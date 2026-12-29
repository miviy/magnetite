//! Font choices for the interface, note text, headings and code.
//!
//! Nothing is bundled beyond egui's own fonts (the `Built-in` choice). A
//! preset names a typeface that ships with the operating system, found among
//! a few known files, so the same choice looks alike on every computer; the
//! user can also add font files of their own. A file is read only when a
//! choice needs it, and kept at most once per process while it is unchanged
//! ([`read`]). egui panics on a font it can't parse, so every file passes
//! [`faces`] first: it accepts only well-formed TrueType and OpenType fonts and
//! collections with outlines, and is at least as strict as egui's parser.
//!
//! egui also panics while drawing a glyph larger than its font atlas, which
//! only drawing can reveal. So a font file the user adds is first drawn in
//! full by a separate process ([`check`]: `magnetite check-font <file>`), and
//! used only while its size and modification time match what passed.

use std::borrow::Cow;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use eframe::egui::epaint::text::{Tag, VariationCoords};
use eframe::egui::{self, FontData, FontDefinitions, FontFamily, FontTweak};

use crate::model::FontSettings;
use crate::theme;

/// Largest font file Magnetite reads.
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Font files Settings keeps at most.
pub const MAX_FILES: usize = 8;
/// Font bytes kept for the life of the process, so egui borrows them instead
/// of copying them. Past this, a font is copied and freed once it is unused.
const KEEP_BYTES: usize = 64 * 1024 * 1024;
/// A choice that names a font file starts with this, then the absolute path.
const FILE: &str = "file:";
/// Variable fonts with an optical size axis are shown at this size: the
/// interface and note text, rather than display lettering.
const TEXT_OPTICAL_SIZE: f32 = 14.0;
/// The argument that runs the font check in a process of its own.
pub const CHECK_COMMAND: &str = "check-font";
/// The font check draws at one pixel per em (unhinted outlines scale
/// linearly), so a glyph's size in pixels is its size in ems.
const TRIAL_SIZE: f32 = 1.0;
/// A glyph larger than this many ems fails the check. Letters stay within
/// about 2 em; only a damaged or hostile font comes near this.
pub const MAX_GLYPH_EM: f32 = 8.0;
/// A font that maps more characters than this fails the check (Unicode's
/// fullest fonts map about 65,000).
const MAX_CHARS: usize = 200_000;
/// The side of the font check's glyph atlas (at most 64 MB). At one pixel
/// per em no usable font comes near it; a glyph too large for it ends the
/// check, which then refuses the font.
const TRIAL_ATLAS: usize = 4096;

// ---------------------------------------------------------------------------
// Choices
// ---------------------------------------------------------------------------

/// A part of the window with a font of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    /// Menus, lists, buttons and dialogs.
    Interface,
    /// Note text, also in the reading view.
    Notes,
    /// Note headings.
    Headings,
    /// Code, tables in Markdown source and other monospaced text.
    Code,
}

impl Area {
    pub const ALL: [Area; 4] = [Area::Interface, Area::Notes, Area::Headings, Area::Code];

    pub fn label(self) -> &'static str {
        match self {
            Area::Interface => "Interface",
            Area::Notes => "Note text",
            Area::Headings => "Headings",
            Area::Code => "Code",
        }
    }

    /// The choice the area has until the user picks another.
    pub fn default_choice(self) -> &'static str {
        match self {
            Area::Code => Preset::Builtin.id(),
            _ => Preset::System.id(),
        }
    }

    /// The choice in effect: with one font for all text, note text and
    /// headings follow the interface.
    pub fn choice(self, f: &FontSettings) -> &str {
        match self {
            Area::Notes | Area::Headings if !f.per_area => &f.interface,
            _ => self.field(f),
        }
    }

    /// The area's own saved choice, whatever the mode.
    pub fn field(self, f: &FontSettings) -> &String {
        match self {
            Area::Interface => &f.interface,
            Area::Notes => &f.notes,
            Area::Headings => &f.headings,
            Area::Code => &f.code,
        }
    }

    pub fn field_mut(self, f: &mut FontSettings) -> &mut String {
        match self {
            Area::Interface => &mut f.interface,
            Area::Notes => &mut f.notes,
            Area::Headings => &mut f.headings,
            Area::Code => &mut f.code,
        }
    }
}

/// A typeface that every computer has in some form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    /// The operating system's own interface font.
    System,
    /// Helvetica or Arial.
    Sans,
    /// Verdana: wide letters and generous spacing, made for screens.
    Wide,
    /// Georgia, a serif made for screens.
    Serif,
    /// Palatino, a book serif.
    Book,
    /// The system's code font.
    Mono,
    /// egui's own fonts, compiled into Magnetite: nothing is read.
    Builtin,
}

impl Preset {
    pub const ALL: [Preset; 7] = [Preset::System, Preset::Sans, Preset::Wide, Preset::Serif, Preset::Book, Preset::Mono, Preset::Builtin];

    /// Saved in settings; never change one.
    pub fn id(self) -> &'static str {
        match self {
            Preset::System => "system",
            Preset::Sans => "sans",
            Preset::Wide => "wide",
            Preset::Serif => "serif",
            Preset::Book => "book",
            Preset::Mono => "mono",
            Preset::Builtin => "builtin",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Preset::System => "System",
            Preset::Sans => "Sans serif",
            Preset::Wide => "Wide sans",
            Preset::Serif => "Serif",
            Preset::Book => "Book serif",
            Preset::Mono => "Monospace",
            Preset::Builtin => "Built-in",
        }
    }

    /// The typeface this preset uses here: the first one installed that
    /// hasn't failed to load. `None` for `Built-in`, and when none is
    /// installed or every one failed.
    pub fn installed(self) -> Option<&'static Typeface> {
        let failed = failed_typefaces();
        self.found().iter().copied().find(|t| !failed.iter().any(|(f, _)| *f == t.regular))
    }

    /// Its typefaces whose files are here, loadable or not. Looked up once.
    fn found(self) -> &'static [&'static Typeface] {
        static FOUND: OnceLock<Vec<(Preset, Vec<&'static Typeface>)>> = OnceLock::new();
        let found = FOUND.get_or_init(|| {
            Preset::ALL.into_iter().map(|p| (p, p.typefaces().iter().filter(|t| Path::new(t.regular).is_file()).collect())).collect()
        });
        found.iter().find(|(p, _)| *p == self).map_or(&[], |(_, ts)| ts.as_slice())
    }

    /// Why its typefaces here can't be used: the first one's failure, once
    /// every one has failed to load.
    fn unreadable(self) -> Option<String> {
        let first = self.found().first()?;
        if self.installed().is_some() {
            return None;
        }
        failed_typefaces().iter().find(|(f, _)| *f == first.regular).map(|(_, why)| why.clone())
    }

    /// The typeface's name, shown next to the preset: what an area that
    /// picks it gets here, or why it can't.
    pub fn detail(self, area: Area) -> &'static str {
        match (self, self.installed()) {
            (Preset::Builtin, _) if area == Area::Code => "Hack",
            (Preset::Builtin, _) => "Ubuntu Light",
            (_, Some(t)) => t.name,
            // Installed, but none of it loads: the area's default is used.
            (_, None) if !self.found().is_empty() => "couldn't be read",
            // Without a system font, Magnetite's own.
            (Preset::System, None) => Preset::Builtin.detail(area),
            // Without a system code font, egui's own takes its place.
            (Preset::Mono, None) => "Hack",
            (_, None) => "not installed",
        }
    }

    /// Whether choosing it gives what its name says.
    pub fn available(self) -> bool {
        match self {
            Preset::Builtin => true,
            // With nothing installed, they stand in for a built-in font.
            Preset::System | Preset::Mono => self.installed().is_some() || self.found().is_empty(),
            _ => self.installed().is_some(),
        }
    }

    fn typefaces(self) -> &'static [Typeface] {
        match self {
            Preset::System => table::SYSTEM,
            Preset::Sans => table::SANS,
            Preset::Wide => table::WIDE,
            Preset::Serif => table::SERIF,
            Preset::Book => table::BOOK,
            Preset::Mono => table::MONO,
            Preset::Builtin => &[],
        }
    }
}

/// Regular files of system typefaces that failed to load this run, and
/// why, so that a preset moves on to its next typeface and every rebuild
/// says the same.
static FAILED: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());

