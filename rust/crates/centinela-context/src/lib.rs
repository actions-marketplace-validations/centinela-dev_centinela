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
    #[serde(default)]
    pub lines: Vec<usize>,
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

fn first_line_trimmed(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    first.chars().take(max_chars).collect()
}

fn is_exported_parent(node: Node<'_>, lang: LanguageId, src: &[u8]) -> bool {
    match lang {
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            node.parent().is_some_and(|p| p.kind() == "export_statement")
        }
        LanguageId::Rust => {
            let mut cursor = node.walk();
            node.children(&mut cursor)
                .any(|c| c.kind() == "visibility_modifier" && node_text(c, src).starts_with("pub"))
        }
        LanguageId::Go => node
            .child_by_field_name("name")
            .map(|n| node_text(n, src))
            .is_some_and(|s| s.chars().next().is_some_and(char::is_uppercase)),
        LanguageId::Python => node
            .child_by_field_name("name")
            .map(|n| node_text(n, src))
            .is_some_and(|s| !s.starts_with('_')),
    }
}

fn extract_callee_name(callee_node: Node<'_>, src: &[u8]) -> Option<String> {
    let text = node_text(callee_node, src).trim();
    if text.is_empty() {
        return None;
    }
    // Extract trailing identifier from member/path expressions (`obj.method`, `mod::func`, `self.run`).
    let leaf = text
        .rsplit(['.', ':', '?'])
        .next()
        .unwrap_or(text)
        .trim();
    if leaf.is_empty() || leaf.len() > 80 {
        return None;
    }
    if leaf
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
    {
        Some(leaf.to_owned())
    } else {
        None
    }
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
    let mut pending: Vec<(Node<'_>, Option<usize>)> = vec![(root, None)];
    while let Some((node, enclosing)) = pending.pop() {
        let inner = visit_node(node, lang, file, src, enclosing, symbols, calls);
        let first_child = pending.len();
        pending.extend(node.children(&mut cursor).map(|child| (child, inner)));
        pending[first_child..].reverse();
    }
}

/// Records what `node` defines or calls and returns the index of the symbol enclosing its children.
fn visit_node(
    node: Node<'_>,
    lang: LanguageId,
    file: &str,
    src: &[u8],
    enclosing: Option<usize>,
    symbols: &mut Vec<SymbolDef>,
    calls: &mut Vec<CallSite>,
) -> Option<usize> {
    let kind = node.kind();
    let mut enclosing = enclosing;

    // 1. Symbol definitions
    let sym_info: Option<(String, &str, bool)> = match lang {
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => match kind {
            "function_declaration" | "generator_function_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported_parent(node, lang, src))),
            "method_definition" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "method", false)),
            "class_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "class", is_exported_parent(node, lang, src))),
            "interface_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "interface", is_exported_parent(node, lang, src))),
            "type_alias_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "type", is_exported_parent(node, lang, src))),
            "enum_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "enum", is_exported_parent(node, lang, src))),
            "variable_declarator" => {
                // Capture arrow functions and exported const bindings.
                let is_fn_val = node.child_by_field_name("value").is_some_and(|v| {
                    matches!(v.kind(), "arrow_function" | "function_expression" | "function")
                });
                let exported = node
                    .parent()
                    .and_then(|p| p.parent())
                    .is_some_and(|gp| gp.kind() == "export_statement");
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
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported_parent(node, lang, src))),
            "struct_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "struct", is_exported_parent(node, lang, src))),
            "enum_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "enum", is_exported_parent(node, lang, src))),
            "trait_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "trait", is_exported_parent(node, lang, src))),
            "type_item" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "type", is_exported_parent(node, lang, src))),
            _ => None,
        },
        LanguageId::Go => match kind {
            "function_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported_parent(node, lang, src))),
            "method_declaration" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "method", is_exported_parent(node, lang, src))),
            "type_spec" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "type", is_exported_parent(node, lang, src))),
            _ => None,
        },
        LanguageId::Python => match kind {
            "function_definition" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "function", is_exported_parent(node, lang, src))),
            "class_definition" => node
                .child_by_field_name("name")
                .map(|n| (node_text(n, src).to_owned(), "class", is_exported_parent(node, lang, src))),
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
            signature: first_line_trimmed(node_text(node, src), 140),
            exported,
        });
        enclosing = Some(symbols.len() - 1);
    }

    // 2. Call expressions
    let call_target = match lang {
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            if kind == "call_expression" {
                node.child_by_field_name("function")
            } else if kind == "new_expression" {
                node.child_by_field_name("constructor")
            } else {
                None
            }
        }
        LanguageId::Rust | LanguageId::Go | LanguageId::Python => {
            if kind == "call_expression" || kind == "call" {
                node.child_by_field_name("function")
            } else {
                None
            }
        }
    };
    if let Some(target) = call_target
        && let Some(callee) = extract_callee_name(target, src)
    {
        calls.push(CallSite {
            callee,
            file: file.to_owned(),
            line: node.start_position().row + 1,
            enclosing_symbol: enclosing.map(|i| symbols[i].name.clone()),
            snippet: first_line_trimmed(node_text(node, src), 120),
        });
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
        let changed_map: HashMap<&str, HashSet<usize>> = changes
            .iter()
            .map(|c| (c.file.as_str(), c.lines.iter().copied().collect()))
            .collect();

        let mut changed_symbols: Vec<SymbolDef> = self
            .symbols
            .iter()
            .filter(|sym| {
                let Some(line_set) = changed_map.get(sym.file.as_str()) else {
                    return false;
                };
                if line_set.is_empty() {
                    return true;
                }
                line_set
                    .iter()
                    .any(|&ln| ln >= sym.start_line && ln <= sym.end_line)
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
            let Some(line_set) = changed_map.get(call.file.as_str()) else {
                continue;
            };
            let inside_change = line_set.is_empty()
                || line_set.contains(&call.line)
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
                lines: vec![2],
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
}
