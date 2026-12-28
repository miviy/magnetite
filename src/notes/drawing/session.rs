//! A drawing being made or edited: opening the file, saving the picture and
//! handing it to the note, and the copy of an unfinished drawing kept on
//! disk so that closing the window or a crash never loses it.
//!
//! Files are read, drawn and written on a helper thread. An edited drawing
//! replaces its own file; a new one, or one whose file changed or went
//! meanwhile, is added beside the note the way any picture is.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};

use super::board::Board;
use super::raster::{picture, scale_for, Layer, Letters};
use super::ui::Canvas;
use super::{file, Drawing, Paper, Pattern, Rgba};
use crate::model::{DrawingSettings, DRAWING_CANVASES, DRAWING_SHARPNESS};
use crate::notes::format::Format;
use crate::notes::images::{attach, import::Purpose, links, network, view};
use crate::notes::markdown;
use crate::state::{AppState, Section};
use crate::storage::recovery;

/// Where the finished drawing goes.
#[derive(Clone, Debug)]
pub enum Target {
    /// Into the note, at the editor's mark or the place `near`.
    New { mark: Option<u64>, near: usize },
    /// Over the file it was read from.
    Edit { file: PathBuf, picture: view::Relink, before: u64, shown: f32 },
}

struct Loaded {
    drawing: Drawing,
    layer: Layer,
    letters: Letters,
    before: u64,
    shown: f32,
    changed: bool,
}

/// What came of saving.
enum Saved {
    /// The file was replaced. What to know about that.
    Written(Vec<String>),
    /// A picture to add to the note.
    Picture(Vec<u8>),
}

type Answer<T> = Receiver<T>;

enum Stage {
    Opening { answer: Answer<Result<Box<Loaded>, String>>, stop: Arc<AtomicBool> },
    Drawing,
    Saving { answer: Answer<(Layer, Result<Saved, String>)>, shown: f32 },
    /// The picture is being copied beside the note.
    Adding { was: f32, shown: f32 },
    /// The editor is putting the picture's link in the note.
    Linking(attach::Added),
}

pub struct Session {
    pub target: Target,
    stage: Stage,
    pub canvas: Option<Canvas>,
    /// Why it wasn't saved, and other things to know.
    pub notice: Option<String>,
    /// Asked whether to throw the changes away.
    pub asking: bool,
    /// The board's changes when it was opened and when the copy on disk was
    /// last written.
    opened_at: (u64, u64),
    kept_at: (u64, u64),
    kept: Option<Instant>,
    done: bool,
    /// It is in the note, not thrown away.
    inserted: bool,
}

/// What the copy on disk says before the drawing itself.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Kept {
    note: String,
    /// The picture's link as the note writes it; empty for a new drawing.
    dest: String,
    near: usize,
    before: String,
    shown: f32,
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    attach::open_image(path)?.take(attach::MAX_IMAGE_BYTES).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Run `work` on a thread of its own and wake the window with its answer.
fn work<T: Send + 'static>(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Option<Answer<T>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    let run = move || {
        let _ = tx.send(work());
        ctx.request_repaint();
    };
    std::thread::Builder::new().name("magnetite-drawing".into()).spawn(run).ok().map(|_| rx)
}

fn load(path: &Path, root: &Path, sharpness: f32, max_side: usize, mut letters: Letters, stop: &AtomicBool) -> Result<Box<Loaded>, String> {
    if network::elsewhere(path, root) {
        return Err(network::REFUSED.into());
    }
    let bytes = read_file(path).map_err(|e| format!("The drawing can't be read: {e}"))?;
    let read = file::read(&bytes).map_err(|e| e.to_string())?.ok_or("This picture isn't a drawing that can be edited.")?;
    let mut drawing = read.drawing;
    letters.measure_all(&mut drawing);
    let mut layer = Layer::new(drawing.size, scale_for(drawing.size, sharpness, max_side));
    layer.draw_all(&drawing, &mut letters, Some(stop));
    Ok(Box::new(Loaded { drawing, layer, letters, before: recovery::fingerprint(&bytes), shown: read.shown, changed: read.changed }))
}

