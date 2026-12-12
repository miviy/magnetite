//! Settings > Updates: the version, checking for a new one, installing it,
//! and the opt-in daily check. The work happens in `crate::updates`.
use eframe::egui::{self, RichText, Ui};

use super::controls::{button, group, notice, primary_button, switch_row};
use crate::model::Settings;
use crate::theme::{self, Palette};
use crate::updates::{self, Release, State, Updater};

/// A button pressed on the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Request {
    Check,
    Install,
    Cancel,
    Restart,
    ReleaseNotes(Release),
    DownloadPage,
}

pub(super) fn page(ui: &mut Ui, s: &mut Settings, d: &Settings, updater: &Updater, pal: &Palette) -> Option<Request> {
    let mut request = None;
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Magnetite").font(theme::bold(16.0)));
        ui.label(RichText::new(env!("CARGO_PKG_VERSION")).color(pal.muted));
    });
    ui.add_space(4.0);
    if let Some(why) = updates::unavailable() {
        notice(ui, why);
        if button(ui, "Open download page").on_hover_text(updates::releases_page()).clicked() {
            request = Some(Request::DownloadPage);
        }
        return request;
    }
    status(ui, updater, pal, &mut request);

    group(ui, "Automatic check", |ui| {
        let help = "While Magnetite is open, ask once a day whether a new version is out. Nothing installs without you.";
        switch_row(ui, "Check once a day", Some(help), &mut s.check_for_updates, d.check_for_updates);
    });
    notice(
        ui,
        "A check asks GitHub for the newest release of Magnetite and sends nothing about you or your data. \
         Nothing is installed until you choose to. Each release is signed: Magnetite installs it only after \
         checking the signature, and keeps the version you have if anything goes wrong.",
    );
    request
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
        State::Installed(r) => {
            ui.label(format!("Magnetite {} is installed. It opens as soon as this window has saved and closed.", r.version));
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
