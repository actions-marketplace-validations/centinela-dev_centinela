//! Embedded `tree-sitter` symbol & caller/callee context graph for local review and MCP.
//!
//! Pure over `(path, source)` inputs (zero ambient I/O), targeting `<20 ms` indexing on typical repos.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use tree_sitter::{Language, Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageId {
    TypeScript,
    Tsx,
    JavaScript,
    Rust,
    Go,
    Python,
}

impl LanguageId {
    pub fn from_path(path: &str) -> Option<Self> {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".tsx") {
            Some(Self::Tsx)
        } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
            Some(Self::TypeScript)
        } else if lower.ends_with(".js")
            || lower.ends_with(".jsx")
            || lower.ends_with(".mjs")
            || lower.ends_with(".cjs")
        {
            Some(Self::JavaScript)
        } else if lower.ends_with(".rs") {
            Some(Self::Rust)
        } else if lower.ends_with(".go") {
            Some(Self::Go)
        } else if lower.ends_with(".py") {
            Some(Self::Python)
        } else {
            None
        }
    }

    fn ts_language(self) -> Language {
        match self {
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolDef {
    pub name: String,
    pub kind: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    pub exported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallSite {
    pub callee: String,
    pub file: String,
    pub line: usize,
    pub enclosing_symbol: Option<String>,
    pub snippet: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChangedFileLines {
    pub file: String,
    /// `None` means the whole file.
    #[serde(default)]
    pub touched: Option<TouchedLines>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TouchedLines {
    /// Added or modified lines in the new file.
    pub added: Vec<usize>,
    /// For each removal, the new-file line that follows it.
    pub gaps: Vec<usize>,
}

impl TouchedLines {
    fn touches(&self, sym: &SymbolDef) -> bool {
        // A Python body has no closing line, so removing its last line leaves a gap just past the end.
        let open_ended = LanguageId::from_path(&sym.file) == Some(LanguageId::Python);
        let last_gap = sym.end_line + usize::from(open_ended);
        any_in(&self.added, sym.start_line, sym.end_line)
            || any_in(&self.gaps, sym.start_line + 1, last_gap)
    }
}

/// Whether an ascending list has a value in `first..=last`.
fn any_in(sorted: &[usize], first: usize, last: usize) -> bool {
    let i = sorted.partition_point(|&line| line < first);
    sorted.get(i).is_some_and(|&line| line <= last)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedFileRank {
    pub file: String,
    pub score: usize,
    pub caller_hits: usize,
    pub callee_hits: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphStats {
    pub files_indexed: usize,
    pub symbols_indexed: usize,
    pub calls_indexed: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactReport {
    pub changed_symbols: Vec<SymbolDef>,
    pub callers: Vec<CallSite>,
    pub callees: Vec<SymbolDef>,
    pub related_files: Vec<RelatedFileRank>,
    pub stats: GraphStats,
}

#[derive(Debug, Clone)]
pub struct ContextGraph {
    pub symbols: Vec<SymbolDef>,
    pub calls: Vec<CallSite>,
    pub files_indexed: usize,
    pub build_elapsed_ms: u64,
}

fn node_text<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

/// First line of a node, decoding only that line because an outer node can span the whole file.
fn first_line_trimmed(node: Node<'_>, src: &[u8], max_chars: usize) -> String {
    let text = &src[node.byte_range()];
    let window = &text[..text.len().min(max_chars * 8)];
    let first = window.split(|&b| b == b'\n').next().unwrap_or_default();
    String::from_utf8_lossy(first)
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

fn is_exported(node: Node<'_>, lang: LanguageId, src: &[u8], in_export: bool) -> bool {
    let name = || {
        node.child_by_field_name("name")
            .map_or("", |n| node_text(n, src))
    };
    match lang {
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => in_export,
        LanguageId::Rust => {
            let mut cursor = node.walk();
            node.children(&mut cursor)
                .any(|c| c.kind() == "visibility_modifier" && node_text(c, src).starts_with("pub"))
        }
        LanguageId::Go => name().chars().next().is_some_and(char::is_uppercase),
        LanguageId::Python => !name().starts_with('_'),
    }
}

/// The called name: the last identifier of a member, path or generic expression.
fn callee_name(callee: Node<'_>, src: &[u8]) -> Option<String> {
    let mut node = callee;
    loop {
        let next = match node.kind() {
            "identifier" | "property_identifier" | "private_property_identifier"
            | "field_identifier" | "type_identifier" => break,
            "member_expression" | "nested_identifier" => node.child_by_field_name("property"),
            "selector_expression" | "field_expression" => node.child_by_field_name("field"),
            "attribute" => node.child_by_field_name("attribute"),
            "scoped_identifier" => node.child_by_field_name("name"),
            "generic_function" => node.child_by_field_name("function"),
            "parenthesized_expression" | "non_null_expression" => node.named_child(0),
            _ => None,
        };
        node = next?;
    }
    let name = node_text(node, src);
    (!name.is_empty() && name.len() <= 80).then(|| name.to_owned())
}

/// What a node inherits from its parent during the walk.
#[derive(Clone, Copy)]
struct Scope {
    enclosing: Option<usize>,
    in_export: bool,
}

/// Collects symbols and calls in source order. The explicit stack keeps deeply nested or
/// generated source from overflowing the thread stack and killing the MCP server.
fn walk_tree(
    root: Node<'_>,
    lang: LanguageId,
    file: &str,
    src: &[u8],
    symbols: &mut Vec<SymbolDef>,
    calls: &mut Vec<CallSite>,
) {
    let mut cursor = root.walk();
    let mut pending: Vec<(Node<'_>, Scope)> = vec![(
        root,
        Scope {
            enclosing: None,
            in_export: false,
        },
    )];
    while let Some((node, scope)) = pending.pop() {
        let enclosing = visit_node(node, lang, file, src, scope, symbols, calls);
        let kind = node.kind();
        let inner = Scope {
            enclosing,
            // `export const x = ...` puts a declaration between the export and the declarator.
            in_export: kind == "export_statement"
                || (scope.in_export
                    && matches!(kind, "lexical_declaration" | "variable_declaration")),
        };
        let first_child = pending.len();
        pending.extend(node.children(&mut cursor).map(|child| (child, inner)));
        pending[first_child..].reverse();
    }
}

fn has_function_value(node: Node<'_>) -> bool {
    node.child_by_field_name("value").is_some_and(|v| {
        matches!(
            v.kind(),
            "arrow_function" | "function_expression" | "function"
        )
    })
}

/// Records what `node` defines or calls and returns the index of the symbol enclosing its children.
fn visit_node(
    node: Node<'_>,
    lang: LanguageId,
    file: &str,
    src: &[u8],
    scope: Scope,
    symbols: &mut Vec<SymbolDef>,
    calls: &mut Vec<CallSite>,
) -> Option<usize> {
    let kind = node.kind();
    let mut enclosing = scope.enclosing;

    // 1. Symbol definitions
    let sym_info: Option<(String, &str, bool)> = match lang {
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => match kind {
            "function_declaration" | "generator_function_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported(node, lang, src, scope.in_export))),
            "method_definition" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "method", false)),
            "class_declaration" | "abstract_class_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "class", is_exported(node, lang, src, scope.in_export))),
            "interface_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "interface", is_exported(node, lang, src, scope.in_export))),
            "type_alias_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "type", is_exported(node, lang, src, scope.in_export))),
            "enum_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "enum", is_exported(node, lang, src, scope.in_export))),
            // Class fields holding a function, named `name` in the TS grammar and `property` in the JS one.
            "public_field_definition" | "field_definition" if has_function_value(node) => node
                .child_by_field_name("name")
                .or_else(|| node.child_by_field_name("property"))
                .map(|n| (node_text(n, src).to_owned(), "method", false)),
            "variable_declarator" => {
                // Capture arrow functions and exported const bindings.
                let is_fn_val = has_function_value(node);
                let exported = scope.in_export;
                if is_fn_val || exported {
                    node.child_by_field_name("name")
                        .filter(|n| n.kind() == "identifier")
                        .map(|n| {
                            (
                                node_text(n, src).to_owned(),
                                if is_fn_val { "function" } else { "const" },
                                exported,
                            )
                        })
                } else {
                    None
                }
            }
            _ => None,
        },
        LanguageId::Rust => match kind {
            "function_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported(node, lang, src, scope.in_export))),
            "struct_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "struct", is_exported(node, lang, src, scope.in_export))),
            "enum_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "enum", is_exported(node, lang, src, scope.in_export))),
            "trait_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "trait", is_exported(node, lang, src, scope.in_export))),
            "type_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "type", is_exported(node, lang, src, scope.in_export))),
            _ => None,
        },
        LanguageId::Go => match kind {
            "function_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported(node, lang, src, scope.in_export))),
            "method_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "method", is_exported(node, lang, src, scope.in_export))),
            "type_spec" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "type", is_exported(node, lang, src, scope.in_export))),
            _ => None,
        },
        LanguageId::Python => match kind {
            "function_definition" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported(node, lang, src, scope.in_export))),
            "class_definition" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "class", is_exported(node, lang, src, scope.in_export))),
            _ => None,
        },
    };

    if let Some((name, sym_kind, exported)) = sym_info
        && !name.is_empty()
    {
        symbols.push(SymbolDef {
            name,
            kind: sym_kind.to_owned(),
            file: file.to_owned(),
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            signature: first_line_trimmed(node, src, 140),
            exported,
        });
        enclosing = Some(symbols.len() - 1);
    }

    // 2. Calls
    let mut record = |callee: Option<String>, at: Node<'_>| {
        if let Some(callee) = callee {
            calls.push(CallSite {
                callee,
                file: file.to_owned(),
                line: at.start_position().row + 1,
                enclosing_symbol: enclosing.map(|i| symbols[i].name.clone()),
                snippet: first_line_trimmed(at, src, 120),
            });
        }
    };
    match kind {
        "call_expression" | "call" | "new_expression" => {
            let target = node
                .child_by_field_name("function")
                .or_else(|| node.child_by_field_name("constructor"));
            record(target.and_then(|t| callee_name(t, src)), node);
        }
        // Lowercase JSX names are DOM elements, not components.
        "jsx_opening_element" | "jsx_self_closing_element" => {
            let component = node.child_by_field_name("name").filter(|n| {
                n.kind() != "identifier" || node_text(*n, src).starts_with(char::is_uppercase)
            });
            record(component.and_then(|n| callee_name(n, src)), node);
        }
        // Macro arguments are raw tokens: a name directly followed by `(...)` is a call.
        "token_tree" => {
            let mut cursor = node.walk();
            let mut name: Option<Node<'_>> = None;
            for child in node.children(&mut cursor) {
                if child.kind() == "token_tree" && src[child.start_byte()] == b'(' {
                    record(name.and_then(|n| callee_name(n, src)), name.unwrap_or(child));
                }
                name = (child.kind() == "identifier").then_some(child);
            }
        }
        _ => {}
    }
    enclosing
}

