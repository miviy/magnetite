//! Settings > Updates: the version, checking for a new one, installing it,
//! the opt-in automatic check and its schedule, and the backups made before
//! updates. The work happens in `crate::updates`.
use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText, Ui};

use super::controls::{button, card, divider, group, group_title, menu, muted, notice, primary_button, row, switch_row, warning};
use crate::model::Settings;
use crate::folder::transfer::size_label;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::updates::backup::{self, Ask, Backups, Plan, Saved};
use crate::updates::{self, Frequency, Release, State, Updater};
use crate::welcome::{shown, FolderChange};

/// A button pressed on the page.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Request {
    Check,
    Install,
    Cancel,
    Restart,
    ReleaseNotes(Release),
    DownloadPage,
    ChooseBackupFolder,
    GoBack(Saved),
    Restore(Saved),
    ShowBackup(PathBuf),
}

/// The Magnetite folder in use.
pub(super) struct Data<'a> {
    pub folder: &'a Path,
    /// Why it can't be changed, if it can't.
    pub locked: Option<String>,
}

pub(super) fn page(
    ui: &mut Ui,
    s: &mut Settings,
    d: &Settings,
    updater: &Updater,
    backups: &mut Backups,
    data: Data<'_>,
    pal: &Palette,
) -> Option<Request> {
    let mut request = None;
    ui.add_space(12.0);
    card(ui, |ui| {
        ui.label(RichText::new(format!("Magnetite {}", env!("CARGO_PKG_VERSION"))).font(theme::bold(15.0)));
        ui.add_space(8.0);
        match updates::unavailable() {
            Some(why) => {
                ui.add(egui::Label::new(RichText::new(why).color(pal.muted)).wrap());
                ui.add_space(8.0);
                if button(ui, "Open download page").on_hover_text(updates::releases_page()).clicked() {
                    request = Some(Request::DownloadPage);
                }
            }
            None => status(ui, updater, pal, &mut request),
        }
    });
    if updates::unavailable().is_some() {
        return request;
    }
    backup_settings(ui, s, d, data.folder, backups, &mut request);
    backups.tick(ui.ctx(), &backup::location(&s.backup_folder, data.folder));
    saved_backups(ui, backups.found(), updater, data.locked.as_deref(), &mut request);
    schedule(ui, s, d);
    notice(
        ui,
        "A check asks GitHub for the newest release of Magnetite and sends nothing about you or your data. \
         Nothing is installed until you choose to. Each release is signed: Magnetite installs it only after \
         checking the signature, and keeps the version you have if anything goes wrong.",
    );
    request
}

/// Whether to back up before an update, and where backups go.
fn backup_settings(ui: &mut Ui, s: &mut Settings, d: &Settings, data: &Path, backups: &mut Backups, request: &mut Option<Request>) {
    // The chooser's answer goes into the settings here, as the page edits them.
    let mut error = None;
    if let Some(answer) = backups.pick.as_ref().and_then(|rx| rx.try_recv().ok()) {
        backups.pick = None;
        match answer {
            Ok(Some(folder)) => match (backup::refused(&folder, data), folder.to_str()) {
                (Some(why), _) => error = Some(why),
                (None, Some(path)) => s.backup_folder = path.to_owned(),
                (None, None) => error = Some("That folder's path can't be saved. Choose another place.".into()),
            },
            Ok(None) => {}
            Err(e) => error = Some(e),
        }
        backups.pick_error = error;
    }
    group(ui, "Backups", |ui| {
        let help = "Ask before an update whether to save a copy of your Magnetite folder and this version, so you can go back.";
        switch_row(ui, "Back up before updating", Some(help), &mut s.backup_before_update, d.backup_before_update);
        let help = shown(&backup::location(&s.backup_folder, data));
        let choosing = backups.pick.is_some();
        row(ui, "Backups folder", Some(&help), &mut s.backup_folder, d.backup_folder.clone(), |ui, _| {
            let choose = ui.add_enabled_ui(!choosing, |ui| button(ui, "Choose\u{2026}")).inner.on_hover_text("Choose a folder outside your Magnetite folder, on another drive if you like");
            if choose.clicked() {
                *request = Some(Request::ChooseBackupFolder);
            }
            choose
        });
    });
    let dir = backup::location(&s.backup_folder, data);
    // Said while the folder can't be used, too: the Magnetite folder may
    // have moved around it since it was chosen.
    if let Some(why) = backups.pick_error.clone().or_else(|| backups.refused(&dir, data)) {
        warning(ui, &why);
    }
}

