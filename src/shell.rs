//! The window's top level. Before the Magnetite folder is open it shows the
//! welcome (first run) or why the folder can't be opened; then the app; and
//! while the folder is being copied or moved, the progress.
//!
//! Changing the folder needs no restart. The app saves everything, stops
//! taking assistants' calls and stays as it is while a helper thread copies
//! (`folder::transfer`). Then the new folder is locked and prepared, saved
//! as the location, and a new app opens on it. Only after that, for a move,
//! are the originals deleted, still holding the old folder's lock. When
//! anything fails before the switch, the app that was open carries on.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use crate::app::MagnetiteApp;
use crate::folder::transfer::{self, Copied, Failure, Mode, Phase, Plan, Progress, Source};
use crate::folder::{self, Action, Chosen, Config, Request, Startup, Target};
use crate::model::Settings;
use crate::storage::{self, Storage};
use crate::welcome::{self, shown, FolderChange, Look, Wizard};

/// Open the window on what `start` found.
pub fn run(start: Startup, config: Option<Config>, desktop_launch: bool, options: impl FnOnce(bool) -> eframe::NativeOptions) -> eframe::Result {
    let (stage, integrated, note) = match start {
        Startup::Open(root, chosen) => match open_at_start(&root, chosen, None) {
            Ok((lock, converted)) => {
                let integrated = !storage::peek_standard_title_bar(&root);
                let note = converted.then(|| format!("Magnetite sorted {} into its folders.", shown(&root)));
                (First::Open(root, chosen, lock), integrated, note)
            }
            // A launch from a terminal, or with --data-dir, says why there.
            Err(e) if !desktop_launch => return Err(eframe::Error::AppCreation(e.message.into())),
            Err(e) => (First::Problem(Problem::new(e.title, e.message, Some(root), chosen)), false, None),
        },
        Startup::Missing(root) => (First::Problem(Problem::missing(root)), false, None),
        Startup::FirstRun => (First::Welcome, false, None),
        Startup::Unreadable(e) => (First::Problem(Problem::new("Magnetite can't start", e, None, Chosen::Saved)), false, None),
    };
    let options = options(integrated);
    eframe::run_native("Magnetite", options, Box::new(move |cc| {
        #[cfg(target_os = "macos")]
        crate::macos_quit::install(&cc.egui_ctx);
        // Zooming follows the customizable shortcuts instead of egui's fixed keys.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let mut shell = Shell { stage: Stage::Empty, config, integrated, cleanup: None, styled: None, quit_when_done: false };
        shell.stage = match stage {
            First::Open(root, chosen, lock) => {
                let mut app = MagnetiteApp::new(&cc.egui_ctx, root.clone(), integrated, chosen);
                app.sync_assistants(&cc.egui_ctx);
                if let Some(note) = note {
                    app.toast(true, note);
                }
                Stage::Running(Box::new(Running { app, lock: Some(lock), folder: root }))
            }
            First::Problem(problem) => Stage::Problem(problem),
            First::Welcome => Stage::Welcome(Box::new(Wizard::first_run(folder::find_older()))),
        };
        Ok(Box::new(shell))
    }))
}

enum First {
    Open(PathBuf, Chosen, File),
    Problem(Problem),
    Welcome,
}

/// Why a folder couldn't be opened.
struct OpenError {
    title: &'static str,
    message: String,
}

/// Lock and prepare the folder chosen at startup. `found`: what was at a
/// folder chosen with Find it, which must still be there.
fn open_at_start(root: &Path, chosen: Chosen, found: Option<folder::Kind>) -> Result<(File, bool), OpenError> {
    let cant = |message: String| OpenError { title: "Magnetite can't open its folder", message };
    if chosen != Chosen::Saved {
        // --data-dir and the environment may name a folder to make.
        std::fs::create_dir_all(root).map_err(|e| cant(format!("Couldn't make {}: {e}", root.display())))?;
    }
    let (lock, made) = lock_waiting(root).map_err(|e| cant(lock_message(root, &e)))?;
    if let Some(found) = found {
        if !still(found, folder::kind_of(root, !made)) {
            return Err(cant(changed(root)));
        }
    }
    let prepared = folder::prepare_locked(root, chosen != Chosen::Saved, made).map_err(cant)?;
    Ok((lock, prepared == folder::Prepared::Converted))
}

/// Whether a folder chosen as `then` is still that kind (`now`): a folder
/// from before may have been reorganized meanwhile by another window.
fn still(then: folder::Kind, now: std::io::Result<folder::Kind>) -> bool {
    match (then, now) {
        (folder::Kind::Older, Ok(now)) => matches!(now, folder::Kind::Older | folder::Kind::Magnetite),
        (then, Ok(now)) => then == now,
        (_, Err(_)) => false,
    }
}

fn changed(root: &Path) -> String {
    format!("What's at {} changed after you chose it, so nothing was changed. Choose the folder again.", root.display())
}

/// Take the folder's lock, and say whether its lock file was made just now
/// (see `storage::lock_data_dir_made`). An assistant's call holds it for the
/// moment it takes while no window is open, so a busy lock is tried again
/// briefly.
pub fn lock_waiting(root: &Path) -> std::io::Result<(File, bool)> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match storage::lock_data_dir_made(root) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