fn failed_typefaces() -> std::sync::MutexGuard<'static, Vec<(&'static str, String)>> {
    FAILED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A typeface installed with the operating system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Typeface {
    pub name: &'static str,
    /// A static font, a variable font or a collection holding a regular face.
    regular: &'static str,
    /// The bold face's file, when it isn't in `regular` (another face of the
    /// collection, or the weight axis of a variable font).
    bold: Option<&'static str>,
}

const fn face(name: &'static str, regular: &'static str, bold: &'static str) -> Typeface {
    Typeface { name, regular, bold: Some(bold) }
}

/// A collection or variable font: both faces come from one file.
const fn family(name: &'static str, file: &'static str) -> Typeface {
    Typeface { name, regular: file, bold: None }
}

#[cfg(target_os = "macos")]
mod table {
    use super::{face, family, Typeface};

    pub(super) const SYSTEM: &[Typeface] = &[
        family("SF Pro", "/System/Library/Fonts/SFNS.ttf"),
        family("Helvetica Neue", "/System/Library/Fonts/HelveticaNeue.ttc"),
        face("Arial", "/System/Library/Fonts/Supplemental/Arial.ttf", "/System/Library/Fonts/Supplemental/Arial Bold.ttf"),
        face("Arial", "/Library/Fonts/Arial.ttf", "/Library/Fonts/Arial Bold.ttf"),
    ];
    pub(super) const SANS: &[Typeface] = &[
        family("Helvetica", "/System/Library/Fonts/Helvetica.ttc"),
        face("Arial", "/System/Library/Fonts/Supplemental/Arial.ttf", "/System/Library/Fonts/Supplemental/Arial Bold.ttf"),
        face("Arial", "/Library/Fonts/Arial.ttf", "/Library/Fonts/Arial Bold.ttf"),
    ];
    pub(super) const WIDE: &[Typeface] = &[
        face("Verdana", "/System/Library/Fonts/Supplemental/Verdana.ttf", "/System/Library/Fonts/Supplemental/Verdana Bold.ttf"),
        face("Verdana", "/Library/Fonts/Verdana.ttf", "/Library/Fonts/Verdana Bold.ttf"),
    ];
    pub(super) const SERIF: &[Typeface] = &[
        face("Georgia", "/System/Library/Fonts/Supplemental/Georgia.ttf", "/System/Library/Fonts/Supplemental/Georgia Bold.ttf"),
        face("Georgia", "/Library/Fonts/Georgia.ttf", "/Library/Fonts/Georgia Bold.ttf"),
    ];
    pub(super) const BOOK: &[Typeface] = &[
        family("Palatino", "/System/Library/Fonts/Palatino.ttc"),
        family("Palatino", "/System/Library/Fonts/Supplemental/Palatino.ttc"),
    ];
    pub(super) const MONO: &[Typeface] = &[
        family("Menlo", "/System/Library/Fonts/Menlo.ttc"),
        family("SF Mono", "/System/Library/Fonts/SFNSMono.ttf"),
    ];
}

#[cfg(windows)]
mod table {
    use super::{face, family, Typeface};

    pub(super) const SYSTEM: &[Typeface] = &[face("Segoe UI", "C:\\Windows\\Fonts\\segoeui.ttf", "C:\\Windows\\Fonts\\segoeuib.ttf")];
    pub(super) const SANS: &[Typeface] = &[face("Arial", "C:\\Windows\\Fonts\\arial.ttf", "C:\\Windows\\Fonts\\arialbd.ttf")];
    pub(super) const WIDE: &[Typeface] = &[
        face("Verdana", "C:\\Windows\\Fonts\\verdana.ttf", "C:\\Windows\\Fonts\\verdanab.ttf"),
        face("Tahoma", "C:\\Windows\\Fonts\\tahoma.ttf", "C:\\Windows\\Fonts\\tahomabd.ttf"),
    ];
    pub(super) const SERIF: &[Typeface] = &[face("Georgia", "C:\\Windows\\Fonts\\georgia.ttf", "C:\\Windows\\Fonts\\georgiab.ttf")];
    pub(super) const BOOK: &[Typeface] = &[face("Palatino Linotype", "C:\\Windows\\Fonts\\pala.ttf", "C:\\Windows\\Fonts\\palab.ttf")];
    pub(super) const MONO: &[Typeface] = &[
        face("Consolas", "C:\\Windows\\Fonts\\consola.ttf", "C:\\Windows\\Fonts\\consolab.ttf"),
        family("Cascadia Mono", "C:\\Windows\\Fonts\\CascadiaMono.ttf"),
    ];
}

#[cfg(all(not(target_os = "macos"), not(windows)))]
mod table {
    use super::{face, family, Typeface};

    const NOTO_SANS: [Typeface; 3] = [
        face("Noto Sans", "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf"),
        face("Noto Sans", "/usr/share/fonts/noto/NotoSans-Regular.ttf", "/usr/share/fonts/noto/NotoSans-Bold.ttf"),
        face("Noto Sans", "/usr/share/fonts/google-noto/NotoSans-Regular.ttf", "/usr/share/fonts/google-noto/NotoSans-Bold.ttf"),
    ];
    const DEJAVU_SANS: [Typeface; 4] = [
        face("DejaVu Sans", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
        face("DejaVu Sans", "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf", "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf"),
        face("DejaVu Sans", "/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"),
        face("DejaVu Sans", "/usr/share/fonts/dejavu/DejaVuSans.ttf", "/usr/share/fonts/dejavu/DejaVuSans-Bold.ttf"),
    ];
    const LIBERATION_SANS: [Typeface; 3] = [
        face(
            "Liberation Sans",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        ),
        face("Liberation Sans", "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf", "/usr/share/fonts/liberation-sans/LiberationSans-Bold.ttf"),
        face("Liberation Sans", "/usr/share/fonts/liberation/LiberationSans-Regular.ttf", "/usr/share/fonts/liberation/LiberationSans-Bold.ttf"),
    ];

    pub(super) const SYSTEM: &[Typeface] = &[
        NOTO_SANS[0],
        NOTO_SANS[1],
        NOTO_SANS[2],
        family("Noto Sans", "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf"),
        DEJAVU_SANS[0],
        DEJAVU_SANS[1],
        DEJAVU_SANS[2],
        DEJAVU_SANS[3],
        LIBERATION_SANS[0],
        LIBERATION_SANS[1],
        LIBERATION_SANS[2],
    ];
    pub(super) const SANS: &[Typeface] = &[
        LIBERATION_SANS[0],
        LIBERATION_SANS[1],
        LIBERATION_SANS[2],
        face("Arimo", "/usr/share/fonts/truetype/croscore/Arimo-Regular.ttf", "/usr/share/fonts/truetype/croscore/Arimo-Bold.ttf"),
        face("Nimbus Sans", "/usr/share/fonts/opentype/urw-base35/NimbusSans-Regular.otf", "/usr/share/fonts/opentype/urw-base35/NimbusSans-Bold.otf"),
        face("Nimbus Sans", "/usr/share/fonts/urw-base35/NimbusSans-Regular.otf", "/usr/share/fonts/urw-base35/NimbusSans-Bold.otf"),
        face("FreeSans", "/usr/share/fonts/truetype/freefont/FreeSans.ttf", "/usr/share/fonts/truetype/freefont/FreeSansBold.ttf"),
    ];
    pub(super) const WIDE: &[Typeface] = &[
        face("Verdana", "/usr/share/fonts/truetype/msttcorefonts/Verdana.ttf", "/usr/share/fonts/truetype/msttcorefonts/Verdana_Bold.ttf"),
        DEJAVU_SANS[0],
        DEJAVU_SANS[1],
        DEJAVU_SANS[2],
        DEJAVU_SANS[3],
    ];
    pub(super) const SERIF: &[Typeface] = &[
        face("Georgia", "/usr/share/fonts/truetype/msttcorefonts/Georgia.ttf", "/usr/share/fonts/truetype/msttcorefonts/Georgia_Bold.ttf"),
        face("Noto Serif", "/usr/share/fonts/truetype/noto/NotoSerif-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSerif-Bold.ttf"),
        face("Noto Serif", "/usr/share/fonts/noto/NotoSerif-Regular.ttf", "/usr/share/fonts/noto/NotoSerif-Bold.ttf"),
        face("Noto Serif", "/usr/share/fonts/google-noto/NotoSerif-Regular.ttf", "/usr/share/fonts/google-noto/NotoSerif-Bold.ttf"),
        face("DejaVu Serif", "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSerif-Bold.ttf"),
        face("DejaVu Serif", "/usr/share/fonts/dejavu-serif-fonts/DejaVuSerif.ttf", "/usr/share/fonts/dejavu-serif-fonts/DejaVuSerif-Bold.ttf"),
        face("DejaVu Serif", "/usr/share/fonts/TTF/DejaVuSerif.ttf", "/usr/share/fonts/TTF/DejaVuSerif-Bold.ttf"),
        face(
            "Liberation Serif",
            "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSerif-Bold.ttf",
        ),
        face("Liberation Serif", "/usr/share/fonts/liberation-serif/LiberationSerif-Regular.ttf", "/usr/share/fonts/liberation-serif/LiberationSerif-Bold.ttf"),
        face("FreeSerif", "/usr/share/fonts/truetype/freefont/FreeSerif.ttf", "/usr/share/fonts/truetype/freefont/FreeSerifBold.ttf"),
    ];
    pub(super) const BOOK: &[Typeface] = &[
        face("P052", "/usr/share/fonts/opentype/urw-base35/P052-Roman.otf", "/usr/share/fonts/opentype/urw-base35/P052-Bold.otf"),
        face("P052", "/usr/share/fonts/urw-base35/P052-Roman.otf", "/usr/share/fonts/urw-base35/P052-Bold.otf"),
        face("TeX Gyre Pagella", "/usr/share/fonts/opentype/tex-gyre/texgyrepagella-regular.otf", "/usr/share/fonts/opentype/tex-gyre/texgyrepagella-bold.otf"),
        face(
            "TeX Gyre Pagella",
            "/usr/share/texmf/fonts/opentype/public/tex-gyre/texgyrepagella-regular.otf",
            "/usr/share/texmf/fonts/opentype/public/tex-gyre/texgyrepagella-bold.otf",
        ),
    ];
    pub(super) const MONO: &[Typeface] = &[
        face("DejaVu Sans Mono", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"),
        face("DejaVu Sans Mono", "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf", "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono-Bold.ttf"),
        face("DejaVu Sans Mono", "/usr/share/fonts/TTF/DejaVuSansMono.ttf", "/usr/share/fonts/TTF/DejaVuSansMono-Bold.ttf"),
        face("Noto Sans Mono", "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSansMono-Bold.ttf"),
        face(
            "Liberation Mono",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Bold.ttf",
        ),
        face("Liberation Mono", "/usr/share/fonts/liberation-mono/LiberationMono-Regular.ttf", "/usr/share/fonts/liberation-mono/LiberationMono-Bold.ttf"),
    ];
}

/// A saved choice, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Preset(Preset),
    File(PathBuf),
}

impl Choice {
    /// `None` for anything that isn't a preset id or `file:` and an absolute path.
    pub fn parse(id: &str) -> Option<Self> {
        match id.strip_prefix(FILE) {
            Some(path) => file_choice(Path::new(path)).map(|_| Choice::File(PathBuf::from(path))),
            None => Preset::from_id(id).map(Choice::Preset),
        }
    }
}

/// The choice that names the font file at `path`. `None` when settings
/// can't keep it: a relative path, or one that isn't valid Unicode (settings
/// are JSON text).
pub fn file_choice(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    (path.is_absolute() && text.len() <= 1024 && !text.contains('\0')).then(|| format!("{FILE}{text}"))
}

/// The file name a font file is listed under.
pub fn file_label(path: &str) -> String {
    let path = Path::new(path);
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// What a menu shows for a choice: its name, and the typeface or full path.
pub fn describe(area: Area, id: &str) -> (String, String) {
    match Choice::parse(id) {
        Some(Choice::Preset(p)) => (p.label().to_owned(), p.detail(area).to_owned()),
        Some(Choice::File(path)) => (file_label(&path.to_string_lossy()), path.display().to_string()),
        None => describe(area, area.default_choice()),
    }
}

/// Make hand-edited font settings safe to use: unknown choices go back to
/// their defaults, and the file list keeps at most [`MAX_FILES`] distinct
/// absolute paths, including every file a choice names.
pub fn sanitize(f: &mut FontSettings) {
    let mut files: Vec<String> = Vec::new();
    for path in std::mem::take(&mut f.files) {
        if file_choice(Path::new(&path)).is_some() && !files.contains(&path) && files.len() < MAX_FILES {
            files.push(path);
        }
    }
    for area in Area::ALL {
        let field = area.field_mut(f);
        match Choice::parse(field) {
            Some(Choice::File(path)) => {
                let path = path.to_string_lossy().into_owned();
                if !files.contains(&path) {
                    if files.len() < MAX_FILES {
                        files.push(path);
                    } else {
                        *field = area.default_choice().to_owned();
                    }
                }
            }
            Some(Choice::Preset(_)) => {}
            None => *field = area.default_choice().to_owned(),
        }
    }
    f.checked.retain(|path, stamp| files.contains(path) && stamp.len() <= 1024);
    f.files = files;
}

/// Keep the font file at `path`, which passed the check as `stamp`, in the
/// list, and give it to `area`.
pub fn add_file(f: &mut FontSettings, path: &Path, stamp: String, area: Option<Area>) -> Result<(), String> {
    let id = file_choice(path).ok_or("Magnetite can only keep a font file whose full path is plain text")?;
    let text = id[FILE.len()..].to_owned();
    if !f.files.contains(&text) {
        if f.files.len() >= MAX_FILES {
            return Err(format!("Settings keeps up to {MAX_FILES} font files. Remove one under Font files first."));
        }
        f.files.push(text.clone());
    }
    f.checked.insert(text, stamp);
    if let Some(area) = area {
        *area.field_mut(f) = id;
    }
    Ok(())
}

/// Whether the font file at `path` is as it was when it passed the check.
pub fn is_checked(f: &FontSettings, path: &str) -> bool {
    f.checked.get(path).is_some_and(|record| stamp(Path::new(path)).is_some_and(|now| now == unmarked(record)))
}

/// The size and modification time of a font file and of the files beside it
/// that could hold its bold. `None` if `path` isn't a file.
pub fn stamp(path: &Path) -> Option<String> {
    stamp_with_siblings(path).map(|(stamp, _)| stamp)
}

/// [`stamp`], and the files beside it that it covers, in its order.
fn stamp_with_siblings(path: &Path) -> Option<(String, Vec<PathBuf>)> {
    let one = |path: &Path| std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file).and_then(|m| file_stamp(&m));
    let mut stamp = one(path)?;
    let siblings = bold_siblings(path);
    for bold in &siblings {
        stamp.push(';');
        stamp.push_str(&one(bold)?);
    }
    Some((stamp, siblings))
}

/// What a check keeps: the file's [`stamp`], with the parts of the files
/// it drew given as `files`, their ids (see [`FontFile::id`]), and the file
/// beside it that bold was drawn from, if any, marked `*`. `None` when the
/// ids aren't of the files in the stamp.
fn record(stamp: &str, bold: Option<usize>, files: &[String]) -> Option<String> {
    let mut parts: Vec<String> = stamp.split(';').map(str::to_owned).collect();
    let mut drawn = files.iter();
    *parts.first_mut()? = drawn.next()?.clone();
    if let Some(k) = bold {
        *parts.get_mut(k + 1)? = format!("*{}", drawn.next()?);
    }
    let record = parts.join(";");
    (drawn.next().is_none() && unmarked(&record) == stamp).then_some(record)
}

/// The stamp in a check's record.
fn unmarked(record: &str) -> String {
    record.split(';').map(|part| part.trim_start_matches('*').split('@').next().unwrap_or_default()).collect::<Vec<_>>().join(";")
}

/// Which file beside it a check drew the bold from, by its place among
/// the siblings in the stamp.
fn marked_bold(record: &str) -> Option<usize> {
    record.split(';').skip(1).position(|part| part.starts_with('*'))
}

/// One file's part of a stamp: its size and modification time, which may
/// be before 1970.
fn file_stamp(meta: &std::fs::Metadata) -> Option<String> {
    let modified = match meta.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_nanos().to_string(),
        Err(before) => format!("-{}", before.duration().as_nanos()),
    };
    Some(format!("{}:{modified}", meta.len()))
}

/// Whether a font was loaded from the files its check drew, with the same
/// bytes: the regular file, and the bold beside it that the record marks,
/// or none.
fn loaded_as(loaded: &Loaded, record: &str) -> bool {
    let regular = record.split(';').next();
    let bold = record.split(';').skip(1).find_map(|part| part.strip_prefix('*'));
    match loaded.files.as_slice() {
        [first] => regular == Some(first.as_str()) && bold.is_none(),
        [first, beside] => regular == Some(first.as_str()) && bold == Some(beside.as_str()),
        _ => false,
    }
}

/// Whether each area's font file, if it uses one, may be loaded now.
/// Files in `gone` count as away, whatever is there now.
pub fn usable_files(f: &FontSettings, gone: &[String]) -> Vec<bool> {
    Area::ALL
        .into_iter()
        .filter_map(|area| match Choice::parse(area.choice(f)) {
            Some(Choice::File(path)) => {
                let path = path.to_string_lossy();
                Some(!gone.iter().any(|g| *g == path) && is_checked(f, &path))
            }
            _ => None,
        })
        .collect()
}

/// Forget a font file; areas that used it go back to their defaults.
pub fn remove_file(f: &mut FontSettings, path: &str) {
    f.files.retain(|p| p != path);
    f.checked.remove(path);
    let id = format!("{FILE}{path}");
    for area in Area::ALL {
        let field = area.field_mut(f);
        if *field == id {
            *field = area.default_choice().to_owned();
        }
    }
}

// ---------------------------------------------------------------------------
// Font definitions
// ---------------------------------------------------------------------------

/// egui's fonts for the font settings, and what couldn't be used as asked.
pub struct Built {
    pub defs: FontDefinitions,
    /// One sentence per choice that fell back to another font.
    pub problems: Vec<String>,
    /// The font files among those choices.
    pub failed_files: Vec<String>,
    /// Those whose files weren't as their check found them when they were
    /// read (missing, of another size or time, or with a file beside them
    /// gone), which a later look may find otherwise. Not those that are as
    /// they were but can't be read or drawn.
    pub away_files: Vec<String>,
}

/// Font definitions for `settings`. Each family starts with the chosen face
/// and falls back to egui's fonts for characters it lacks (symbols, emoji).
pub fn definitions(settings: &FontSettings) -> Built {
    let mut defs = theme::builtin_fonts();
    let base = FontDefinitions::default();
    let text = base.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mono = base.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    // Each choice is loaded once, however many areas share it.
    let mut loaded: Vec<(String, Result<Option<Keys>, Failure>)> = Vec::new();
    // What couldn't be used: the reason, what is used instead, and where.
    let mut failed: Vec<(String, String, Vec<Area>)> = Vec::new();
    let mut failed_files: Vec<String> = Vec::new();
    let mut away_files: Vec<String> = Vec::new();
    for area in Area::ALL {
        let mut id = area.choice(settings).to_owned();
        let mut problems = Vec::new();
        let keys = loop {
            let result = match loaded.iter().find(|(d, _)| *d == id) {
                Some((_, result)) => result.clone(),
                None => {
                    let result = load_choice(&mut defs, settings, &id, &mono);
                    loaded.push((id.clone(), result.clone()));
                    result
                }
            };
            match result {
                Ok(keys) => break keys,
                Err(Failure { problem, away }) => {
                    if let Some(path) = id.strip_prefix(FILE).filter(|p| !failed_files.iter().any(|f| f == p)) {
                        failed_files.push(path.to_owned());
                        if away {
                            away_files.push(path.to_owned());
                        }
                    }
                    problems.push(problem);
                    // The area's default, then the built-in font, which always loads.
                    id = if id == area.default_choice() { Preset::Builtin.id() } else { area.default_choice() }.to_owned();
                }
            }
        };
        // What the area ends up with, after however many tries.
        let instead = describe(area, &id).0;
        for problem in problems {
            match failed.iter_mut().find(|(p, i, _)| *p == problem && *i == instead) {
                Some((_, _, areas)) => areas.push(area),
                None => failed.push((problem, instead.clone(), vec![area])),
            }
        }
        let regular = keys.as_ref().map(|k| &k.regular);
        let bold = keys.as_ref().map(|k| &k.bold);
        let list = |first: Option<&String>, rest: &[String]| {
            let mut list: Vec<String> = first.into_iter().cloned().collect();
            list.extend(rest.iter().filter(|r| Some(*r) != first).cloned());
            list
        };
        match area {
            Area::Interface => {
                defs.families.insert(FontFamily::Proportional, list(regular, &text));
                defs.families.insert(theme::bold_family(), list(bold, &text));
            }
            Area::Notes => {
                defs.families.insert(theme::note_family(), list(regular, &text));
                defs.families.insert(theme::note_bold_family(), list(bold, &text));
            }
            Area::Headings => {
                defs.families.insert(theme::heading_family(), list(bold, &text));
            }
            Area::Code => {
                defs.families.insert(FontFamily::Monospace, list(regular, &mono));
            }
        }
    }
    let problems = failed
        .into_iter()
        .map(|(problem, instead, areas)| {
            let names: Vec<String> = areas.iter().map(|a| a.label().to_lowercase()).collect();
            let (names, verb) = match names.split_last() {
                Some((last, rest)) if !rest.is_empty() => (format!("{} and {last}", rest.join(", ")), "use"),
                _ => (names.concat(), "uses"),
            };
            format!("{problem}, so {names} {verb} {instead}.")
        })
        .collect();
    Built { defs, problems, failed_files, away_files }
}

const CHANGED: &str = "it changed since it was checked; check it again under Settings > Fonts";
const GONE: &str = "it isn't there anymore";
const UNCHECKED: &str = "it hasn't been checked; check it under Settings > Fonts";

/// Names of a typeface's faces in `FontDefinitions::font_data`. `bold` is
/// the regular face again when the typeface has no bold.
#[derive(Clone, Debug)]
struct Keys {
    regular: String,
    bold: String,
}

/// A choice that couldn't be used: why, and whether its files weren't as
/// their check found them (see [`Built::away_files`]).
#[derive(Clone, Debug)]
struct Failure {
    problem: String,
    away: bool,
}

impl From<String> for Failure {
    fn from(problem: String) -> Self {
        Failure { problem, away: false }
    }
}

/// Add the faces of choice `id` to `defs`. `Ok(None)` means egui's own
/// fonts; `mono` is egui's code font list.
fn load_choice(defs: &mut FontDefinitions, settings: &FontSettings, id: &str, mono: &[String]) -> Result<Option<Keys>, Failure> {
    let loaded = match Choice::parse(id) {
        None | Some(Choice::Preset(Preset::Builtin)) => return Ok(None),
        Some(Choice::Preset(p)) => load_preset(p)?,
        Some(Choice::File(path)) => {
            let text = path.to_string_lossy();
            let record = settings.checked.get(text.as_ref());
            let as_checked = |now: &Option<(String, Vec<PathBuf>)>| matches!((now, record), (Some((now, _)), Some(r)) if *now == unmarked(r));
            let before = stamp_with_siblings(&path);
            let loaded = match (&before, record) {
                // Only the files that passed the check, still unchanged, and
                // the bold the check drew.
                (Some((now, siblings)), Some(record)) if *now == unmarked(record) => marked_bold(record)
                    .map(|k| siblings.get(k).ok_or_else(|| CHANGED.to_owned()))
                    .transpose()
                    .and_then(|bold| load_file(&path, bold.map(PathBuf::as_path)))
                    .and_then(|l| if loaded_as(&l, record) { Ok(l) } else { Err(CHANGED.to_owned()) }),
                (Some(_), Some(_)) => Err(CHANGED.to_owned()),
                (Some(_), None) => Err(UNCHECKED.to_owned()),
                // Missing, or not a file: reading says which.
                (None, _) => Err(read(&path).err().unwrap_or_else(|| CHANGED.to_owned())),
            };
            Some(loaded.map_err(|e| Failure {
                problem: format!("\u{201c}{}\u{201d} can't be used ({e})", file_label(&text)),
                // Checked, but its files didn't match the check when this
                // began, or don't now (a file beside it that went away
                // meanwhile isn't in the first look).
                away: record.is_some() && (e.contains(GONE) || !as_checked(&before) || !as_checked(&stamp_with_siblings(&path))),
            })?)
        }
    };
    Ok(match loaded {
        Some(loaded) => Some(insert(defs, id, loaded)),
        // Monospace without a system code font is egui's code font, here
        // and in every other area.
        None if id == Preset::Mono.id() => mono.first().map(|hack| Keys { regular: hack.clone(), bold: hack.clone() }),
        None => None,
    })
}

/// A preset's first installed typeface that loads. `None` when none is
/// installed and the preset stands in for egui's own font.
fn load_preset(p: Preset) -> Result<Option<Loaded>, String> {
    while let Some(t) = p.installed() {
        match load(Path::new(t.regular), t.bold.map(Path::new)) {
            Ok(loaded) => return Ok(Some(loaded)),
            Err(e) => failed_typefaces().push((t.regular, format!("{} couldn't be read ({e})", t.name))),
        }
    }
    if let Some(problem) = p.unreadable() {
        return Err(problem);
    }
    match p {
        Preset::Mono | Preset::System => Ok(None),
        _ => Err(format!("{} isn't installed on this computer", p.label())),
    }
}

fn insert(defs: &mut FontDefinitions, id: &str, loaded: Loaded) -> Keys {
    let regular = format!("magnetite:{id}");
    defs.font_data.insert(regular.clone(), Arc::new(loaded.regular));
    let bold = match loaded.bold {
        Some(bold) => {
            let key = format!("magnetite:{id}:bold");
            defs.font_data.insert(key.clone(), Arc::new(bold));
            key
        }
        None => regular.clone(),
    };
    Keys { regular, bold }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// A typeface ready for egui: its regular face and, if it has one, its bold.
struct Loaded {
    regular: FontData,
    bold: Option<FontData>,
    /// Which files were read, regular first (see [`FontFile::id`]).
    files: Vec<String>,
}

/// Load a typeface from its regular file. Bold comes from `bold`, another
/// face of the same collection, or the weight axis of a variable font.
fn load(regular: &Path, bold: Option<&Path>) -> Result<Loaded, String> {
    let file = read(regular)?;
    let face = pick(file.faces.iter(), 400).ok_or("it has no typeface")?;
    let regular = face_data(&file, face, 400.0);
    let mut files = vec![file.id.clone()];
    let bold = match bold.and_then(bold_from) {
        Some((bold, stamp)) => {
            files.push(stamp);
            Some(bold)
        }
        None => pick(file.faces.iter().filter(|f| f.index != face.index && f.weight >= 600), 700)
            .map(|b| face_data(&file, b, 700.0))
            .or_else(|| weight_range(&regular).filter(|(_, max)| *max >= 600.0).map(|_| face_data(&file, face, 700.0))),
    };
    Ok(Loaded { regular, bold, files })
}

/// A font file the user added: like [`load`], with its bold drawn from
/// `bold`, a file beside it, if given.
fn load_file(path: &Path, bold: Option<&Path>) -> Result<Loaded, String> {
    let mut loaded = load(path, None)?;
    if let Some(bold) = bold {
        let (face, stamp) = bold_from(bold).ok_or("the file beside it that holds its bold can't be read")?;
        loaded.bold = Some(face);
        loaded.files.push(stamp);
    }
    // Hinting runs the font's own programs, which can move outlines
    // differently at every size; unhinted outlines only scale, so a glyph's
    // size in the check bounds its size at every other.
    for face in std::iter::once(&mut loaded.regular).chain(loaded.bold.as_mut()) {
        face.tweak.hinting = Some(false);
    }
    Ok(loaded)
}

/// A font file as a check draws it: with its own bold, or else from the
/// first of `siblings` that holds one, whose index comes too.
fn load_found(path: &Path, siblings: &[PathBuf]) -> Result<(Loaded, Option<usize>), String> {
    let own = load_file(path, None)?;
    if own.bold.is_some() {
        return Ok((own, None));
    }
    match siblings.iter().position(|p| bold_from(p).is_some()) {
        Some(k) => Ok((load_file(path, Some(&siblings[k]))?, Some(k))),
        None => Ok((own, None)),
    }
}

/// The boldest-looking face of a file that holds a bold, and which file
/// it was (see [`FontFile::id`]).
fn bold_from(path: &Path) -> Option<(FontData, String)> {
    let file = read(path).ok()?;
    let face = pick(file.faces.iter(), 700)?;
    Some((face_data(&file, face, 700.0), file.id))
}

/// Files beside a static font that usually hold its bold:
/// `Inter-Regular.otf` → `Inter-Bold.otf`, `Lato.ttf` → `Lato-Bold.ttf`,
/// `georgia.ttf` → `georgiab.ttf`. Only names that exist as files.
fn bold_siblings(path: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem), Some(ext)) =
        (path.parent(), path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
    else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for (from, to) in [("Regular", "Bold"), ("regular", "bold"), ("Roman", "Bold")] {
        if let Some(at) = stem.rfind(from) {
            names.push(format!("{}{to}{}", &stem[..at], &stem[at + from.len()..]));
        }
    }
    for suffix in ["-Bold", " Bold", "_Bold", "Bold", "-bold", "bd", "b"] {
        names.push(format!("{stem}{suffix}"));
    }
    names.dedup();
    names.into_iter().map(|n| dir.join(format!("{n}.{ext}"))).filter(|p| p != path && p.is_file()).collect()
}

fn face_data(file: &FontFile, face: Face, weight: f32) -> FontData {
    let mut data = FontData { font: file.bytes.clone(), index: face.index, tweak: FontTweak::default() };
    data.tweak.coords = variation(&data, weight);
    data
}

/// Coordinates that show a variable font at `weight` and at text size.
/// Empty for a static font.
fn variation(data: &FontData, weight: f32) -> VariationCoords {
    let mut coords = VariationCoords::default();
    for axis in data.variation_axes() {
        let (min, max) = (axis.range.min, axis.range.max);
        if min.is_nan() || max.is_nan() || min > max {
            continue;
        }
        if axis.tag == Tag::new(b"wght") && (axis.default - weight).abs() > 50.0 {
            coords.push(axis.tag, weight.clamp(min, max));
        } else if axis.tag == Tag::new(b"opsz") {
            coords.push(axis.tag, TEXT_OPTICAL_SIZE.clamp(min, max));
        }
    }
    coords
}

/// The weight axis of a variable font, as (min, max).
fn weight_range(data: &FontData) -> Option<(f32, f32)> {
    data.variation_axes().into_iter().find(|a| a.tag == Tag::new(b"wght")).map(|a| (a.range.min, a.range.max))
}

/// The face closest to `weight`: upright and normal width first.
fn pick<'a>(faces: impl Iterator<Item = &'a Face>, weight: u16) -> Option<Face> {
    faces.min_by_key(|f| (f.italic, f.width.abs_diff(5), f.weight.abs_diff(weight))).copied()
}

