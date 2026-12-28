//! Lookaround-free Unicode language detection and whole-word matching matching `src/lib/core.mjs`.

const SPANISH_WORDS: &[&str] = &[
    "el", "la", "los", "las", "que", "para", "con", "por", "una", "del", "cuando", "pero", "como",
    "esto", "está", "cómo", "qué", "porque", "también", "pasos",
];

const ENGLISH_WORDS: &[&str] = &[
    "the", "and", "for", "with", "when", "this", "that", "but", "from", "should", "steps",
    "because", "what", "how", "why",
];

/// Returns all case-insensitive matches of whole-word terms/phrases using Unicode `\p{L}` boundaries.
/// Preserves the original matched substring slice from `text` (matching JS `words(list)` regex).
pub fn find_word_matches<'a>(text: &'a str, terms: &[&str]) -> Vec<&'a str> {
    if text.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    // Pre-lowercase text with byte offset map back to original string.
    let mut lower = String::with_capacity(text.len());
    let mut orig_start_for_lower_byte: Vec<usize> = Vec::with_capacity(text.len() + 1);
    let mut orig_end_for_lower_byte: Vec<usize> = Vec::with_capacity(text.len() + 1);
    let mut char_is_letter_before: Vec<bool> = Vec::with_capacity(text.len() + 1);

    let mut prev_is_letter = false;
    for (orig_idx, ch) in text.char_indices() {
        let orig_end = orig_idx + ch.len_utf8();
        let is_letter = ch.is_alphabetic();
        for lc in ch.to_lowercase() {
            let l_len = lc.len_utf8();
            for b in 0..l_len {
                orig_start_for_lower_byte.push(orig_idx);
                orig_end_for_lower_byte.push(orig_end);
                char_is_letter_before.push(if b == 0 { prev_is_letter } else { is_letter });
            }
            lower.push(lc);
        }
        prev_is_letter = is_letter;
    }
    orig_start_for_lower_byte.push(text.len());
    orig_end_for_lower_byte.push(text.len());
    char_is_letter_before.push(prev_is_letter);

    let lower_terms: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
    let mut matches = Vec::new();
    let mut pos = 0usize;

    while pos < lower.len() {
        // Check `\p{L}` left boundary: preceding char must not be alphabetic.
        if !char_is_letter_before[pos] {
            let rest = &lower[pos..];
            let mut matched_len: Option<usize> = None;
            for term in &lower_terms {
                if term.is_empty() || !rest.starts_with(term.as_str()) {
                    continue;
                }
                let end = pos + term.len();
                let next_is_letter = lower[end..].chars().next().is_some_and(char::is_alphabetic);
                if !next_is_letter {
                    matched_len = Some(term.len());
                    break;
                }
            }
            if let Some(len) = matched_len {
                let end = pos + len;
                let orig_s = orig_start_for_lower_byte[pos];
                let orig_e = orig_end_for_lower_byte[end - 1];
                matches.push(&text[orig_s..orig_e]);
                pos = end;
                continue;
            }
        }
        let step = lower[pos..].chars().next().map_or(1, char::len_utf8);
        pos += step;
    }
    matches
}

pub fn has_word_match(text: &str, terms: &[&str]) -> bool {
    !find_word_matches(text, terms).is_empty()
}

/// Counts whole-word matches using Unicode alphabetic (`\p{L}`) boundaries without regex lookaround.
fn count_word_hits(text: &str, vocab: &[&str]) -> usize {
    let mut hits = 0;
    let mut token = String::new();
    for ch in text.chars() {
        if ch.is_alphabetic() {
            for lower in ch.to_lowercase() {
                token.push(lower);
            }
        } else if !token.is_empty() {
            if vocab.contains(&token.as_str()) {
                hits += 1;
            }
            token.clear();
        }
    }
    if !token.is_empty() && vocab.contains(&token.as_str()) {
        hits += 1;
    }
    hits
}

/// Detects majority language (`"es"` or `"en"`) across one or more text segments.
pub fn detect_language(texts: &[&str]) -> &'static str {
    let joined = texts.join(" ");
    let es = count_word_hits(&joined, SPANISH_WORDS);
    let en = count_word_hits(&joined, ENGLISH_WORDS);
    if es > en { "es" } else { "en" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_spanish_with_accents_and_punctuation() {
        assert_eq!(
            detect_language(&["¿Cómo está el flujo?", "También pasos para probar"]),
            "es"
        );
    }

    #[test]
    fn prefers_english_on_ties_or_empty() {
        assert_eq!(detect_language(&[""]), "en");
        assert_eq!(detect_language(&["el the"]), "en");
        assert_eq!(detect_language(&["Steps to reproduce the bug"]), "en");
    }

    #[test]
    fn respects_unicode_letter_boundaries_without_lookaround() {
        assert_eq!(detect_language(&["estándar quémalo"]), "en");
        assert_eq!(find_word_matches("Vos podés probarlo", &["vos", "podés"]), vec!["Vos", "podés"]);
        assert!(find_word_matches("estándar quémalo", &["está", "qué"]).is_empty());
        assert_eq!(find_word_matches("No funciona la pantalla en blanco", &["no funciona", "pantalla en blanco"]), vec!["No funciona", "pantalla en blanco"]);
    }
}