fn lock_message(root: &Path, error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        format!(
            "{} is busy: it is open in another Magnetite window, or an AI assistant is using it. Close the other window, or wait a moment, then try again.",
            root.display()
        )
    } else {
        format!("Couldn't open {}: {error}. Reconnect the drive or check the folder's permissions, then try again.", root.display())
    }
}

pub struct Shell {
    stage: Stage,
    config: Option<Config>,
    /// The window draws its own title bar (chosen when it opened).
    integrated: bool,
    /// Deleting the originals of a move, after the app opened on the copy.
    cleanup: Option<Cleanup>,
    /// The look applied while no app is open (the welcome's choices).
    styled: Option<Look>,
    /// Quit was asked for while the folder was moving: close once it's done.
    quit_when_done: bool,
}

enum Stage {
    /// Only while changing stage.
    Empty,
    Welcome(Box<Wizard>),
    Problem(Problem),
    Running(Box<Running>),
    Working(Box<Working>),
}

struct Running {
    app: MagnetiteApp,
    /// The folder's lock, held while the app has it open.
    lock: Option<File>,
    folder: PathBuf,
}

/// A folder that can't be opened, and the ways out.
struct Problem {
    title: String,
    message: String,
    folder: Option<PathBuf>,
    chosen: Chosen,
    /// The folder chooser for Find it.
    finding: Option<Receiver<crate::feeds::Picked>>,
    error: Option<String>,
    /// The look the welcome chose for `folder`, still to be given it (Try
    /// again after a move that couldn't open the folder).
    look: Option<Box<Look>>,
    /// `folder` was chosen with Find it, as this kind: Try again opens it
    /// or nothing (it never follows a move).
    found: Option<folder::Kind>,
}

impl Problem {
    fn new(title: impl Into<String>, message: String, folder: Option<PathBuf>, chosen: Chosen) -> Self {
        Self { title: title.into(), message, folder, chosen, finding: None, error: None, look: None, found: None }
    }

    fn with_look(mut self, look: Option<Look>) -> Self {
        self.look = look.map(Box::new);
        self
    }

    fn found(mut self, found: Option<folder::Kind>) -> Self {
        self.found = found;
        self
    }

    /// The saved folder isn't there.
    fn missing(root: PathBuf) -> Self {
        let message = format!(
            "It was at {}. If it's on a drive or in a synced folder that isn't connected, connect it and choose Try again. \
             If you moved it, choose Find it.",
            root.display()
        );
        Self::new("Magnetite can't find its folder", message, Some(root), Chosen::Saved)
    }
}

/// Copying, moving or setting up a folder on a helper thread.
struct Working {
    progress: Arc<Progress>,
    done: Receiver<Result<Done, Failure>>,
    request: Request,
    /// The app that was open (a change made in Settings), as it was.
    from: Option<Box<Running>>,
    /// The welcome to go back to if the work doesn't happen: first run, or
    /// run again from Settings.
    welcome: Option<Box<Wizard>>,
    /// The look the welcome chose, for the folder that opens.
    look: Option<Look>,
    /// The work honours Stop (a copy or move).
    stoppable: bool,
    /// Stop came as the copy was being put in place, and was turned down.
    stop_refused: bool,
    /// The lock of a folder from before that is being brought in.
    source_lock: Option<File>,
    /// Settings a new, empty folder starts with.
    carry: Option<Settings>,
}

/// Deleting what a move left behind.
struct Cleanup {
    /// What stayed, or why nothing was removed.
    done: Receiver<Result<Vec<PathBuf>, String>>,
    thread: Option<std::thread::JoinHandle<()>>,
    old: PathBuf,
    new: PathBuf,
}