/// A font file, read and checked.
struct FontFile {
    bytes: Cow<'static, [u8]>,
    faces: Vec<Face>,
    /// Which file was read: its size and modification time (see
    /// [`file_stamp`]; empty if they can't be told), `@`, and the SHA-256
    /// of its bytes.
    id: String,
}

/// A font file kept for the rest of the process.
struct Kept {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    bytes: &'static [u8],
    hash: [u8; 32],
    /// Not the file's bytes now, as far as is known: read it again. Still
    /// counted in the budget, since nothing frees it.
    stale: bool,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

/// Read and check a font file. egui keeps the bytes of every face it is
/// given and copies owned ones again for each set of fonts it builds, so a
/// file is read once while it is unchanged and its bytes are kept for good
/// (up to [`KEEP_BYTES`] in all; beyond that a copy that is freed later).
fn read(path: &Path) -> Result<FontFile, String> {
    let not_a_file = || "it isn't a file".to_owned();
    // Windows doesn't open a folder at all.
    let file = open(path).map_err(|e| if path.is_dir() { not_a_file() } else { io_message(&e) })?;
    let meta = file.metadata().map_err(|e| io_message(&e))?;
    if !meta.is_file() {
        return Err(not_a_file());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("it is larger than {} MB", MAX_FILE_BYTES / (1024 * 1024)));
    }
    let modified = meta.modified().ok();
    let stamp = file_stamp(&meta).unwrap_or_default();
    let same = |k: &Kept| k.path == path && k.len == meta.len() && k.modified == modified;
    if let Some((bytes, hash)) = kept().iter().find(|k| same(k) && !k.stale).map(|k| (k.bytes, k.hash)) {
        return Ok(FontFile { bytes: Cow::Borrowed(bytes), faces: faces(bytes).map_err(str::to_owned)?, id: file_id(&stamp, hash) });
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(|e| io_message(&e))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("it is larger than {} MB", MAX_FILE_BYTES / (1024 * 1024)));
    }
    let faces = faces(&bytes).map_err(str::to_owned)?;
    let hash = sha256(&bytes);
    let id = file_id(&stamp, hash);
    let mut kept = kept();
    // These are the file's bytes now: any others kept for it are set
    // aside, and the same bytes kept already (by another read meanwhile, or
    // before a check set them aside) are used again.
    for k in kept.iter_mut().filter(|k| k.path == path) {
        k.stale = !(same(k) && k.hash == hash);
    }
    if let Some(k) = kept.iter().find(|k| k.path == path && !k.stale) {
        return Ok(FontFile { bytes: Cow::Borrowed(k.bytes), faces, id });
    }
    // No room: these bytes, not kept.
    if kept.iter().map(|k| k.bytes.len()).sum::<usize>() + bytes.len() > KEEP_BYTES {
        return Ok(FontFile { bytes: Cow::Owned(bytes), faces, id });
    }
    let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    kept.push(Kept { path: path.to_path_buf(), len: meta.len(), modified, bytes, hash, stale: false });
    Ok(FontFile { bytes: Cow::Borrowed(bytes), faces, id })
}

