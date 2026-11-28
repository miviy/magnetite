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

/// The same text, allowing for composed and decomposed accents (file names
/// read back from macOS can be in either form). Case matters.
fn same_spelling(a: &str, b: &str) -> bool {
    if a == b || a.is_ascii() || b.is_ascii() {
        return a == b;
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