/// The picture of `drawing` as a file. Returns it and how wide it shows.
pub fn encode(drawing: &Drawing, layer: &Layer, trim: bool) -> io::Result<Vec<u8>> {
    let part = drawing.shown(trim);
    let mut png = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        &mut png,
        image::codecs::png::CompressionType::Default,
        image::codecs::png::FilterType::Adaptive,
    );
    picture(drawing, layer, part).write_with_encoder(encoder).map_err(io::Error::other)?;
    file::embed(&png, drawing, part.width())
}

/// Put `bytes` in place of the drawing at `path`, if it still is the one
/// that was opened.
fn write_over(path: &Path, bytes: &[u8], before: u64) -> io::Result<bool> {
    // A link stays a link: the file it leads to is written.
    let Ok(path) = path.canonicalize() else { return Ok(false) };
    if !read_file(&path).is_ok_and(|now| recovery::fingerprint(&now) == before) {
        return Ok(false);
    }
    recovery::replace(&path, bytes, before)?;
    Ok(true)
}

/// Text drawn with the fonts in use now.
fn letters(ctx: &egui::Context) -> Letters {
    Letters::new(ctx.fonts(|f| f.definitions().clone()))
}

pub fn sharpness(s: &DrawingSettings) -> f32 {
    f32::from(s.sharpness.clamp(*DRAWING_SHARPNESS.start(), *DRAWING_SHARPNESS.end()))
}

fn blank(s: &DrawingSettings) -> Drawing {
    let size = DRAWING_CANVASES.iter().find(|c| c.0 == s.canvas).unwrap_or(&DRAWING_CANVASES[1]).2;
    Drawing::new(size.into(), Paper { color: Rgba::parse(&s.paper).unwrap_or(Rgba::WHITE), pattern: Pattern::from_id(&s.pattern) })
}

impl Session {
    fn drawing(ctx: &egui::Context, target: Target, drawing: Drawing, s: &DrawingSettings) -> Self {
        let mut letters = letters(ctx);
        let mut drawing = drawing;
        letters.measure_all(&mut drawing);
        let max_side = ctx.input(|i| i.max_texture_side);
        let mut layer = Layer::new(drawing.size, scale_for(drawing.size, sharpness(s), max_side));
        layer.draw_all(&drawing, &mut letters, None);
        let canvas = Canvas::new(Board::new(drawing), layer, letters);
        Self { target, stage: Stage::Drawing, canvas: Some(canvas), notice: None, asking: false, opened_at: (0, 0), kept_at: (0, 0), kept: None, done: false, inserted: false }
    }

    pub fn saving(&self) -> bool {
        matches!(self.stage, Stage::Saving { .. } | Stage::Adding { .. } | Stage::Linking(_))
    }

    fn mark(&self) -> Option<u64> {
        match &self.target {
            Target::New { mark, .. } => *mark,
            Target::Edit { picture, .. } => picture.mark,
        }
    }

    /// There is something Cancel would lose.
    pub fn changed(&self) -> bool {
        self.canvas.as_ref().is_some_and(|c| c.revision() != self.opened_at)
    }

    /// Close it and forget what isn't saved.
    pub fn discard(&mut self) {
        if let Stage::Opening { stop, .. } = &self.stage {
            stop.store(true, Ordering::Relaxed);
        }
        self.done = true;
    }