fn file_id(stamp: &str, hash: [u8; 32]) -> String {
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("{stamp}@{hex}")
}

/// SHA-256 (FIPS 180-4) of a font file's bytes, so that a check's record
/// names exactly the bytes it drew, and a file made to match it can't be
/// found. std has no digest, and one function isn't worth a dependency.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01,
        0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
        0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
        0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08,
        0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
        0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut state: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    // The last part block, then 0x80, zeros, and the length in bits.
    let whole = bytes.len() / 64 * 64;
    let mut tail = bytes[whole..].to_vec();
    tail.push(0x80);
    while tail.len() % 64 != 56 {
        tail.push(0);
    }
    tail.extend_from_slice(&(bytes.len() as u64).wrapping_mul(8).to_be_bytes());
    let mut w = [0u32; 64];
    for block in bytes[..whole].chunks_exact(64).chain(tail.chunks_exact(64)) {
        for (word, four) in w.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes([four[0], four[1], four[2], four[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (k, word) in K.iter().zip(w.iter()) {
            let t1 = h
                .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(*k)
                .wrapping_add(*word);
            let t2 = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22)).wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0u8; 32];
    for (four, s) in out.chunks_exact_mut(4).zip(state) {
        four.copy_from_slice(&s.to_be_bytes());
    }
    out
}

/// Have the next read of each of `paths` read the file, not bytes kept from
/// before: another file can have the same size and time.
fn forget<'a>(paths: impl IntoIterator<Item = &'a Path>) {
    let mut kept = kept();
    for path in paths {
        for k in kept.iter_mut().filter(|k| k.path == path) {
            k.stale = true;
        }
    }
}

fn kept() -> std::sync::MutexGuard<'static, Vec<Kept>> {
    KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Open without blocking on a FIFO or device that a path may name instead
