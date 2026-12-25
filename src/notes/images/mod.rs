//! Images in notes: copying dropped files next to the note, keeping their
//! links right when notes move, and drawing them without slowing typing.
//!
//! - `links`: pure Markdown link parsing, formatting and rewriting.
//! - `attach`: the store's file operations (copy, dedupe, follow moves).
//! - `cache`: background probing, decoding and texture eviction.
//! - `import`: adding dropped or chosen files off the UI thread.
//! - `marks`: places in the open note that follow edits while files copy.
//! - `network`: which pictures on other computers may be read (Windows).
//! - `view`: laying images out in the editor and reading view.
//! - `wrap`: text beside pictures.
pub mod attach;
pub mod cache;
pub mod import;
pub mod links;
pub mod marks;
pub mod network;
pub mod view;
pub mod wrap;

pub use attach::clean_folder;
pub use links::ASSETS_SUFFIX;

/// A real 1×1 PNG in the given shade of red, for tests.
#[cfg(test)]
pub(crate) fn test_png(color: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([color, 0, 0, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encoding a 1×1 PNG");
    out
}
