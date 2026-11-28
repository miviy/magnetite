//! Markdown notes: file store, editor, and notes UI.
pub mod editor;
pub mod markdown;
pub mod store;
pub mod ui;

/// Canonically equivalent spellings that differ only in letter case: a
/// case-only rename on a case-insensitive filesystem.
fn equivalent_name(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    nfc.normalize_iter(a.chars().flat_map(char::to_lowercase))
        .eq(nfc.normalize_iter(b.chars().flat_map(char::to_lowercase)))
}

/// Notebook links match caselessly: canonical normalization plus case
/// folding, so every sigma form (Σ, σ, ς) matches the others.
fn link_name_eq(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    let fold = |c: char| c.to_lowercase().map(|l| if l == '\u{3c2}' { '\u{3c3}' } else { l });
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    nfc.normalize_iter(a.chars().flat_map(fold)).eq(nfc.normalize_iter(b.chars().flat_map(fold)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links_match_every_sigma_form() {
        assert!(super::link_name_eq("\u{39f}\u{3a3}", "\u{3bf}\u{3c2}"));
        assert!(super::link_name_eq("\u{3bb}\u{3cc}\u{3b3}\u{3bf}\u{3c2}", "\u{39b}\u{38c}\u{393}\u{39f}\u{3a3}"));
    }
}
