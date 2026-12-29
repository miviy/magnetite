//! Notes: Markdown notes and other text documents, their file store,
//! editor and UI.
pub mod bullets;
mod code;
pub mod count;
pub mod drawing;
pub mod editor;
pub mod format;
pub mod graph;
pub mod history;
pub mod images;
mod latex;
mod lines;
pub(crate) mod math;
pub mod links;
pub mod marks;
pub mod names;
pub(crate) mod restyle;
pub mod order;
pub mod outside;
pub mod markdown;
pub mod page;
mod paper;
pub mod print;
pub mod store;
pub(crate) mod syntax;
pub mod ui;
mod vim;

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

/// The same text, allowing for composed and decomposed accents (file names
/// read back from macOS can be in either form). Case matters.
fn same_spelling(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return false;
    }
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    nfc.normalize_iter(a.chars()).eq(nfc.normalize_iter(b.chars()))
}

/// macOS volumes may return a different Unicode composition when listing a
/// path than the one used to create it. Other systems can distinguish both.
pub(super) fn path_key(path: &str) -> std::borrow::Cow<'_, str> {
    #[cfg(target_os = "macos")]
    if !path.is_ascii() {
        return icu_normalizer::ComposingNormalizer::new_nfc().normalize(path);
    }
    std::borrow::Cow::Borrowed(path)
}

/// Notebook links match caselessly: canonical normalization plus case
/// folding, so every sigma form (Σ, σ, ς) matches the others.
pub(crate) fn link_name_eq(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    if a == b {
        return true;
    }
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    nfc.normalize_iter(case_fold(a).chars()).eq(nfc.normalize_iter(case_fold(b).chars()))
}

/// Unicode case folding for name matching: lowercase, with the full-folding
/// expansions that lowercasing misses (final sigma, sharp s).
fn case_fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        for l in c.to_lowercase() {
            match l {
                '\u{3c2}' => out.push('\u{3c3}'),
                '\u{df}' | '\u{1e9e}' => out.push_str("ss"),
                l => out.push(l),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn links_match_every_sigma_form() {
        assert!(super::link_name_eq("\u{39f}\u{3a3}", "\u{3bf}\u{3c2}"));
        assert!(super::link_name_eq("\u{3bb}\u{3cc}\u{3b3}\u{3bf}\u{3c2}", "\u{39b}\u{38c}\u{393}\u{39f}\u{3a3}"));
        assert!(super::link_name_eq("Stra\u{df}e", "STRASSE"));
    }
}
