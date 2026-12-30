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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use crate::app::MagnetiteApp;
use crate::folder::transfer::{self, Copied, Failure, Mode, Phase, Plan, Progress, Source};
use crate::folder::{self, Action, Chosen, Config, Request, Startup, Target};
use crate::model::Settings;
use crate::notes::restyle;
use crate::storage::layout::{self, Failed};
use crate::storage::{self, Storage};
use crate::welcome::{self, shown, FolderChange, Look, Wizard};

/// Open the window on what `start` found.
pub fn run(start: Startup, config: Option<Config>, desktop_launch: bool, options: impl FnOnce(bool, &str) -> eframe::NativeOptions) -> eframe::Result {
    let mut icon = crate::app_icon::DEFAULT.to_owned();
    let (stage, integrated, note) = match start {
        Startup::Open(root, chosen) => match open_at_start(&root, chosen, None) {
            Ok((lock, converted, recovery)) => {
                let integrated = !storage::peek_standard_title_bar(&root);
                icon = storage::peek_app_icon(&root);
                let note = converted.then(|| format!("Magnetite sorted {} into its folders.", shown(&root)));
                (First::Open(root, chosen, lock, recovery), integrated, note)
            }
            // A launch from a terminal, or with --data-dir, says why there.
            Err(e) if !desktop_launch => return Err(eframe::Error::AppCreation(e.message.into())),
            Err(e) => (First::Problem(Problem::new(e.title, e.message, Some(root), chosen)), false, None),
        },
        Startup::Missing(root) => (First::Problem(Problem::missing(root)), false, None),
        Startup::FirstRun => (First::Welcome, false, None),
        Startup::Unreadable(e) => (First::Problem(Problem::new("Magnetite can't start", e, None, Chosen::Saved)), false, None),
    };
    let options = options(integrated, &icon);
    eframe::run_native("Magnetite", options, Box::new(move |cc| {
        #[cfg(target_os = "macos")]
        crate::macos_quit::install(&cc.egui_ctx);
        // Zooming follows the customizable shortcuts instead of egui's fixed keys.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let mut shell = Shell { stage: Stage::Empty, config, integrated, cleanup: None, styled: None, quit_when_done: false, clicks: Default::default() };
        shell.stage = match stage {
            First::Open(root, chosen, lock, recovery) => {
                let mut app = MagnetiteApp::new(&cc.egui_ctx, root.clone(), integrated, chosen);
                for (ok, text) in recovery { app.toast(ok, text); }
                app.sync_assistants(&cc.egui_ctx);
                if let Some(note) = note {
                    app.toast(true, note);
                }
                Stage::Running(Box::new(Running { app, lock: Some(lock), folder: root }))
            }
            First::Problem(problem) => Stage::Problem(problem),
            First::Welcome => {
                let wizard = Wizard::first_run(folder::find_older());
                // Font definitions take effect at the beginning of a pass.
                // The welcome uses the bold family on its very first frame.
                style_for(&cc.egui_ctx, &mut shell.styled, wizard.settings());
                Stage::Welcome(Box::new(wizard))
            }
        };
        Ok(Box::new(shell))
    }))
}

enum First {
    Open(PathBuf, Chosen, File, Vec<Said>),
    Problem(Problem),
    Welcome,
}

/// Why a folder couldn't be opened.
struct OpenError {
    title: &'static str,
    message: String,
}

/// Lock and prepare the folder chosen at startup. `want`: what must still
/// be there (a folder chosen with Find it, or one a move put there).
fn open_at_start(root: &Path, chosen: Chosen, want: Option<&Want>) -> Result<(File, bool, Vec<Said>), OpenError> {
    let cant = |message: String| OpenError { title: "Magnetite can't open its folder", message };
    if chosen != Chosen::Saved {
        // --data-dir and the environment may name a folder to make.
        storage::ensure_dir(root).map_err(|e| cant(format!("Couldn't make {}: {e}", root.display())))?;
    }
    let (lock, made) = lock_waiting(root).map_err(|e| cant(lock_message(root, &e)))?;
    let there = match want {
        None => true,
        Some(Want::Kind(kind)) => still(*kind, folder::kind_of(root, !made)),
        Some(Want::Made(folder)) => folder.is_at(root),
    };
    if !there {
        let_go(lock, root, made);
        return Err(cant(changed(root)));
    }
    match folder::prepare_locked(root, chosen != Chosen::Saved, made).and_then(|prepared| Ok((prepared, recover(root)?))) {
        Ok((prepared, recovery)) => Ok((lock, prepared == folder::Prepared::Converted, recovery)),
        Err(e) => {
            let_go(lock, root, made);
            Err(cant(e))
        }
    }
}

/// Something to tell the person, and whether it is good news.
type Said = (bool, String);

/// Finish what a crash interrupted in the folder at `root`, whose lock is
/// held. An error: it can't be used until that is done.
fn recover(root: &Path) -> Result<Vec<Said>, String> {
    let mut said: Vec<Said> = storage::recovery::recover(root).into_iter().map(|done| (true, done)).collect();
    said.extend(restyle::finish(root)?);
    Ok(said)
}

/// What a folder chosen before must still be, to open it again.
#[derive(Clone, Debug)]
enum Want {
    /// Chosen with Find it, as this kind: Try again opens it or nothing (it
    /// never follows a move).
    Kind(folder::Kind),
    /// The folder a move put there, not one put at its name since.
    Made(Box<transfer::Made>),
}

/// Let go of a folder that isn't opened after all. A lock file this launch
/// made there goes too, while still held (so it is never another window's
/// lock): it would count later as a sign of an older Magnetite.
fn let_go(lock: File, root: &Path, made: bool) {
    if made {
        if let Some(lock) = storage::keep_lock(lock, root) {
            let _ = std::fs::remove_file(root.join(storage::LOCK_FILE));
            drop(lock);
        }
    }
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
    clicks: crate::clicks::Clicks,
}

