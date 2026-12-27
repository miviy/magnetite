//! Equations in notes: LaTeX between dollar signs, `$…$` in a line and `$$…$$`
//! on lines of its own, drawn in place.
//!
//! [`parse`] reads the source, [`layout`] places its parts with the sizes of
//! the bundled math font, and [`draw`] turns those into text or a picture.
//! Nothing here runs a program, reads a file or can take long, whatever the
//! source.
pub(crate) mod dollars;
mod draw;
pub(crate) mod edit;
mod layout;
mod metrics;
pub(crate) mod page;
mod parse;
mod symbols;
#[cfg(test)]
mod tests;

pub(crate) use draw::{edited, Edited, lay_out, line, too_long_to_show, Look, Placeholder, Printer, PLACE};

/// Longer sources are shown as they are written.
pub(crate) const MAX_SOURCE: usize = 8 * 1024;

/// What a part of an equation is to its neighbours, which sets the space
/// between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Ord,
    Op,
    Bin,
    Rel,
    Open,
    Close,
    Punct,
    Inner,
}

/// Why an equation can't be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Error {
    pub message: String,
    /// The byte of the source it was found at.
    pub at: usize,
}

/// One thing to draw. Lengths are in sizes of the equation's letters, with `y`
/// counted up from the line they stand on.
#[derive(Clone, Copy, Debug)]
struct Part {
    x: f32,
    y: f32,
    shape: Shape,
    color: Option<[u8; 3]>,
}

#[derive(Clone, Copy, Debug)]
enum Shape {
    /// A character and its size.
    Char(char, f32),
    /// A filled bar up and right of its place.
    Rule { w: f32, h: f32 },
    Line { dx: f32, dy: f32, width: f32 },
    /// Nothing to draw: a caret can stand here, `at` this byte of the source.
    /// `h` and `d` are its row's height and depth, `em` the size of its letters.
    Stop { at: usize, em: f32, h: f32, d: f32, empty: bool },
}

/// A placed equation.
#[derive(Clone, Debug, Default)]
pub(crate) struct Equation {
    pub width: f32,
    /// Above the line its letters stand on.
    pub height: f32,
    /// Below it.
    pub depth: f32,
    parts: Vec<Part>,
}

/// Read and place an equation. `width` gives the width of a character that the
/// math font lacks.
pub(crate) fn equation(source: &str, display: bool, width: &mut dyn FnMut(char) -> f32) -> Result<Equation, Error> {
    if source.len() > MAX_SOURCE {
        return Err(Error { message: "This equation is too long".into(), at: MAX_SOURCE });
    }
    layout::equation(&parse::parse(source)?, display, width)
}

/// What is wrong with `source`, if anything.
pub(crate) fn problem(source: &str) -> Option<Error> {
    equation(source, true, &mut |_| 0.6).err()
}