    /// Make the picture and put it in the note.
    pub fn save(&mut self, ctx: &egui::Context, s: &DrawingSettings) {
        if !matches!(self.stage, Stage::Drawing) {
            return;
        }
        self.notice = None;
        let Some(canvas) = self.canvas.as_mut() else { return };
        canvas.settle(ctx, s);
        let drawing = canvas.board.drawing().clone();
        let shown = drawing.shown(s.trim).width();
        let Some(layer) = canvas.layer.take() else { return };
        let (trim, target) = (s.trim, self.target.clone());
        let answer = work(ctx, move || {
            let result = encode(&drawing, &layer, trim).and_then(|bytes| match &target {
                Target::Edit { file, before, .. } if write_over(file, &bytes, *before)? => Ok(Saved::Written(crate::storage::take_warnings())),
                _ => Ok(Saved::Picture(bytes)),
            });
            (layer, result.map_err(|e| format!("The drawing wasn't saved: {e}")))
        });
        match answer {
            Some(answer) => self.stage = Stage::Saving { answer, shown },
            None => {
                self.notice = Some("The drawing wasn't saved: Magnetite couldn't start saving it.".into());
            }
        }
    }
}

/// Start a new drawing for the open note, at its caret.
pub fn new(ctx: &egui::Context, st: &mut AppState) {
    if st.notes_ui.drawing.is_some() || !st.settings.drawing.on {
        return;
    }
    let Some(note) = st.open_note.as_ref() else {
        return st.toast("Open a note to draw in it");
    };
    if note.format().editing(st.settings.markdown_in_text) != Format::Markdown {
        return st.toast("Drawings can go only in Markdown notes");
    }
    let near = markdown::commands::byte_at(&note.text, st.editor.selection().end);
    let mark = Some(st.editor.mark_caret(&note.text, 1));
    let session = Session::drawing(ctx, Target::New { mark, near }, blank(&st.settings.drawing), &st.settings.drawing);
    st.notes_ui.drawing = Some(Box::new(session));
}

/// Edit the drawing in `file`, which the open note shows as `picture`.
pub fn edit(ctx: &egui::Context, st: &mut AppState, picture: view::Relink, file: PathBuf) {
    if st.notes_ui.drawing.is_some() || !st.settings.drawing.on {
        return st.editor.release_mark(picture.mark);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (letters, stopped) = (letters(ctx), Arc::clone(&stop));
    let (path, root, sharp) = (file.clone(), st.notes.root.clone(), sharpness(&st.settings.drawing));
    let max_side = ctx.input(|i| i.max_texture_side);
    let Some(answer) = work(ctx, move || load(&path, &root, sharp, max_side, letters, &stopped)) else {
        st.editor.release_mark(picture.mark);
        return st.toast_err("Magnetite couldn't start opening the drawing");
    };
    st.notes_ui.drawing = Some(Box::new(Session {
        target: Target::Edit { file, picture, before: 0, shown: 0.0 },
        stage: Stage::Opening { answer, stop },
        canvas: None,
        notice: None,
        asking: false,
        opened_at: (0, 0),
        kept_at: (0, 0),
        kept: None,
        done: false,
        inserted: false,
    }));
}

fn poll<T>(answer: &Answer<T>) -> Option<Result<T, ()>> {
    match answer.try_recv() {
        Ok(v) => Some(Ok(v)),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(())),
    }
}

/// Take what the helper thread did, and close what is finished.
pub fn tick(ctx: &egui::Context, st: &mut AppState) {
    if st.notes_ui.drawing_finished && st.notes_ui.drawing.is_none() && st.open_note.iter().chain(st.note_beside()).all(|n| !n.is_dirty()) {
        st.notes_ui.drawing_finished = false;
        forget(st);
    }
    if !st.notes_ui.drawing_resumed && st.settings.drawing.on && st.settings.notes_section && st.welcome.is_none() && st.folder_dialog.is_none() {
        st.notes_ui.drawing_resumed = true;
        resume(ctx, st);
    }
    let Some(mut session) = st.notes_ui.drawing.take() else { return };
    let waited = !matches!(session.stage, Stage::Drawing);
    match &session.stage {
        Stage::Opening { answer, .. } => match poll(answer) {
            None => {}
            Some(Ok(Ok(loaded))) => {
                let Loaded { drawing, layer, letters, before, shown, changed } = *loaded;
                if let Target::Edit { before: b, shown: s, .. } = &mut session.target {
                    (*b, *s) = (before, shown);
                }
                if changed {
                    session.notice = Some("Another app changed this picture since it was drawn. Saving puts this drawing in its place.".into());
                }
                session.canvas = Some(Canvas::new(Board::new(drawing), layer, letters));
                session.stage = Stage::Drawing;
            }
            Some(failed) => {
                let why = failed.ok().and_then(Result::err).unwrap_or_else(|| "The drawing can't be opened.".into());
                st.toast_err(why);
                return st.editor.release_mark(session.mark());
            }
        },
        Stage::Saving { answer, .. } => {
            if let Some(answer) = poll(answer) {
                saved(ctx, st, &mut session, answer.ok());
            }
        }
        Stage::Linking(_) => linked(st, &mut session),
        Stage::Drawing | Stage::Adding { .. } => {}
    }
    if session.done {
        st.editor.release_mark(session.mark());
        // Its note is written first: until then the copy is the only way back.
        st.notes_ui.drawing_finished = session.inserted && !st.flush_note();
        if !st.notes_ui.drawing_finished {
            forget(st);
        }
        ctx.request_repaint();
        return;
    }
    if waited && matches!(session.stage, Stage::Drawing) {
        ctx.request_repaint();
    }
    st.notes_ui.drawing = Some(session);
}