/// The backups there are, and what each can bring back.
fn saved_backups(ui: &mut Ui, found: &[Saved], updater: &Updater, locked: Option<&str>, request: &mut Option<Request>) {
    if found.is_empty() {
        return;
    }
    group_title(ui, "Saved backups", None);
    let busy = updater.busy() || matches!(updater.state(), State::Installed(_));
    let wait = "An update is under way";
    card(ui, |ui| {
        for (n, saved) in found.iter().enumerate() {
            if n > 0 {
                ui.add_space(8.0);
                divider(ui);
                ui.add_space(8.0);
            }
            ui.push_id(&saved.folder, |ui| {
                let made = saved.made;
                ui.label(format!("{}, {}", made.format("%b %-d, %Y"), crate::widgets::friendly_time(made.time())));
                let mut about = format!("Your data and Magnetite {}", saved.version);
                match saved.left_out {
                    0 => {}
                    1 => about.push_str(". 1 linked or special item isn't included"),
                    n => about.push_str(&format!(". {n} linked or special items aren't included")),
                }
                muted(ui, &about);
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if saved.app.is_some() && saved.version != updates::Version::current() {
                        let back = ui
                            .add_enabled_ui(!busy, |ui| button(ui, &format!("Switch to {}\u{2026}", saved.version)))
                            .inner
                            .on_hover_text("Put this version of Magnetite back")
                            .on_disabled_hover_text(wait);
                        if back.clicked() {
                            *request = Some(Request::GoBack(saved.clone()));
                        }
                    }
                    let restore = ui
                        .add_enabled_ui(!busy && locked.is_none(), |ui| button(ui, "Restore data\u{2026}"))
                        .inner
                        .on_hover_text("Open a copy of the data in this backup")
                        .on_disabled_hover_text(locked.unwrap_or(wait));
                    if restore.clicked() {
                        *request = Some(Request::Restore(saved.clone()));
                    }
                    if button(ui, "Show in folder").clicked() {
                        *request = Some(Request::ShowBackup(saved.folder.clone()));
                    }
                });
            });
        }
    });
}