impl eframe::App for Shell {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll(ctx);
        if let Stage::Running(running) = &mut self.stage {
            running.app.logic(ctx, frame);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut next = None;
        match &mut self.stage {
            Stage::Running(running) => {
                running.app.ui(ui, frame);
                if let Some(change) = running.app.take_folder_request() {
                    next = Some(Next::Change(change));
                }
            }
            Stage::Welcome(wizard) => {
                style_for(&ctx, &mut self.styled, wizard.settings());
                bar(ui, self.integrated);
                if let Some(welcome::Outcome::Finish { look, request: Some(request) }) = welcome::first_run_screen(ui, wizard) {
                    next = Some(Next::FirstRun(*look, request));
                }
                answer_quit(&ctx, true);
            }
            Stage::Problem(problem) => {
                style_for(&ctx, &mut self.styled, &Settings::default());
                bar(ui, self.integrated);
                next = problem_screen(ui, problem);
                answer_quit(&ctx, true);
            }
            Stage::Working(working) => {
                bar(ui, self.integrated);
                working_screen(ui, working);
                if ctx.input(|i| i.viewport().close_requested()) {
                    // Closing now would stop the copy part way: close after.
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.quit_when_done = true;
                    answer_quit(&ctx, false);
                }
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Stage::Empty => {}
        }
        if let Some(next) = next {
            self.go(&ctx, next);
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Stage::Running(running) = &mut self.stage {
            running.app.on_exit(gl);
        }
        // Let the deletion of a move's originals finish.
        if let Some(mut cleanup) = self.cleanup.take() {
            if let Some(thread) = cleanup.thread.take() {
                let _ = thread.join();
            }
        }
        // Free the folder (its lock) before main starts an update.
        self.stage = Stage::Empty;
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

/// The work on the helper thread: what it copied, if anything.
type Job = Box<dyn FnOnce(&Progress) -> Result<Done, Failure> + Send>;

/// What the work on the helper thread hands back. Folder locks are taken
/// there too, as they may be waited for (`lock_waiting`).
struct Done {
    copied: Option<Copied>,
    /// The new folder's lock, and whether its lock file was made then;
    /// `None` for a folder renamed while the window held it.
    lock: Option<std::io::Result<(File, bool)>>,
    /// The lock of a folder from before that was brought in.
    source_lock: Option<File>,
}

/// What the window does next.
enum Next {
    /// The welcome finished: set up the folder.
    FirstRun(Look, Request),
    /// Settings (or the welcome run again) asked for another folder.
    Change(FolderChange),
    /// Open a folder again (Try again), giving it a look if one is still
    /// owed.
    Open(PathBuf, Chosen, Option<Look>),
    /// Open the folder chosen with Find it, of this kind, as the saved
    /// folder.
    Found(PathBuf, folder::Kind),
    /// Show the welcome (Use another folder).
    Welcome,
}

impl Shell {
    fn go(&mut self, ctx: &egui::Context, next: Next) {
        match next {
            Next::FirstRun(look, request) => {
                let Stage::Welcome(wizard) = std::mem::replace(&mut self.stage, Stage::Empty) else { return };
                self.start(ctx, request, None, Some(wizard), Some(look), None);
            }
            Next::Change(FolderChange { request, look, wizard }) => {
                let Stage::Running(mut running) = std::mem::replace(&mut self.stage, Stage::Empty) else { return };
                // Refused: the folder in use stays exactly as it was, and the
                // welcome (if it came from there) opens again to say why.
                if let Err(e) = self.may_change(&request, &running) {
                    running.app.refuse(e, wizard);
                    self.stage = Stage::Running(running);
                    return;
                }
                if let Err(e) = running.app.leave(ctx) {
                    running.app.resume(ctx, e, wizard);
                    self.stage = Stage::Running(running);
                    return;
                }
                let carry = matches!(request.action, Action::Fresh).then(|| running.app.settings().clone());
                self.start(ctx, request, Some(running), wizard, look, carry);
            }
            Next::Open(root, Chosen::Saved, look) => {
                // Try again on the saved folder: a move that stopped part way
                // may have put it elsewhere, on a drive connected since.
                let root = match &self.config {
                    Some(config) => config.where_now(root),
                    None => root,
                };
                self.open_saved(ctx, root, look, None);
            }
            // The folder chosen with Find it is that folder or none, even
            // when it is the saved one and a move note names another.
            Next::Found(root, kind) => self.open_saved(ctx, root, None, Some(kind)),
            Next::Open(root, chosen, look) => self.open(ctx, root, chosen, look, None),
            Next::Welcome => {
                self.stage = Stage::Welcome(Box::new(Wizard::first_run(folder::find_older())));
            }
        }
    }

    /// Open `root` to save as the folder (Try again, Find it), or say why
    /// it can't be. `found`: what Find it saw there.
    fn open_saved(&mut self, ctx: &egui::Context, root: PathBuf, look: Option<Look>, found: Option<folder::Kind>) {
        if !root.is_dir() {
            return self.problem(Problem::missing(root).with_look(look).found(found));
        }
        // Checked before anything in it changes (a folder from before is
        // reorganized when it opens).
        if let Some(Err(e)) = self.config.as_ref().map(|c| c.can_save(&root)) {
            let message = format!("{}: {e}.", root.display());
            return self.problem(Problem::new("Magnetite can't use that folder", message, Some(root), Chosen::Saved).with_look(look).found(found));
        }
        self.open(ctx, root, Chosen::Saved, look, found);
    }

    /// Open `root` as it is (Try again, Find it), with the look it is
    /// still owed, if any. `found`: what Find it saw there.
    fn open(&mut self, ctx: &egui::Context, root: PathBuf, chosen: Chosen, look: Option<Look>, found: Option<folder::Kind>) {
        match open_at_start(&root, chosen, found) {
                Ok((lock, converted)) => {
                    let unread = match give_settings(&root, look.as_ref(), None) {
                        Ok(unread) => unread,
                        Err(e) => {
                            drop(lock);
                            self.problem(Problem::new("Magnetite can't open its folder", e, Some(root), chosen).with_look(look).found(found));
                            return;
                        }
                    };
                    if chosen == Chosen::Saved {
                        if let Some(Err(e)) = self.config.as_ref().map(|c| c.save(&root)) {
                            self.problem(Problem::new("Magnetite can't save where its folder is", e.to_string(), Some(root), chosen).found(found));
                            return;
                        }
                    }
                    ctx.data_mut(|d| d.clear());
                    let mut app = MagnetiteApp::new(ctx, root.clone(), self.integrated, chosen);
                    app.sync_assistants(ctx);
                    if converted {
                        app.toast(true, format!("Magnetite sorted {} into its folders.", shown(&root)));
                    }
                    if let Some(note) = unread {
                        app.toast(false, note);
                    }
                    self.stage = Stage::Running(Box::new(Running { app, lock: Some(lock), folder: root }));
                }
                Err(e) => self.problem(Problem::new(e.title, e.message, Some(root), chosen).with_look(look).found(found)),
        }
    }

    fn problem(&mut self, problem: Problem) {
        self.stage = Stage::Problem(problem);
    }

    /// Whether a change asked for in Settings can go ahead.
    fn may_change(&self, request: &Request, running: &Running) -> Result<(), String> {
        if self.config.is_none() {
            return Err("Magnetite can't save where its folder is on this computer.".into());
        }
        if let Some(why) = running.app.folder_chosen().locked_reason() {
            return Err(why);
        }
        // One at a time: its result is said, and quitting waits for it.
        if let Some(cleanup) = &self.cleanup {
            return Err(format!("Magnetite is still removing the old copy in {}. Try again once it's done.", shown(&cleanup.old)));
        }
        if let Action::Bring(Source::Folder(from), _) = &request.action {
            if from != &running.folder {
                return Err("That isn't the folder Magnetite has open.".into());
            }
        }
        Ok(())
    }

    /// Begin the work a request needs.
    fn start(
        &mut self,
        ctx: &egui::Context,
        request: Request,
        from: Option<Box<Running>>,
        welcome: Option<Box<Wizard>>,
        look: Option<Look>,
        carry: Option<Settings>,
    ) {
        let progress = Arc::new(Progress::default());
        let (tx, done) = mpsc::channel();
        let stoppable = matches!(request.action, Action::Bring(..));
        let working = Working {
            progress: progress.clone(),
            done,
            request: request.clone(),
            from,
            welcome,
            look,
            stoppable,
            stop_refused: false,
            source_lock: None,
            carry,
        };
        // Nothing is made or moved that Magnetite couldn't then save as
        // its folder.
        if self.config.is_none() {
            return self.fail(ctx, working, "Magnetite can't save where its folder is on this computer.".into());
        }
        let to = request.target.path().to_path_buf();
        let job: Job = match (&request.target, request.action) {
            (Target::New(_), Action::Bring(source, mode)) => {
                let older = match &source {
                    Source::Older(old) => Some(old.clone()),
                    Source::Folder(_) => None,
                };
                let mut moving = None;
                if mode == Mode::Move {
                    if let (Some(config), Source::Folder(from)) = (&self.config, &source) {
                        match config.begin_move(from, &to) {
                            Ok(mark) => moving = Some(mark),
                            Err(e) => return self.fail(ctx, working, format!("Couldn't note the move: {e}")),
                        }
                    }
                }
                let plan = Plan { source, to, mode, moving };
                Box::new(move |progress| {
                    // An older Magnetite must not write while it is copied,
                    // and what is copied is what was found there.
                    let source_lock = match &older {
                        Some(old) => match lock_waiting(old) {
                            Ok((lock, made)) if matches!(folder::kind_of(old, !made), Ok(folder::Kind::Older)) => Some(lock),
                            Ok(_) => return Err(Failure::Failed(changed(old))),
                            Err(e) => return Err(Failure::Failed(lock_message(old, &e))),
                        },
                        None => None,
                    };
                    let copied = transfer::copy(&plan, progress)?;
                    let lock = (!copied.renamed).then(|| lock_waiting(&plan.to));
                    Ok(Done { copied: Some(copied), lock, source_lock })
                })
            }
            (Target::New(_), Action::Fresh) => Box::new(move |_| {
                transfer::make_new(&to)?;
                Ok(Done { copied: None, lock: Some(lock_waiting(&to)), source_lock: None })
            }),
            (Target::Existing(_) | Target::Older(_), Action::Use) => {
                Box::new(move |_| Ok(Done { copied: None, lock: Some(lock_waiting(&to)), source_lock: None }))
            }
            _ => return self.fail(ctx, working, "That folder can't be used that way.".into()),
        };
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new().name("magnetite-folder".into()).spawn(move || {
            let _ = tx.send(job(&progress));
            repaint.request_repaint();
        });
        if let Err(e) = spawned {
            end_move(self.config.as_ref(), &working.request);
            return self.fail(ctx, working, format!("Couldn't start: {e}"));
        }
        self.stage = Stage::Working(Box::new(working));
    }

    /// Take in the results of work on helper threads.
    fn poll(&mut self, ctx: &egui::Context) {
        if let Stage::Working(working) = &self.stage {
            if let Ok(result) = working.done.try_recv() {
                let Stage::Working(working) = std::mem::replace(&mut self.stage, Stage::Empty) else { return };
                match result {
                    Ok(done) => self.switch(ctx, *working, done),
                    Err(failure) => {
                        end_move(self.config.as_ref(), &working.request);
                        self.fail(ctx, *working, failure.message());
                    }
                }
                // Quit was asked for while it ran: now it can, whatever came of it.
                if std::mem::take(&mut self.quit_when_done) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        let finished = self.cleanup.as_ref().and_then(|c| match c.done.try_recv() {
            Ok(kept) => Some(Some(kept)),
            // The thread ended without an answer: nothing is known removed.
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
            Err(mpsc::TryRecvError::Empty) => None,
        });
        if let Some(kept) = finished {
            let Some(cleanup) = self.cleanup.take() else { return };
            if let Stage::Running(running) = &mut self.stage {
                let (ok, text) = match kept {
                    Some(Err(why)) => (
                        false,
                        format!(
                            "Magnetite now uses {}, but {why}, so nothing was removed from {}. Check the new folder, then delete the old one yourself.",
                            shown(&cleanup.new),
                            shown(&cleanup.old)
                        ),
                    ),
                    Some(Ok(kept)) if kept.is_empty() => (true, format!("Moved everything from {} to {}.", shown(&cleanup.old), shown(&cleanup.new))),
                    Some(Ok(kept)) => (
                        false,
                        if kept.len() == 1 {
                            format!("Moved to {}. 1 item changed or was added during the move, so it stayed in {}.", shown(&cleanup.new), shown(&cleanup.old))
                        } else {
                            format!(
                                "Moved to {}. {} items changed or were added during the move, so they stayed in {}.",
                                shown(&cleanup.new),
                                kept.len(),
                                shown(&cleanup.old)
                            )
                        },
                    ),
                    None => (false, format!("Magnetite now uses {}, but couldn't remove the old copy in {}. You can delete it yourself.", shown(&cleanup.new), shown(&cleanup.old))),
                };
                running.app.toast(ok, text);
            }
        }
    }

    /// The work failed or was stopped: nothing changed. Back to where it began.
    fn fail(&mut self, ctx: &egui::Context, working: Working, message: String) {
        if let Some(mut from) = working.from {
            // The folder in use stays as it was; the welcome it came from
            // opens again, with what was chosen there.
            from.app.resume(ctx, message, working.welcome);
            self.stage = Stage::Running(from);
        } else if let Some(mut wizard) = working.welcome {
            wizard.fail(message);
            self.stage = Stage::Welcome(wizard);
        } else {
            self.problem(Problem::new("Magnetite can't open its folder", message, None, Chosen::Saved));
        }
    }

    /// The copy is in place (or nothing needed copying): open the app on the
    /// new folder, save it as the location, then delete a move's originals.
    fn switch(&mut self, ctx: &egui::Context, mut working: Working, done: Done) {
        let Done { copied, lock, source_lock } = done;
        working.source_lock = source_lock;
        let to = working.request.target.path().to_path_buf();
        let renamed = copied.as_ref().is_some_and(|c| c.renamed);
        let mut old_lock = working.from.as_mut().and_then(|from| from.lock.take());
        // The renamed folder's lock is the old one: the new app goes on
        // holding it, so the folder is never let go of on the way (another
        // window would take the move's note for out of date).
        let held = if renamed { old_lock.take().map(|file| Ok((file, false))) } else { lock };
        // A folder chosen as it was must still be so (not emptied meanwhile),
        // and a copy the one put in place.
        let expect = match (&working.request.action, &copied) {
            (Action::Use, _) => Expect::Chosen(&working.request.target),
            (_, Some(copied)) if !copied.renamed => Expect::Copy(copied),
            _ => Expect::Any,
        };
        match self.open_new(ctx, &to, held, working.look.as_ref(), working.carry.as_ref(), expect) {
            Ok(mut running) => {
                end_move(self.config.as_ref(), &working.request);
                let skipped = copied.as_ref().map_or(0, |c| c.skipped.len());
                if skipped > 0 {
                    running.app.note(format!("{skipped} special files (not documents) couldn't be copied and stayed where they were."));
                }
                let mode = match &working.request.action {
                    Action::Bring(source, mode) => Some((source.clone(), *mode)),
                    _ => None,
                };
                match (mode, copied) {
                    // The drive didn't say the copy is safely on it: the
                    // originals stay too.
                    (Some((source, mode)), Some(copied)) if copied.unconfirmed => running.app.toast(
                        false,
                        format!(
                            "Copied to {}, but the drive didn't confirm the copy is saved on it, so {} {}. Once you've checked the new folder, you can delete the old one yourself.",
                            shown(&to),
                            shown(source.path()),
                            if mode == Mode::Move { "was kept as it was too" } else { "stays as it was" },
                        ),
                    ),
                    // Says so once the originals are gone.
                    (Some((source, Mode::Move)), Some(copied)) if !copied.renamed => {
                        let lock = old_lock.take().or(working.source_lock.take());
                        self.cleanup = Some(start_cleanup(ctx, copied, lock, source, to.clone()));
                    }
                    (Some((source, Mode::Move)), _) => {
                        running.app.toast(true, format!("Moved everything from {} to {}.", shown(source.path()), shown(&to)));
                    }
                    (Some((source, Mode::Copy)), _) => running.app.toast(
                        true,
                        format!("Copied everything to {}. {} stays as it was.", shown(&to), shown(source.path())),
                    ),
                    (None, _) => running.app.toast(true, format!("Magnetite now uses {}.", shown(&to))),
                }
                // An assistant set up before names the folder Magnetite used then.
                if running.app.settings().mcp.enabled {
                    running.app.note("The folder changed: copy the new setup for your AI assistant from Settings > AI assistants.".to_owned());
                }
                // The old app goes without saving: it saved before the copy.
                drop(working.from.take());
                drop(old_lock);
                self.stage = Stage::Running(Box::new(running));
            }
            Err(message) => {
                if renamed {
                    // The folder already moved: only opening it is left.
                    drop(working.from.take());
                    let message = format!("Magnetite moved its folder to {}, but couldn't open it there: {message}", to.display());
                    self.problem(Problem::new("Magnetite can't open its folder", message, Some(to), Chosen::Saved).with_look(working.look.clone()));
                    return;
                }
                if let Some(from) = working.from.as_mut() {
                    from.lock = old_lock;
                }
                end_move(self.config.as_ref(), &working.request);
                let message = if copied.is_some() {
                    format!("Copied to {}, but couldn't switch to it: {message} Your data is still where it was.", to.display())
                } else {
                    message
                };
                self.fail(ctx, working, message);
            }
        }
    }

    /// Lock and prepare `folder`, give it settings, save it as the location
    /// and open an app on it. `held`: its lock as taken already (on the
    /// helper thread, or a folder renamed while locked). `expect`: what must
    /// be there.
    fn open_new(
        &self,
        ctx: &egui::Context,
        folder: &Path,
        held: Option<std::io::Result<(File, bool)>>,
        look: Option<&Look>,
        carry: Option<&Settings>,
        expect: Expect,
    ) -> Result<Running, String> {
        let config = self.config.as_ref().ok_or("Magnetite can't save where its folder is on this computer.")?;
        let held = match held {
            Some(Ok((file, made))) => storage::keep_lock(file, folder).map(|file| (file, made)),
            Some(Err(e)) => return Err(lock_message(folder, &e)),
            None => None,
        };
        // Not held, or no longer the lock there: taken now.
        let (lock, made) = match held {
            Some(held) => held,
            None => lock_waiting(folder).map_err(|e| lock_message(folder, &e))?,
        };
        let there = match expect {
            Expect::Any | Expect::Chosen(Target::New(_)) => true,
            Expect::Chosen(Target::Existing(_)) => still(folder::Kind::Magnetite, folder::kind_of(folder, !made)),
            Expect::Chosen(Target::Older(_)) => still(folder::Kind::Older, folder::kind_of(folder, !made)),
            Expect::Copy(copied) => transfer::is_made(copied, folder),
        };
        if !there {
            return Err(changed(folder));
        }
        folder::prepare(folder, false)?;
        let unread = give_settings(folder, look, carry)?;
        config.save(folder).map_err(|e| format!("Couldn't save where the folder is: {e}"))?;
        ctx.data_mut(|d| d.clear());
        let mut app = MagnetiteApp::new(ctx, folder.to_path_buf(), self.integrated, Chosen::Saved);
        app.sync_assistants(ctx);
        if let Some(note) = unread {
            app.toast(false, note);
        }
        Ok(Running { app, lock: Some(lock), folder: folder.to_path_buf() })
    }
}

/// What must be at the folder `Shell::open_new` opens, looked at once it
/// holds the folder.
enum Expect<'a> {
    /// Whatever is there: a folder just renamed there (its lock was held all
    /// along), or a new one.
    Any,
    /// What the user chose there (Use).
    Chosen(&'a Target),
    /// The copy just put there, not a folder put in its place since.
    Copy(&'a Copied),
}

/// The move `request` noted is over (`Config::begin_move`).
fn end_move(config: Option<&Config>, request: &Request) {
    if let (Some(config), Action::Bring(Source::Folder(from), Mode::Move)) = (config, &request.action) {
        config.end_move(from, request.target.path());
    }
}

/// Give `folder` the settings it starts with (`carry`) and the look chosen
/// for it. When its settings file can't be read (it is kept aside), they go
/// onto the settings Magnetite starts with then, and what happened comes
/// back to be said once the app is open.
fn give_settings(folder: &Path, look: Option<&Look>, carry: Option<&Settings>) -> Result<Option<String>, String> {
    if look.is_none() && carry.is_none() {
        return Ok(None);
    }
    let storage = Storage::new(folder.to_path_buf());
    let (mut settings, problem) = storage.load_settings();
    if let Some(carry) = carry {
        settings = carry.clone();
    }
    if let Some(look) = look {
        look.apply(&mut settings);
    }
    // Never written over an unreadable file still in place (see `save_settings`).
    let saved = storage.save_settings(&settings);
    match (saved, problem) {
        (Ok(()), None) => Ok(None),
        (Err(e), None) => Err(format!("Couldn't save settings in {}: {e}", folder.display())),
        (Ok(()), Some(problem)) => Ok(Some(format!("{problem}. Your look was saved with the other settings back at the start."))),
        (Err(e), Some(problem)) => Ok(Some(format!("{problem}. Your look couldn't be saved: {e}"))),
    }
}

/// Delete what a move copied, still holding the old folder's lock, then
/// the old folder if nothing else is in it.
fn start_cleanup(ctx: &egui::Context, copied: Copied, lock: Option<File>, source: Source, new: PathBuf) -> Cleanup {
    let (tx, done) = mpsc::channel();
    let old = source.path().to_path_buf();
    let repaint = ctx.clone();
    let root = old.clone();
    let thread = std::thread::Builder::new()
        .name("magnetite-cleanup".into())
        .spawn(move || {
            let kept = transfer::remove_originals(&copied, &Progress::default());
            if let Source::Older(root) = &source {
                let _ = std::fs::remove_dir(root.join("exports"));
            }
            folder::remove_if_emptied(&root, lock);
            let _ = tx.send(kept);
            repaint.request_repaint();
        })
        // Not started: the poll hears the channel close and says so.
        .ok();
    Cleanup { done, thread, old, new }
}

/// Apply the welcome's look to the window while no app is open.
fn style_for(ctx: &egui::Context, styled: &mut Option<Look>, settings: &Settings) {
    let look = Look::of(settings);
    if styled.as_ref() == Some(&look) {
        return;
    }
    let fonts_changed = styled.as_ref().is_none_or(|s| s.fonts != look.fonts);
    crate::theme::apply(ctx, settings);
    crate::theme::apply_tooltips(ctx, settings);
    if fonts_changed {
        ctx.set_fonts(crate::fonts::definitions(&settings.fonts).defs);
        crate::theme::fonts_changed();
    }
    *styled = Some(look);
    ctx.request_repaint();
}

/// On macOS, answer a Quit from the Dock or menu that is waiting.
fn answer_quit(ctx: &egui::Context, allow: bool) {
    if ctx.input(|i| i.viewport().close_requested()) {
        #[cfg(target_os = "macos")]
        crate::macos_quit::answer(allow);
        #[cfg(not(target_os = "macos"))]
        let _ = allow;
    }
}

/// A title bar for screens shown before the app, when the window draws its own.
fn bar(ui: &mut egui::Ui, integrated: bool) {
    if !integrated {
        return;
    }
    egui::Panel::top("shell_bar").exact_size(crate::chrome::BAR_H).frame(egui::Frame::NONE).show(ui, |ui| {
        crate::chrome::title_bar_area(ui, integrated);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| crate::chrome::window_buttons(ui, integrated));
    });
}

/// A centred column, as wide as `width` at most, filling the window.
pub fn card(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default().show(ui, |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let w = width.min(ui.available_width() - 16.0).max(240.0);
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.08).clamp(12.0, 64.0));
                ui.allocate_ui_with_layout(egui::vec2(w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(w);
                    add(ui);
                });
            });
        });
    });
}

