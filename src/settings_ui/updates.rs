//! Settings > Updates: the version, checking for a new one, installing it,
//! and the opt-in automatic check and its schedule. The work happens in `crate::updates`.
use eframe::egui::{self, RichText, Ui};

use super::controls::{button, card, group, menu, notice, primary_button, row, switch_row};
use crate::model::Settings;
use crate::theme::{self, Palette};
use crate::updates::{self, Frequency, Release, State, Updater};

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
    schedule(ui, s, d);
    notice(
        ui,
        "A check asks GitHub for the newest release of Magnetite and sends nothing about you or your data. \
         Nothing is installed until you choose to. Each release is signed: Magnetite installs it only after \
         checking the signature, and keeps the version you have if anything goes wrong.",
    );
    request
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