impl ContextGraph {
    /// Parses all supported files with embedded `tree-sitter` grammars into a symbol + caller graph.
    pub fn build(files: &[(String, String)]) -> Self {
        let started = Instant::now();
        let mut parsers: HashMap<LanguageId, Parser> = HashMap::new();
        let mut symbols = Vec::new();
        let mut calls = Vec::new();
        let mut files_indexed = 0usize;

        for (path, source) in files {
            let Some(lang) = LanguageId::from_path(path) else {
                continue;
            };
            let parser = parsers.entry(lang).or_insert_with(|| {
                let mut p = Parser::new();
                p.set_language(&lang.ts_language())
                    .expect("embedded tree-sitter grammar matches library ABI");
                p
            });
            let Some(tree) = parser.parse(source.as_str(), None) else {
                continue;
            };
            files_indexed += 1;
            walk_tree(
                tree.root_node(),
                lang,
                path,
                source.as_bytes(),
                &mut symbols,
                &mut calls,
            );
        }

        Self {
            symbols,
            calls,
            files_indexed,
            build_elapsed_ms: started.elapsed().as_millis() as u64,
        }
    }

    /// Computes symbol/caller/callee impact and ranked related files for a set of changed files & lines.
    pub fn impact(
        &self,
        changes: &[ChangedFileLines],
        max_callers: usize,
        max_related: usize,
    ) -> ImpactReport {
        let changed_map: HashMap<&str, Option<&TouchedLines>> = changes
            .iter()
            .map(|c| (c.file.as_str(), c.touched.as_ref()))
            .collect();

        let mut changed_symbols: Vec<SymbolDef> = self
            .symbols
            .iter()
            .filter(|sym| {
                changed_map
                    .get(sym.file.as_str())
                    .is_some_and(|touched| touched.is_none_or(|t| t.touches(sym)))
            })
            .cloned()
            .collect();
        changed_symbols.sort_by(|a, b| a.file.cmp(&b.file).then(a.start_line.cmp(&b.start_line)));

        let changed_names: HashSet<&str> = changed_symbols.iter().map(|s| s.name.as_str()).collect();

        // Cross-file and intra-file callers of changed symbols (prioritize cross-file).
        let mut seen_caller: HashSet<(&str, usize, &str)> = HashSet::new();
        let mut cross_callers: Vec<CallSite> = Vec::new();
        let mut same_callers: Vec<CallSite> = Vec::new();
        let mut caller_hits_by_file: HashMap<String, usize> = HashMap::new();

        for call in &self.calls {
            if !changed_names.contains(call.callee.as_str()) {
                continue;
            }
            if !seen_caller.insert((call.file.as_str(), call.line, call.callee.as_str())) {
                continue;
            }
            if !changed_map.contains_key(call.file.as_str()) {
                *caller_hits_by_file.entry(call.file.clone()).or_insert(0) += 1;
                cross_callers.push(call.clone());
            } else {
                same_callers.push(call.clone());
            }
        }
        cross_callers.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
        same_callers.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
        let mut callers = cross_callers;
        callers.extend(same_callers);
        callers.truncate(max_callers);

        // Callees invoked inside changed lines/symbols, resolved to definitions in other files.
        let mut outgoing_names: HashSet<&str> = HashSet::new();
        for call in &self.calls {
            let Some(touched) = changed_map.get(call.file.as_str()) else {
                continue;
            };
            let inside_change = touched.is_none_or(|t| any_in(&t.added, call.line, call.line))
                || call
                    .enclosing_symbol
                    .as_deref()
                    .is_some_and(|enc| changed_names.contains(enc));
            if inside_change {
                outgoing_names.insert(call.callee.as_str());
            }
        }

        let mut callees: Vec<SymbolDef> = Vec::new();
        let mut seen_callee: HashSet<(&str, &str, usize)> = HashSet::new();
        let mut callee_hits_by_file: HashMap<String, usize> = HashMap::new();
        for sym in &self.symbols {
            if changed_map.contains_key(sym.file.as_str()) {
                continue;
            }
            if !outgoing_names.contains(sym.name.as_str()) {
                continue;
            }
            if seen_callee.insert((sym.file.as_str(), sym.name.as_str(), sym.start_line)) {
                *callee_hits_by_file.entry(sym.file.clone()).or_insert(0) += 1;
                callees.push(sym.clone());
            }
        }
        callees.sort_by(|a, b| a.file.cmp(&b.file).then(a.start_line.cmp(&b.start_line)));
        callees.truncate(max_callers);

        // Rank related files outside the changed set by caller & callee coupling.
        let mut all_related_files: HashSet<String> = HashSet::new();
        for f in caller_hits_by_file.keys() {
            all_related_files.insert(f.clone());
        }
        for f in callee_hits_by_file.keys() {
            all_related_files.insert(f.clone());
        }
        let mut related_files: Vec<RelatedFileRank> = all_related_files
            .into_iter()
            .map(|file| {
                let caller_hits = caller_hits_by_file.get(&file).copied().unwrap_or(0);
                let callee_hits = callee_hits_by_file.get(&file).copied().unwrap_or(0);
                RelatedFileRank {
                    file,
                    score: caller_hits * 3 + callee_hits * 2,
                    caller_hits,
                    callee_hits,
                }
            })
            .collect();
        related_files.sort_by(|a, b| b.score.cmp(&a.score).then(a.file.cmp(&b.file)));
        related_files.truncate(max_related);

        ImpactReport {
            changed_symbols,
            callers,
            callees,
            related_files,
            stats: GraphStats {
                files_indexed: self.files_indexed,
                symbols_indexed: self.symbols.len(),
                calls_indexed: self.calls.len(),
                elapsed_ms: self.build_elapsed_ms,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_cross_file_symbol_and_caller_graph_across_languages() {
        let files = vec![
            (
                "src/auth.ts".to_owned(),
                "export function verifyToken(raw: string): boolean {\n  return parseClaims(raw) !== null;\n}\n".to_owned(),
            ),
            (
                "src/claims.ts".to_owned(),
                "export function parseClaims(raw: string) {\n  return raw.length > 0 ? { sub: raw } : null;\n}\n".to_owned(),
            ),
            (
                "src/handler.tsx".to_owned(),
                "import { verifyToken } from './auth';\nexport function AuthGate(token: string) {\n  if (!verifyToken(token)) return null;\n  return <div />;\n}\n".to_owned(),
            ),
            (
                "internal/server.go".to_owned(),
                "package main\nfunc HandleAuth() {\n  verifyToken(\"x\")\n}\n".to_owned(),
            ),
            (
                "crates/core/src/lib.rs".to_owned(),
                "pub fn check_budget(limit: u64) -> bool {\n    limit > 0\n}\n".to_owned(),
            ),
            (
                "scripts/tool.py".to_owned(),
                "def run_check():\n    return check_budget(10)\n".to_owned(),
            ),
        ];

        let graph = ContextGraph::build(&files);
        assert_eq!(graph.files_indexed, 6);
        assert!(graph.symbols.iter().any(|s| s.name == "verifyToken" && s.exported));
        assert!(graph.symbols.iter().any(|s| s.name == "check_budget" && s.exported));

        let report = graph.impact(
            &[ChangedFileLines {
                file: "src/auth.ts".into(),
                touched: Some(TouchedLines {
                    added: vec![2],
                    gaps: Vec::new(),
                }),
            }],
            20,
            10,
        );
        assert_eq!(report.changed_symbols.len(), 1);
        assert_eq!(report.changed_symbols[0].name, "verifyToken");
        assert!(
            report
                .callers
                .iter()
                .any(|c| c.file == "src/handler.tsx" && c.enclosing_symbol.as_deref() == Some("AuthGate"))
        );
        assert!(report.callees.iter().any(|c| c.name == "parseClaims" && c.file == "src/claims.ts"));
        assert!(report.related_files.iter().any(|r| r.file == "src/handler.tsx"));
        assert!(report.related_files.iter().any(|r| r.file == "src/claims.ts"));
    }

    #[test]
    fn deeply_nested_source_does_not_overflow_the_stack() {
        let depth = 20_000;
        let source = format!("const x = {}hit(){};\n", "[".repeat(depth), "]".repeat(depth));
        let graph = ContextGraph::build(&[("src/deep.js".to_owned(), source)]);
        assert_eq!(graph.files_indexed, 1);
        assert_eq!(graph.calls[0].callee, "hit");
    }

    fn graph_of(path: &str, source: &str) -> ContextGraph {
        ContextGraph::build(&[(path.to_owned(), source.to_owned())])
    }

    #[test]
    fn records_components_macro_calls_turbofish_and_function_fields() {
        let calls = |path: &str, source: &str| -> Vec<(String, Option<String>)> {
            graph_of(path, source)
                .calls
                .into_iter()
                .map(|c| (c.callee, c.enclosing_symbol))
                .collect()
        };
        let by = |callee: &str, symbol: &str| (callee.to_owned(), Some(symbol.to_owned()));
        assert_eq!(
            calls("a.tsx", "function Page() { return <Form.Row><Button /><div /></Form.Row>; }"),
            vec![by("Row", "Page"), by("Button", "Page")]
        );
        assert_eq!(
            calls(
                "a.rs",
                "fn t() { assert_eq!(cfg.budget(1), x[0]); crate::load::<Config>(p); vec![a, b]; }"
            ),
            vec![by("budget", "t"), by("load", "t")]
        );
        for path in ["a.ts", "a.js"] {
            assert_eq!(
                calls(path, "class A { size = 1; run = () => { go(); }; }"),
                vec![by("go", "run")]
            );
        }
        let base = graph_of("b.ts", "export abstract class Base { stop() {} }");
        assert_eq!((base.symbols[0].name.as_str(), base.symbols[0].exported), ("Base", true));
    }

    #[test]
    fn removals_mark_only_the_symbol_they_were_in() {
        let changed = |path: &str, source: &str, gap: usize| -> Vec<String> {
            let touched = Some(TouchedLines {
                added: Vec::new(),
                gaps: vec![gap],
            });
            let change = ChangedFileLines {
                file: path.into(),
                touched,
            };
            let report = graph_of(path, source).impact(&[change], 10, 10);
            report.changed_symbols.into_iter().map(|s| s.name).collect()
        };
        let js = "function a() {\n}\nfunction b() {\n}\n";
        assert_eq!(changed("a.js", js, 4), vec!["b"]);
        assert_eq!(changed("a.js", js, 3), Vec::<String>::new());
        assert_eq!(changed("a.py", "def a():\n    x()\n\ndef b():\n    y()\n", 3), vec!["a"]);
    }

    #[test]
    fn nested_functions_and_call_chains_stay_near_linear() {
        let depth = 12_000;
        let nested = "function a(){\n".repeat(depth) + &"}".repeat(depth);
        let chained = format!("x{}", ".then()".repeat(depth));
        let started = Instant::now();
        assert_eq!(graph_of("a.js", &nested).symbols.len(), depth);
        assert_eq!(graph_of("b.js", &chained).calls.len(), depth);
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
