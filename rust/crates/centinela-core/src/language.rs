//! Lookaround-free Unicode language detection matching `src/lib/core.mjs:detectLanguage`.

const SPANISH_WORDS: &[&str] = &[
    "el", "la", "los", "las", "que", "para", "con", "por", "una", "del", "cuando", "pero", "como",
    "esto", "está", "cómo", "qué", "porque", "también", "pasos",
];

const ENGLISH_WORDS: &[&str] = &[
    "the", "and", "for", "with", "when", "this", "that", "but", "from", "should", "steps",
    "because", "what", "how", "why",
];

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
        // "qué" inside "quémalo" must not count as a whole word; "está" inside "estándar" must not.
        assert_eq!(detect_language(&["estándar quémalo"]), "en");
    }
}