/// The helper thread finished saving (`None`: it ended without an answer).
fn saved(ctx: &egui::Context, st: &mut AppState, session: &mut Session, answer: Option<(Layer, Result<Saved, String>)>) {
    let Stage::Saving { shown, .. } = session.stage else { return };
    session.stage = Stage::Drawing;
    let Some(canvas) = session.canvas.as_mut() else { return };
    let Some((layer, result)) = answer else {
        // The canvas is drawn again when it next shows.
        session.notice = Some("The drawing wasn't saved. Try again.".into());
        return;
    };
    canvas.layer = Some(layer);
    match result {
        Err(why) => session.notice = Some(why),
        Ok(Saved::Written(warnings)) => {
            warnings.into_iter().for_each(crate::storage::warn);
            if let Target::Edit { file, picture, shown: was, .. } = &session.target {
                st.editor.refresh_image(file);
                refit(st, picture, *was, shown);
            }
            (session.done, session.inserted) = (true, true);
        }
        Ok(Saved::Picture(png)) => {
            let Some(note) = st.open_note.as_ref() else {
                session.notice = Some("The drawing isn't in a note yet: its note was closed.".into());
                return;
            };
            let (rel, text) = (note.rel.clone(), note.text.as_str());
            // The picture's link may have gone or changed meanwhile: then the
            // drawing goes in as a new picture where that was.
            if let Target::Edit { picture, .. } = &mut session.target {
                match st.editor.picture_at(text, picture) {
                    Some(span) if picture.mark.is_none_or(|m| !st.editor.has_mark(m)) => picture.mark = Some(st.editor.mark_picture(text, span)),
                    Some(_) => {}
                    None => {
                        let near = picture.near;
                        st.editor.release_mark(picture.mark);
                        session.target = Target::New { mark: None, near };
                    }
                }
            }
            let (purpose, was) = match &mut session.target {
                Target::New { mark, near } => {
                    if mark.is_none_or(|m| !st.editor.has_mark(m)) {
                        *mark = Some(st.editor.mark_at(text, (*near).min(text.len())));
                    }
                    (Purpose::Insert(*mark), 0.0)
                }
                Target::Edit { picture, shown, .. } => (Purpose::Relink(picture.clone()), *shown),
            };
            // The import uses up the mark: one more use is this session's.
            st.editor.hold_mark(session.mark());
            session.stage = Stage::Adding { was, shown };
            crate::notes::ui::add_drawing(ctx, st, rel, png, shown, purpose);
        }
    }
}

/// The picture was copied and the editor will link it, or it wasn't.
pub fn added(st: &mut AppState, added: Option<attach::Added>) {
    let Some(session) = st.notes_ui.drawing.as_mut() else { return };
    let Stage::Adding { was, shown } = session.stage else { return };
    let Some(added) = added else {
        session.stage = Stage::Drawing;
        session.notice = Some("The drawing isn't in the note yet.".into());
        return;
    };
    session.stage = Stage::Linking(added);
    if let Target::Edit { picture, .. } = &session.target {
        let picture = picture.clone();
        // Made in the same frame as the link's.
        refit(st, &picture, was, shown);
    }
}