/// The question before an update, going back or restoring, if one is open.
pub fn ask(ctx: &egui::Context, st: &mut AppState) {
    let Some(ask) = st.backups.ask.clone() else { return };
    let plan = Plan { data: st.storage.root.clone(), chosen: st.settings.backup_folder.clone() };
    let dir = shown(&backup::location(&plan.chosen, &plan.data));
    let current = updates::Version::current();
    let (title, text, yes, no) = match &ask {
        Ask::Install(r) => (
            format!("Back up before updating to {}?", r.version),
            format!("Magnetite can save a copy of everything in your Magnetite folder, and of version {current}, in {dir}. You can go back to them from here later."),
            Some("Back up and install"),
            Some("Install without a backup"),
        ),
        Ask::GoBack(saved) if !backup::opens(saved.version, &plan.data) => (
            format!("Magnetite {} can't open this folder", saved.version),
            format!(
                "Magnetite's own folders have new names that version {} doesn't know. To go back to it, use Restore data for a backup from before the names changed, then switch.",
                saved.version
            ),
            None,
            None,
        ),
        Ask::GoBack(saved) => (
            format!("Switch to Magnetite {}?", saved.version),
            format!(
                "Magnetite restarts in version {}. Your notes, tasks and calendar stay as they are now. Anything only version {current} understands may be lost when the other version saves, so back up first. The backup goes in {dir}.",
                saved.version
            ),
            Some("Back up and switch"),
            Some("Switch without a backup"),
        ),
        Ask::Restore(saved, request) => (
            format!("Restore the data from {}?", saved.made.format("%b %-d, %Y")),
            format!(
                "Magnetite copies the data in this backup to {} and opens it there. The folder you use now, {}, stays as it is, so nothing is lost.",
                shown(request.target.path()),
                shown(&plan.data)
            ),
            Some("Restore"),
            None,
        ),
    };
    // What was chosen: with a backup first (or the only choice), or without.
    let mut chosen = None;
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::new("backup_ask")).frame(crate::widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(440.0_f32.min(ctx.content_rect().width() - 60.0));
        ui.heading(title);
        ui.add_space(6.0);
        ui.add(egui::Label::new(text).wrap());
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            if yes.is_some_and(|yes| primary_button(ui, yes).clicked()) {
                chosen = Some(true);
            }
            if no.is_some_and(|no| button(ui, no).clicked()) {
                chosen = Some(false);
            }
            close = button(ui, if yes.is_some() { "Cancel" } else { "Close" }).clicked();
        });
    });
    // A quick tap in Settings raises it over a question opened by the same tap.
    if !modal.is_top_modal {
        ctx.move_to_top(modal.response.layer_id);
        ctx.request_repaint();
    }
    if chosen.is_none() && !close && !modal.should_close() {
        return;
    }
    st.backups.ask = None;
    let Some(first) = chosen else { return };
    let plan = first.then_some(plan);
    match ask {
        // The release may have been replaced by a newer check since.
        Ask::Install(r) if *st.updater.state() == State::Available(r) => st.updater.install(plan),
        Ask::Install(_) => {}
        Ask::GoBack(saved) => st.updater.go_back(&saved, plan),
        Ask::Restore(_, request) => st.folder_request = Some(FolderChange { request, look: None, wizard: None }),
    }
}

/// Whether, how often and when Magnetite checks on its own.
fn schedule(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Automatic check", |ui| {
        let help = "Ask GitHub whether a new version is out, while Magnetite is open. Nothing installs without you.";
        switch_row(ui, "Check automatically", Some(help), &mut s.check_for_updates, d.check_for_updates);
        let on = s.check_for_updates;
        let off = "Turn on Check automatically first";
        let mut frequency = Frequency::from_id(&s.update_frequency);
        let help = "A check missed while Magnetite was closed runs the next time it opens.";
        row(ui, "How often", Some(help), &mut frequency, Frequency::from_id(&d.update_frequency), |ui, v| {
            let options: Vec<(Frequency, &str, &str)> = Frequency::ALL.iter().map(|f| (*f, f.label(), "")).collect();
            ui.add_enabled_ui(on, |ui| menu(ui, v, &options)).inner.on_disabled_hover_text(off)
        });
        if frequency.id() != s.update_frequency {
            s.update_frequency = frequency.id().to_owned();
        }
        if frequency == Frequency::Weekly {
            row(ui, "Day", Some("The day of the week to check."), &mut s.update_weekday, d.update_weekday, |ui, v| {
                const DAYS: [(u8, &str, &str); 7] = [
                    (0, "Monday", ""),
                    (1, "Tuesday", ""),
                    (2, "Wednesday", ""),
                    (3, "Thursday", ""),
                    (4, "Friday", ""),
                    (5, "Saturday", ""),
                    (6, "Sunday", ""),
                ];
                ui.add_enabled_ui(on, |ui| menu(ui, v, &DAYS)).inner.on_disabled_hover_text(off)
            });
        }
        if frequency != Frequency::Launch {
            let help = "The check waits until this time of day.";
            row(ui, "Time", Some(help), &mut s.update_hour, d.update_hour, |ui, v| {
                let names: Vec<String> = (0..24u32)
                    .map(|h| format!("From {}", crate::widgets::friendly_time(chrono::NaiveTime::from_hms_opt(h, 0, 0).unwrap_or_default())))
                    .collect();
                let mut options: Vec<(Option<u8>, &str, &str)> = vec![(None, "Any time", "")];
                options.extend((0..24u8).zip(&names).map(|(h, name)| (Some(h), name.as_str(), "")));
                ui.add_enabled_ui(on, |ui| menu(ui, v, &options)).inner.on_disabled_hover_text(off)
            });
        }
    });
}