enum Stage {
    /// Only while changing stage.
    Empty,
    Welcome(Box<Wizard>),
    Problem(Problem),
    Running(Box<Running>),
    Working(Box<Working>),
    Renaming(Box<Renaming>),
}

/// Renaming every file on a helper thread (`notes::restyle`), after a backup.
struct Renaming {
    progress: Arc<Progress>,
    /// The backup is made: files are being renamed, which can't be stopped.
    begun: Arc<AtomicBool>,
    request: restyle::Request,
    done: Receiver<Result<restyle::Renamed, restyle::Failure>>,
    /// The app that was open, as it was, still holding the folder.
    from: Box<Running>,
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
    /// What `folder` must still be for Try again to open it.
    want: Option<Want>,
}

impl Problem {
    fn new(title: impl Into<String>, message: String, folder: Option<PathBuf>, chosen: Chosen) -> Self {
        Self { title: title.into(), message, folder, chosen, finding: None, error: None, look: None, want: None }
    }

    fn with_look(mut self, look: Option<Look>) -> Self {
        self.look = look.map(Box::new);
        self
    }

    fn want(mut self, want: Option<Want>) -> Self {
        self.want = want;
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
    /// `old` is a folder from before, which may hold other things (the
    /// Desktop, say): never one to tell the user to delete.
    older: bool,
    new: PathBuf,
}

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.clicks.prepare(ctx, input, |pos, typed| match &mut self.stage {
            Stage::Running(running) => running.app.hold_press(ctx, pos, typed),
            _ => None,
        });
        // An app that waits while its folder moves may carry on: it has to
        // see a gesture end meanwhile.
        let running = match &mut self.stage {
            Stage::Running(running) => Some(running),
            Stage::Working(working) => working.from.as_mut(),
            Stage::Renaming(renaming) => Some(&mut renaming.from),
            _ => None,
        };
        if let Some(running) = running {
            running.app.raw_input_hook(ctx, input);
        }
    }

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
                } else if let Some(request) = running.app.take_rename_request() {
                    next = Some(Next::Rename(request));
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
                self.quit_when_done |= close_later(&ctx);
            }
            Stage::Renaming(renaming) => {
                bar(ui, self.integrated);
                renaming_screen(ui, renaming);
                self.quit_when_done |= close_later(&ctx);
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
    /// A new folder made (`Action::Fresh`).
    made: Option<transfer::Made>,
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
    /// Settings asked to rename every file.
    Rename(restyle::Request),
    /// Open a folder again (Try again), giving it a look if one is still
    /// owed.
    Open(PathBuf, Chosen, Option<Look>),
    /// Open a folder as the saved folder only if it is still what it was:
    /// chosen with Find it, or put there by a move (with the look it is
    /// still owed).
    Found(PathBuf, Want, Option<Look>),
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
                // A font file added in Settings while the welcome was open
                // went in just now (`leave`): the welcome's look keeps it,
                // unless the welcome chose the fonts itself.
                let mut look = look;
                if let (Some(look), Some(before)) = (look.as_mut(), wizard.as_ref().and_then(|w| w.before_look())) {
                    if look.fonts == before.fonts {
                        look.fonts = running.app.settings().fonts.clone();
                    }
                }
                let carry = matches!(request.action, Action::Fresh).then(|| running.app.settings().clone());
                self.start(ctx, request, Some(running), wizard, look, carry);
            }
            Next::Rename(request) => self.rename(ctx, request),
            Next::Open(root, Chosen::Saved, look) => {
                // Try again on the saved folder: a move that stopped part way
                // may have put it elsewhere, on a drive connected since.
                let root = match &self.config {
                    Some(config) => config.where_now(root),
                    None => root,
                };
                self.open_saved(ctx, root, look, None);
            }
            // The folder chosen with Find it (or moved there) is that folder
            // or none, even when it is the saved one and a move note names
            // another.
            Next::Found(root, want, look) => self.open_saved(ctx, root, look, Some(want)),
            Next::Open(root, chosen, look) => self.open(ctx, root, chosen, look, None),
            Next::Welcome => {
                self.stage = Stage::Welcome(Box::new(Wizard::first_run(folder::find_older())));
            }
        }
    }

    /// Open `root` to save as the folder (Try again, Find it), or say why
    /// it can't be. `want`: what must still be there.
    fn open_saved(&mut self, ctx: &egui::Context, root: PathBuf, look: Option<Look>, want: Option<Want>) {
        if !root.is_dir() {
            return self.problem(Problem::missing(root).with_look(look).want(want));
        }
        // Checked before anything in it changes (a folder from before is
        // reorganized when it opens).
        if let Some(Err(e)) = self.config.as_ref().map(|c| c.can_save(&root)) {
            let message = format!("{}: {e}.", root.display());
            return self.problem(Problem::new("Magnetite can't use that folder", message, Some(root), Chosen::Saved).with_look(look).want(want));
        }
        self.open(ctx, root, Chosen::Saved, look, want);
    }

    /// Open `root` as it is (Try again, Find it), with the look it is
    /// still owed, if any. `want`: what must still be there.
    fn open(&mut self, ctx: &egui::Context, root: PathBuf, chosen: Chosen, look: Option<Look>, want: Option<Want>) {
        match open_at_start(&root, chosen, want.as_ref()) {
                Ok((lock, converted, recovery)) => {
                    let unread = match give_settings(&root, look.as_ref(), None) {
                        Ok(unread) => unread,
                        Err(e) => {
                            drop(lock);
                            self.problem(Problem::new("Magnetite can't open its folder", e, Some(root), chosen).with_look(look).want(want));
                            return;
                        }
                    };
                    if chosen == Chosen::Saved {
                        if let Some(Err(e)) = self.config.as_ref().map(|c| c.save(&root)) {
                            self.problem(Problem::new("Magnetite can't save where its folder is", e.to_string(), Some(root), chosen).want(want));
                            return;
                        }
                    }
                    ctx.data_mut(|d| d.clear());
                    let mut app = MagnetiteApp::new(ctx, root.clone(), self.integrated, chosen);
                    for (ok, text) in recovery { app.toast(ok, text); }
                    app.sync_assistants(ctx);
                    if converted {
                        app.toast(true, format!("Magnetite sorted {} into its folders.", shown(&root)));
                    }
                    if let Some(note) = unread {
                        app.toast(false, note);
                    }
                    self.stage = Stage::Running(Box::new(Running { app, lock: Some(lock), folder: root }));
                }
                Err(e) => self.problem(Problem::new(e.title, e.message, Some(root), chosen).with_look(look).want(want)),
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
            if from != &running.folder && !crate::updates::backup::is_data(from) {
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
                            Ok((lock, made)) => {
                                let_go(lock, old, made);
                                return Err(Failure::Failed(changed(old)));
                            }
                            Err(e) => return Err(Failure::Failed(lock_message(old, &e))),
                        },
                        None => None,
                    };
                    let copied = transfer::copy(&plan, progress)?;
                    let lock = (!copied.renamed).then(|| lock_waiting(&plan.to));
                    Ok(Done { copied: Some(copied), made: None, lock, source_lock })
                })
            }
            (Target::New(_), Action::Fresh) => Box::new(move |_| {
                let made = transfer::make_new(&to)?;
                Ok(Done { copied: None, made: Some(made), lock: Some(lock_waiting(&to)), source_lock: None })
            }),
            (Target::Existing(_) | Target::Older(_), Action::Use) => {
                Box::new(move |_| Ok(Done { copied: None, made: None, lock: Some(lock_waiting(&to)), source_lock: None }))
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

    /// Rename every file in the folder in use, with the app that has it open
    /// put aside.
    fn rename(&mut self, ctx: &egui::Context, request: restyle::Request) {
        let Stage::Running(mut running) = std::mem::replace(&mut self.stage, Stage::Empty) else { return };
        let ready = match &self.cleanup {
            Some(cleanup) => Err(format!("Magnetite is still removing the old copy in {}. Try again once it's done.", shown(&cleanup.old))),
            // Asked for alone, renaming the own folders takes those notes.
            None => match layout::elsewhere_says(&running.folder).filter(|_| request.files) {
                Some(says) => Err(format!("Nothing was renamed. {says} Then try again.")),
                None => running.app.leave(ctx),
            },
        };
        if let Err(e) = ready {
            running.app.resume(ctx, e, None);
            self.stage = Stage::Running(running);
            return;
        }
        // Another computer renamed them, or is at it: this window knows them
        // by names they don't have for long. Opening the folder settles it.
        let was = running.app.layout();
        let files = request.files;
        let changed = move |root: &Path| storage::Layout::of(root) != was || layout::unsettled(root) || (files && layout::notes_elsewhere(root).is_some());
        const CHANGED: &str = "Another computer or a sync app renamed Magnetite's own folders. Try again to open them. Nothing is lost.";
        if changed(&running.folder) {
            let (root, chosen) = (running.folder.clone(), running.app.folder_chosen());
            drop(running);
            return self.problem(Problem::new("Magnetite's folders have new names", CHANGED.to_owned(), Some(root), chosen));
        }
        let progress = Arc::new(Progress::default());
        let begun = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let backup = request.backup.then(|| crate::updates::backup::Plan { data: running.folder.clone(), chosen: running.app.settings().backup_folder.clone() });
        let renaming = Renaming { progress: progress.clone(), begun: begun.clone(), request, done, from: running };
        let root = renaming.from.folder.clone();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new().name("magnetite-rename".into()).spawn(move || {
            let ready = || {
                if let Some(plan) = &backup {
                    crate::updates::backup::make_now(plan, &progress).map_err(|e| match e {
                        // The window can't go on with the old names.
                        _ if changed(&root) => restyle::Failure::Unfinished(CHANGED.to_owned()),
                        Failure::Stopped => restyle::Failure::Stopped,
                        Failure::Failed(why) => restyle::Failure::Unchanged(format!("Nothing was renamed, because the backup couldn't be made. {why}")),
                    })?;
                } else if !progress.commit() {
                    return Err(restyle::Failure::Stopped);
                }
                if changed(&root) {
                    return Err(restyle::Failure::Unfinished(CHANGED.to_owned()));
                }
                begun.store(true, Ordering::Release);
                Ok(())
            };
            let files = if request.files { restyle::run(&root, request.to, ready) } else { ready().map(|()| restyle::Renamed::default()) };
            let _ = tx.send(files.and_then(|mut done| {
                if changed(&root) {
                    return Err(restyle::Failure::Unfinished(CHANGED.to_owned()));
                }
                match request.own.map_or(Ok(0), |to| layout::rename(&root, to)) {
                    Ok(n) => done.own = n > 0,
                    Err(Failed::Unchanged(why)) if !request.files => return Err(restyle::Failure::Unchanged(why)),
                    Err(Failed::Unchanged(why)) => done.kept = Some(why),
                    Err(Failed::Unfinished(why)) => return Err(restyle::Failure::Unfinished(why)),
                }
                Ok(done)
            }));
            repaint.request_repaint();
        });
        match spawned {
            Ok(_) => self.stage = Stage::Renaming(Box::new(renaming)),
            Err(e) => self.renamed(ctx, renaming, Err(restyle::Failure::Unchanged(format!("Couldn't start: {e}")))),
        }
    }

    /// Open the app again on what the renaming left.
    fn renamed(&mut self, ctx: &egui::Context, renaming: Renaming, result: Result<restyle::Renamed, restyle::Failure>) {
        let Renaming { mut from, request, .. } = renaming;
        let (mut root, chosen) = (from.folder.clone(), from.app.folder_chosen());
        match result {
            Ok(mut done) => {
                // The old app goes without saving: it saved before, and knows
                // the files by names they no longer have.
                let mut lock = from.lock.take();
                let mcp = from.app.settings().mcp.enabled;
                drop(from);
                let top = request.own.filter(|_| request.files && chosen == Chosen::Saved && done.kept.is_none()).and_then(|own| folder::top_rename(&root, own));
                let (mut moved, mut top_left) = (false, false);
                if let (Some((_, name)), Some(config)) = (top, &self.config) {
                    // Windows doesn't rename a folder with a file open in it.
                    if cfg!(windows) {
                        drop(lock.take());
                    }
                    match folder::rename_top(config, &root, name) {
                        Ok(to) => (root, moved, done.own) = (to, true, true),
                        Err(why) => (done.kept, top_left) = (Some(why), true),
                    }
                    if lock.is_none() {
                        match lock_waiting(&root) {
                            Ok((held, _)) => lock = Some(held),
                            Err(e) => return self.problem(Problem::new("Magnetite can't open its folder", lock_message(&root, &e), Some(root), chosen)),
                        }
                    }
                }
                ctx.data_mut(|d| d.clear());
                let mut app = MagnetiteApp::new(ctx, root.clone(), self.integrated, chosen);
                app.sync_assistants(ctx);
                if top_left {
                    app.top_is_left();
                }
                let kept = if request.backup { " The backup is listed in Settings > Updates." } else { "" };
                app.toast(done.whole(), format!("{}{kept}", done.message()));
                if moved && mcp {
                    app.note("The folder changed: copy the new setup for your AI assistant from Settings > AI assistants.".to_owned());
                }
                self.stage = Stage::Running(Box::new(Running { app, lock, folder: root }));
            }
            Err(restyle::Failure::Unfinished(why)) => {
                drop(from);
                self.problem(Problem::new("Magnetite couldn't finish renaming your files", why, Some(root), chosen));
            }
            Err(failure) => {
                let why = match failure {
                    restyle::Failure::Unchanged(why) => why,
                    _ => "Stopped. Nothing was renamed.".to_owned(),
                };
                from.app.resume(ctx, why, None);
                self.stage = Stage::Running(from);
            }
        }
    }

    /// Take in the results of work on helper threads.
    fn poll(&mut self, ctx: &egui::Context) {
        if let Stage::Renaming(renaming) = &self.stage {
            let result = match renaming.done.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                // The thread ended without an answer: opening looks at what
                // it left.
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(restyle::Failure::Unfinished("Something went wrong while your files were being renamed. Try again to go on. Nothing is lost.".into())))
                }
            };
            if let Some(result) = result {
                let Stage::Renaming(renaming) = std::mem::replace(&mut self.stage, Stage::Empty) else { return };
                self.renamed(ctx, *renaming, result);
                if std::mem::take(&mut self.quit_when_done) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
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
                            "Magnetite now uses {}, but {why}, so nothing was removed from {}.{}",
                            shown(&cleanup.new),
                            shown(&cleanup.old),
                            if cleanup.older { "" } else { " Once you've checked the new folder, you can delete the old one yourself." }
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
                    None => (
                        false,
                        format!(
                            "Magnetite now uses {}, but couldn't finish removing what was moved from {}, so some of it may still be there.{}",
                            shown(&cleanup.new),
                            shown(&cleanup.old),
                            if cleanup.older { "" } else { " Once you've checked the new folder, you can delete the old one yourself." }
                        ),
                    ),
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
        let Done { copied, made, lock, source_lock } = done;
        working.source_lock = source_lock;
        let to = working.request.target.path().to_path_buf();
        let renamed = copied.as_ref().is_some_and(|c| c.renamed);
        let mut old_lock = working.from.as_mut().and_then(|from| from.lock.take());
        // The renamed folder's lock is the old one: the new app goes on
        // holding it, so the folder is never let go of on the way (another
        // window would take the move's note for out of date).
        let held = if renamed { old_lock.take().map(|file| Ok((file, false))) } else { lock };
        // A folder chosen as it was must still be so (not emptied meanwhile),
        // and one made, copied or renamed there the one put in place.
        let expect = match (&working.request.action, &copied) {
            (Action::Use, _) => Expect::Chosen(&working.request.target),
            (_, Some(copied)) => Expect::Made(copied.made.as_ref()),
            _ => Expect::Made(made.as_ref()),
        };
        match self.open_new(ctx, &to, held, working.look.as_ref(), working.carry.as_ref(), expect) {
            Ok((mut running, saved)) => {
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
                    // The drive didn't say the copy, or the new location, is
                    // safely on it: the originals stay too.
                    (Some((source, mode)), Some(copied)) if copied.unconfirmed || (!saved && mode == Mode::Move && !copied.renamed) => {
                        let what = if copied.unconfirmed { "the copy is saved on it" } else { "it saved where the folder is now" };
                        let text = match (&source, mode) {
                            (Source::Folder(old), Mode::Move) => format!(
                                "Copied to {}, but the drive didn't confirm {what}, so {} was kept as it was too. Once you've checked the new folder, you can delete the old one yourself.",
                                shown(&to),
                                shown(old)
                            ),
                            // A folder from before may hold other things
                            // (the Desktop, say): nothing there is for the
                            // user to clear out.
                            (Source::Older(old), Mode::Move) => format!(
                                "Copied to {}, but the drive didn't confirm {what}, so Magnetite's files in {} were kept as they were too.",
                                shown(&to),
                                shown(old)
                            ),
                            (_, Mode::Copy) => format!("Copied to {}, but the drive didn't confirm {what}. {} stays as it was.", shown(&to), shown(source.path())),
                        };
                        running.app.toast(false, text);
                    }
                    // Says so once the originals are gone.
                    (Some((source, Mode::Move)), Some(copied)) if !copied.renamed => {
                        let lock = old_lock.take().or(working.source_lock.take());
                        self.cleanup = Some(start_cleanup(ctx, copied, lock, source, to.clone()));
                    }
                    (None, _) if !saved => running.app.toast(
                        false,
                        format!("Magnetite now uses {}, but the drive didn't confirm it saved that: after a power cut, Magnetite may open the folder it used before.", shown(&to)),
                    ),
                    (Some((source, Mode::Move)), _) => {
                        running.app.toast(true, format!("Moved everything from {} to {}.", shown(source.path()), shown(&to)));
                    }
                    (Some((Source::Folder(data), Mode::Copy)), _) if crate::updates::backup::is_data(&data) => {
                        running.app.toast(true, format!("Restored. Magnetite now uses {}.", shown(&to)));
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
                    // Try again opens the folder moved there, or nothing.
                    let want = copied.and_then(|c| c.made).map(|made| Want::Made(Box::new(made)));
                    self.problem(Problem::new("Magnetite can't open its folder", message, Some(to), Chosen::Saved).with_look(working.look.clone()).want(want));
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
    /// be there. Once the location is saved nothing fails; with the app
    /// comes whether the drive confirmed that save (see `Config::save`).
    fn open_new(
        &self,
        ctx: &egui::Context,
        folder: &Path,
        held: Option<std::io::Result<(File, bool)>>,
        look: Option<&Look>,
        carry: Option<&Settings>,
        expect: Expect,
    ) -> Result<(Running, bool), String> {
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
            Expect::Chosen(Target::New(_)) => true,
            Expect::Chosen(Target::Existing(_)) => still(folder::Kind::Magnetite, folder::kind_of(folder, !made)),
            Expect::Chosen(Target::Older(_)) => still(folder::Kind::Older, folder::kind_of(folder, !made)),
            Expect::Made(put) => put.is_some_and(|put| put.is_at(folder)),
        };
        if !there {
            let_go(lock, folder, made);
            return Err(changed(folder));
        }
        folder::prepare(folder, false)?;
        let recovery = recover(folder)?;
        let unread = give_settings(folder, look, carry)?;
        // Saved even if the drive doesn't confirm it (`Ok(false)`): what
        // opens next is this folder, so this window opens it too.
        let saved = config.save(folder).map_err(|e| format!("Couldn't save where the folder is: {e}"))?;
        ctx.data_mut(|d| d.clear());
        let mut app = MagnetiteApp::new(ctx, folder.to_path_buf(), self.integrated, Chosen::Saved);
        for (ok, text) in recovery { app.toast(ok, text); }
        app.sync_assistants(ctx);
        if let Some(note) = unread {
            app.toast(false, note);
        }
        Ok((Running { app, lock: Some(lock), folder: folder.to_path_buf() }, saved))
    }
}

/// What must be at the folder `Shell::open_new` opens, looked at once it
/// holds the folder.
enum Expect<'a> {
    /// What the user chose there (Use).
    Chosen(&'a Target),
    /// The folder just made, copied or renamed there, not one put at its
    /// name since (`None`: it couldn't be told, so nothing opens).
    Made(Option<&'a transfer::Made>),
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
        // Only a fresh folder inherits preferences. Sharing a different
        // collection needs its own opt-in, including destructive permissions.
        settings.mcp = Default::default();
        settings.resume = None;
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
    let older = matches!(source, Source::Older(_));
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
    Cleanup { done, thread, old, older, new }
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

/// Whether the window was asked to close while work goes on, which closing
/// would stop part way: it closes after. Keeps the progress shown fresh.
fn close_later(ctx: &egui::Context) -> bool {
    let asked = ctx.input(|i| i.viewport().close_requested());
    if asked {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        answer_quit(ctx, false);
    }
    ctx.request_repaint_after(Duration::from_millis(100));
    asked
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
                // Measure the real content so short pages sit in the centre
                // and long pages scroll from the top, even at large text sizes.
                let id = ui.id().with("card_height");
                let height = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or_default();
                let available = ui.available_height();
                let inset = |h: f32| ((available - h) * 0.5).max(8.0);
                ui.add_space(inset(height));
                let card = ui.allocate_ui_with_layout(egui::vec2(w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(w);
                    add(ui);
                });
                let measured = card.response.rect.height();
                if height != measured {
                    ui.data_mut(|d| d.insert_temp(id, measured));
                    if (inset(height) - inset(measured)).abs() > 0.5 {
                        ui.ctx().request_discard("centre setup content");
                    }
                }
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
                    next = Some(Next::Found(std::fs::canonicalize(&path).unwrap_or(path), Want::Kind(kind), None));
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
                    let look = problem.look.as_deref().cloned();
                    next = Some(match &problem.want {
                        Some(want) => Next::Found(folder.clone(), want.clone(), look),
                        None => Next::Open(folder.clone(), problem.chosen, look),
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

fn renaming_screen(ui: &mut egui::Ui, renaming: &Renaming) {
    let progress = &renaming.progress;
    let begun = renaming.begun.load(Ordering::Acquire);
    card(ui, 480.0, |ui| {
        ui.heading("Renaming your files");
        ui.add_space(14.0);
        let (files, total_files, bytes, total_bytes) = progress.counts();
        let status = match progress.phase() {
            _ if begun => "Renaming files and updating the links between them\u{2026}".to_owned(),
            Phase::Copying => format!(
                "Backing up: {files} of {total_files} files ({} of {})",
                transfer::size_label(bytes),
                transfer::size_label(total_bytes)
            ),
            Phase::Counting => "Looking at your notes\u{2026}".to_owned(),
            _ => "Finishing the backup\u{2026}".to_owned(),
        };
        let fraction = if begun { 1.0 } else if total_bytes > 0 { bytes as f32 / total_bytes as f32 } else { 0.0 };
        ui.add(egui::ProgressBar::new(fraction.clamp(0.0, 1.0)).animate(true));
        ui.add_space(6.0);
        ui.label(status);
        ui.add_space(10.0);
        let what = if renaming.request.backup {
            "Nothing is renamed until the backup is complete and checked. If this is interrupted, Magnetite finishes it the next time it opens."
        } else {
            "If this is interrupted, Magnetite finishes it the next time it opens."
        };
        ui.add(egui::Label::new(RichText::new(what).small().color(ui.visuals().weak_text_color())).wrap());
        ui.add_space(10.0);
        let stopping = progress.stopping();
        if !begun && progress.can_stop() && ui.add_enabled(!stopping, egui::Button::new(if stopping { "Stopping\u{2026}" } else { "Stop" })).clicked() {
            // Turned down as the backup is put in place: it goes on.
            let _ = progress.stop();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, MouseWheelUnit, TouchPhase};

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
        Shell { stage: Stage::Empty, config: Some(config), integrated: false, cleanup: None, styled: None, quit_when_done: false, clicks: Default::default() }
    }

    #[test]
    fn launch_recovers_after_writer_exits_between_sync_and_rename() {
        use std::{env, fs, process};
        const CHILD: &str = "MAGNETITE_TEST_INTERRUPTED_SAVE";
        let old = b"first\r\n";
        let new = b"first\r\nsecond\r\n";
        if let Some(root) = env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let _lock = storage::lock_data_dir(&root).unwrap();
            let notes = Storage::new(root).notes_root();
            let path = notes.join("Draft.TXT");
            let _save = storage::recovery::stage_note(&notes, &path, new, Some(old)).unwrap();
            // Bypass all destructors, including the lock and pending save.
            process::exit(42);
        }
        let root = env::temp_dir().join(format!("magnetite-test-exit-{}", process::id()));
        let _ = fs::remove_dir_all(&root);
        folder::init(&root).unwrap();
        let path = Storage::new(root.clone()).notes_root().join("Draft.TXT");
        fs::write(&path, old).unwrap();
        let status = process::Command::new(env::current_exe().unwrap())
            .arg("launch_recovers_after_writer_exits_between_sync_and_rename")
            .env(CHILD, &root).status().unwrap();
        assert_eq!(status.code(), Some(42));
        assert_eq!(fs::read(&path).unwrap(), old);
        for count in [1, 0] {
            let (_lock, _, notices) = open_at_start(&root, Chosen::Saved, None).unwrap_or_else(|e| panic!("{}", e.message));
            assert_eq!(notices.len(), count);
            assert!(storage::take_warnings().is_empty());
            assert_eq!(fs::read(&path).unwrap(), new);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_fresh_folder_does_not_inherit_assistant_access() {
        let Some(place) = lasting("fresh-mcp") else { return };
        let folder = place.join("new");
        folder::init(&folder).unwrap();
        let old = Settings { mcp: crate::mcp::access::everything(), ..Settings::default() };
        give_settings(&folder, None, Some(&old)).unwrap();
        let (saved, problem) = Storage::new(folder).load_settings();
        assert!(problem.is_none());
        assert_eq!(saved.mcp, Default::default());
        std::fs::remove_dir_all(place).unwrap();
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
        window.go(&ctx, Next::Found(a.clone(), Want::Kind(folder::Kind::Magnetite), None));
        let Stage::Problem(problem) = &window.stage else { panic!("A is reported missing") };
        assert_eq!(problem.folder.as_deref(), Some(a.as_path()));
        assert_eq!(problem.chosen, Chosen::Saved, "Find it is still there");
        assert!(matches!(problem.want, Some(Want::Kind(folder::Kind::Magnetite))), "Try again opens A or nothing");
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
        window.go(&ctx, Next::Found(c.clone(), Want::Kind(folder::Kind::Magnetite), None));
        let Stage::Problem(problem) = &window.stage else { panic!("C changed") };
        assert!(problem.message.contains("changed"), "{}", problem.message);
        assert!(!c.join(folder::MARKER).exists(), "C wasn't set up");
        // Nor left a lock file that would make it look like a folder from
        // before when tried again.
        assert!(!c.join(storage::LOCK_FILE).exists());
        assert_eq!(config.saved().unwrap(), Some(b.clone()));
        std::fs::remove_dir_all(place).unwrap();
    }

    /// Run the shell until the work on its helper threads is done.
    fn settle(window: &mut Shell, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while (matches!(window.stage, Stage::Working(_) | Stage::Renaming(_)) || window.cleanup.is_some()) && Instant::now() < deadline {
            window.poll(ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn moving_a_folder_from_before_takes_every_original_once_the_new_folder_is_open() {
        let Some(place) = lasting("move-older") else { return };
        let config = Config::at(place.join("config"));
        let (old, new) = (place.join("Desktop"), place.join("Magnetite"));
        let write = |rel: &str, text: &str| {
            let path = old.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("notes/School/Essay.md", "# Essay\n");
        write("tasks.json", r#"{"tasks": []}"#);
        write("settings.json", r#"{"theme": "Light", "wheel_speed": 200, "trackpad_speed": 200}"#);
        write("holiday.jpg", "someone else's");
        let ctx = egui::Context::default();
        let mut window = shell(config.clone());
        window.stage = Stage::Welcome(Box::new(Wizard::first_run(Vec::new())));
        let request = Request { target: Target::New(new.clone()), action: Action::Bring(Source::Older(old.clone()), Mode::Move) };
        // The look chosen in the welcome goes into the new folder first.
        window.go(&ctx, Next::FirstRun(Look::of(&Settings::default()), request));
        settle(&mut window, &ctx);
        assert!(matches!(window.stage, Stage::Running(_)), "the new folder opened");
        assert_eq!(config.saved().unwrap(), Some(new.clone()));
        assert_eq!(std::fs::read_to_string(new.join("Notes database/School/Essay.md")).unwrap(), "# Essay\n");
        // Magnetite's own files went, the settings too (given the look
        // meanwhile); the rest stayed.
        assert!(!old.join("notes").exists() && !old.join("tasks.json").exists() && !old.join("settings.json").exists());
        assert_eq!(std::fs::read_to_string(old.join("holiday.jpg")).unwrap(), "someone else's");
        // The open window scrolls as its settings say.
        let scrolled = |window: &mut Shell, phase, modifiers| {
            let wheel = Event::MouseWheel { unit: MouseWheelUnit::Point, delta: egui::vec2(0.0, 3.0), phase, modifiers };
            let mut input = egui::RawInput { events: vec![wheel], ..Default::default() };
            eframe::App::raw_input_hook(window, &ctx, &mut input);
            let [Event::MouseWheel { delta, .. }] = input.events[..] else { panic!("{:?}", input.events) };
            delta.y
        };
        assert_eq!(scrolled(&mut window, TouchPhase::Move, Default::default()), 6.0);
        // Also after a wait in which a gesture that zoomed ended.
        assert_eq!(scrolled(&mut window, TouchPhase::Start, egui::Modifiers::COMMAND), 3.0);
        let Stage::Running(running) = std::mem::replace(&mut window.stage, Stage::Empty) else { unreachable!() };
        window.stage = Stage::Working(Box::new(Working {
            progress: Default::default(),
            done: mpsc::channel().1,
            request: Request { target: Target::New(new), action: Action::Fresh },
            from: Some(running),
            welcome: None,
            look: None,
            stoppable: false,
            stop_refused: false,
            source_lock: None,
            carry: None,
        }));
        scrolled(&mut window, TouchPhase::End, Default::default());
        let Stage::Working(working) = std::mem::replace(&mut window.stage, Stage::Empty) else { unreachable!() };
        window.stage = Stage::Running(working.from.unwrap());
        assert_eq!(scrolled(&mut window, TouchPhase::Move, Default::default()), 6.0);
        // The open window sees each frame's input first.
        let alt = egui::Modifiers { alt: true, ..egui::Modifiers::COMMAND };
        let mut input = egui::RawInput { events: vec![egui::Event::Copy], modifiers: alt, ..Default::default() };
        eframe::App::raw_input_hook(&mut window, &ctx, &mut input);
        assert!(matches!(input.events[..], [egui::Event::Key { key: egui::Key::C, .. }]), "{:?}", input.events);
        // And a click within one frame takes two, whatever is on screen.
        let frame = |window: &mut Shell, events| {
            let mut input = egui::RawInput { events, ..Default::default() };
            eframe::App::raw_input_hook(window, &ctx, &mut input);
            input.events
        };
        let button = |pressed| egui::Event::PointerButton { pos: egui::Pos2::ZERO, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        assert_eq!(frame(&mut window, vec![button(true), button(false)]), [button(true)]);
        window.stage = Stage::Empty;
        assert_eq!(frame(&mut window, Vec::new()), [button(false)]);
        std::fs::remove_dir_all(place).unwrap();
    }
    #[test]
    fn renaming_everything_backs_up_first_and_opens_the_folder_again() {
        use crate::notes::names::{FileNames, Letters, Spaces};
        let Some(place) = lasting("rename") else { return };
        let config = Config::at(place.join("config"));
        let root = place.join("Magnetite");
        let ctx = egui::Context::default();
        let mut window = shell(config);
        std::fs::create_dir(&root).unwrap();
        window.open(&ctx, root.clone(), Chosen::Saved, None, None);
        let notes = root.join("Notes");
        std::fs::create_dir(notes.join("CS 101")).unwrap();
        std::fs::write(notes.join("CS 101/Week 1.md"), "one\n").unwrap();
        std::fs::write(notes.join("Index.md"), "[[Week 1]]\n").unwrap();
        let to = FileNames { letters: Letters::Lowercase, spaces: Spaces::Underscore, ..Default::default() };
        window.go(&ctx, Next::Rename(restyle::Request { to, files: true, own: None, backup: true }));
        assert!(matches!(window.stage, Stage::Renaming(_)));
        settle(&mut window, &ctx);
        let Stage::Running(running) = &window.stage else { panic!("the folder opened again") };
        assert!(running.lock.is_some() && running.app.settings().file_names == to);
        assert_eq!(std::fs::read_to_string(notes.join("index.md")).unwrap(), "[[week_1|Week 1]]\n");
        let backups: Vec<_> = std::fs::read_dir(place.join("Magnetite Backups")).unwrap().flatten().collect();
        let [backup] = &backups[..] else { panic!("{backups:?}") };
        assert_eq!(std::fs::read_to_string(backup.path().join("Data/Notes/CS 101/Week 1.md")).unwrap(), "one\n");
        // No backup, no renaming: the backups folder can't be made.
        std::fs::remove_dir_all(place.join("Magnetite Backups")).unwrap();
        std::fs::write(place.join("Magnetite Backups"), "a file").unwrap();
        window.go(&ctx, Next::Rename(restyle::Request { to: FileNames::default(), files: true, own: None, backup: true }));
        settle(&mut window, &ctx);
        assert!(matches!(window.stage, Stage::Running(_)) && notes.join("cs_101/week_1.md").exists());
        // Unless none is asked for.
        window.go(&ctx, Next::Rename(restyle::Request { to: FileNames::default(), files: true, own: None, backup: false }));
        settle(&mut window, &ctx);
        assert!(matches!(window.stage, Stage::Running(_)) && notes.join("CS 101/Week 1.md").exists());
        // The one screen drawn meanwhile.
        let Stage::Running(running) = std::mem::replace(&mut window.stage, Stage::Empty) else { unreachable!() };
        let renaming = Renaming { progress: Default::default(), begun: Default::default(), request: restyle::Request { to, files: true, own: None, backup: true }, done: mpsc::channel().1, from: running };
        let _ = ctx.run_ui(Default::default(), |ui| renaming_screen(ui, &renaming));
        // Its helper thread is gone without a word: nothing opens until
        // it is known what it left.
        window.renamed(&ctx, renaming, Err(restyle::Failure::Unfinished("why".into())));
        assert!(matches!(&window.stage, Stage::Problem(p) if p.message == "why" && p.folder.as_ref() == Some(&root)));
        window.go(&ctx, Next::Open(root.clone(), Chosen::Saved, None));
        assert!(matches!(window.stage, Stage::Running(_)));
        window.stage = Stage::Empty;
        std::fs::remove_dir_all(place).unwrap();
    }

    /// The folder's own folders, and the folder itself, with no backup.
    #[test]
    fn magnetites_own_folders_are_renamed_with_everything_or_alone() {
        use crate::notes::names::{FileNames, Letters, Spaces};
        use crate::storage::Layout;
        let Some(place) = lasting("own-names") else { return };
        let config = Config::at(place.join("config"));
        // As an earlier version made it.
        let root = place.join("Magnetite");
        std::fs::create_dir_all(root.join("Notes database")).unwrap();
        std::fs::write(root.join("Notes database/Week 1.md"), "one\n").unwrap();
        std::fs::write(root.join(folder::MARKER), "{\"layout\":1}\n").unwrap();
        let ctx = egui::Context::default();
        let mut window = shell(config);
        window.open(&ctx, root.clone(), Chosen::Saved, None, None);
        assert!(root.join("Notes database/Week 1.md").exists() && !root.join("Notes").exists(), "opening renames nothing");
        let as_typed = FileNames::default();
        let request = || restyle::Request { to: as_typed, files: false, own: Some(Layout::Capitals), backup: false };
        // A sync app brings the marker of another computer that did it.
        std::fs::write(root.join(folder::MARKER), Layout::Capitals.marker()).unwrap();
        window.go(&ctx, Next::Rename(request()));
        assert!(matches!(&window.stage, Stage::Problem(p) if p.folder.as_ref() == Some(&root)));
        assert!(!root.join("Notes").exists(), "no empty one beside the notes");
        window.go(&ctx, Next::Open(root.clone(), Chosen::Saved, None));
        assert!(matches!(window.stage, Stage::Running(_)));
        assert_eq!(std::fs::read_to_string(root.join("Notes/Week 1.md")).unwrap(), "one\n");
        window.go(&ctx, Next::Rename(restyle::Request { own: Some(Layout::Old), ..request() }));
        settle(&mut window, &ctx);
        assert!(root.join("Notes database/Week 1.md").exists());
        window.go(&ctx, Next::Rename(request()));
        settle(&mut window, &ctx);
        assert_eq!(std::fs::read_to_string(root.join("Notes/Week 1.md")).unwrap(), "one\n");
        assert!(!root.join("Notes database").exists() && root.join("Tasks").is_dir());
        // With a style, all the way to the top.
        let to = FileNames { letters: Letters::Lowercase, spaces: Spaces::Underscore, ..as_typed };
        window.go(&ctx, Next::Rename(restyle::Request { to, files: true, own: Some(Layout::Lowercase), backup: false }));
        settle(&mut window, &ctx);
        let small = place.join("magnetite");
        let Stage::Running(running) = &window.stage else { panic!("the folder opened again") };
        assert!(running.lock.is_some() && running.folder == small && running.app.settings().file_names == to);
        // What goes beside the settings knows their folder's name too.
        storage::Storage::new(small.clone()).save_bar_usage(&Default::default()).unwrap();
        let named = |dir: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| !n.starts_with('.')).collect();
            names.sort();
            names
        };
        assert_eq!(named(&small), ["archive", "calendar", "exports", "notes", "settings", "tasks"]);
        assert_eq!(named(&place), ["config", "magnetite"]);
        assert_eq!(std::fs::read_to_string(small.join("notes/week_1.md")).unwrap(), "one\n");
        assert_eq!(window.config.as_ref().unwrap().saved().unwrap(), Some(small.clone()), "found again at the next start");
        assert!(!small.join(folder::MOVED_FILE).exists() && !place.join("config/data-folder-moving.txt").exists());
        // And back.
        window.go(&ctx, Next::Rename(restyle::Request { to: as_typed, files: true, own: Some(as_typed.own_folders(Layout::Lowercase)), backup: false }));
        settle(&mut window, &ctx);
        assert_eq!(std::fs::read_to_string(root.join("Notes/Week 1.md")).unwrap(), "one\n");
        assert_eq!(named(&place), ["Magnetite", "config"]);
        // The saved folder is found by a start that was cut off half way too.
        window.stage = Stage::Empty;
        std::fs::write(root.join(folder::MARKER), "{\"layout\":2,\"names\":\"lowercase\",\"renaming\":\"capitals\"}").unwrap();
        std::fs::rename(root.join("Notes"), root.join("notes")).unwrap();
        window.open(&ctx, root.clone(), Chosen::Saved, None, None);
        assert!(matches!(window.stage, Stage::Running(_)));
        assert_eq!(named(&root), ["archive", "calendar", "exports", "notes", "settings", "tasks"]);
        window.stage = Stage::Empty;
        std::fs::remove_dir_all(place).unwrap();
    }
}