/// Finish once the note links the picture. Nothing is taken for done before.
fn linked(st: &mut AppState, session: &mut Session) {
    let Stage::Linking(added) = &session.stage else { return };
    if st.open_note.is_some() && crate::notes::editor::has_pending_images(&st.editor) {
        return;
    }
    let there = st.open_note.as_ref().is_some_and(|n| markdown::images(&n.text).iter().any(|r| n.text[r.dest.clone()] == added.dest));
    if there {
        if let Target::Edit { .. } = session.target {
            st.toast("The drawing's file had changed or moved, so it was saved as a new picture");
        }
        (session.done, session.inserted) = (true, true);
    } else {
        crate::notes::ui::drop_import(st, added);
        session.notice = Some("The drawing isn't in the note: its place there changed. Try again.".into());
        session.stage = Stage::Drawing;
    }
}

/// A drawing that got wider or narrower keeps its scale in the note.
fn refit(st: &mut AppState, picture: &view::Relink, was: f32, shown: f32) {
    let Some(note) = st.open_note.as_ref() else { return };
    let Some(span) = st.editor.picture_at(&note.text, picture) else { return };
    let refs = markdown::images(&note.text);
    let Some(r) = refs.iter().find(|r| r.dest.start <= span.start && span.end <= r.dest.end) else { return };
    let alt = &note.text[r.alt.clone()];
    let cell = links::in_cell(&note.text, r.alt.start);
    let now = links::read_alt(alt, cell).1;
    let Some(width) = now.width.filter(|_| was >= 1.0) else { return };
    let text = links::write_alt(alt, links::Shown { width: Some((width * shown / was).round().clamp(16.0, 4000.0)), ..now }, cell);
    if text != alt {
        let change = view::Change { range: r.alt.clone(), expect: alt.to_owned(), text };
        st.editor.change_picture(change);
    }
}

// ----------------------------------------------------------------------
// The unfinished drawing on disk
// ----------------------------------------------------------------------

/// Write the unfinished drawing if it changed. Returns whether it is safe.
pub fn keep(st: &mut AppState) -> bool {
    let Some(session) = st.notes_ui.drawing.as_ref() else { return true };
    let Some(canvas) = session.canvas.as_ref().filter(|_| !session.done) else { return true };
    let changes = canvas.revision();
    if changes == session.kept_at {
        return true;
    }
    if st.notes_ui.drawing_locked && aside(&st.storage.drawing_path()).is_none() {
        if let Some(session) = st.notes_ui.drawing.as_mut() {
            session.kept = Some(Instant::now());
        }
        st.toast_err("No copy of this drawing is kept: an older one that can't be read is in its place, in the Settings folder.");
        return false;
    }
    st.notes_ui.drawing_locked = false;
    let note = st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default();
    let head = match &session.target {
        Target::New { near, .. } => Kept { note, near: *near, ..Default::default() },
        Target::Edit { picture, before, shown, .. } => {
            Kept { note, dest: picture.dest.clone(), near: picture.near, before: format!("{before:016x}"), shown: *shown }
        }
    };
    let written = serde_json::to_vec(&head).and_then(|mut out| {
        out.push(b'\n');
        out.extend(file::to_json(&canvas.snapshot(), 0.0, 0)?);
        Ok(out)
    });
    let written = written.map_err(io::Error::from).and_then(|out| crate::storage::atomic_write(&st.storage.drawing_path(), &out));
    if let Some(session) = st.notes_ui.drawing.as_mut() {
        session.kept = Some(Instant::now());
        if written.is_ok() {
            st.notes_ui.drawing_finished = false;
            session.kept_at = changes;
        }
    }
    if let Err(e) = &written {
        st.toast_err(format!("Could not keep a copy of your unfinished drawing: {e}"));
    }
    written.is_ok()
}

