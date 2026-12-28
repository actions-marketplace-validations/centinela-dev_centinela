//! Static ReDoS risk analyzer matching `src/lib/core.mjs:regexRisk`.
//!
//! Builds a position automaton over JS regex syntax without ever executing the regex,
//! checking for exponential ambiguity and polynomial worst-case step counts.

use crate::core::MAX_PATTERN_LINE_LENGTH;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

const MAX_REGEX_ATOMS: usize = 500;
const MAX_REGEX_COPIES: usize = 4;
const MAX_REGEX_SEARCH: usize = 200_000;
const MAX_REGEX_STEPS: u64 = 100_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(bits: usize) -> Self {
        Self {
            words: vec![0; bits.div_ceil(64).max(1)],
        }
    }

    fn all(bits: usize) -> Self {
        let mut bs = Self::new(bits);
        for i in 0..bits {
            bs.set(i);
        }
        bs
    }

    fn set(&mut self, bit: usize) {
        self.words[bit / 64] |= 1u64 << (bit % 64);
    }

    fn get(&self, bit: usize) -> bool {
        (self.words[bit / 64] >> (bit % 64)) & 1 != 0
    }

    fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    fn intersects(&self, other: &Self) -> bool {
        self.words
            .iter()
            .zip(&other.words)
            .any(|(&a, &b)| (a & b) != 0)
    }

    fn bitand(&self, other: &Self) -> Self {
        Self {
            words: self
                .words
                .iter()
                .zip(&other.words)
                .map(|(&a, &b)| a & b)
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct Node {
    source: String,
    next: BTreeMap<usize, u64>,
    loop_id: i32,
    span: usize,
    sealed: bool,
    chars: BitSet,
}

#[derive(Debug, Clone)]
struct Fragment {
    empty: u64,
    first: Vec<(usize, u64)>,
    last: Vec<(usize, u64)>,
    length: usize,
    end: usize,
    branches: usize,
}

impl Fragment {
    fn nothing(end: usize) -> Self {
        Self {
            empty: 1,
            first: Vec::new(),
            last: Vec::new(),
            length: 0,
            end,
            branches: 1,
        }
    }
}

/// Strips a trailing unescaped `.*` or `.*?` using explicit trailing backslash parity.
fn strip_trailing_dot_star(pattern: &str) -> &str {
    let candidate = if let Some(prefix) = pattern.strip_suffix(".*?") {
        prefix
    } else if let Some(prefix) = pattern.strip_suffix(".*") {
        prefix
    } else {
        return pattern;
    };
    let backslashes = candidate.bytes().rev().take_while(|&b| b == b'\\').count();
    if backslashes.is_multiple_of(2) {
        candidate
    } else {
        pattern
    }
}

/// Token stream in either UTF-16 code units (legacy mode) or Unicode scalars (`u`/`v` mode).
#[derive(Debug, Clone)]
struct CodeStream {
    units: Vec<u32>,
    unicode: bool,
}

impl CodeStream {
    fn new(pattern: &str, unicode: bool) -> Self {
        let units = if unicode {
            pattern.chars().map(|c| c as u32).collect()
        } else {
            pattern.encode_utf16().map(u32::from).collect()
        };
        Self { units, unicode }
    }

    fn len(&self) -> usize {
        self.units.len()
    }

    fn get(&self, idx: usize) -> Option<u32> {
        self.units.get(idx).copied()
    }

    fn slice_to_string(&self, start: usize, end: usize) -> String {
        let mut out = String::new();
        for &u in &self.units[start..end] {
            if let Some(c) = char::from_u32(u) {
                out.push(c);
            } else {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
        out
    }
}

fn is_ascii_hex(u: u32) -> bool {
    matches!(u, 0x30..=0x39 | 0x41..=0x46 | 0x61..=0x66)
}

fn is_ascii_digit(u: u32) -> bool {
    matches!(u, 0x30..=0x39)
}

fn is_ascii_alpha(u: u32) -> bool {
    matches!(u, 0x41..=0x5A | 0x61..=0x7A)
}

fn parse_hex(units: &[u32]) -> Option<u32> {
    let mut val = 0u32;
    if units.is_empty() {
        return None;
    }
    for &u in units {
        let d = match u {
            0x30..=0x39 => u - 0x30,
            0x41..=0x46 => u - 0x41 + 10,
            0x61..=0x66 => u - 0x61 + 10,
            _ => return None,
        };
        val = val.checked_mul(16)?.checked_add(d)?;
    }
    Some(val)
}

fn class_end(stream: &CodeStream, start: usize, nested: bool) -> Result<usize, String> {
    let mut depth = 0usize;
    let mut i = start;
    while i < stream.len() {
        let ch = stream.units[i];
        if ch == b'\\' as u32 {
            if i + 1 >= stream.len() {
                return Err("Invalid regular expression: unterminated character class".into());
            }
            i += 2;
            continue;
        }
        if ch == b'[' as u32 && (depth == 0 || nested) {
            depth += 1;
        } else if ch == b']' as u32 {
            depth -= 1;
            if depth == 0 {
                return Ok(i + 1);
            }
        }
        i += 1;
    }
    Err("Invalid regular expression: unterminated character class".into())
}

fn atom_end(stream: &CodeStream, start: usize) -> Result<usize, String> {
    let ch = stream.units[start];
    if ch != b'\\' as u32 {
        return Ok(start + 1);
    }
    if start + 1 >= stream.len() {
        return Err("Invalid regular expression: trailing backslash".into());
    }
    let next = stream.units[start + 1];
    if stream.unicode && next == b'u' as u32 && stream.get(start + 2) == Some(b'{' as u32) {
        let mut i = start + 3;
        while i < stream.len() && stream.units[i] != b'}' as u32 {
            i += 1;
        }
        if i >= stream.len() {
            return Err("Invalid regular expression: invalid unicode escape".into());
        }
        return Ok(i + 1);
    }
    if next == b'u' as u32
        && start + 5 < stream.len()
        && stream.units[start + 2..start + 6]
            .iter()
            .all(|&u| is_ascii_hex(u))
    {
        return Ok(start + 6);
    }
    if next == b'x' as u32
        && start + 3 < stream.len()
        && is_ascii_hex(stream.units[start + 2])
        && is_ascii_hex(stream.units[start + 3])
    {
        return Ok(start + 4);
    }
    if next == b'c' as u32 && stream.get(start + 2).is_some_and(is_ascii_alpha) {
        return Ok(start + 3);
    }
    if stream.unicode
        && (next == b'p' as u32 || next == b'P' as u32)
        && stream.get(start + 2) == Some(b'{' as u32)
    {
        let mut i = start + 3;
        while i < stream.len() && stream.units[i] != b'}' as u32 {
            i += 1;
        }
        if i >= stream.len() {
            return Err("Invalid regular expression: invalid property escape".into());
        }
        return Ok(i + 1);
    }
    Ok(start + 2)
}

enum GroupHeader {
    Normal(usize),
    Assertion { end: usize, behind: bool },
}

fn parse_group_header(stream: &CodeStream, start: usize) -> Result<GroupHeader, String> {
    if stream.get(start + 1) != Some(b'?' as u32) {
        return Ok(GroupHeader::Normal(start + 1));
    }
    let Some(c2) = stream.get(start + 2) else {
        return Err("Invalid regular expression: invalid group".into());
    };
    if c2 == b':' as u32 {
        return Ok(GroupHeader::Normal(start + 3));
    }
    if c2 == b'=' as u32 || c2 == b'!' as u32 {
        return Ok(GroupHeader::Assertion {
            end: start + 3,
            behind: false,
        });
    }
    if c2 == b'<' as u32 {
        let Some(c3) = stream.get(start + 3) else {
            return Err("Invalid regular expression: invalid group".into());
        };
        if c3 == b'=' as u32 || c3 == b'!' as u32 {
            return Ok(GroupHeader::Assertion {
                end: start + 4,
                behind: true,
            });
        }
        // Named capturing group `(?<name>...)`
        let mut i = start + 3;
        while i < stream.len() && stream.units[i] != b'>' as u32 {
            i += 1;
        }
        if i >= stream.len() {
            return Err("Invalid regular expression: unterminated group name".into());
        }
        return Ok(GroupHeader::Normal(i + 1));
    }
    // Inline flags `(?i:...)` / `(?im-s:...)`
    let mut i = start + 2;
    while i < stream.len()
        && (is_ascii_alpha(stream.units[i]) || stream.units[i] == b'-' as u32)
    {
        i += 1;
    }
    if stream.get(i) == Some(b':' as u32) && i > start + 2 {
        return Err("it has inline flags".into());
    }
    Err("Invalid regular expression: invalid group".into())
}

struct Quantifier {
    min: usize,
    max: Option<usize>, // None = Infinity
    end: usize,
}

fn parse_quantifier(stream: &CodeStream, start: usize) -> Option<Quantifier> {
    let ch = stream.get(start)?;
    let (min, max, mut end) = if ch == b'*' as u32 {
        (0, None, start + 1)
    } else if ch == b'+' as u32 {
        (1, None, start + 1)
    } else if ch == b'?' as u32 {
        (0, Some(1), start + 1)
    } else if ch == b'{' as u32 {
        let mut i = start + 1;
        let low_start = i;
        while i < stream.len() && is_ascii_digit(stream.units[i]) {
            i += 1;
        }
        if i == low_start {
            return None;
        }
        let low_str: String = stream.units[low_start..i]
            .iter()
            .map(|&u| u as u8 as char)
            .collect();
        let low = low_str.parse::<usize>().ok()?;
        if stream.get(i) == Some(b'}' as u32) {
            (low, Some(low), i + 1)
        } else if stream.get(i) == Some(b',' as u32) {
            i += 1;
            let high_start = i;
            while i < stream.len() && is_ascii_digit(stream.units[i]) {
                i += 1;
            }
            if stream.get(i) != Some(b'}' as u32) {
                return None;
            }
            let high = if i == high_start {
                None
            } else {
                let high_str: String = stream.units[high_start..i]
                    .iter()
                    .map(|&u| u as u8 as char)
                    .collect();
                Some(high_str.parse::<usize>().ok()?)
            };
            (low, high, i + 1)
        } else {
            return None;
        }
    } else {
        return None;
    };
    if stream.get(end) == Some(b'?' as u32) {
        end += 1;
    }
    Some(Quantifier { min, max, end })
}

struct Parser<'a> {
    stream: &'a CodeStream,
    flags: &'a str,
    nodes: Vec<Node>,
    atoms: usize,
    loops: i32,
}

impl<'a> Parser<'a> {
    fn add_node(&mut self, source: String) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(Node {
            source,
            next: BTreeMap::new(),
            loop_id: 0,
            span: 0,
            sealed: false,
            chars: BitSet::new(1),
        });
        idx
    }

    fn repeat(&mut self, from: usize, span: usize) {
        self.loops += 1;
        let lid = self.loops;
        for node in &mut self.nodes[from..] {
            if !node.sealed {
                node.loop_id = lid;
                node.span = span;
            }
        }
    }

    fn connect(&mut self, from: &[(usize, u64)], to: &[(usize, u64)], ways: u64) {
        for &(p, m) in from {
            for &(q, n) in to {
                let add = m.saturating_mul(n).saturating_mul(ways);
                let cur = self.nodes[p].next.get(&q).copied().unwrap_or(0);
                self.nodes[p]
                    .next
                    .insert(q, cur.saturating_add(add).min(MAX_REGEX_STEPS));
            }
        }
    }

    fn weigh(entries: &[(usize, u64)], ways: u64) -> Vec<(usize, u64)> {
        if ways == 0 {
            return Vec::new();
        }
        entries
            .iter()
            .map(|&(p, n)| (p, n.saturating_mul(ways).min(MAX_REGEX_STEPS)))
            .collect()
    }

    fn concat(&mut self, a: Fragment, b: Fragment) -> Fragment {
        self.connect(&a.last, &b.first, 1);
        let mut first = a.first;
        first.extend(Self::weigh(&b.first, a.empty));
        let mut last = Self::weigh(&a.last, b.empty);
        last.extend(b.last);
        Fragment {
            empty: a.empty.saturating_mul(b.empty).min(MAX_REGEX_STEPS),
            first,
            last,
            length: (a.length + b.length).min(MAX_PATTERN_LINE_LENGTH),
            end: b.end,
            branches: 1,
        }
    }

    fn parse_atom(&mut self, start: usize) -> Result<Fragment, String> {
        self.atoms += 1;
        if self.atoms > MAX_REGEX_ATOMS {
            return Err("it is too large to check".into());
        }
        let ch = self.stream.units[start];
        if ch == b'(' as u32 {
            let header = parse_group_header(self.stream, start)?;
            let from = self.nodes.len();
            let (body_start, assertion, behind) = match header {
                GroupHeader::Normal(e) => (e, false, false),
                GroupHeader::Assertion { end, behind } => (end, true, behind),
            };
            let group = self.parse_group(body_start, true)?;
            if !assertion {
                return Ok(group);
            }
            for node in &mut self.nodes[from..] {
                if behind && node.loop_id != 0 {
                    return Err("it has a quantifier in a lookbehind".into());
                }
                node.sealed = true;
            }
            return Ok(Fragment {
                empty: 1,
                first: group.first,
                last: Vec::new(),
                length: 0,
                end: group.end,
                branches: 1,
            });
        }
        if matches!(ch, 0x2A | 0x2B | 0x3F) {
            return Err("Invalid regular expression: nothing to repeat".into());
        }
        let end = if ch == b'[' as u32 {
            class_end(self.stream, start, self.flags.contains('v'))?
        } else {
            atom_end(self.stream, start)?
        };
        let source = self.stream.slice_to_string(start, end);
        if source.starts_with('\\')
            && let Some(c2) = source.chars().nth(1)
            && (matches!(c2, '1'..='9') || c2 == 'k')
        {
            return Err("it has a backreference".into());
        }
        if source == "\\0" && self.stream.get(end).is_some_and(is_ascii_digit) {
            return Err("it has an octal escape".into());
        }
        if matches!(source.as_str(), "$" | "^" | "\\b" | "\\B") {
            return Ok(Fragment::nothing(end));
        }
        let idx = self.add_node(source);
        Ok(Fragment {
            empty: 0,
            first: vec![(idx, 1)],
            last: vec![(idx, 1)],
            length: 1,
            end,
            branches: 1,
        })
    }

    fn parse_term(&mut self, start: usize) -> Result<Fragment, String> {
        let mut from = self.nodes.len();
        let mut atom = self.parse_atom(start)?;
        let Some(q) = parse_quantifier(self.stream, atom.end) else {
            return Ok(atom);
        };
        if let Some(max) = q.max
            && q.min > max
        {
            return Err("Invalid regular expression: numbers out of order in {} quantifier".into());
        }
        if q.max == Some(0) {
            return Ok(Fragment::nothing(q.end));
        }
        let folded = q.min > MAX_REGEX_COPIES;
        let mut result = Fragment::nothing(start);
        if !folded {
            for copy in 1..=q.min {
                result = self.concat(result, atom);
                if q.max == Some(copy) {
                    result.end = q.end;
                    return Ok(result);
                }
                from = self.nodes.len();
                atom = self.parse_atom(start)?;
            }
        }
        let count: Option<usize> = if folded {
            q.max
        } else {
            q.max.map(|m| m - q.min)
        };
        let length = if atom.length == 0 {
            0
        } else {
            match count {
                None => MAX_PATTERN_LINE_LENGTH,
                Some(c) => atom
                    .length
                    .saturating_mul(c)
                    .min(MAX_PATTERN_LINE_LENGTH),
            }
        };
        let repeats = match count {
            None => true,
            Some(c) => c > 1,
        };
        if repeats {
            let ways = if folded && atom.empty > 0 { 2 } else { 1 };
            self.connect(&atom.last, &atom.first, ways);
            self.repeat(from, length);
        }
        let tail = Fragment {
            empty: if folded { atom.empty } else { 1 },
            first: atom.first,
            last: atom.last,
            length,
            end: q.end,
            branches: 1,
        };
        let mut combined = self.concat(result, tail);
        combined.end = q.end;
        Ok(combined)
    }

    fn parse_group(&mut self, start: usize, expect_close: bool) -> Result<Fragment, String> {
        let mut i = start;
        let mut branch = Fragment::nothing(start);
        let mut union = Fragment {
            empty: 0,
            first: Vec::new(),
            last: Vec::new(),
            length: 0,
            end: start,
            branches: 0,
        };
        loop {
            let ch = self.stream.get(i);
            if ch.is_none() || ch == Some(b'|' as u32) || ch == Some(b')' as u32) {
                union.empty = union.empty.saturating_add(branch.empty).min(MAX_REGEX_STEPS);
                union.first.extend(branch.first);
                union.last.extend(branch.last);
                union.length = union.length.max(branch.length);
                union.branches += 1;
                if ch == Some(b'|' as u32) {
                    branch = Fragment::nothing(i + 1);
                    i += 1;
                    continue;
                }
                if expect_close && ch != Some(b')' as u32) {
                    return Err("Invalid regular expression: unterminated group".into());
                }
                if !expect_close && ch == Some(b')' as u32) {
                    return Err("Invalid regular expression: unmatched ')'".into());
                }
                union.end = i + 1;
                return Ok(union);
            }
            let term = self.parse_term(i)?;
            i = term.end;
            branch = self.concat(branch, term);
        }
    }
}

fn is_js_whitespace(code: u32) -> bool {
    matches!(
        code,
        0x09..=0x0D
            | 0x20
            | 0xA0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

fn is_ascii_word(code: u32) -> bool {
    matches!(code, 0x30..=0x39 | 0x41..=0x5A | 0x5F | 0x61..=0x7A)
}

fn eq_code(a: u32, b: u32, ignore_case: bool) -> bool {
    if a == b {
        return true;
    }
    if !ignore_case {
        return false;
    }
    match (char::from_u32(a), char::from_u32(b)) {
        (Some(ca), Some(cb)) => ca.to_lowercase().eq(cb.to_lowercase()),
        _ => false,
    }
}

fn decode_escape_code(chars: &[char], idx: usize, unicode: bool) -> Option<(u32, usize)> {
    let next = *chars.get(idx + 1)?;
    match next {
        'n' => Some((0x0A, idx + 2)),
        'r' => Some((0x0D, idx + 2)),
        't' => Some((0x09, idx + 2)),
        'f' => Some((0x0C, idx + 2)),
        'v' => Some((0x0B, idx + 2)),
        '0' => Some((0x00, idx + 2)),
        'b' => Some((0x08, idx + 2)),
        'c' => {
            if let Some(&c) = chars.get(idx + 2)
                && c.is_ascii_alphabetic()
            {
                return Some(((c as u32) % 32, idx + 3));
            }
            Some(('c' as u32, idx + 2))
        }
        'x' => {
            if idx + 3 < chars.len() {
                let hex: Vec<u32> = chars[idx + 2..idx + 4].iter().map(|&c| c as u32).collect();
                if let Some(v) = parse_hex(&hex) {
                    return Some((v, idx + 4));
                }
            }
            Some(('x' as u32, idx + 2))
        }
        'u' => {
            if unicode && chars.get(idx + 2) == Some(&'{') {
                let mut j = idx + 3;
                while j < chars.len() && chars[j] != '}' {
                    j += 1;
                }
                if j < chars.len() {
                    let hex: Vec<u32> = chars[idx + 3..j].iter().map(|&c| c as u32).collect();
                    if let Some(v) = parse_hex(&hex) {
                        return Some((v, j + 1));
                    }
                }
            }
            if idx + 5 < chars.len() {
                let hex: Vec<u32> = chars[idx + 2..idx + 6].iter().map(|&c| c as u32).collect();
                if let Some(v) = parse_hex(&hex) {
                    return Some((v, idx + 6));
                }
            }
            Some(('u' as u32, idx + 2))
        }
        other => Some((other as u32, idx + 2)),
    }
}

#[derive(Debug, Clone)]
enum CharMatcher {
    Any,
    Dot(bool), // dot_all
    Code(u32),
    Digit(bool),
    Word(bool),
    Space(bool),
    UnicodeProp(regex::Regex),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    SetInter(Box<CharMatcher>, Box<CharMatcher>),
    SetDiff(Box<CharMatcher>, Box<CharMatcher>),
}

#[derive(Debug, Clone)]
enum ClassItem {
    Single(u32),
    Range(u32, u32),
    Sub(CharMatcher),
}

impl CharMatcher {
    fn matches(&self, code: u32, ignore_case: bool) -> bool {
        match self {
            CharMatcher::Any => true,
            CharMatcher::Dot(dot_all) => {
                *dot_all || !matches!(code, 0x0A | 0x0D | 0x2028 | 0x2029)
            }
            CharMatcher::Code(c) => eq_code(*c, code, ignore_case),
            CharMatcher::Digit(pos) => is_ascii_digit(code) == *pos,
            CharMatcher::Word(pos) => is_ascii_word(code) == *pos,
            CharMatcher::Space(pos) => is_js_whitespace(code) == *pos,
            CharMatcher::UnicodeProp(re) => char::from_u32(code).is_some_and(|c| {
                let mut buf = [0u8; 4];
                re.is_match(c.encode_utf8(&mut buf))
            }),
            CharMatcher::Class { negated, items } => {
                let hit = items.iter().any(|item| match item {
                    ClassItem::Single(c) => eq_code(*c, code, ignore_case),
                    ClassItem::Range(lo, hi) => {
                        if code >= *lo && code <= *hi {
                            true
                        } else if ignore_case {
                            if let Some(ch) = char::from_u32(code) {
                                ch.to_lowercase()
                                    .any(|lc| (lc as u32) >= *lo && (lc as u32) <= *hi)
                                    || ch
                                        .to_uppercase()
                                        .any(|uc| (uc as u32) >= *lo && (uc as u32) <= *hi)
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    }
                    ClassItem::Sub(sub) => sub.matches(code, ignore_case),
                });
                if *negated { !hit } else { hit }
            }
            CharMatcher::SetInter(a, b) => a.matches(code, ignore_case) && b.matches(code, ignore_case),
            CharMatcher::SetDiff(a, b) => a.matches(code, ignore_case) && !b.matches(code, ignore_case),
        }
    }
}

fn compile_class(chars: &[char], flags: &str) -> Result<CharMatcher, String> {
    // chars starts with '[' and ends with ']'
    let inner = &chars[1..chars.len() - 1];
    let v_mode = flags.contains('v');
    let unicode = flags.contains('u') || v_mode;
    let (negated, body) = if inner.first() == Some(&'^') {
        (true, &inner[1..])
    } else {
        (false, inner)
    };

    // In v-mode, handle top-level `&&` and `--` binary set operators.
    if v_mode {
        let mut depth = 0usize;
        let mut i = 0usize;
        while i + 1 < body.len() {
            if body[i] == '\\' {
                i += 2;
                continue;
            }
            if body[i] == '[' {
                depth += 1;
            } else if body[i] == ']' {
                depth = depth.saturating_sub(1);
            } else if depth == 0 && ((body[i] == '&' && body[i + 1] == '&') || (body[i] == '-' && body[i + 1] == '-')) {
                let is_inter = body[i] == '&';
                let mut left_chars = vec!['['];
                left_chars.extend_from_slice(&body[..i]);
                left_chars.push(']');
                let mut right_chars = vec!['['];
                right_chars.extend_from_slice(&body[i + 2..]);
                right_chars.push(']');
                let left = compile_class(&left_chars, flags)?;
                let right = compile_class(&right_chars, flags)?;
                let combined = if is_inter {
                    CharMatcher::SetInter(Box::new(left), Box::new(right))
                } else {
                    CharMatcher::SetDiff(Box::new(left), Box::new(right))
                };
                return if negated {
                    Ok(CharMatcher::Class {
                        negated: true,
                        items: vec![ClassItem::Sub(combined)],
                    })
                } else {
                    Ok(combined)
                };
            }
            i += 1;
        }
    }

    let mut items = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        if v_mode && body[i] == '[' {
            let mut depth = 0usize;
            let mut j = i;
            while j < body.len() {
                if body[j] == '\\' {
                    j += 2;
                    continue;
                }
                if body[j] == '[' {
                    depth += 1;
                } else if body[j] == ']' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            let sub = compile_class(&body[i..=j], flags)?;
            items.push(ClassItem::Sub(sub));
            i = j + 1;
            continue;
        }

        let (item, next_i) = parse_class_atom(body, i, unicode, flags)?;
        if let ClassItem::Single(lo) = item
            && body.get(next_i) == Some(&'-')
            && next_i + 1 < body.len()
        {
            let (hi_item, after_hi) = parse_class_atom(body, next_i + 1, unicode, flags)?;
            if let ClassItem::Single(hi) = hi_item {
                if lo > hi {
                    return Err("Invalid regular expression: range out of order in character class".into());
                }
                items.push(ClassItem::Range(lo, hi));
                i = after_hi;
                continue;
            }
            items.push(ClassItem::Single(lo));
            items.push(ClassItem::Single('-' as u32));
            items.push(hi_item);
            i = after_hi;
            continue;
        }
        items.push(item);
        i = next_i;
    }

    Ok(CharMatcher::Class { negated, items })
}

fn parse_class_atom(
    body: &[char],
    i: usize,
    unicode: bool,
    flags: &str,
) -> Result<(ClassItem, usize), String> {
    if body[i] != '\\' {
        return Ok((ClassItem::Single(body[i] as u32), i + 1));
    }
    let Some(&next) = body.get(i + 1) else {
        return Err("Invalid regular expression: trailing backslash in class".into());
    };
    match next {
        'd' => Ok((ClassItem::Sub(CharMatcher::Digit(true)), i + 2)),
        'D' => Ok((ClassItem::Sub(CharMatcher::Digit(false)), i + 2)),
        'w' => Ok((ClassItem::Sub(CharMatcher::Word(true)), i + 2)),
        'W' => Ok((ClassItem::Sub(CharMatcher::Word(false)), i + 2)),
        's' => Ok((ClassItem::Sub(CharMatcher::Space(true)), i + 2)),
        'S' => Ok((ClassItem::Sub(CharMatcher::Space(false)), i + 2)),
        'p' | 'P' if unicode && body.get(i + 2) == Some(&'{') => {
            let mut j = i + 3;
            while j < body.len() && body[j] != '}' {
                j += 1;
            }
            let src: String = body[i..=j.min(body.len() - 1)].iter().collect();
            let prefix = if flags.contains('i') { "(?i)^" } else { "^" };
            let re = regex::Regex::new(&format!("{prefix}{src}$"))
                .map_err(|e| format!("Invalid regular expression: {e}"))?;
            Ok((ClassItem::Sub(CharMatcher::UnicodeProp(re)), j + 1))
        }
        _ => {
            let (code, end) = decode_escape_code(body, i, unicode)
                .ok_or_else(|| "Invalid regular expression: invalid escape".to_owned())?;
            Ok((ClassItem::Single(code), end))
        }
    }
}

fn compile_atom(source: &str, flags: &str) -> Result<CharMatcher, String> {
    if source == "[^]" {
        return Ok(CharMatcher::Any);
    }
    if source == "." {
        return Ok(CharMatcher::Dot(flags.contains('s')));
    }
    let chars: Vec<char> = source.chars().collect();
    if chars.first() == Some(&'[') {
        return compile_class(&chars, flags);
    }
    let unicode = flags.contains('u') || flags.contains('v');
    if chars.first() == Some(&'\\') {
        let Some(&next) = chars.get(1) else {
            return Err("Invalid regular expression: trailing backslash".into());
        };
        return match next {
            'd' => Ok(CharMatcher::Digit(true)),
            'D' => Ok(CharMatcher::Digit(false)),
            'w' => Ok(CharMatcher::Word(true)),
            'W' => Ok(CharMatcher::Word(false)),
            's' => Ok(CharMatcher::Space(true)),
            'S' => Ok(CharMatcher::Space(false)),
            'p' | 'P' if unicode => {
                let prefix = if flags.contains('i') { "(?i)^" } else { "^" };
                let re = regex::Regex::new(&format!("{prefix}{source}$"))
                    .map_err(|e| format!("Invalid regular expression: {e}"))?;
                Ok(CharMatcher::UnicodeProp(re))
            }
            _ => {
                let (code, _) = decode_escape_code(&chars, 0, unicode)
                    .ok_or_else(|| "Invalid regular expression: invalid escape".to_owned())?;
                Ok(CharMatcher::Code(code))
            }
        };
    }
    Ok(CharMatcher::Code(chars[0] as u32))
}

fn classify_chars(nodes: &mut [Node], pattern: &str, flags: &str) -> Result<usize, String> {
    let ignore_case = flags.contains('i');
    let mut codes: Vec<u32> = Vec::new();
    for ch in pattern.chars() {
        codes.push(ch as u32);
    }
    for u in pattern.encode_utf16() {
        codes.push(u32::from(u));
    }
    // Extract hex escapes (\u{...}, \uXXXX, \xXX)
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes[i + 1] == b'u' && bytes.get(i + 2) == Some(&b'{') {
                let mut j = i + 3;
                while j < bytes.len() && bytes[j] != b'}' {
                    j += 1;
                }
                if j < bytes.len()
                    && let Ok(v) = u32::from_str_radix(&pattern[i + 3..j], 16)
                {
                    codes.push(v);
                }
                i = j + 1;
                continue;
            } else if bytes[i + 1] == b'u' && i + 5 < bytes.len() {
                if let Ok(v) = u32::from_str_radix(&pattern[i + 2..i + 6], 16) {
                    codes.push(v);
                }
                i += 6;
                continue;
            } else if bytes[i + 1] == b'x' && i + 3 < bytes.len() {
                if let Ok(v) = u32::from_str_radix(&pattern[i + 2..i + 4], 16) {
                    codes.push(v);
                }
                i += 4;
                continue;
            }
        }
        i += 1;
    }

    let mut sample: HashSet<u32> = [0x2028, 0x3042, 0x4E00, 0xAC00].into_iter().collect();
    for code in 0..0x500u32 {
        sample.insert(code);
    }
    for code in codes {
        for near in [code.saturating_sub(1), code, code.saturating_add(1)] {
            if near > 0x10_FFFF {
                continue;
            }
            sample.insert(near);
            if let Some(ch) = char::from_u32(near) {
                for lc in ch.to_lowercase() {
                    sample.insert(lc as u32);
                }
                for uc in ch.to_uppercase() {
                    sample.insert(uc as u32);
                }
            }
        }
    }

    let mut sources: Vec<String> = Vec::new();
    let mut source_idx: HashMap<String, usize> = HashMap::new();
    for node in nodes.iter() {
        if !source_idx.contains_key(&node.source) {
            source_idx.insert(node.source.clone(), sources.len());
            sources.push(node.source.clone());
        }
    }

    let matchers: Vec<CharMatcher> = sources
        .iter()
        .map(|s| compile_atom(s, flags))
        .collect::<Result<_, _>>()?;

    let mut kind_set: HashSet<Vec<u8>> = HashSet::new();
    let mut kinds: Vec<Vec<u8>> = Vec::new();
    for &code in &sample {
        let sig: Vec<u8> = matchers
            .iter()
            .map(|m| u8::from(m.matches(code, ignore_case)))
            .collect();
        if kind_set.insert(sig.clone()) {
            kinds.push(sig);
        }
    }

    let num_kinds = kinds.len();
    let all = BitSet::all(num_kinds);
    for node in nodes.iter_mut() {
        let at = source_idx[&node.source];
        let mut mask = BitSet::new(num_kinds);
        for (bit, kind) in kinds.iter().enumerate() {
            if kind[at] != 0 {
                mask.set(bit);
            }
        }
        if flags.contains('u') && (node.source.contains("\\p{") || node.source.contains("\\P{")) {
            mask = all.clone();
        }
        if mask.is_empty() {
            return Err(format!("it cannot check {}", node.source));
        }
        node.chars = mask;
    }
    Ok(num_kinds)
}

fn spend(budget: &mut usize) -> Result<(), String> {
    if *budget == 0 {
        return Err("it is too large to check".into());
    }
    *budget -= 1;
    Ok(())
}

fn has_ambiguous_loop(
    nodes: &[Node],
    within: &[Vec<(usize, u64)>],
    budget: &mut usize,
) -> Result<bool, String> {
    let mut seen: HashSet<usize> = HashSet::new();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let n = nodes.len();

    let enqueue = |p: usize,
                   q: usize,
                   seen: &mut HashSet<usize>,
                   queue: &mut VecDeque<(usize, usize)>| {
        let key = if p < q { p * n + q } else { q * n + p };
        if seen.contains(&key) || !nodes[p].chars.intersects(&nodes[q].chars) {
            return;
        }
        seen.insert(key);
        queue.push_back((p, q));
    };

    for inner in within {
        for &(p, ways) in inner {
            if ways > 1 {
                return Ok(true);
            }
            for &(q, _) in inner {
                if p < q {
                    enqueue(p, q, &mut seen, &mut queue);
                }
            }
        }
    }

    while let Some((p, q)) = queue.pop_front() {
        for &(a, _) in &within[p] {
            for &(b, _) in &within[q] {
                spend(budget)?;
                if a == b {
                    return Ok(true);
                }
                enqueue(a, b, &mut seen, &mut queue);
            }
        }
    }
    Ok(false)
}

fn shares_text(
    nodes: &[Node],
    within: &[Vec<(usize, u64)>],
    p: usize,
    q: usize,
    budget: &mut usize,
) -> Result<bool, String> {
    let n = nodes.len();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut queue: VecDeque<(usize, usize, usize)> = VecDeque::new();
    queue.push_back((p, p, q));

    while let Some((x, y, z)) = queue.pop_front() {
        for &(a, _) in &within[x] {
            for &(c, _) in &within[z] {
                let chars = nodes[a].chars.bitand(&nodes[c].chars);
                if chars.is_empty() {
                    continue;
                }
                for &b in nodes[y].next.keys() {
                    spend(budget)?;
                    if !chars.intersects(&nodes[b].chars) {
                        continue;
                    }
                    if a == p && b == q && c == q {
                        return Ok(true);
                    }
                    let key = (a * n + b) * n + c;
                    if seen.insert(key) {
                        queue.push_back((a, b, c));
                    }
                }
            }
        }
    }
    Ok(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GroupKey {
    Loop(i32),
    Node(usize),
}

struct GroupMemo {
    exit: u64,
    links: Vec<GroupKey>,
    costs: HashMap<usize, u64>,
}

fn worst_steps(
    nodes: &[Node],
    kinds: usize,
    within: &[Vec<(usize, u64)>],
    budget: &mut usize,
) -> Result<u64, String> {
    let group_key_of = |p: usize| -> GroupKey {
        if nodes[p].loop_id != 0 {
            GroupKey::Loop(nodes[p].loop_id)
        } else {
            GroupKey::Node(p)
        }
    };

    let mut groups: HashMap<GroupKey, Vec<usize>> = HashMap::new();
    let mut loop_keys: Vec<GroupKey> = Vec::new();
    let mut seen_loop: HashSet<GroupKey> = HashSet::new();
    for (p, node) in nodes.iter().enumerate() {
        let gk = group_key_of(p);
        groups.entry(gk).or_default().push(p);
        if node.loop_id != 0 && seen_loop.insert(gk) {
            loop_keys.push(gk);
        }
    }

    let mut memo: HashMap<GroupKey, GroupMemo> = HashMap::new();

    #[allow(clippy::too_many_arguments)]
    fn cost_of(
        gk: GroupKey,
        longest: usize,
        nodes: &[Node],
        kinds: usize,
        within: &[Vec<(usize, u64)>],
        groups: &HashMap<GroupKey, Vec<usize>>,
        loop_keys: &[GroupKey],
        memo: &mut HashMap<GroupKey, GroupMemo>,
        budget: &mut usize,
    ) -> Result<u64, String> {
        let group_key_of = |p: usize| -> GroupKey {
            if nodes[p].loop_id != 0 {
                GroupKey::Loop(nodes[p].loop_id)
            } else {
                GroupKey::Node(p)
            }
        };

        if !memo.contains_key(&gk) {
            let members = &groups[&gk];
            let mut max_exit = 1u64;
            for &p in members {
                let mut exit_costs: Vec<(&BitSet, u64)> = Vec::new();
                for (&q, &ways) in &nodes[p].next {
                    let qk = group_key_of(q);
                    if qk != gk {
                        let q_span = nodes[groups[&qk][0]].span;
                        let qc = cost_of(
                            qk, q_span, nodes, kinds, within, groups, loop_keys, memo, budget,
                        )?;
                        exit_costs.push((&nodes[q].chars, ways.saturating_mul(qc)));
                    }
                }
                let mut most = 1u64;
                if !exit_costs.is_empty() {
                    for bit in 0..kinds {
                        let sum: u64 = exit_costs
                            .iter()
                            .filter(|(chars, _)| chars.get(bit))
                            .fold(0u64, |acc, &(_, c)| acc.saturating_add(c));
                        if sum > most {
                            most = sum;
                        }
                    }
                }
                if most > max_exit {
                    max_exit = most;
                }
            }

            let mut links = Vec::new();
            if nodes[members[0]].loop_id != 0 {
                for &other in loop_keys {
                    if other == gk {
                        continue;
                    }
                    let other_members = &groups[&other];
                    let mut linked = false;
                    'outer: for &p in members {
                        for &q in other_members {
                            if shares_text(nodes, within, p, q, budget)? {
                                linked = true;
                                break 'outer;
                            }
                        }
                    }
                    if linked {
                        links.push(other);
                    }
                }
            }

            memo.insert(
                gk,
                GroupMemo {
                    exit: max_exit,
                    links,
                    costs: HashMap::new(),
                },
            );
        }

        if let Some(&cached) = memo[&gk].costs.get(&longest) {
            return Ok(cached);
        }

        let exit = memo[&gk].exit;
        let links = memo[&gk].links.clone();
        let mut best = exit;
        for other in links {
            let span = nodes[groups[&other][0]].span;
            let sub = cost_of(
                other,
                longest.max(span),
                nodes,
                kinds,
                within,
                groups,
                loop_keys,
                memo,
                budget,
            )?;
            let candidate = (longest.min(span) as u64).saturating_mul(sub);
            if candidate > best {
                best = candidate;
            }
        }
        memo.get_mut(&gk).unwrap().costs.insert(longest, best);
        Ok(best)
    }

    let start_key = group_key_of(0);
    let start_span = nodes[groups[&start_key][0]].span;
    let c = cost_of(
        start_key,
        start_span,
        nodes,
        kinds,
        within,
        &groups,
        &loop_keys,
        &mut memo,
        budget,
    )?;
    Ok((MAX_PATTERN_LINE_LENGTH as u64).saturating_mul(c))
}

/// Validates regex flags (`dgimsuvy`, no duplicates, not both `u` and `v`).
fn validate_flags(flags: &str) -> Result<String, String> {
    let mut seen = HashSet::new();
    let mut cleaned = String::new();
    for ch in flags.chars() {
        if !matches!(ch, 'd' | 'g' | 'i' | 'm' | 's' | 'u' | 'v' | 'y') || !seen.insert(ch) {
            return Err(format!("Invalid regular expression flags: {flags}"));
        }
        if !matches!(ch, 'd' | 'g' | 'y') {
            cleaned.push(ch);
        }
    }
    if seen.contains(&'u') && seen.contains(&'v') {
        return Err(format!("Invalid regular expression flags: {flags}"));
    }
    Ok(cleaned)
}

/// Returns why a regex can stall on a crafted line, or `None` when safe.
pub fn regex_risk(pattern: &str, flags: &str) -> Option<String> {
    let cleaned_flags = match validate_flags(flags) {
        Ok(f) => f,
        Err(e) => return Some(e),
    };
    let unicode = cleaned_flags.contains('u') || cleaned_flags.contains('v');

    // Check unmodeled constructs before stripping trailing `.*`.
    if unicode && has_escaped_surrogate(pattern) {
        return Some("it has an escaped surrogate".into());
    }
    if cleaned_flags.contains('v') && has_string_set_property(pattern) {
        return Some("it has a set of strings".into());
    }

    let trimmed = strip_trailing_dot_star(pattern);
    let stream = CodeStream::new(trimmed, unicode);
    let mut parser = Parser {
        stream: &stream,
        flags: &cleaned_flags,
        nodes: Vec::new(),
        atoms: 0,
        loops: 0,
    };

    let search_idx = parser.add_node("[^]".into());
    let root = match parser.parse_group(0, false) {
        Ok(r) => r,
        Err(e) => return Some(e),
    };
    parser.connect(&[(search_idx, 1)], &root.first, 1);
    if !trimmed.starts_with('^') || root.branches > 1 || cleaned_flags.contains('m') {
        parser.connect(&[(search_idx, 1)], &[(search_idx, 1)], 1);
        parser.nodes[0].loop_id = -1;
        parser.nodes[0].span = MAX_PATTERN_LINE_LENGTH;
    }

    let mut nodes = parser.nodes;
    let kinds = match classify_chars(&mut nodes, trimmed, &cleaned_flags) {
        Ok(k) => k,
        Err(e) => return Some(e),
    };

    let within: Vec<Vec<(usize, u64)>> = nodes
        .iter()
        .map(|node| {
            node.next
                .iter()
                .filter(|&(&q, _)| node.loop_id != 0 && nodes[q].loop_id == node.loop_id)
                .map(|(&q, &w)| (q, w))
                .collect()
        })
        .collect();

    let mut budget = MAX_REGEX_SEARCH;
    match has_ambiguous_loop(&nodes, &within, &mut budget) {
        Ok(true) => return Some("a repeated group can match the same text in several ways".into()),
        Ok(false) => {}
        Err(e) => return Some(e),
    }

    match worst_steps(&nodes, kinds, &within, &mut budget) {
        Ok(steps) if steps > MAX_REGEX_STEPS => {
            Some("several quantifiers or branches can match the same text".into())
        }
        Ok(_) => None,
        Err(e) => Some(e),
    }
}

fn has_escaped_surrogate(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0;
    while i + 3 < b.len() {
        if b[i] == b'\\'
            && b[i + 1] == b'u'
            && matches!(b[i + 2], b'd' | b'D')
            && matches!(b[i + 3], b'8' | b'9' | b'a'..=b'f' | b'A'..=b'F')
        {
            return true;
        }
        i += 1;
    }
    false
}

fn has_string_set_property(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == b'\\' && matches!(b[i + 1], b'p' | b'P' | b'q') && b[i + 2] == b'{' {
            return true;
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_all_known_risky_patterns() {
        let risky: &[(&str, &str, &str)] = &[
            ("(a+)+$", "", "repeated group"),
            ("((a)+)+", "", "repeated group"),
            ("(a?b?)+", "", "repeated group"),
            ("(aa?)+$", "", "repeated group"),
            ("(a|aa)*b", "", "repeated group"),
            ("(?:x?(?:a|a))+$", "", "repeated group"),
            ("(?=(a+)+$)", "", "repeated group"),
            ("(a|A)+$", "i", "repeated group"),
            ("(a+){10}", "", "repeated group"),
            ("(\\d|\\w){28}$", "", "repeated group"),
            ("(a?){30}a{30}", "", "repeated group"),
            ("(?:\\u5000a|\\u5000a\\u5000a)+$", "", "repeated group"),
            ("(?:🚀|\\ud83d\\ude80)+x", "", "repeated group"),
            ("(?:\\p{Script=Thai}|\\p{L})+$", "u", "repeated group"),
            (".*.*x", "", "several quantifiers"),
            ("\\w+_\\w+_id\\b", "", "several quantifiers"),
            (".{0,50}\\w+-", "", "several quantifiers"),
            ("^(?:(?:(?:a?|b?|c?|d?|e?|f?)x){4}){3}$", "", "several quantifiers"),
            (".*foo.*bar.*", "", "several quantifiers"),
            ("^(?:0|\\060)+$", "", "octal"),
            (".*ab.*ab.*abx", "", "several quantifiers"),
            ("(?:ab)*(?:ab)*c", "", "several quantifiers"),
            ("(?:(?=.*x)a)*b", "", "several quantifiers"),
            ("(\\w+)\\1", "", "backreference"),
            ("(?<a>\\w)\\k<a>", "", "backreference"),
            ("(?i:(a|A)+)$", "", "inline flags"),
            ("(?<=a.*)b", "", "lookbehind"),
            ("(?:\\ud83d\\ude00|\\u{1f600})+$", "u", "surrogate"),
            ("(?:[\\q{ab|a}]b?)+$", "v", "set of strings"),
            ("[]a", "", "cannot check"),
            ("[unclosed", "", "Invalid regular expression"),
        ];
        for &(pat, flags, needle) in risky {
            let res = regex_risk(pat, flags).unwrap_or_else(|| "no risk".into());
            assert!(
                res.contains(needle),
                "expected /{pat}/{flags} to contain '{needle}', got '{res}'"
            );
        }
        let too_many_a = "a".repeat(501);
        assert!(regex_risk(&too_many_a, "").unwrap().contains("too large"));
        let many_opt = format!("{}b", "a?".repeat(28));
        assert!(regex_risk(&many_opt, "").unwrap().contains("several quantifiers"));
    }

    #[test]
    fn accepts_all_known_fast_patterns() {
        let fast: &[(&str, &str)] = &[
            ("console\\.log\\(", ""),
            ("(?:\\r?\\n)+", ""),
            ("(?:\\w+\\.)*x", ""),
            ("(a|ab)+", ""),
            ("(?:[^\"\\\\]|\\\\.)*\"", ""),
            ("\\d{1,3}.\\d{1,3}.\\d{1,3}.\\d{1,3}", ""),
            ("(?:[0-9a-f]{40}\\s)+", ""),
            (".{501,}", ""),
            ("^.*.*x", ""),
            ("foo.*bar", ""),
            (".*console\\.log.*", ""),
            ("(?:(?!</script>).)*", ""),
            ("[a+]+", ""),
            ("(a|A)+$", ""),
            ("[[a-z]&&[b-y]]+", "v"),
            ("(?:😀|a)+", "u"),
        ];
        for &(pat, flags) in fast {
            assert_eq!(regex_risk(pat, flags), None, "expected /{pat}/{flags} to be safe");
        }
    }
}