/// of a file.
fn open(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

fn io_message(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => GONE.into(),
        std::io::ErrorKind::PermissionDenied => "Magnetite isn't allowed to read it".into(),
        _ => e.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Checking font files
// ---------------------------------------------------------------------------

/// A typeface in a font file, as its `OS/2` (or `head`) table describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Face {
    /// Its index in a collection; 0 in a single font.
    pub index: u32,
    /// 100 (thin) to 900 (black); 400 is regular, 700 bold.
    pub weight: u16,
    /// 1 (ultra-condensed) to 9 (ultra-expanded); 5 is normal.
    pub width: u16,
    pub italic: bool,
}

const NOT_A_FONT: &str = "it isn't a TrueType or OpenType font";
/// Faces of a collection read at most; more is refused.
const MAX_FACES: u32 = 64;
const MAX_TABLES: u16 = 512;

/// The usable faces of a TrueType or OpenType font or collection, refusing
/// anything egui's parser (skrifa's `FontRef::from_index`) could reject: a
/// face is usable only when its table directory and every table it lists lie
/// inside the file, and it has a character map and outlines. Faces of a
/// collection that aren't usable are left out; none at all is an error.
pub(crate) fn faces(data: &[u8]) -> Result<Vec<Face>, &'static str> {
    if data.get(..4) != Some(b"ttcf".as_slice()) {
        return face_at(data, 0, 0).map(|f| vec![f]);
    }
    let major = be16(data, 4).ok_or(NOT_A_FONT)?;
    let count = be32(data, 8).ok_or(NOT_A_FONT)?;
    if !(1..=2).contains(&major) || count == 0 || count > MAX_FACES {
        return Err(NOT_A_FONT);
    }
    // Version 2 headers end with three more fields (a signature's place).
    let header = 12 + count as usize * 4 + if major == 2 { 12 } else { 0 };
    if header > data.len() {
        return Err(NOT_A_FONT);
    }
    let found: Vec<Face> =
        (0..count).filter_map(|i| be32(data, 12 + i as usize * 4).and_then(|at| face_at(data, at as usize, i).ok())).collect();
    if found.is_empty() {
        return Err(NOT_A_FONT);
    }
    Ok(found)
}

/// The face whose table directory starts at `at`.
fn face_at(data: &[u8], at: usize, index: u32) -> Result<Face, &'static str> {
    const VERSIONS: [u32; 3] = [0x0001_0000, u32::from_be_bytes(*b"OTTO"), u32::from_be_bytes(*b"true")];
    let version = be32(data, at).ok_or(NOT_A_FONT)?;
    let count = be16(data, at + 4).ok_or(NOT_A_FONT)?;
    if !VERSIONS.contains(&version) || count == 0 || count > MAX_TABLES {
        return Err(NOT_A_FONT);
    }
    let records = at.checked_add(12).ok_or(NOT_A_FONT)?;
    if records + count as usize * 16 > data.len() {
        return Err(NOT_A_FONT);
    }
    let mut tables: Vec<([u8; 4], &[u8])> = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let r = records + i * 16;
        let tag: [u8; 4] = data.get(r..r + 4).and_then(|t| t.try_into().ok()).ok_or(NOT_A_FONT)?;
        let offset = be32(data, r + 8).ok_or(NOT_A_FONT)? as usize;
        let len = be32(data, r + 12).ok_or(NOT_A_FONT)? as usize;
        let table = offset.checked_add(len).and_then(|end| data.get(offset..end)).ok_or("the file is cut short")?;
        tables.push((tag, table));
    }
    // A table at offset 0 or with no bytes counts as missing, as in skrifa.
    let table = |tag: &[u8; 4]| tables.iter().find(|(t, d)| t == tag && !d.is_empty()).map(|(_, d)| *d);
    for tag in [b"cmap", b"head", b"hhea", b"hmtx", b"maxp"] {
        if table(tag).is_none() {
            return Err(NOT_A_FONT);
        }
    }
    // egui scales outlines by the font's units per em: a `head` that can't
    // be read gives 0 and an infinite scale. Its size and magic number must
    // hold, and the units per em lie in the range the format allows.
    let head = table(b"head").filter(|h| h.len() >= 54 && be32(h, 12) == Some(0x5F0F_3CF5)).ok_or(NOT_A_FONT)?;
    if !be16(head, 18).is_some_and(|units| (16..=16384).contains(&units)) {
        return Err(NOT_A_FONT);
    }
    if table(b"hhea").is_none_or(|h| h.len() < 36) || table(b"maxp").is_none_or(|m| m.len() < 6) {
        return Err(NOT_A_FONT);
    }
    if !((table(b"glyf").is_some() && table(b"loca").is_some()) || table(b"CFF ").is_some() || table(b"CFF2").is_some()) {
        return Err("it has no outlines (fonts made only of pictures, like emoji fonts, aren't supported)");
    }
    let (mut weight, mut width, mut italic) = (400, 5, false);
    if let Some(os2) = table(b"OS/2").filter(|t| t.len() >= 64) {
        weight = be16(os2, 4).unwrap_or(400).clamp(1, 1000);
        width = be16(os2, 6).unwrap_or(5).clamp(1, 9);
        // ITALIC or OBLIQUE.
        italic = be16(os2, 62).is_some_and(|s| s & 0x0201 != 0);
    } else if let Some(style) = table(b"head").and_then(|h| be16(h, 44)) {
        weight = if style & 1 != 0 { 700 } else { 400 };
        italic = style & 2 != 0;
    }
    Ok(Face { index, weight, width, italic })
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at.checked_add(2)?).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at.checked_add(4)?).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

// ---------------------------------------------------------------------------
// Adding a font file
// ---------------------------------------------------------------------------

/// A font file being chosen and checked on a helper thread, and what for.
pub struct Pick {
    pub purpose: Purpose,
    rx: Receiver<Result<Option<Checked>, String>>,
}

/// Why a font file is being checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Adding a file, for `area` if one asked; `was` is the area's choice
    /// then and `per_area` the menus' mode, so that a choice made meanwhile
    /// isn't overwritten, nor the file given to more areas than asked.
    Add { area: Option<Area>, was: String, per_area: bool },
    /// Checking a listed file again.
    Check,
}

/// A font file that passed the check, and its stamp then.
pub struct Checked {
    pub path: PathBuf,
    pub stamp: String,
}

/// Ask for a font file and check it, on a helper thread so that neither the
/// chooser nor a slow disk stalls the window.
pub fn start_pick(ctx: egui::Context, f: &FontSettings, area: Option<Area>) -> Pick {
    let was = area.map(|a| a.field(f).clone()).unwrap_or_default();
    spawn(ctx, Purpose::Add { area, was, per_area: f.per_area }, None)
}

/// Check the font file at `path` again (it changed since it passed).
pub fn start_check(ctx: egui::Context, path: PathBuf) -> Pick {
    spawn(ctx, Purpose::Check, Some(path))
}

fn spawn(ctx: egui::Context, purpose: Purpose, path: Option<PathBuf>) -> Pick {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("magnetite-font".into()).spawn(move || {
        let path = match path {
            Some(path) => Ok(Some(path)),
            None => crate::feeds::pick_file(crate::feeds::PickKind::Font),
        };
        let result = path.and_then(|path| match path {
            Some(path) => check(&path).map(|stamp| Some(Checked { path, stamp })),
            None => Ok(None),
        });
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    if spawned.is_err() {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Err("Couldn't start checking the font".to_owned()));
        return Pick { purpose, rx };
    }
    Pick { purpose, rx }
}

impl Pick {
    /// A pick that already finished with `result`.
    #[cfg(test)]
    pub fn finished(purpose: Purpose, result: Result<Option<Checked>, String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(result);
        Pick { purpose, rx }
    }

    /// A pick still under way, and what finishes it.
    #[cfg(test)]
    pub fn waiting(purpose: Purpose) -> (Self, mpsc::Sender<Result<Option<Checked>, String>>) {
        let (tx, rx) = mpsc::channel();
        (Pick { purpose, rx }, tx)
    }

    /// The checked file once the helper is done: `Ok(None)` if the chooser
    /// was cancelled.
    pub fn poll(&self) -> Option<Result<Option<Checked>, String>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("The font check stopped unexpectedly".to_owned())),
        }
    }
}

/// Put a file that passed the check into the settings: listed, and given to
/// the area that asked, unless its choice changed meanwhile. A recheck
/// only renews the stamp of a file still listed. `Ok(false)` when nothing
/// changed.
pub fn apply_check(f: &mut FontSettings, purpose: Purpose, checked: Checked) -> Result<bool, String> {
    let name = file_label(&checked.path.to_string_lossy());
    if stamp(&checked.path) != Some(unmarked(&checked.stamp)) {
        return Err(format!("\u{201c}{name}\u{201d} changed while it was being checked. Check it again."));
    }
    match purpose {
        Purpose::Add { area, was, per_area } => {
            let area = area.filter(|a| *a.field(f) == was && f.per_area == per_area);
            add_file(f, &checked.path, checked.stamp, area)?;
            Ok(true)
        }
        Purpose::Check => {
            let path = checked.path.to_string_lossy().into_owned();
            if !f.files.contains(&path) {
                return Ok(false);
            }
            f.checked.insert(path, checked.stamp);
            Ok(true)
        }
    }
}

/// Check the font file at `path`: it must load, and every character in it
/// must draw at a sane size. Returns the record of what passed (see
/// [`record`]). The files are read afresh, not from bytes kept earlier.
pub fn check(path: &Path) -> Result<String, String> {
    let name = file_label(&path.to_string_lossy());
    let refuse = |e: String| format!("\u{201c}{name}\u{201d} can't be used as a font: {e}");
    if file_choice(path).is_none() {
        return Err("Magnetite can only keep a font file whose full path is plain text".into());
    }
    let (before, siblings) = stamp_with_siblings(path)
        .ok_or_else(|| refuse(read(path).err().unwrap_or_else(|| "a file beside it that could hold its bold can't be read".into())))?;
    forget(std::iter::once(path).chain(siblings.iter().map(PathBuf::as_path)));
    let (loaded, bold) = load_found(path, &siblings).map_err(refuse)?;
    let drawn = trial(path, bold.map(|k| siblings[k].as_path())).map_err(refuse)?;
    // What passed must be what is kept: the bytes the trial drew, from
    // files still as they were.
    let changed = || refuse("it changed while it was being checked".into());
    if drawn != loaded.files {
        return Err(changed());
    }
    let record = record(&before, bold, &loaded.files).ok_or_else(changed)?;
    match stamp(path) {
        Some(after) if after == before => Ok(record),
        _ => Err(changed()),
    }
}

/// `magnetite check-font <file> [<bold file>]`: the exit code and message
/// that [`trial`] reads.
pub fn check_command(path: &Path, bold: Option<&Path>) -> i32 {
    match trial_here(path, bold) {
        Ok(drawn) => {
            println!("{}", drawn.join(" "));
            0
        }
        Err(e) => {
            println!("{e}");
            3
        }
    }
}

