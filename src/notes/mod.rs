//! Markdown notes: file store, editor, and notes UI.
pub mod editor;
pub mod markdown;
pub mod store;
pub mod ui;

/// Canonically equivalent Unicode spellings identify the same notebook link.
fn equivalent_name(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    nfc.normalize_iter(a.chars().flat_map(char::to_lowercase))
        .eq(nfc.normalize_iter(b.chars().flat_map(char::to_lowercase)))
}
