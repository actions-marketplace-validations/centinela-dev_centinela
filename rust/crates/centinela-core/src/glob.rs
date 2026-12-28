//! Linear-time NFA glob matcher matching `src/lib/core.mjs:globToRegExp`.
//!
//! Supports `*`, `**`, `?`, `{a,b}` (including nested alternation), and `\` escapes.
//! Brackets `[` / `]` stay literal, wildcards span newlines, and matching never backtracks.

#[derive(Debug, Clone)]
enum Token {
    Literal(char),
    One,
    Star,
    Deep,
    Dirs,
    Alt(Vec<Vec<Token>>),
}

/// Escapes a real file name so it matches only itself.
pub fn escape_glob(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if matches!(ch, '*' | '?' | '{' | '}' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn is_escape(chars: &[char], i: usize) -> bool {
    chars[i] == '\\' && i + 1 < chars.len()
}

fn starts_with_dirs(chars: &[char], idx: usize) -> bool {
    idx + 2 < chars.len() && chars[idx] == '*' && chars[idx + 1] == '*' && chars[idx + 2] == '/'
}

fn run_end(chars: &[char], from: usize) -> usize {
    let mut end = from;
    while end < chars.len()
        && (chars[end] == '*' || chars[end] == '?')
        && !(end > from && starts_with_dirs(chars, end))
    {
        end += 1;
    }
    end
}

fn closing_brace(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        if is_escape(chars, i) {
            i += 2;
            continue;
        }
        if chars[i] == '{' {
            depth += 1;
        } else if chars[i] == '}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn alternatives(body: &[char]) -> Vec<&[char]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut from = 0usize;
    let mut i = 0usize;
    while i < body.len() {
        if is_escape(body, i) {
            i += 2;
            continue;
        }
        if body[i] == '{' {
            depth += 1;
        } else if body[i] == '}' {
            depth = depth.saturating_sub(1);
        } else if body[i] == ',' && depth == 0 {
            parts.push(&body[from..i]);
            from = i + 1;
        }
        i += 1;
    }
    parts.push(&body[from..]);
    parts
}

fn tokenize_chars(chars: &[char]) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if starts_with_dirs(chars, i) {
            tokens.push(Token::Dirs);
            i += 3;
        } else if ch == '*' || ch == '?' {
            let end = run_end(chars, i);
            while i < end {
                if chars[i] == '?' {
                    tokens.push(Token::One);
                    i += 1;
                } else if i + 1 < end && chars[i + 1] == '*' {
                    tokens.push(Token::Deep);
                    i += 2;
                } else {
                    tokens.push(Token::Star);
                    i += 1;
                }
            }
        } else if is_escape(chars, i) {
            tokens.push(Token::Literal(chars[i + 1]));
            i += 2;
        } else if ch == '{'
            && let Some(end) = closing_brace(chars, i)
            && end > 0
        {
            let opts = alternatives(&chars[i + 1..end]);
            if opts.len() > 1 {
                tokens.push(Token::Alt(opts.into_iter().map(tokenize_chars).collect()));
                i = end + 1;
            } else {
                tokens.push(Token::Literal(ch));
                i += 1;
            }
        } else {
            tokens.push(Token::Literal(ch));
            i += 1;
        }
    }
    tokens
}

fn advance(tokens: &[Token], file: &[char], from: Vec<u8>) -> Vec<u8> {
    let n = file.len();
    let mut at = from;
    for token in tokens {
        let mut out = vec![0u8; n + 1];
        match token {
            Token::Alt(options) => {
                for opt in options {
                    let reached = advance(opt, file, at.clone());
                    for j in 0..=n {
                        out[j] |= reached[j];
                    }
                }
            }
            Token::Star => {
                for j in 0..=n {
                    out[j] = if at[j] != 0 || (j > 0 && out[j - 1] != 0 && file[j - 1] != '/') {
                        1
                    } else {
                        0
                    };
                }
            }
            Token::Deep => {
                for j in 0..=n {
                    out[j] = if at[j] != 0 || (j > 0 && out[j - 1] != 0) {
                        1
                    } else {
                        0
                    };
                }
            }
            Token::Dirs => {
                let mut seen = 0u8;
                for j in 0..=n {
                    out[j] = if at[j] != 0 || (j > 0 && file[j - 1] == '/' && seen != 0) {
                        1
                    } else {
                        0
                    };
                    seen |= at[j];
                }
            }
            Token::One => {
                for j in 0..n {
                    if at[j] != 0 && file[j] != '/' {
                        out[j + 1] = 1;
                    }
                }
            }
            Token::Literal(expected) => {
                for j in 0..n {
                    if at[j] != 0 && file[j] == *expected {
                        out[j + 1] = 1;
                    }
                }
            }
        }
        at = out;
    }
    at
}

#[derive(Debug, Clone)]
pub struct Glob {
    tokens: Vec<Token>,
}

impl Glob {
    pub fn compile(glob: &str) -> Self {
        let chars: Vec<char> = glob.chars().collect();
        Self {
            tokens: tokenize_chars(&chars),
        }
    }

    pub fn is_match(&self, file: &str) -> bool {
        let chars: Vec<char> = file.chars().collect();
        let mut start = vec![0u8; chars.len() + 1];
        start[0] = 1;
        advance(&self.tokens, &chars, start)[chars.len()] == 1
    }
}

#[derive(Debug, Clone, Default)]
pub struct GlobMatcher {
    patterns: Vec<Glob>,
}

impl GlobMatcher {
    pub fn new<S: AsRef<str>>(globs: &[S]) -> Self {
        Self {
            patterns: globs.iter().map(|g| Glob::compile(g.as_ref())).collect(),
        }
    }

    pub fn is_match(&self, file: &str) -> bool {
        self.patterns.iter().any(|p| p.is_match(file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_stars_double_stars_braces_brackets_and_newlines() {
        assert!(Glob::compile("src/**/*.{tsx,vue}").is_match("src/orders/Table.vue"));
        assert!(!Glob::compile("src/**/*.{tsx,vue}").is_match("src/orders/export.js"));
        assert!(Glob::compile("views/[locale]/page.html").is_match("views/[locale]/page.html"));
        assert!(Glob::compile("secrets/**").is_match("secrets/a\nb"));
        assert!(Glob::compile("**/*a*b*c*d*e*f*g*h*.env").is_match("config/xaxbxcxdxexfxgxh.env"));
        assert!(Glob::compile("{a,b}/{c,d}/{e,f}/*x*x*x*x*x*x*x").is_match("a/c/e/xxxxxxx"));
        assert!(Glob::compile(&escape_glob("a*b?{c,d}\\e")).is_match("a*b?{c,d}\\e"));
        assert!(!Glob::compile(&escape_glob("a*b")).is_match("axxb"));
    }

    #[test]
    fn stays_linear_on_adversarial_stars_and_braces() {
        let g = Glob::compile("********************x");
        assert!(!g.is_match(&"a".repeat(200)));
        let nested = Glob::compile("{{a,b},{c,d}}/**/*.ts");
        assert!(nested.is_match("d/foo/bar.ts"));
        assert!(Glob::compile("a/{single}/b").is_match("a/{single}/b"));
    }
}