/// Draw the whole font in a separate process, since a font egui can't draw
/// makes it panic: in the window that would be a crash, and with the font
/// saved in Settings, a crash on every launch. Returns the ids of the files
/// it drew (see [`FontFile::id`]).
#[cfg(not(test))]
fn trial(path: &Path, bold: Option<&Path>) -> Result<Vec<String>, String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    /// How long the font check may take.
    const CHECK_SECONDS: u64 = 30;
    let exe = std::env::current_exe().map_err(|e| format!("the font check couldn't start ({e})"))?;
    let mut command = Command::new(exe);
    command.arg(CHECK_COMMAND).arg(path).args(bold).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::feeds::hide_console(&mut command);
    let mut child = command.spawn().map_err(|e| format!("the font check couldn't start ({e})"))?;
    let deadline = Instant::now() + Duration::from_secs(CHECK_SECONDS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("checking it took too long".into());
            }
            Err(e) => return Err(format!("the font check failed ({e})")),
        }
    };
    let mut message = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(1024).read_to_string(&mut message);
    }
    match status.code() {
        Some(0) => Ok(message.split_whitespace().map(str::to_owned).collect()),
        Some(3) if !message.trim().is_empty() => Err(message.trim().to_owned()),
        _ => Err("drawing it stopped the font check, so it is probably damaged".into()),
    }
}

/// In tests the test binary has no `check-font` command; the fonts tests
/// use are safe to draw here.
#[cfg(test)]
fn trial(path: &Path, bold: Option<&Path>) -> Result<Vec<String>, String> {
    trial_here(path, bold)
}

/// Draw every character of the font file at `path`, in its regular and
/// bold faces as the window would use them (bold from `bold`, if given),
/// and refuse glyphs far larger than letters. Run in a process of its own:
/// a font that makes egui panic ends that process, not the window. Returns
/// the ids of the files drawn.
fn trial_here(path: &Path, bold: Option<&Path>) -> Result<Vec<String>, String> {
    let loaded = load_file(path, bold)?;
    draw_all(std::iter::once(loaded.regular).chain(loaded.bold))?;
    Ok(loaded.files)
}