/// Keep the unfinished drawing every so often. Returns when to look again.
pub fn keep_sometimes(st: &mut AppState) -> Option<Duration> {
    let session = st.notes_ui.drawing.as_mut()?;
    let changes = session.canvas.as_ref()?.revision();
    if changes == session.kept_at || session.done {
        return None;
    }
    let every = Duration::from_secs_f32(st.settings.autosave_secs).max(Duration::from_secs(2));
    let left = every.saturating_sub(session.kept.get_or_insert_with(Instant::now).elapsed());
    if left.is_zero() {
        keep(st);
        return Some(every);
    }
    Some(left)
}

fn forget(st: &mut AppState) {
    if st.notes_ui.drawing_locked {
        return;
    }
    match fs::remove_file(st.storage.drawing_path()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => st.toast_err(format!("Could not remove the copy of the finished drawing: {e}")),
        _ => {}
    }
}

/// Give the unreadable copy at `path` another name. `None`: it stays there.
fn aside(path: &Path) -> Option<PathBuf> {
    let free = (1..1000).map(|n| path.with_extension(format!("unopened-{n}.json"))).find(|p| !p.exists())?;
    match crate::storage::rename_no_replace(path, &free) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => None,
        _ => Some(free),
    }
}

/// Keep an unfinished drawing that can't be opened under another name, so
/// it neither comes back at each start nor is lost to the next one.
fn set_aside(st: &mut AppState, path: &Path) {
    let kept = aside(path);
    st.notes_ui.drawing_locked = kept.is_none();
    let kept = kept.as_deref().unwrap_or(path);
    st.toast_err(format!("An unfinished drawing couldn't be opened. It is kept as {}.", kept.display()));
}

/// Open the drawing that wasn't finished when Magnetite last ended.
pub fn resume(ctx: &egui::Context, st: &mut AppState) {
    let path = st.storage.drawing_path();
    if st.notes_ui.drawing.is_some() || !path.is_file() {
        return;
    }
    let read = || -> io::Result<(Kept, Drawing)> {
        let bytes = read_file(&path)?;
        let end = bytes.iter().position(|b| *b == b'\n').unwrap_or(0);
        Ok((serde_json::from_slice(&bytes[..end])?, file::from_json(&bytes[end..])?.0))
    };
    let Ok((kept, drawing)) = read() else { return set_aside(st, &path) };
    // Its note, or a new one if that is gone.
    let there = st.notes.entries.iter().any(|e| !e.is_dir && e.rel == kept.note);
    let rel = if there { Ok(kept.note.clone()) } else { st.notes.create_note("", "Unfinished drawing", Format::Markdown, "") };
    let opened = match rel {
        Ok(rel) => {
            if !there {
                st.notes.scan();
            }
            if st.only_beside(&rel) {
                st.activate();
            }
            st.open_note(&rel)
        }
        Err(_) => false,
    };
    let Some(note) = st.open_note.as_ref().filter(|_| opened) else { return set_aside(st, &path) };
    let resolved = links::parse_destination(&kept.dest).and_then(|d| attach::resolve_file(&st.notes.root, &note.rel, &d.target));
    let resolved = resolved.filter(|file| there && !kept.dest.is_empty() && !network::elsewhere(file, &st.notes.root));
    let target = match resolved {
        Some(file) => Target::Edit {
            file,
            picture: view::Relink { dest: kept.dest, near: kept.near, mark: None },
            before: u64::from_str_radix(&kept.before, 16).unwrap_or(0),
            shown: kept.shown,
        },
        None => Target::New { mark: None, near: kept.near },
    };
    st.section = Section::Notes;
    let mut session = Session::drawing(ctx, target, drawing, &st.settings.drawing);
    // Not saved yet, whatever happens to it now.
    session.opened_at = (u64::MAX, 0);
    session.notice = Some("Your unfinished drawing is back.".into());
    st.notes_ui.drawing = Some(Box::new(session));
}