fn problem_screen(ui: &mut egui::Ui, problem: &mut Problem) -> Option<Next> {
    let mut next = None;
    if let Some(picked) = problem.finding.as_ref().and_then(|rx| rx.try_recv().ok()) {
        problem.finding = None;
        match picked {
            // The folder a link leads to is the one saved and opened.
            Ok(Some(path)) => match folder::kind(&path) {
                Ok(kind @ (folder::Kind::Magnetite | folder::Kind::Older)) => {
                    next = Some(Next::Found(std::fs::canonicalize(&path).unwrap_or(path), kind));
                }
                Ok(_) => problem.error = Some(format!("{} isn't a Magnetite folder.", path.display())),
                Err(e) => problem.error = Some(format!("Couldn't look in {}: {e}", path.display())),
            },
            Ok(None) => {}
            Err(e) => problem.error = Some(format!("{e} Choose Use another folder\u{2026} to type where it is.")),
        }
    }
    card(ui, 520.0, |ui| {
        ui.heading(&problem.title);
        ui.add_space(8.0);
        ui.add(egui::Label::new(&problem.message).wrap());
        if let Some(error) = &problem.error {
            ui.add_space(6.0);
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            if let Some(folder) = &problem.folder {
                if ui.button("Try again").clicked() {
                    next = Some(match problem.found {
                        Some(kind) => Next::Found(folder.clone(), kind),
                        None => Next::Open(folder.clone(), problem.chosen, problem.look.as_deref().cloned()),
                    });
                }
            }
            if problem.chosen == Chosen::Saved {
                let finding = problem.finding.is_some();
                let label = if finding { "Finding\u{2026}" } else { "Find it\u{2026}" };
                if ui.add_enabled(!finding, egui::Button::new(label)).on_hover_text("Choose where your Magnetite folder is now").clicked() {
                    problem.finding = Some(crate::feeds::start_pick(ui.ctx().clone(), crate::feeds::PickKind::Folder));
                }
                if ui.button("Use another folder\u{2026}").on_hover_text("Set up a new Magnetite folder, or use one that is somewhere else").clicked() {
                    next = Some(Next::Welcome);
                }
            }
            if ui.button("Quit").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    });
    next
}

fn working_screen(ui: &mut egui::Ui, working: &mut Working) {
    let progress = working.progress.clone();
    let to = working.request.target.path().display().to_string();
    let (title, what) = match &working.request.action {
        Action::Bring(_, Mode::Move) => ("Moving your Magnetite folder", format!("To {to}")),
        Action::Bring(_, Mode::Copy) => ("Copying your Magnetite folder", format!("To {to}")),
        Action::Fresh => ("Setting up your Magnetite folder", to.clone()),
        Action::Use => ("Opening your Magnetite folder", to.clone()),
    };
    card(ui, 480.0, |ui| {
        ui.heading(title);
        ui.add_space(4.0);
        ui.label(RichText::new(what).color(ui.visuals().weak_text_color()));
        ui.add_space(14.0);
        let (files, total_files, bytes, total_bytes) = progress.counts();
        let fraction = if total_bytes > 0 { bytes as f32 / total_bytes as f32 } else if total_files > 0 { files as f32 / total_files as f32 } else { 0.0 };
        let status = match progress.phase() {
            Phase::Counting => "Looking at what to copy\u{2026}".to_owned(),
            Phase::Copying => format!(
                "Copying and checking: {files} of {total_files} files ({} of {})",
                transfer::size_label(bytes),
                transfer::size_label(total_bytes)
            ),
            Phase::Finishing => "Putting the copy in place\u{2026}".to_owned(),
            Phase::Removing => "Removing the old copy\u{2026}".to_owned(),
        };
        ui.add(egui::ProgressBar::new(fraction.clamp(0.0, 1.0)).animate(true));
        ui.add_space(6.0);
        ui.label(status);
        ui.add_space(10.0);
        ui.label(
            RichText::new("Every file is read back and compared with the original. Nothing is deleted until the copy is complete and checked.")
                .small()
                .color(ui.visuals().weak_text_color()),
        );
        ui.add_space(10.0);
        let stopping = progress.stopping();
        if working.stoppable && progress.can_stop() && ui.add_enabled(!stopping, egui::Button::new(if stopping { "Stopping\u{2026}" } else { "Stop" })).clicked() {
            // Turned down once the copy is being put in place: say so, as
            // the work goes on (and may come back to copying, Stop again).
            working.stop_refused = !progress.stop();
        }
        if working.stop_refused {
            let text = if progress.can_stop() {
                "Stop came just as the copy was being put in place, so it went on. Choose Stop again to stop it now."
            } else {
                "Stop came just as the copy was being put in place, which can't be stopped. It's almost done."
            };
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(text).small().color(ui.visuals().warn_fg_color)).wrap());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder away from the temporary folders, which can't be saved.
    fn lasting(tag: &str) -> Option<PathBuf> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("shell-tests").join(format!("{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).ok()?;
        let p = std::fs::canonicalize(&p).ok()?;
        if folder::is_temporary(&p) {
            let _ = std::fs::remove_dir_all(&p);
            return None;
        }
        Some(p)
    }

    fn shell(config: Config) -> Shell {
        Shell { stage: Stage::Empty, config: Some(config), integrated: false, cleanup: None, styled: None, quit_when_done: false }
    }

    #[test]
    fn a_folder_found_with_find_it_is_that_folder_or_none() {
        let Some(place) = lasting("find-it") else { return };
        let config = Config::at(place.join("config"));
        // A is saved and gone; a move note says it went to B, which is a
        // Magnetite folder.
        let (a, b) = (place.join("A"), place.join("B"));
        folder::init(&b).unwrap();
        config.save(&a).unwrap();
        let mark = config.begin_move(&a, &b).unwrap();
        std::fs::write(b.join(folder::MOVED_FILE), &mark).unwrap();
        // Find it chose A (as it was a moment ago): A is reported missing,
        // and B is neither opened nor saved, also by Try again there.
        let ctx = egui::Context::default();
        let mut window = shell(config.clone());
        window.go(&ctx, Next::Found(a.clone(), folder::Kind::Magnetite));
        let Stage::Problem(problem) = &window.stage else { panic!("A is reported missing") };
        assert_eq!(problem.folder.as_deref(), Some(a.as_path()));
        assert_eq!(problem.chosen, Chosen::Saved, "Find it is still there");
        assert_eq!(problem.found, Some(folder::Kind::Magnetite), "Try again opens A or nothing");
        assert_eq!(config.saved().unwrap(), Some(a.clone()));
        // Try again on the saved folder follows the move.
        assert_eq!(config.where_now(a.clone()), b);
        assert_eq!(config.saved().unwrap(), Some(b.clone()));
        // Another window's Try again, after this one found where it went.
        assert_eq!(config.where_now(a.clone()), b);
        // A folder found with Find it that changed before it was opened
        // isn't opened: an empty folder where a Magnetite folder was.
        let c = place.join("C");
        std::fs::create_dir(&c).unwrap();
        window.go(&ctx, Next::Found(c.clone(), folder::Kind::Magnetite));
        let Stage::Problem(problem) = &window.stage else { panic!("C changed") };
        assert!(problem.message.contains("changed"), "{}", problem.message);
        assert!(!c.join(folder::MARKER).exists(), "C wasn't set up");
        assert_eq!(config.saved().unwrap(), Some(b.clone()));
        std::fs::remove_dir_all(place).unwrap();
    }
}