fn status(ui: &mut Ui, updater: &Updater, pal: &Palette, request: &mut Option<Request>) {
    let check = |ui: &mut Ui, request: &mut Option<Request>, label: &str| {
        if button(ui, label).on_hover_text("Ask GitHub for the newest release").clicked() {
            *request = Some(Request::Check);
        }
    };
    match updater.state() {
        State::Idle => check(ui, request, "Check for updates"),
        State::Checking => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking for updates\u{2026}");
            });
        }
        State::UpToDate => {
            ui.horizontal(|ui| {
                check(ui, request, "Check again");
                ui.label(RichText::new("Magnetite is up to date.").color(pal.muted));
            });
        }
        State::Available(r) => {
            ui.label(RichText::new(format!("Magnetite {} is available", r.version)).font(theme::bold(14.0)));
            // The daily check may be running; installing waits for it.
            let checking = updater.busy();
            ui.horizontal(|ui| {
                let install = ui
                    .add_enabled_ui(!checking, |ui| primary_button(ui, "Install and restart"))
                    .inner
                    .on_hover_text(format!("Download {} and restart into the new version", updates::megabytes(r.size)))
                    .on_disabled_hover_text("Checking for a newer release first");
                if install.clicked() {
                    *request = Some(Request::Install);
                }
                if button(ui, "What's new").on_hover_text("Open the release notes on GitHub").clicked() {
                    *request = Some(Request::ReleaseNotes(*r));
                }
                if checking {
                    ui.spinner();
                }
            });
            notice(ui, "Everything is saved before Magnetite restarts.");
        }
        State::Downloading(r) => {
            let (got, total) = updater.progress().unwrap_or((0, r.size));
            let done = got >= total;
            let text = if done {
                "Installing\u{2026}".to_owned()
            } else {
                format!("Downloading {} of {}", updates::megabytes(got), updates::megabytes(total))
            };
            ui.add(egui::ProgressBar::new(got as f32 / total.max(1) as f32).desired_width(280.0).text(text));
            if !done && button(ui, "Cancel").clicked() {
                *request = Some(Request::Cancel);
            }
        }
        State::BackingUp(_) => {
            let (files, all_files, bytes, all_bytes) = updater.backup_progress().unwrap_or_default();
            let text = if all_files == 0 {
                "Backing up\u{2026}".to_owned()
            } else {
                format!("Backing up {} of {}", size_label(bytes), size_label(all_bytes))
            };
            let done = if all_bytes > 0 { bytes as f32 / all_bytes as f32 } else { files as f32 / all_files.max(1) as f32 };
            ui.add(egui::ProgressBar::new(done.clamp(0.0, 1.0)).desired_width(280.0).text(text));
            if button(ui, "Cancel").clicked() {
                *request = Some(Request::Cancel);
            }
        }
        State::GoingBack(version) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Putting back Magnetite {version}\u{2026}"));
            });
        }
        State::Installed(version) => {
            ui.label(format!("Magnetite {version} is installed. It opens as soon as this window has saved and closed."));
            if primary_button(ui, "Restart now").clicked() {
                *request = Some(Request::Restart);
            }
        }
        State::Failed(e) => {
            ui.add(egui::Label::new(RichText::new(e).color(pal.danger)).wrap());
            ui.horizontal(|ui| {
                check(ui, request, "Try again");
                if button(ui, "Open download page").on_hover_text(updates::releases_page()).clicked() {
                    *request = Some(Request::DownloadPage);
                }
            });
        }
    }
}
