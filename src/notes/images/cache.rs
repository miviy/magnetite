//! Decoded images for the notes on screen.
//!
//! The UI thread never reads an image file. A worker thread reads headers
//! (size and orientation), decodes pictures straight to the size they are
//! shown at, and uploads them as textures; it starts when there is work and
//! exits after a quiet spell. The cache keeps only what was drawn recently,
//! within a fixed memory budget, and notices when a file changes or appears.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, TextureHandle, TextureOptions};
use image::metadata::Orientation;

use super::attach::{self, MAX_IMAGE_BYTES};
use super::network;
use crate::notes::drawing::file::is_drawing;

/// Texture memory kept for images, in bytes (RGBA).
const TEXTURE_BUDGET: usize = 64 * 1024 * 1024;
/// A texture not drawn for this long is released.
const TEXTURE_IDLE: Duration = Duration::from_secs(20);
/// What is known about a file not drawn for this long is forgotten.
const ENTRY_IDLE: Duration = Duration::from_secs(10 * 60);
/// How often a file on screen is checked for changes (or for appearing).
const RECHECK: Duration = Duration::from_secs(3);
/// The worker exits after this long without work.
const WORKER_IDLE: Duration = Duration::from_secs(20);
/// Most jobs waiting for the worker at once; more wait for a later frame.
const MAX_IN_FLIGHT: usize = 4;
/// Largest picture side Magnetite decodes, in pixels.
const MAX_SIDE: u32 = 20_000;
/// Memory a decoder may use for one picture.
const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// What is known about an image file.
#[derive(Clone, Debug, PartialEq)]
pub enum Probe {
    /// Not looked at yet.
    Pending,
    /// A picture of this many pixels, as shown (after EXIF rotation).
    Size([u32; 2]),
    /// No file there.
    Missing,
    /// An image format Magnetite can't draw (SVG, HEIC, …).
    Unsupported,
    /// Can't be shown, and why.
    Broken(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

struct Entry {
    probe: Probe,
    stamp: Option<Stamp>,
    /// It holds a drawing that can be edited.
    drawing: bool,
    /// When the file was last looked at (or a look was asked for).
    checked: Option<Instant>,
    probing: bool,
    texture: Option<TextureHandle>,
    /// The size the texture was decoded to fit, in pixels.
    fit: [u32; 2],
    decoding: bool,
    decode_failed: Option<String>,
    /// When the image was last laid out or drawn.
    used: Instant,
    /// When its texture was last drawn.
    drawn: Instant,
}

impl Entry {
    fn new(now: Instant) -> Self {
        Self { probe: Probe::Pending, stamp: None, drawing: false, checked: None, probing: false, texture: None, fit: [0, 0], decoding: false, decode_failed: None, used: now, drawn: now }
    }

    fn texture_bytes(&self) -> usize {
        self.texture.as_ref().map_or(0, |t| t.size()[0] * t.size()[1] * 4)
    }
}

enum Job {
    /// Read the header, unless the file is still `known`. The notes are at
    /// `root` (see `network`).
    Probe { path: PathBuf, root: PathBuf, known: Option<Stamp> },
    /// Decode the picture to fit inside `fit` pixels.
    Decode { path: PathBuf, fit: [u32; 2] },
}

impl Job {
    fn path(&self) -> &Path {
        match self {
            Job::Probe { path, .. } | Job::Decode { path, .. } => path,
        }
    }
}

enum Done {
    Probed { path: PathBuf, stamp: Option<Stamp>, probe: Probe, drawing: bool },
    /// The file is as it was: nothing to redo.
    Unchanged { path: PathBuf },
    Decoded { path: PathBuf, fit: [u32; 2], texture: Result<TextureHandle, String> },
}

struct Worker {
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

/// Files with the same name as a missing image, found by a search.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub searching: bool,
    pub candidates: Vec<PathBuf>,
}

/// Decoded images and what is known about image files.
#[derive(Default)]
pub struct ImageCache {
    entries: HashMap<PathBuf, Entry>,
    /// Last texture request. A hidden editor needs one wakeup to release
    /// the textures, even if the user never opens another note.
    last_draw: Option<Instant>,
    worker: Option<Worker>,
    in_flight: usize,
    /// Set when a job waited because the worker was full: the worker then
    /// wakes the UI with its next answer, even one that changes nothing.
    starved: Arc<AtomicBool>,
    /// Bumped whenever a picture's size becomes known or changes, or a card
    /// takes its place, so laid out text that reserves room for images
    /// knows to update.
    generation: u64,
    /// Missing files and where files of the same name were found.
    found: HashMap<PathBuf, Found>,
    search: Option<Receiver<HashMap<String, Vec<PathBuf>>>>,
    /// Names searched for by the running search.
    searching: HashSet<String>,
    /// Where to search next, for paths asked for while a search ran.
    next_search: Option<(egui::Context, PathBuf)>,
    /// Finished work waits for the next frame (see `hold_frame`).
    still: bool,
    /// The picture held with the mouse, in whichever view shows the note.
    pub held: Option<super::view::Held>,
}

impl ImageCache {
    /// Whether no file is being looked at, decoded or searched for, so that
    /// pictures keep their size until something changes.
    #[cfg(test)]
    pub fn idle(&self) -> bool {
        self.search.is_none() && self.next_search.is_none() && self.entries.values().all(|e| !e.probing && !e.decoding)
    }

    /// Changes whenever the room a picture needs may have changed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Take a picture with the mouse, or let go of it.
    pub fn hold(&mut self, held: Option<super::view::Held>) {
        if self.held != held {
            self.held = held;
            self.generation += 1;
        }
    }

    pub fn trim_hidden(&mut self, ctx: &egui::Context) {
        let Some(last) = self.last_draw else { return };
        if let Some(delay) = TEXTURE_IDLE.checked_sub(last.elapsed()) {
            ctx.request_repaint_after(delay);
        } else {
            self.begin_frame();
            // The worker can still have a decode in flight. It requests a
            // repaint when ready, so drain that answer before going idle.
            if self.in_flight == 0 {
                self.last_draw = None;
            }
        }
    }

    /// Take finished work and release what hasn't been drawn lately. Call
    /// once per frame before drawing images.
    pub fn begin_frame(&mut self) {
        let now = Instant::now();
        self.still = false;
        self.receive();
        self.receive_search();
        self.entries.retain(|_, e| e.decoding || e.probing || now.duration_since(e.used) < ENTRY_IDLE);
        for e in self.entries.values_mut() {
            if e.texture.is_some() && now.duration_since(e.drawn) > TEXTURE_IDLE {
                e.texture = None;
                e.fit = [0, 0];
            }
        }
        let mut total: usize = self.entries.values().map(Entry::texture_bytes).sum();
        if total > TEXTURE_BUDGET {
            // Least recently drawn first; anything drawn this second stays.
            let mut order: Vec<_> = self.entries.values_mut().filter(|e| e.texture.is_some()).collect();
            order.sort_unstable_by_key(|e| e.drawn);
            for e in order {
                if total <= TEXTURE_BUDGET || now.duration_since(e.drawn) < Duration::from_secs(1) {
                    break;
                }
                total -= e.texture_bytes();
                e.texture = None;
                e.fit = [0, 0];
            }
        }
        if self.found.len() > 256 {
            self.found.clear();
        }
    }

    /// Instead of `begin_frame`, for a frame in which no picture may change
    /// its size: finished work waits. The caller asks for another frame.
    pub fn hold_frame(&mut self) {
        self.still = true;
    }

    /// What is known about `path`. Asks the worker to look when it hasn't, or
    /// when it last did a while ago (files change and reappear).
    pub fn probe(&mut self, ctx: &egui::Context, path: &Path, root: &Path) -> Probe {
        let now = Instant::now();
        let entry = self.entries.entry(path.to_path_buf()).or_insert_with(|| Entry::new(now));
        entry.used = now;
        let stale = entry.checked.is_none_or(|t| now.duration_since(t) > RECHECK);
        if stale && !entry.probing && !entry.decoding && self.room() {
            if let Some(entry) = self.entries.get_mut(path) {
                entry.probing = true;
                entry.checked = Some(now);
                let job = Job::Probe { path: path.to_path_buf(), root: root.to_path_buf(), known: entry.stamp };
                self.send(ctx, job);
            }
        }
        self.entries.get(path).map_or(Probe::Pending, |e| e.probe.clone())
    }

    /// Whether the file at `path` is a drawing, as far as is known yet.
    pub fn is_drawing(&self, path: &Path) -> bool {
        self.entries.get(path).is_some_and(|e| e.drawing)
    }

    /// The texture for `path`, decoded to fit `fit` pixels, if there is one
    /// yet. A smaller texture is returned while a sharper one is decoded.
    pub fn texture(&mut self, ctx: &egui::Context, path: &Path, fit: [u32; 2]) -> Option<&TextureHandle> {
        let max_side = ctx.input(|i| i.max_texture_side).min(MAX_SIDE as usize) as u32;
        let fit = [fit[0].clamp(1, max_side), fit[1].clamp(1, max_side)];
        let now = Instant::now();
        let entry = self.entries.get_mut(path)?;
        entry.used = now;
        entry.drawn = now;
        let Probe::Size(size) = entry.probe else { return None };
        self.last_draw = Some(now);
        // Decode again only for a clearly larger box the picture can fill.
        let wanted = fitted(size, fit);
        let have = fitted(size, entry.fit);
        let sharper = entry.texture.is_none() || (wanted[0] > have[0] + have[0] / 4 && have[0] < size[0]);
        if sharper && !entry.decoding && entry.decode_failed.is_none() && self.room() {
            if let Some(entry) = self.entries.get_mut(path).filter(|e| !e.decoding) {
                entry.decoding = true;
                let bucket = [round_up(fit[0]).min(max_side), round_up(fit[1]).min(max_side)];
                self.send(ctx, Job::Decode { path: path.to_path_buf(), fit: bucket });
            }
        }
        self.entries.get(path)?.texture.as_ref()
    }

    /// Whether the worker can take another job now. When it is full, the
    /// worker is asked to wake the UI with its next answer (`starved`), and
    /// answers it already sent are taken: one sent just before the flag was
    /// set is seen here, so no job waits for a frame that never comes.
    fn room(&mut self) -> bool {
        if self.in_flight < MAX_IN_FLIGHT {
            return true;
        }
        // Paired with the worker's swap: an answer sent before it cleared
        // the flag is in the channel by the time this reads it.
        self.starved.swap(true, Ordering::AcqRel);
        if !self.still {
            self.receive();
        }
        self.in_flight < MAX_IN_FLIGHT
    }

    /// Why the picture at `path` couldn't be decoded, if it couldn't.
    pub fn decode_error(&self, path: &Path) -> Option<&str> {
        self.entries.get(path)?.decode_failed.as_deref()
    }

    /// Look for files named like the missing `path` in the notes folder or,
    /// if none is there, the usual places pictures come from. Searches run
    /// one at a time: paths asked for meanwhile wait, and are all searched
    /// for together once the running search ends.
    pub fn find(&mut self, ctx: &egui::Context, path: &Path, root: &Path) -> Found {
        if let Some(f) = self.found.get(path) {
            return f.clone();
        }
        let Some(name) = search_key(path) else { return Found::default() };
        let searching = match self.search {
            // Found by the running search if it looks for the same name,
            // or else by the next.
            Some(_) => {
                if !self.searching.contains(&name) {
                    self.next_search = Some((ctx.clone(), root.to_path_buf()));
                }
                true
            }
            None => self.start_search(ctx, root, HashSet::from([name])),
        };
        let found = Found { searching, candidates: Vec::new() };
        self.found.insert(path.to_path_buf(), found.clone());
        found
    }

    /// Search for files named one of `names` on a thread of its own.
    /// Returns whether the search started.
    fn start_search(&mut self, ctx: &egui::Context, root: &Path, names: HashSet<String>) -> bool {
        let (tx, rx) = mpsc::channel();
        let roots = search_roots(root);
        let ctx = ctx.clone();
        let wanted = names.clone();
        let spawned = std::thread::Builder::new().name("magnetite-find-image".into()).spawn(move || {
            let _ = tx.send(search(&roots, &wanted));
            ctx.request_repaint();
        });
        if spawned.is_ok() {
            self.search = Some(rx);
            self.searching = names;
        }
        spawned.is_ok()
    }

    /// What a search for the missing `path` found, if one was asked for.
    pub fn found(&self, path: &Path) -> Option<&Found> {
        self.found.get(path)
    }

    /// Forget a search result, so the next `find` looks again.
    pub fn forget_found(&mut self, path: &Path) {
        if !self.found.get(path).is_some_and(|f| f.searching) {
            self.found.remove(path);
        }
    }

    /// Look at `path` again on the next frame (it was just written or moved).
    pub fn refresh(&mut self, path: &Path) {
        if let Some(e) = self.entries.get_mut(path) {
            e.checked = None;
        }
        self.found.remove(path);
    }

    fn send(&mut self, ctx: &egui::Context, job: Job) {
        let job = match &self.worker {
            Some(w) => match w.jobs.send(job) {
                Ok(()) => {
                    self.in_flight += 1;
                    return;
                }
                // The worker exited after a quiet spell: take what it
                // answered and forget the jobs it never will, then start another.
                Err(mpsc::SendError(job)) => {
                    self.receive();
                    self.worker_gone();
                    // This job is in flight again, with the new worker.
                    if let Some(e) = self.entries.get_mut(job.path()) {
                        match job {
                            Job::Probe { .. } => (e.probing, e.checked) = (true, Some(Instant::now())),
                            Job::Decode { .. } => e.decoding = true,
                        }
                    }
                    job
                }
            },
            None => job,
        };
        let (jobs_tx, jobs_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let (ctx2, starved) = (ctx.clone(), self.starved.clone());
        let spawned = std::thread::Builder::new().name("magnetite-images".into()).spawn(move || worker(jobs_rx, done_tx, ctx2, starved));
        if spawned.is_err() {
            self.worker = None;
            self.fail(job, "Magnetite couldn't start loading images");
            return;
        }
        let _ = jobs_tx.send(job);
        self.worker = Some(Worker { jobs: jobs_tx, done: done_rx });
        self.in_flight += 1;
    }

    /// The worker is gone: a job sent just as it exited is lost, so
    /// anything still waiting is asked again.
    fn worker_gone(&mut self) {
        self.worker = None;
        self.in_flight = 0;
        for e in self.entries.values_mut() {
            if e.probing {
                e.checked = None;
            }
            e.probing = false;
            e.decoding = false;
        }
    }

    fn fail(&mut self, job: Job, why: &str) {
        if let Some(e) = self.entries.get_mut(job.path()) {
            e.probing = false;
            e.decoding = false;
            e.probe = Probe::Broken(why.to_owned());
            // A card takes the picture's place, at its own size.
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn receive(&mut self) {
        loop {
            let done = match self.worker.as_ref().map(|w| w.done.try_recv()) {
                Some(Ok(done)) => done,
                Some(Err(TryRecvError::Disconnected)) => {
                    // It exited after a quiet spell.
                    self.worker_gone();
                    break;
                }
                Some(Err(TryRecvError::Empty)) | None => break,
            };
            self.in_flight = self.in_flight.saturating_sub(1);
            match done {
                Done::Unchanged { path } => {
                    if let Some(e) = self.entries.get_mut(&path) {
                        e.probing = false;
                    }
                }
                Done::Probed { path, stamp, probe, drawing } => {
                    let Some(e) = self.entries.get_mut(&path) else { continue };
                    e.probing = false;
                    e.drawing = drawing;
                    if e.probe != probe || e.stamp != stamp {
                        // A different file now: everything decoded from the old one goes.
                        if e.stamp != stamp {
                            e.texture = None;
                            e.fit = [0, 0];
                            e.decode_failed = None;
                        }
                        e.probe = probe;
                        e.stamp = stamp;
                        self.generation = self.generation.wrapping_add(1);
                        if !matches!(e.probe, Probe::Missing) {
                            self.found.remove(&path);
                        }
                    }
                }
                Done::Decoded { path, fit, texture } => {
                    let Some(e) = self.entries.get_mut(&path) else { continue };
                    e.decoding = false;
                    match texture {
                        Ok(t) => {
                            e.texture = Some(t);
                            e.fit = fit;
                            e.decode_failed = None;
                        }
                        Err(why) => {
                            if e.decode_failed.is_none() {
                                // A card takes the picture's place, at its own size.
                                self.generation = self.generation.wrapping_add(1);
                            }
                            e.decode_failed = Some(why);
                        }
                    }
                }
            }
        }
    }

    fn receive_search(&mut self) {
        let Some(rx) = self.search.as_ref() else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => HashMap::new(),
        };
        self.search = None;
        // Cards listing what was found change height.
        self.generation = self.generation.wrapping_add(1);
        let names = std::mem::take(&mut self.searching);
        // Results for every waiting path searched for; others search next.
        self.found.retain(|path, f| {
            if !f.searching {
                return true;
            }
            let Some(name) = search_key(path) else { return false };
            if names.contains(&name) {
                f.searching = false;
                f.candidates = result.get(&name).cloned().unwrap_or_default();
            }
            true
        });
        // Paths asked for while it ran: one search for all of them.
        let waiting: HashSet<String> = self.found.iter().filter(|(_, f)| f.searching).filter_map(|(path, _)| search_key(path)).collect();
        let next = self.next_search.take();
        if waiting.is_empty() {
            return;
        }
        if !next.is_some_and(|(ctx, root)| self.start_search(&ctx, &root, waiting)) {
            // No search could start: nothing was found for them.
            self.found.values_mut().for_each(|f| f.searching = false);
        }
    }
}

/// `size` scaled down (never up) to fit inside `fit`.
pub fn fitted(size: [u32; 2], fit: [u32; 2]) -> [u32; 2] {
    if size[0] == 0 || size[1] == 0 {
        return [0, 0];
    }
    let scale = (fit[0] as f64 / size[0] as f64).min(fit[1] as f64 / size[1] as f64).min(1.0);
    [((size[0] as f64 * scale).round() as u32).max(1), ((size[1] as f64 * scale).round() as u32).max(1)]
}

/// Requested sizes in steps of 256 pixels, so resizing the window a little
/// never decodes a picture again.
fn round_up(px: u32) -> u32 {
    px.div_ceil(256).max(1) * 256
}

fn worker(jobs: Receiver<Job>, done: Sender<Done>, ctx: egui::Context, starved: Arc<AtomicBool>) {
    loop {
        let job = match jobs.recv_timeout(WORKER_IDLE) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                // Let the UI see this worker is gone, in case a job was sent
                // just now and has to be asked again.
                drop(done);
                ctx.request_repaint();
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let answer = match job {
            // Not even looked at: that alone would contact the other computer.
            Job::Probe { path, root, .. } if network::elsewhere(&path, &root) => {
                Done::Probed { path, stamp: None, probe: Probe::Broken(network::REFUSED.into()), drawing: false }
            }
            Job::Probe { path, known, .. } => {
                // Only the file's size and time are read for a file seen before.
                let same = known.is_some() && fs::metadata(&path).is_ok_and(|m| m.is_file() && Some(stamp_of(&m)) == known);
                if same {
                    Done::Unchanged { path }
                } else {
                    let (stamp, probe) = read_header(&path);
                    let drawing = matches!(probe, Probe::Size(_)) && attach::open_image(&path).is_ok_and(|f| is_drawing(&mut BufReader::new(f)));
                    Done::Probed { path, stamp, probe, drawing }
                }
            }
            Job::Decode { path, fit } => Done::Decoded { texture: decode_texture(&ctx, &path, fit), path, fit },
        };
        // A file that is as it was needs no new frame (the answer is taken
        // with the next one), unless a job is waiting for the room it frees.
        let news = !matches!(answer, Done::Unchanged { .. });
        if done.send(answer).is_err() {
            return;
        }
        if starved.swap(false, Ordering::AcqRel) || news {
            ctx.request_repaint();
        }
    }
}

fn stamp_of(meta: &fs::Metadata) -> Stamp {
    Stamp { len: meta.len(), modified: meta.modified().ok() }
}

/// Size and orientation from the file's header.
fn read_header(path: &Path) -> (Option<Stamp>, Probe) {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (None, Probe::Missing),
        Err(e) => return (None, Probe::Broken(format!("Can't read it: {e}"))),
    };
    // Never open a pipe or device: only ordinary files.
    if !meta.is_file() {
        return (None, Probe::Broken("It isn't a file".into()));
    }
    let stamp = Some(stamp_of(&meta));
    if meta.len() > MAX_IMAGE_BYTES {
        return (stamp, Probe::Broken(format!("It is larger than {} MB", MAX_IMAGE_BYTES / (1024 * 1024))));
    }
    match attach::sniff(path) {
        Ok(Some(attach::Kind::Picture(image::ImageFormat::Jpeg))) => {
            // The JPEG decoder reads the whole file to report a size; the
            // markers before the picture data are enough.
            if let Some(size) = attach::open_image(path).ok().and_then(|f| jpeg_size(BufReader::new(f))) {
                return (stamp, checked_size(size));
            }
        }
        Ok(Some(attach::Kind::Picture(_))) => {}
        Ok(Some(attach::Kind::Other)) => return (stamp, Probe::Unsupported),
        Ok(None) => return (stamp, Probe::Broken(format!("It isn't an image Magnetite can show ({})", attach::SHOWN_FORMATS))),
        Err(e) => return (stamp, Probe::Broken(format!("Can't read it: {e}"))),
    }
    let result = (|| -> image::ImageResult<[u32; 2]> {
        use image::ImageDecoder;
        let mut decoder = reader(path)?.into_decoder()?;
        let (w, h) = decoder.dimensions();
        let rotated = matches!(
            decoder.orientation().unwrap_or(Orientation::NoTransforms),
            Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
        );
        Ok(if rotated { [h, w] } else { [w, h] })
    })();
    match result {
        Ok(size) => (stamp, checked_size(size)),
        Err(e) => (stamp, Probe::Broken(describe(&e))),
    }
}

fn checked_size([w, h]: [u32; 2]) -> Probe {
    if w == 0 || h == 0 {
        Probe::Broken("The image is empty".into())
    } else if w > MAX_SIDE || h > MAX_SIDE {
        Probe::Broken("The image is too large to show".into())
    } else {
        Probe::Size([w, h])
    }
}

/// A JPEG's size as shown (EXIF rotation applied), from the markers before
/// the picture data. At most 1 MiB is read; `None` leaves it to the decoder.
fn jpeg_size(r: impl Read) -> Option<[u32; 2]> {
    let mut r = r.take(1024 * 1024);
    let byte = |r: &mut dyn Read| -> Option<u8> {
        let mut b = [0u8];
        r.read_exact(&mut b).ok().map(|()| b[0])
    };
    if byte(&mut r)? != 0xFF || byte(&mut r)? != 0xD8 {
        return None;
    }
    let mut quarter_turn = false;
    loop {
        if byte(&mut r)? != 0xFF {
            return None;
        }
        let mut marker = byte(&mut r)?;
        while marker == 0xFF {
            marker = byte(&mut r)?;
        }
        match marker {
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => continue,
            // The picture data or the end came before a frame header.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([byte(&mut r)?, byte(&mut r)?]) as usize;
        let body = len.checked_sub(2)?;
        let frame = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if frame {
            let mut head = [0u8; 5];
            r.read_exact(&mut head).ok()?;
            let h = u32::from(u16::from_be_bytes([head[1], head[2]]));
            let w = u32::from(u16::from_be_bytes([head[3], head[4]]));
            // A height of 0 is given later in the file: let the decoder do it.
            if w == 0 || h == 0 {
                return None;
            }
            return Some(if quarter_turn { [h, w] } else { [w, h] });
        }
        if marker == 0xE1 && !quarter_turn {
            let mut data = vec![0u8; body];
            r.read_exact(&mut data).ok()?;
            quarter_turn = exif_orientation(&data).is_some_and(|o| (5..=8).contains(&o));
        } else {
            let skipped = std::io::copy(&mut (&mut r).take(body as u64), &mut std::io::sink()).ok()?;
            if skipped != body as u64 {
                return None;
            }
        }
    }
}

/// The orientation tag (1–8) of an APP1 `Exif` segment.
fn exif_orientation(app1: &[u8]) -> Option<u16> {
    let tiff = app1.strip_prefix(b"Exif\0\0")?;
    let le = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    (0..count.min(256)).find_map(|i| {
        let entry = ifd.checked_add(2 + i * 12)?;
        // Tag 0x0112, a SHORT.
        (u16_at(entry)? == 0x0112 && u16_at(entry + 2)? == 3).then(|| u16_at(entry + 8)).flatten()
    })
}

fn reader(path: &Path) -> image::ImageResult<image::ImageReader<BufReader<fs::File>>> {
    let file = attach::open_image(path)?;
    let mut reader = image::ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    Ok(reader)
}

fn describe(e: &image::ImageError) -> String {
    match e {
        image::ImageError::Limits(_) => "The image is too large to show".into(),
        image::ImageError::Unsupported(_) => format!("Magnetite can't show this kind of image ({})", attach::SHOWN_FORMATS),
        image::ImageError::IoError(e) => format!("Can't read it: {e}"),
        _ => "The image file is damaged".into(),
    }
}

/// Decode the picture, turn it upright and scale it to fit `fit` pixels.
/// Also returns the size it had.
pub(crate) fn decode(path: &Path, fit: [u32; 2]) -> Result<([u32; 2], image::DynamicImage), String> {
    let mut picture = (|| -> image::ImageResult<image::DynamicImage> {
        use image::ImageDecoder;
        let mut decoder = reader(path)?.into_decoder()?;
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        // The pixels count against the budget too: the decoder's limits
        // don't reserve them, and a picture within the side limit can still
        // need more memory than that.
        if decoder.total_bytes() > MAX_DECODE_BYTES {
            use image::error::{LimitError, LimitErrorKind};
            return Err(image::ImageError::Limits(LimitError::from_kind(LimitErrorKind::InsufficientMemory)));
        }
        let mut picture = image::DynamicImage::from_decoder(decoder)?;
        picture.apply_orientation(orientation);
        Ok(picture)
    })()
    .map_err(|e| describe(&e))?;
    let size = [picture.width(), picture.height()];
    let [w, h] = fitted(size, fit);
    if [w, h] != size {
        // Release the full-size photo before allocating the upload buffers.
        picture = picture.resize_exact(w, h, image::imageops::FilterType::Triangle);
    }
    Ok((size, picture))
}

/// Decode the picture to fit `fit` pixels and upload it.
fn decode_texture(ctx: &egui::Context, path: &Path, fit: [u32; 2]) -> Result<TextureHandle, String> {
    let (_, picture) = decode(path, fit)?;
    let rgba = picture.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Ok(ctx.load_texture("note-image", color, TextureOptions::LINEAR))
}

/// The name a search for a missing file looks for: composed and lowercase,
/// the way `search` reads names in folders.
fn search_key(path: &Path) -> Option<String> {
    path.file_name().map(|n| crate::notes::store::display_name(&n.to_string_lossy()).to_lowercase())
}

/// Where to look for a missing image: the notes folder, then the folders
/// pictures usually come from. A folder that holds the notes (the default
/// data folder is in Documents) is still searched; `search` skips the part
/// it already walked.
fn search_roots(notes: &Path) -> Vec<PathBuf> {
    let mut roots = vec![notes.to_path_buf()];
    if let Some(home) = super::links::home_dir() {
        roots.extend(["Downloads", "Desktop", "Pictures", "Documents"].map(|dir| home.join(dir)));
    }
    roots
}

/// Files named one of `names` (lowercase) under `roots`, the first roots
/// first. A name found under the first root (the notes) isn't looked for
/// further: that file needs no copying, and the folders outside, which
/// macOS may ask about before an app reads them, stay closed for it.
/// Each folder is walked once, even when roots nest. Links are not
/// followed, and the walk is bounded so a huge folder can't keep it busy.
fn search(roots: &[PathBuf], names: &HashSet<String>) -> HashMap<String, Vec<PathBuf>> {
    const MAX_ENTRIES: usize = 60_000;
    const MAX_DEPTH: usize = 8;
    const MAX_PER_NAME: usize = 5;
    let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut wanted = names.clone();
    let mut seen = 0usize;
    for (i, root) in roots.iter().enumerate() {
        if i == 1 {
            wanted.retain(|name| !out.contains_key(name));
            if wanted.is_empty() {
                return out;
            }
        }
        let walked = &roots[..i];
        if walked.iter().any(|w| root.starts_with(w)) {
            continue;
        }
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for e in rd.filter_map(Result::ok) {
                seen += 1;
                if seen > MAX_ENTRIES {
                    return out;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                // Hidden folders hold history, trash and app data.
                if name.starts_with('.') {
                    continue;
                }
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    let path = e.path();
                    if depth < MAX_DEPTH && !walked.contains(&path) {
                        stack.push((path, depth + 1));
                    }
                } else if ft.is_file() {
                    let key = crate::notes::store::display_name(&name).to_lowercase();
                    if wanted.contains(&key) {
                        let list = out.entry(key).or_default();
                        let path = e.path();
                        if list.len() < MAX_PER_NAME && !list.contains(&path) {
                            list.push(path);
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG whose header says `w` × `h` RGBA pixels, with no pixel data.
    fn png_header(w: u32, h: u32) -> Vec<u8> {
        fn crc(bytes: &[u8]) -> u32 {
            let mut c = !0u32;
            for b in bytes {
                c ^= u32::from(*b);
                for _ in 0..8 {
                    c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        }
        let chunk = |kind: &[u8], data: &[u8]| {
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            let body = [kind, data].concat();
            out.extend(&body);
            out.extend(crc(&body).to_be_bytes());
            out
        };
        let mut ihdr = [w.to_be_bytes(), h.to_be_bytes()].concat();
        ihdr.extend([8, 6, 0, 0, 0]);
        [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"IHDR", &ihdr), chunk(b"IDAT", &[]), chunk(b"IEND", &[])].concat()
    }

    #[test]
    fn a_hidden_editor_releases_textures_but_keeps_their_sizes() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let mut cache = ImageCache::default();
        let mut entry = Entry::new(now);
        entry.probe = Probe::Size([32, 32]);
        entry.texture = Some(ctx.load_texture("test", egui::ColorImage::filled([32, 32], egui::Color32::WHITE), TextureOptions::LINEAR));
        let path = PathBuf::from("picture.png");
        cache.entries.insert(path.clone(), entry);
        cache.last_draw = Some(now);
        cache.trim_hidden(&ctx);
        assert!(cache.entries[&path].texture.is_some());
        let expired = now - TEXTURE_IDLE - Duration::from_secs(1);
        cache.last_draw = Some(expired);
        cache.entries.get_mut(&path).unwrap().drawn = expired;
        cache.trim_hidden(&ctx);
        assert!(cache.entries[&path].texture.is_none());
        assert_eq!(cache.entries[&path].probe, Probe::Size([32, 32]));
        assert!(cache.last_draw.is_none());
    }

    #[test]
    fn a_picture_needing_more_memory_than_the_budget_is_never_decoded() {
        let dir = std::env::temp_dir().join(format!("magnetite-image-budget-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Within the side limit, but 12,000 × 12,000 RGBA pixels need 576 MB.
        let big = dir.join("big.png");
        fs::write(&big, png_header(12_000, 12_000)).unwrap();
        let ctx = egui::Context::default();
        assert_eq!(decode_texture(&ctx, &big, [512, 512]).err().as_deref(), Some("The image is too large to show"));
        // A small one with the same missing pixels is merely damaged.
        let small = dir.join("small.png");
        fs::write(&small, png_header(100, 100)).unwrap();
        assert_eq!(decode_texture(&ctx, &small, [512, 512]).err().as_deref(), Some("The image file is damaged"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fitting_never_enlarges_and_keeps_proportions() {
        assert_eq!(fitted([4000, 3000], [1024, 1024]), [1024, 768]);
        assert_eq!(fitted([100, 50], [1024, 1024]), [100, 50]);
        assert_eq!(fitted([1, 10_000], [512, 512]), [1, 512]);
        assert_eq!(fitted([0, 10], [512, 512]), [0, 0]);
        assert_eq!(round_up(1), 256);
        assert_eq!(round_up(256), 256);
        assert_eq!(round_up(257), 512);
    }

    #[test]
    fn headers_report_size_missing_and_broken_files() {
        let dir = std::env::temp_dir().join(format!("magnetite-image-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let png = dir.join("wide.png");
        let img = image::RgbaImage::from_pixel(30, 20, image::Rgba([1, 2, 3, 255]));
        img.save_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!(read_header(&png).1, Probe::Size([30, 20]));
        assert_eq!(read_header(&dir.join("gone.png")).1, Probe::Missing);
        fs::write(dir.join("text.png"), "not a picture").unwrap();
        assert!(matches!(read_header(&dir.join("text.png")).1, Probe::Broken(_)));
        fs::write(dir.join("chart.svg"), "<svg/>").unwrap();
        assert_eq!(read_header(&dir.join("chart.svg")).1, Probe::Unsupported);
        assert!(matches!(read_header(&dir).1, Probe::Broken(_)));
        // A truncated picture fails to decode with a message, never a panic.
        let bytes = fs::read(&png).unwrap();
        fs::write(dir.join("cut.png"), &bytes[..bytes.len() / 2]).unwrap();
        let ctx = egui::Context::default();
        let _ = read_header(&dir.join("cut.png"));
        assert!(decode_texture(&ctx, &dir.join("cut.png"), [64, 64]).is_err());
        let t = decode_texture(&ctx, &png, [15, 15]).unwrap();
        assert_eq!(t.size(), [15, 10]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A JPEG header: SOI, an APP1 with the given EXIF orientation, a frame
    /// header of `w`×`h`, then the start of the picture data.
    fn jpeg(w: u16, h: u16, orientation: Option<u16>) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        if let Some(o) = orientation {
            let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
            tiff.extend([0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
            tiff.extend(o.to_be_bytes());
            tiff.extend([0, 0, 0, 0, 0, 0]);
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend(tiff);
            out.extend([0xFF, 0xE1]);
            out.extend(((app1.len() + 2) as u16).to_be_bytes());
            out.extend(app1);
        }
        // An unrelated segment to skip, with fill bytes before the next marker.
        out.extend([0xFF, 0xE0, 0, 4, 1, 2, 0xFF]);
        out.extend([0xFF, 0xC0, 0, 11, 8]);
        out.extend(h.to_be_bytes());
        out.extend(w.to_be_bytes());
        out.extend([1, 1, 0x11, 0]);
        out.extend([0xFF, 0xDA, 0, 2]);
        out
    }

    #[test]
    fn jpeg_sizes_come_from_the_markers() {
        assert_eq!(jpeg_size(&jpeg(640, 480, None)[..]), Some([640, 480]));
        assert_eq!(jpeg_size(&jpeg(640, 480, Some(1))[..]), Some([640, 480]));
        assert_eq!(jpeg_size(&jpeg(640, 480, Some(6))[..]), Some([480, 640]));
        assert_eq!(jpeg_size(&jpeg(640, 480, Some(8))[..]), Some([480, 640]));
        assert_eq!(jpeg_size(&jpeg(640, 0, None)[..]), None);
        let whole = jpeg(640, 480, Some(6));
        // Cut anywhere before the width and height have been read.
        for cut in 0..whole.len() - 8 {
            assert_eq!(jpeg_size(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(jpeg_size(&b"not a jpeg"[..]), None);
        // And it agrees with the decoder on a real file.
        let mut real = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(37, 21))
            .write_to(&mut std::io::Cursor::new(&mut real), image::ImageFormat::Jpeg)
            .unwrap();
        assert_eq!(jpeg_size(&real[..]), Some([37, 21]));
    }

    #[test]
    fn a_search_finds_a_name_written_either_way_in_unicode() {
        // "café" decomposed (e + combining accent) and composed.
        assert_eq!(search_key(Path::new("/x/Cafe\u{301}.PNG")), search_key(Path::new("/y/caf\u{e9}.png")));
    }

    #[test]
    fn a_full_worker_takes_room_already_freed_instead_of_waiting() {
        let ctx = egui::Context::default();
        let mut cache = ImageCache::default();
        let (jobs, _jobs) = std::sync::mpsc::channel();
        let (answers, done) = std::sync::mpsc::channel();
        cache.worker = Some(Worker { jobs, done });
        cache.in_flight = MAX_IN_FLIGHT;
        // An answer that asked for no frame came after this frame took the
        // answers: the next image still goes out now, not at the next frame.
        answers.send(Done::Unchanged { path: PathBuf::from("/x/a.png") }).unwrap();
        cache.probe(&ctx, Path::new("/x/b.png"), Path::new("/x"));
        assert!(cache.entries[Path::new("/x/b.png")].probing);
        assert_eq!(cache.in_flight, MAX_IN_FLIGHT);
        // Still full: it waits, and the worker is asked to wake the UI.
        cache.probe(&ctx, Path::new("/x/c.png"), Path::new("/x"));
        assert!(!cache.entries[Path::new("/x/c.png")].probing && cache.starved.load(Ordering::Acquire));
    }

    /// A full worker is no reason to take an answer in a frame held still.
    #[test]
    fn a_held_frame_takes_no_answers() {
        let ctx = egui::Context::default();
        let mut cache = ImageCache::default();
        let (jobs, _jobs) = std::sync::mpsc::channel();
        let (answers, done) = std::sync::mpsc::channel();
        cache.worker = Some(Worker { jobs, done });
        let (first, root) = (PathBuf::from("/x/0.png"), Path::new("/x"));
        for n in 0..MAX_IN_FLIGHT {
            cache.probe(&ctx, &root.join(format!("{n}.png")), root);
        }
        answers.send(Done::Probed { path: first.clone(), stamp: None, probe: Probe::Size([40, 30]), drawing: false }).unwrap();
        cache.hold_frame();
        cache.probe(&ctx, &root.join("more.png"), root);
        assert_eq!(cache.probe(&ctx, &first, root), Probe::Pending);
        cache.begin_frame();
        assert_eq!(cache.probe(&ctx, &first, root), Probe::Size([40, 30]));
    }

    /// A picture whose size was known but whose pixels turn out damaged
    /// is drawn as a card: text laid out around the picture makes room
    /// for the card instead.
    #[test]
    fn a_picture_that_fails_to_decode_asks_for_new_room() {
        let ctx = egui::Context::default();
        let mut cache = ImageCache::default();
        let (jobs, _jobs) = std::sync::mpsc::channel();
        let (answers, done) = std::sync::mpsc::channel();
        cache.worker = Some(Worker { jobs, done });
        let path = PathBuf::from("/x/damaged.png");
        answers.send(Done::Probed { path: path.clone(), stamp: None, probe: Probe::Size([40, 30]), drawing: false }).unwrap();
        cache.probe(&ctx, &path, Path::new("/x"));
        cache.begin_frame();
        assert_eq!(cache.probe(&ctx, &path, Path::new("/x")), Probe::Size([40, 30]));
        assert!(cache.texture(&ctx, &path, [40, 30]).is_none());
        let before = cache.generation();
        let damaged = || Done::Decoded { path: path.clone(), fit: [64, 64], texture: Err("The image file is damaged".into()) };
        answers.send(damaged()).unwrap();
        cache.begin_frame();
        assert_eq!(cache.decode_error(&path), Some("The image file is damaged"));
        assert_ne!(cache.generation(), before);
        // The same answer again changes nothing.
        let after = cache.generation();
        answers.send(damaged()).unwrap();
        cache.begin_frame();
        assert_eq!(cache.generation(), after);
    }

    #[test]
    fn a_tall_thin_picture_is_scaled_to_fit_both_ways() {
        let dir = std::env::temp_dir().join(format!("magnetite-image-thin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        image::RgbaImage::from_pixel(1, 1000, image::Rgba([1, 2, 3, 255])).save(dir.join("thin.png")).unwrap();
        let texture = decode_texture(&egui::Context::default(), &dir.join("thin.png"), [256, 256]).unwrap();
        assert_eq!(texture.size(), [1, 256]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_search_asked_for_while_another_runs_runs_next() {
        let dir = std::env::temp_dir().join(format!("magnetite-image-search-queue-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Bio")).unwrap();
        for name in ["first.png", "second.png", "third.png"] {
            fs::write(dir.join("Bio").join(name), "x").unwrap();
        }
        let ctx = egui::Context::default();
        let mut cache = ImageCache::default();
        let gone = |name: &str| dir.join("Old").join(name);
        assert!(cache.find(&ctx, &gone("first.png"), &dir).searching);
        // Both clicked while the first search runs: they wait, then are
        // searched for together.
        assert!(cache.find(&ctx, &gone("second.png"), &dir).searching);
        assert!(cache.find(&ctx, &gone("third.png"), &dir).searching);
        assert!(cache.found(&gone("second.png")).is_some_and(|f| f.searching), "the card shows the search");
        let start = Instant::now();
        while cache.found.values().any(|f| f.searching) {
            assert!(start.elapsed() < Duration::from_secs(10), "the searches finish");
            std::thread::sleep(Duration::from_millis(5));
            cache.begin_frame();
        }
        for name in ["first.png", "second.png", "third.png"] {
            assert_eq!(cache.found(&gone(name)).unwrap().candidates, [dir.join("Bio").join(name)], "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn search_finds_files_by_name_within_bounds() {
        let dir = std::env::temp_dir().join(format!("magnetite-image-search-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();
        fs::write(dir.join("a/b/Photo.PNG"), "x").unwrap();
        fs::write(dir.join(".hidden/photo.png"), "x").unwrap();
        let names: HashSet<String> = ["photo.png".to_owned()].into();
        let found = search(std::slice::from_ref(&dir), &names);
        assert_eq!(found.get("photo.png").map(Vec::len), Some(1));
        // Nested roots: each folder is walked once.
        let notes = dir.join("Tempo/notes");
        fs::create_dir_all(notes.join("Bio")).unwrap();
        let found = search(&[notes.clone(), dir.clone(), dir.join("a")], &names);
        assert_eq!(found["photo.png"], [dir.join("a/b/Photo.PNG")]);
        // A name the notes have isn't looked for outside them (the folders
        // there may need macOS's permission); other names still are. The
        // notes sit inside a searched folder, as the data folder sits in
        // Documents.
        fs::write(notes.join("Bio/photo.png"), "x").unwrap();
        fs::write(dir.join("gel.png"), "x").unwrap();
        let both: HashSet<String> = ["photo.png".to_owned(), "gel.png".to_owned()].into();
        let found = search(&[notes.clone(), dir.clone(), notes.join("Bio")], &both);
        assert_eq!(found["photo.png"], [notes.join("Bio/photo.png")]);
        assert_eq!(found["gel.png"], [dir.join("gel.png")]);
        // Everything found in the notes: nothing outside is opened.
        let missing = dir.join("not-a-folder");
        let found = search(&[notes.clone(), missing], &names);
        assert_eq!(found["photo.png"], [notes.join("Bio/photo.png")]);
        fs::remove_dir_all(dir).unwrap();
    }
}