fn draw_all(faces: impl Iterator<Item = FontData>) -> Result<(), String> {
    use eframe::egui::epaint::text::{Fonts, TextOptions};
    let options = TextOptions { max_texture_side: TRIAL_ATLAS, ..Default::default() };
    for face in faces {
        let mut defs = FontDefinitions { font_data: Default::default(), families: Default::default() };
        defs.font_data.insert("trial".into(), Arc::new(face));
        defs.families.insert(FontFamily::Proportional, vec!["trial".into()]);
        let mut fonts = Fonts::new(options, defs);
        let chars: Vec<char> = fonts.fonts.font(&FontFamily::Proportional).characters().keys().copied().collect();
        if chars.len() > MAX_CHARS {
            return Err("it maps far more characters than any font needs".into());
        }
        let mut view = fonts.with_pixels_per_point(1.0);
        for chunk in chars.chunks(256) {
            let text: String = chunk.iter().filter(|c| !c.is_control()).collect();
            let galley = view.layout_no_wrap(text, egui::FontId::proportional(TRIAL_SIZE), egui::Color32::WHITE);
            let largest = galley.rows.iter().flat_map(|r| &r.row.glyphs).map(|g| g.uv_rect.size.x.max(g.uv_rect.size.y)).fold(0.0, f32::max);
            if largest > MAX_GLYPH_EM * TRIAL_SIZE {
                return Err("some characters are drawn far larger than letters, so it is probably damaged".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::epaint::text::{Fonts, TextOptions};

    const DEJAVU: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    const INTER: &str = "/usr/share/fonts/opentype/inter/Inter-Regular.otf";
    const COLLECTION: &str = "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc";

    fn builtin(name: &str) -> &'static [u8] {
        let defs = FontDefinitions::default();
        match &defs.font_data[name].font {
            Cow::Borrowed(bytes) => bytes,
            Cow::Owned(_) => panic!("{name} is compiled in"),
        }
    }

    /// egui builds every face of the definitions without panicking and
    /// measures text in every family the app names; the widths, so a caller
    /// can check that the letters were found.
    fn egui_builds(defs: FontDefinitions) -> Vec<f32> {
        let mut fonts = Fonts::new(TextOptions::default(), defs);
        let mut view = fonts.with_pixels_per_point(2.0);
        [FontFamily::Proportional, FontFamily::Monospace, theme::bold_family(), theme::note_family(), theme::note_bold_family(), theme::heading_family()]
            .into_iter()
            .map(|family| {
                // Shaping and drawing the letters reads the outlines too.
                let text = "Magnetite fi ffl Ærø 12:30 \u{2014} \u{1F600} \u{534d}";
                for size in [14.0, 40.0] {
                    view.layout_no_wrap(text.to_owned(), egui::FontId::new(size, family.clone()), egui::Color32::WHITE);
                }
                view.glyph_width(&egui::FontId::new(14.0, family), 'M')
            })
            .collect()
    }

    fn egui_accepts(defs: FontDefinitions) {
        let widths = egui_builds(defs);
        assert!(widths.iter().all(|w| *w > 0.0), "{widths:?}");
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("magnetite-fonts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn egui_fonts_pass_the_check() {
        for name in ["Ubuntu-Light", "Hack", "NotoEmoji-Regular", "emoji-icon-font"] {
            let faces = faces(builtin(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(faces.len(), 1);
            assert!(!faces[0].italic);
        }
    }

    #[test]
    fn the_check_refuses_what_is_not_a_font() {
        assert!(faces(b"").is_err());
        assert!(faces(b"hello, this is not a font at all").is_err());
        assert!(faces(&[0, 1, 0, 0, 0, 0]).is_err());
        assert!(faces(b"ttcf\0\x01\0\0\0\0\0\x01").is_err(), "a collection header with nothing after it");
        // A PNG renamed .ttf.
        assert!(faces(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").is_err());
        // A real font's directory with its tables cut off.
        let ubuntu = builtin("Ubuntu-Light");
        assert_eq!(faces(&ubuntu[..ubuntu.len() / 2]), Err("the file is cut short"));
    }

    /// Whatever part of a font is damaged, the checks either refuse it or
    /// egui can build it and draw text with it at the sizes the window uses.
    /// egui panics on a font its parser rejects, on one whose metrics give an
    /// infinite scale, and on glyphs too large for its atlas; the table
    /// check catches the first two, and drawing every character once, as
    /// the font check does in a process of its own, the last.
    fn damage(original: &[u8]) -> usize {
        let mut damaged: Vec<Vec<u8>> = Vec::new();
        for cut in [0, 3, 4, 11, 12, 13, 27, 28, 100, 200, 400, 1000, original.len() / 2, original.len() - 1] {
            damaged.push(original[..cut.min(original.len())].to_vec());
        }
        // Every byte of the header and table directory, and bytes all
        // through the tables.
        let directory = 12 + 16 * usize::from(be16(original, 4).unwrap_or(0));
        let step = (original.len() / 150).max(1);
        for at in (0..directory).chain((directory..original.len()).step_by(step)) {
            let mut bytes = original.to_vec();
            bytes[at] ^= [0x01, 0x80, 0xFF][at % 3];
            damaged.push(bytes);
        }
        let mut accepted = 0;
        for bytes in damaged {
            let Ok(found) = faces(&bytes) else { continue };
            // As a font file is loaded: unhinted.
            let mut face = FontData { index: found[0].index, ..FontData::from_owned(bytes) };
            face.tweak.hinting = Some(false);
            let drawn = std::panic::catch_unwind(|| draw_all(std::iter::once(face.clone())));
            if !matches!(drawn, Ok(Ok(()))) {
                continue;
            }
            accepted += 1;
            let mut defs = FontDefinitions { font_data: Default::default(), families: Default::default() };
            defs.font_data.insert("damaged".into(), Arc::new(face));
            for family in theme::builtin_fonts().families.into_keys() {
                defs.families.insert(family, vec!["damaged".into()]);
            }
            // A damaged character map may lose letters; it must never panic.
            egui_builds(defs);
        }
        accepted
    }

    #[test]
    fn damaged_hack_never_reaches_egui_unchecked() {
        assert!(damage(builtin("Hack")) > 0, "most single-byte damage leaves a usable font");
    }

    #[test]
    fn damaged_ubuntu_never_reaches_egui_unchecked() {
        assert!(damage(builtin("Ubuntu-Light")) > 0, "most single-byte damage leaves a usable font");
    }

    #[test]
    fn damaged_opentype_cff_fonts_never_reach_egui_unchecked() {
        if let Ok(cff) = std::fs::read(INTER) {
            damage(&cff);
        }
    }

    #[test]
    fn built_in_settings_read_no_files() {
        let settings = FontSettings {
            interface: Preset::Builtin.id().into(),
            code: Preset::Builtin.id().into(),
            ..Default::default()
        };
        let built = definitions(&settings);
        assert!(built.problems.is_empty());
        assert_eq!(built.defs.font_data.len(), theme::builtin_fonts().font_data.len());
        egui_accepts(built.defs);
    }

    #[test]
    fn every_preset_installed_here_builds() {
        for preset in Preset::ALL {
            let mut settings = FontSettings { per_area: true, ..Default::default() };
            for area in Area::ALL {
                *area.field_mut(&mut settings) = preset.id().into();
            }
            let built = definitions(&settings);
            if preset.available() {
                assert!(built.problems.is_empty(), "{preset:?}: {:?}", built.problems);
            } else {
                assert!(!built.problems.is_empty(), "{preset:?} isn't installed, and says so");
            }
            egui_accepts(built.defs);
        }
    }

    #[test]
    fn one_font_for_all_text_ignores_the_areas_own_choices() {
        let settings = FontSettings {
            per_area: false,
            interface: Preset::Builtin.id().into(),
            notes: Preset::Serif.id().into(),
            headings: Preset::Book.id().into(),
            ..Default::default()
        };
        assert_eq!(Area::Notes.choice(&settings), "builtin");
        assert_eq!(Area::Headings.choice(&settings), "builtin");
        let built = definitions(&settings);
        assert!(built.problems.is_empty(), "the serif choices aren't loaded: {:?}", built.problems);
        let per_area = FontSettings { per_area: true, ..settings };
        assert_eq!(Area::Notes.choice(&per_area), "serif");
    }

    #[test]
    fn a_static_font_file_finds_its_bold_beside_it() {
        if !Path::new(DEJAVU).is_file() {
            return;
        }
        let siblings = bold_siblings(Path::new(DEJAVU));
        let (loaded, beside) = load_found(Path::new(DEJAVU), &siblings).unwrap();
        assert!(loaded.bold.is_some() && beside.is_some(), "DejaVuSans-Bold.ttf is beside it");
        assert_eq!(loaded.regular.index, 0);
        assert!(loaded.regular.tweak.coords.as_ref().is_empty(), "a static font has no axes");
        assert!(bold_siblings(Path::new(DEJAVU)).iter().any(|p| p.ends_with("DejaVuSans-Bold.ttf")));

        let dir = temp("alone");
        let copy = dir.join("Lonely.ttf");
        std::fs::copy(DEJAVU, &copy).unwrap();
        let loaded = load_found(&copy, &bold_siblings(&copy)).unwrap().0;
        assert!(loaded.bold.is_none(), "no bold beside the copy, so bold text uses the regular face");
        let mut settings = FontSettings::default();
        add_file(&mut settings, &copy, check(&copy).unwrap(), Some(Area::Interface)).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.is_empty(), "{:?}", built.problems);
        egui_accepts(built.defs);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bold_names_follow_the_usual_patterns() {
        let dir = temp("names");
        for name in ["Inter-Regular.otf", "Inter-Bold.otf", "Lato.ttf", "Lato-Bold.ttf", "georgia.ttf", "georgiab.ttf", "P052-Roman.otf", "P052-Bold.otf"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let first = |name: &str| bold_siblings(&dir.join(name)).first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        assert_eq!(first("Inter-Regular.otf").as_deref(), Some("Inter-Bold.otf"));
        assert_eq!(first("Lato.ttf").as_deref(), Some("Lato-Bold.ttf"));
        assert_eq!(first("georgia.ttf").as_deref(), Some("georgiab.ttf"));
        assert_eq!(first("P052-Roman.otf").as_deref(), Some("P052-Bold.otf"));
        assert_eq!(first("Inter-Bold.otf"), None, "a bold file has no bold of its own");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn collections_give_their_regular_and_bold_faces() {
        if !Path::new(COLLECTION).is_file() {
            return;
        }
        let file = read(Path::new(COLLECTION)).unwrap();
        assert!(file.faces.len() > 1, "{:?}", file.faces);
        let mut settings = FontSettings::default();
        let path = Path::new(COLLECTION);
        add_file(&mut settings, path, check(path).unwrap(), Some(Area::Interface)).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.is_empty(), "{:?}", built.problems);
        egui_accepts(built.defs);
    }

    #[test]
    fn opentype_cff_fonts_load() {
        if !Path::new(INTER).is_file() {
            return;
        }
        let loaded = load_found(Path::new(INTER), &bold_siblings(Path::new(INTER))).unwrap().0;
        assert!(loaded.bold.is_some(), "Inter-Bold.otf is beside it");
    }

    #[test]
    fn a_file_is_read_once_while_it_is_unchanged() {
        let dir = temp("kept");
        let path = dir.join("Kept.ttf");
        std::fs::write(&path, builtin("Hack")).unwrap();
        let first = read(&path).unwrap();
        let again = read(&path).unwrap();
        let (Cow::Borrowed(a), Cow::Borrowed(b)) = (&first.bytes, &again.bytes) else { panic!("kept bytes are borrowed") };
        assert!(std::ptr::eq(*a, *b), "the second read uses the kept bytes");
        // A different file at the same path is read again.
        std::fs::write(&path, builtin("Ubuntu-Light")).unwrap();
        let changed = read(&path).unwrap();
        assert_eq!(changed.bytes.len(), builtin("Ubuntu-Light").len());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unusable_files_fall_back_with_a_reason() {
        let dir = temp("broken");
        let fake = dir.join("Fake.ttf");
        std::fs::write(&fake, b"not a font").unwrap();
        let huge = dir.join("Huge.ttf");
        std::fs::File::create(&huge).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
        let missing = dir.join("Missing.otf");
        for (path, reason) in [(&fake, NOT_A_FONT), (&huge, "larger than 32 MB"), (&missing, "isn't there anymore"), (&dir, "isn't a file")] {
            let text = path.to_string_lossy().into_owned();
            // As if the file had passed the check unchanged.
            let checked = stamp(path).map(|s| (text.clone(), s)).into_iter().collect();
            let settings = FontSettings { per_area: true, notes: file_choice(path).unwrap(), files: vec![text], checked, ..Default::default() };
            let built = definitions(&settings);
            assert_eq!(built.problems.len(), 1, "{path:?}: {:?}", built.problems);
            assert!(built.problems[0].contains(reason), "{}", built.problems[0]);
            assert!(built.problems[0].ends_with("so note text uses System."), "{}", built.problems[0]);
            egui_accepts(built.defs);
            let refused = check(path).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_named_like_a_font_is_refused_without_waiting() {
        let dir = temp("fifo");
        let fifo = dir.join("Pipe.ttf");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid C string path and mode.
        if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
            return;
        }
        assert_eq!(read(&fifo).err().as_deref(), Some("it isn't a file"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An absolute path on this platform.
    fn abs(name: &str) -> String {
        if cfg!(windows) {
            format!("C:\\fonts\\{name}")
        } else {
            format!("/fonts/{name}")
        }
    }

    #[test]
    fn hand_edited_settings_are_made_safe() {
        let (a, b, heading) = (abs("a.ttf"), abs("b.ttf"), abs("Heading.otf"));
        let mut f = FontSettings {
            per_area: true,
            interface: "comic".into(),
            notes: "file:relative/font.ttf".into(),
            headings: format!("file:{heading}"),
            code: "mono".into(),
            files: vec![a.clone(), a.clone(), "not/absolute.ttf".into(), b.clone()],
            checked: [(a.clone(), "1:1".to_owned()), (abs("gone.ttf"), "1:1".into()), (b.clone(), "9".repeat(1100))].into_iter().collect(),
        };
        sanitize(&mut f);
        assert_eq!(f.interface, "system");
        assert_eq!(f.notes, "system");
        assert_eq!(f.headings, format!("file:{heading}"));
        assert_eq!(f.code, "mono");
        assert_eq!(f.files, [a.clone(), b, heading]);
        assert_eq!(f.checked.keys().collect::<Vec<_>>(), [&a], "only listed files, with stamps of a sane length");

        let mut full = FontSettings { headings: format!("file:{}", abs("x.ttf")), files: (0..20).map(|i| abs(&format!("f{i}.ttf"))).collect(), ..Default::default() };
        sanitize(&mut full);
        assert_eq!(full.files.len(), MAX_FILES);
        assert_eq!(full.headings, "system", "no room for one more file");
    }

    #[test]
    fn files_are_added_and_removed() {
        let mut f = FontSettings::default();
        let stamp = || "1:1".to_owned();
        let serif = abs("Serif.ttf");
        add_file(&mut f, Path::new(&serif), stamp(), Some(Area::Notes)).unwrap();
        assert_eq!(f.notes, format!("file:{serif}"));
        add_file(&mut f, Path::new(&serif), "2:2".into(), Some(Area::Code)).unwrap();
        assert_eq!(f.files, std::slice::from_ref(&serif), "listed once");
        assert_eq!(f.checked[&serif], "2:2", "the latest check counts");
        assert!(add_file(&mut f, Path::new("relative.ttf"), stamp(), None).is_err());
        for i in 1..MAX_FILES {
            add_file(&mut f, Path::new(&abs(&format!("{i}.ttf"))), stamp(), None).unwrap();
        }
        assert!(add_file(&mut f, Path::new(&abs("one-more.ttf")), stamp(), None).is_err());
        remove_file(&mut f, &serif);
        assert_eq!(f.notes, "system");
        assert_eq!(f.code, "builtin");
        assert!(!f.files.contains(&serif));
        assert!(!f.checked.contains_key(&serif));
    }

    #[test]
    fn a_finished_check_respects_what_changed_meanwhile() {
        let dir = temp("meanwhile");
        let path = dir.join("Reading.ttf");
        std::fs::write(&path, builtin("Ubuntu-Light")).unwrap();
        let checked = || Checked { path: path.clone(), stamp: check(&path).unwrap() };
        let text = path.to_string_lossy().into_owned();

        // Added from the Note text menu, then Built-in chosen before the
        // check finished: the file is listed, the newer choice stays.
        let mut f = FontSettings { per_area: true, ..Default::default() };
        let add = Purpose::Add { area: Some(Area::Notes), was: f.notes.clone(), per_area: true };
        f.notes = "builtin".into();
        assert_eq!(apply_check(&mut f, add.clone(), checked()), Ok(true));
        assert_eq!(f.notes, "builtin");
        assert_eq!(f.files, std::slice::from_ref(&text));
        // Added for Interface in Each area, then All text chosen: given to
        // Interface it would reach every area, so it is only listed.
        let mut f = FontSettings { per_area: true, ..Default::default() };
        let add = Purpose::Add { area: Some(Area::Interface), was: f.interface.clone(), per_area: true };
        f.per_area = false;
        assert_eq!(apply_check(&mut f, add, checked()), Ok(true));
        assert_eq!(f.interface, FontSettings::default().interface);
        assert_eq!(f.files, std::slice::from_ref(&text));
        // Unchanged meanwhile, it is used.
        let mut f = FontSettings { per_area: true, ..Default::default() };
        let add = Purpose::Add { area: Some(Area::Notes), was: f.notes.clone(), per_area: true };
        apply_check(&mut f, add, checked()).unwrap();
        assert_eq!(f.notes, format!("file:{text}"));

        // Removed while it was checked again: it stays removed.
        let again = checked();
        remove_file(&mut f, &text);
        assert_eq!(apply_check(&mut f, Purpose::Check, again), Ok(false));
        assert!(f.files.is_empty() && f.checked.is_empty());

        // Changed after it passed but before the result arrived.
        let stale = checked();
        std::fs::write(&path, builtin("Hack")).unwrap();
        let mut f = FontSettings::default();
        let refused = apply_check(&mut f, Purpose::Add { area: Some(Area::Interface), was: "system".into(), per_area: false }, stale).unwrap_err();
        assert!(refused.contains("changed while it was being checked"), "{refused}");
        assert_eq!(f, FontSettings::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_falls_back_to_each_areas_own_default() {
        let missing = abs("Missing.ttf");
        let id = format!("file:{missing}");
        let settings = FontSettings { per_area: false, interface: id.clone(), code: id, files: vec![missing], ..Default::default() };
        let built = definitions(&settings);
        assert_eq!(built.problems.len(), 2, "{:?}", built.problems);
        assert!(built.problems[0].ends_with("so interface, note text and headings use System."), "{}", built.problems[0]);
        assert!(built.problems[1].ends_with("so code uses Built-in."), "{}", built.problems[1]);
        let mono = &built.defs.families[&FontFamily::Monospace];
        assert_eq!(mono[0], "Hack", "code isn't given the interface's fallback: {mono:?}");
        egui_accepts(built.defs);
    }

    #[test]
    fn files_dated_before_1970_can_be_checked() {
        let dir = temp("epoch");
        let path = dir.join("Old.ttf");
        std::fs::write(&path, builtin("Hack")).unwrap();
        let old = SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(86_400);
        if std::fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(old)).is_err() {
            return;
        }
        let stamp = check(&path).unwrap();
        assert!(stamp.contains(":-"), "{stamp}");
        let mut settings = FontSettings::default();
        add_file(&mut settings, &path, stamp, Some(Area::Interface)).unwrap();
        assert!(definitions(&settings).problems.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_font_is_loaded_only_from_the_files_its_check_drew() {
        let dir = temp("loaded-as");
        let path = dir.join("Pair-Regular.ttf");
        std::fs::write(&path, builtin("Hack")).unwrap();
        let first = dir.join("Pair-Bold.ttf");
        // Not `-Bold`, which is looked for as `-bold` too: a drive that
        // ignores letter case (most Macs, Windows) finds it by both names.
        let second = dir.join("Pair-Regular Bold.ttf");
        std::fs::write(&first, builtin("Hack")).unwrap();
        std::fs::write(&second, builtin("Ubuntu-Light")).unwrap();
        assert_eq!(bold_siblings(&path), [first.clone(), second.clone()]);

        // The check draws the first bold beside it, and says so.
        let record = check(&path).unwrap();
        assert_eq!(marked_bold(&record), Some(0), "{record}");
        assert_eq!(unmarked(&record), stamp(&path).unwrap());
        let drawn = load_file(&path, Some(&first)).unwrap();
        assert!(loaded_as(&drawn, &record));
        // Not the regular face alone, nor another bold, though it is beside it too.
        assert!(!loaded_as(&load_file(&path, None).unwrap(), &record), "without the bold it drew");
        assert!(!loaded_as(&load_file(&path, Some(&second)).unwrap(), &record), "a bold it didn't draw");
        let (regular, rest) = record.split_once(';').unwrap();
        assert!(!loaded_as(&drawn, &format!("1:1;{rest}")), "another regular file");
        assert!(!loaded_as(&drawn, &format!("{regular};*1:1;{}", rest.split_once(';').unwrap().1)), "another bold file");

        let mut settings = FontSettings::default();
        add_file(&mut settings, &path, record, Some(Area::Interface)).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.is_empty(), "{:?}", built.problems);
        assert!(built.defs.font_data.keys().any(|k| k.ends_with(":bold")), "with the bold beside it");
        assert!(is_checked(&settings, &path.to_string_lossy()));

        // When the first isn't a font, the check draws the second, and
        // only the second is used.
        std::fs::write(&first, b"not a font").unwrap();
        assert!(!is_checked(&settings, &path.to_string_lossy()));
        let record = check(&path).unwrap();
        assert_eq!(marked_bold(&record), Some(1), "{record}");
        add_file(&mut settings, &path, record, None).unwrap();
        assert!(definitions(&settings).problems.is_empty());

        // The bold it drew is gone: the file needs a new check, even though
        // another bold is still beside it.
        std::fs::remove_file(&second).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.len() == 1 && built.problems[0].contains(CHANGED), "{:?}", built.problems);
        egui_accepts(built.defs);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bold_found_by_two_spellings_is_used_like_any_other() {
        let dir = temp("spellings");
        let path = dir.join("Plain.ttf");
        let bold = dir.join("Plain-Bold.ttf");
        std::fs::write(&path, builtin("Hack")).unwrap();
        std::fs::write(&bold, builtin("Hack")).unwrap();
        // Also as `Plain-bold.ttf`, where the drive ignores letter case.
        let ignores_case = dir.join("PLAIN.TTF").is_file();
        assert_eq!(bold_siblings(&path).len(), if ignores_case { 2 } else { 1 });

        let record = check(&path).unwrap();
        assert_eq!(marked_bold(&record), Some(0), "{record}");
        let mut settings = FontSettings::default();
        add_file(&mut settings, &path, record, Some(Area::Interface)).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.is_empty(), "{:?}", built.problems);
        assert!(built.defs.font_data.keys().any(|k| k.ends_with(":bold")), "with the bold beside it");

        // Not a font by either name: the regular face stands in.
        std::fs::write(&bold, b"not a font").unwrap();
        assert!(!is_checked(&settings, &path.to_string_lossy()));
        let record = check(&path).unwrap();
        assert_eq!(marked_bold(&record), None, "{record}");
        add_file(&mut settings, &path, record, None).unwrap();
        assert!(definitions(&settings).problems.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_check_keeps_a_fingerprint_of_the_bytes_it_drew() {
        let dir = temp("bytes");
        let path = dir.join("Same.ttf");
        let hack = builtin("Hack");
        std::fs::write(&path, hack).unwrap();
        let record = check(&path).unwrap();
        assert_eq!(record, file_id(&stamp(&path).unwrap(), sha256(hack)));
        assert!(loaded_as(&load_file(&path, None).unwrap(), &record));

        // A file never read here, whose bytes aren't the ones the record
        // names, though its size and time are: not loaded.
        let other = dir.join("Other.ttf");
        std::fs::write(&other, hack).unwrap();
        let mut changed = hack.to_vec();
        let middle = changed.len() / 2;
        changed[middle] ^= 1;
        assert_ne!(sha256(hack), sha256(&changed));
        let text = other.to_string_lossy().into_owned();
        let forged = file_id(&stamp(&other).unwrap(), sha256(&changed));
        let mut settings = FontSettings { per_area: true, code: file_choice(&other).unwrap(), ..Default::default() };
        settings.files.push(text.clone());
        settings.checked.insert(text.clone(), forged);
        assert!(is_checked(&settings, &text), "the stamp alone matches");
        let built = definitions(&settings);
        assert!(built.problems.len() == 1 && built.problems[0].contains(CHANGED), "{:?}", built.problems);
        assert_eq!(built.failed_files, [text]);
        // It is there as it was, so looking again wouldn't help.
        assert!(built.away_files.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_away_during_a_build_is_noticed_when_it_is_back() {
        let dir = temp("away");
        let path = dir.join("Away-Regular.ttf");
        let bold = dir.join("Away-Bold.ttf");
        std::fs::write(&path, builtin("Hack")).unwrap();
        std::fs::write(&bold, builtin("Hack")).unwrap();
        let text = path.to_string_lossy().into_owned();
        let mut settings = FontSettings { per_area: true, ..Default::default() };
        add_file(&mut settings, &path, check(&path).unwrap(), Some(Area::Code)).unwrap();
        assert_eq!(marked_bold(&settings.checked[&text]), Some(0), "its bold is drawn from the file beside it");
        assert_eq!(usable_files(&settings, &[]), [true]);

        // The file, or the bold beside it, away while fonts are built, as on
        // a drive that was unplugged, and back before what was used is noted.
        let hidden = dir.join("hidden");
        for away in [&path, &bold] {
            std::fs::rename(away, &hidden).unwrap();
            let built = definitions(&settings);
            assert_eq!(built.away_files, std::slice::from_ref(&text), "{away:?}");
            std::fs::rename(&hidden, away).unwrap();
            let applied = usable_files(&settings, &built.away_files);
            assert_eq!(applied, [false]);
            // The next look differs from what was applied, so fonts are
            // built again.
            assert_ne!(usable_files(&settings, &[]), applied);
            let built = definitions(&settings);
            assert!(built.problems.is_empty() && built.away_files.is_empty(), "{:?}", built.problems);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_check_reads_the_file_again() {
        // Bytes kept from an earlier read, and another file put in its
        // place with the same size and time: the check draws and names the
        // file there now, and that is what is loaded.
        let dir = temp("fresh");
        let path = dir.join("Fresh.ttf");
        let hack = builtin("Hack");
        std::fs::write(&path, hack).unwrap();
        let first = check(&path).unwrap();
        assert!(first.ends_with(&file_id("", sha256(hack))));
        let when = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut other = hack.to_vec();
        // `head`'s checksum adjustment, which nothing reads.
        let head = table(&other, b"head");
        other[head + 8] ^= 1;
        std::fs::write(&path, &other).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(when).unwrap();
        assert_eq!(stamp(&path).unwrap(), unmarked(&first), "same size and time");

        let second = check(&path).unwrap();
        assert_eq!(second, file_id(&unmarked(&first), sha256(&other)));
        let mut settings = FontSettings { per_area: true, ..Default::default() };
        add_file(&mut settings, &path, second, Some(Area::Code)).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.is_empty(), "{:?}", built.problems);
        // Checked again unchanged, the bytes kept are used again.
        let before = kept().iter().filter(|k| k.path == path).count();
        check(&path).unwrap();
        assert_eq!(kept().iter().filter(|k| k.path == path).count(), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sha256_matches_the_standard() {
        // FIPS 180-4 examples, and lengths around the block's padding.
        let hex = |bytes: &[u8]| file_id("", sha256(bytes))[1..].to_owned();
        assert_eq!(hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(hex(&[b'a'; 1_000_000]), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        assert_eq!(hex(&[0; 55]), "02779466cdec163811d078815c633f21901413081449002f24aa3e80f0b88ef7");
        assert_eq!(hex(&[0; 64]), "f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b");
    }

    #[test]
    fn a_file_is_used_only_as_it_was_when_it_passed_the_check() {
        let dir = temp("stamps");
        let path = dir.join("Mine-Regular.ttf");
        std::fs::write(&path, builtin("Hack")).unwrap();
        let mut settings = FontSettings::default();
        add_file(&mut settings, &path, check(&path).unwrap(), Some(Area::Code)).unwrap();
        assert!(definitions(&settings).problems.is_empty());
        assert!(is_checked(&settings, &path.to_string_lossy()));

        // A bold beside it would be drawn too, so it needs a new check.
        std::fs::write(dir.join("Mine-Bold.ttf"), builtin("Hack")).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.len() == 1 && built.problems[0].contains(CHANGED), "{:?}", built.problems);
        assert!(built.problems[0].ends_with("so code uses Built-in."), "{}", built.problems[0]);
        assert!(!is_checked(&settings, &path.to_string_lossy()));
        add_file(&mut settings, &path, check(&path).unwrap(), None).unwrap();
        assert!(definitions(&settings).problems.is_empty());

        // Replaced by something else under the same name.
        std::fs::write(&path, builtin("Ubuntu-Light")).unwrap();
        let built = definitions(&settings);
        assert!(built.problems.len() == 1 && built.problems[0].contains(CHANGED), "{:?}", built.problems);
        egui_accepts(built.defs);

        // Listed by hand, never checked.
        settings.checked.clear();
        let built = definitions(&settings);
        assert!(built.problems.len() == 1 && built.problems[0].contains(UNCHECKED), "{:?}", built.problems);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The offset of table `tag` in a single-face font.
    fn table(font: &[u8], tag: &[u8; 4]) -> usize {
        let count = usize::from(be16(font, 4).unwrap());
        (0..count).map(|i| 12 + 16 * i).find(|at| &font[*at..at + 4] == tag).map(|at| be32(font, at + 8).unwrap() as usize).unwrap()
    }

    #[test]
    fn fonts_that_draw_far_larger_than_letters_are_refused() {
        // Hack drawn at 128 times its size: its tables are all in order, but
        // in the window a heading's letters would overflow egui's atlas.
        let mut huge = builtin("Hack").to_vec();
        let head = table(&huge, b"head");
        huge[head + 18..head + 20].copy_from_slice(&16u16.to_be_bytes());
        assert!(faces(&huge).is_ok(), "the table check alone lets it through");
        let dir = temp("huge");
        let path = dir.join("Huge.ttf");
        std::fs::write(&path, &huge).unwrap();
        let refused = check(&path).unwrap_err();
        assert!(refused.contains("far larger than letters"), "{refused}");
        assert_eq!(check_command(&path, None), 3);
        std::fs::write(&path, builtin("Hack")).unwrap();
        assert_eq!(check_command(&path, None), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn weights_pick_the_closest_upright_face() {
        let faces = [
            Face { index: 0, weight: 400, width: 5, italic: true },
            Face { index: 1, weight: 300, width: 5, italic: false },
            Face { index: 2, weight: 700, width: 3, italic: false },
            Face { index: 3, weight: 800, width: 5, italic: false },
        ];
        assert_eq!(pick(faces.iter(), 400).map(|f| f.index), Some(1));
        assert_eq!(pick(faces.iter(), 700).map(|f| f.index), Some(3), "normal width before the exact weight");
    }
}
