//! The voice connection test's window, in a test build only (issue #3364,
//! `aurora_voice::test_mode`): which way of connecting is tried now, how the
//! others ended, and the folder of the report to send.

use super::widgets::{self, ActionKind, Floater};
use crate::theme::Palette;
use aurora_voice::test_mode::{AttemptResult, Phase, Snapshot, Variant};
use egui::{RichText, Vec2};

/// The window's id.
pub const WINDOW: &str = "voice_test";

/// What the window asks of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    OpenFolder,
    /// The whole round again.
    Again,
    /// This variant alone.
    Alone(Variant),
}

#[derive(Default)]
pub struct VoiceTestUi {
    /// Closed by the user; a new outcome opens it again.
    closed: bool,
    /// The outcome last shown.
    outcome: Option<Phase>,
    /// The folder could not be opened.
    pub folder_error: bool,
}

/// Results of a round to look at without a voice server (demo mode).
pub fn sample() -> Snapshot {
    Snapshot {
        phase: Phase::Trying(Variant::Trickle),
        results: vec![
            (Variant::Baseline, AttemptResult::NoAnswer),
            (Variant::PlainSocket, AttemptResult::NoAnswer),
            (Variant::Trickle, AttemptResult::Running),
        ],
        forced: None,
    }
}

fn way(v: Variant) -> &'static str {
    match v {
        Variant::Baseline => aurora_i18n::tr!("voice-test-way-baseline"),
        Variant::PlainSocket => aurora_i18n::tr!("voice-test-way-plain-socket"),
        Variant::Trickle => aurora_i18n::tr!("voice-test-way-trickle"),
        Variant::SinglePath => aurora_i18n::tr!("voice-test-way-single-path"),
        Variant::PeerPriority => aurora_i18n::tr!("voice-test-way-peer-priority"),
        Variant::NetworkInfo => aurora_i18n::tr!("voice-test-way-network-info"),
        Variant::NominateEarly => aurora_i18n::tr!("voice-test-way-nominate-early"),
        Variant::ShortCredentials => aurora_i18n::tr!("voice-test-way-short-credentials"),
        Variant::All => aurora_i18n::tr!("voice-test-way-all"),
    }
}

fn result_text(p: &Palette, r: AttemptResult) -> (&'static str, egui::Color32) {
    match r {
        AttemptResult::Running => (aurora_i18n::tr!("voice-test-result-running"), p.ink),
        AttemptResult::Connected => (aurora_i18n::tr!("voice-test-result-connected"), p.success),
        AttemptResult::NoAnswer => (aurora_i18n::tr!("voice-test-result-no-answer"), p.danger),
        AttemptResult::Incomplete => (aurora_i18n::tr!("voice-test-result-incomplete"), p.danger),
        AttemptResult::NotTried => (aurora_i18n::tr!("voice-test-result-not-tried"), p.muted),
        AttemptResult::Interrupted => (aurora_i18n::tr!("voice-test-result-interrupted"), p.muted),
    }
}

/// The line that says where the test stands.
fn status(s: &Snapshot) -> String {
    let total = Variant::ROUND.len().to_string();
    let number = |v: Variant| v.number().to_string();
    match s.phase {
        Phase::Idle => aurora_i18n::tr!("voice-test-idle").to_owned(),
        Phase::Waiting(v) => aurora_i18n::tr!("voice-test-waiting", number = number(v), total = total),
        Phase::Trying(v) => aurora_i18n::tr!("voice-test-trying", number = number(v), total = total),
        Phase::Connected(v) => aurora_i18n::tr!("voice-test-connected", number = number(v), total = total),
        Phase::Failed if s.results.iter().any(|(_, r)| *r == AttemptResult::NotTried) => {
            aurora_i18n::tr!("voice-test-not-reached").to_owned()
        }
        Phase::Failed => match s.forced {
            Some(v) => aurora_i18n::tr!("voice-test-failed-alone", number = number(v)),
            None => aurora_i18n::tr!("voice-test-failed", total = total),
        },
    }
}

impl VoiceTestUi {
    /// Draws the window. `choose` adds a button to each way, to try it alone.
    pub fn show(&mut self, ctx: &egui::Context, p: &Palette, s: &Snapshot, choose: bool) -> Option<Action> {
        let outcome = matches!(s.phase, Phase::Connected(_) | Phase::Failed).then_some(s.phase);
        if outcome.is_some() && outcome != self.outcome {
            self.closed = false;
        }
        if !matches!(s.phase, Phase::Idle) {
            self.outcome = outcome;
        }
        if self.closed {
            return None;
        }
        // the test advances on the voice thread
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let mut action = None;
        let mut open = true;
        let title = aurora_i18n::tr!("voice-test-title").to_owned();
        let mut floater = Floater::new(WINDOW, title, egui::pos2(380.0, 140.0), Vec2::new(430.0, 480.0));
        floater.min_size = Vec2::new(360.0, 300.0);
        floater.show(ctx, p, &mut open, |ui| {
            crate::ui::scroll_area::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| self.content(ui, p, s, choose, &mut action));
        });
        self.closed = !open;
        action
    }

    fn content(&self, ui: &mut egui::Ui, p: &Palette, s: &Snapshot, choose: bool, action: &mut Option<Action>) {
        let color = match s.phase {
            Phase::Connected(_) => p.success,
            Phase::Failed => p.danger,
            _ => p.ink,
        };
        ui.label(RichText::new(status(s)).size(14.0).strong().color(color));
        let note = if matches!(s.phase, Phase::Connected(_) | Phase::Failed) {
            aurora_i18n::tr!("voice-test-send")
        } else {
            aurora_i18n::tr!("voice-test-hint")
        };
        ui.label(RichText::new(note).size(12.5).color(p.muted));
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let label = aurora_i18n::tr!("voice-test-open-folder");
            let width = widgets::action_button_fit(ui, "", label).max(190.0);
            if widgets::primary_button_sized(ui, p, label, Vec2::new(width, 30.0)).clicked() {
                *action = Some(Action::OpenFolder);
            }
            let again = aurora_i18n::tr!("voice-test-again");
            if widgets::action_button(ui, p, "refresh", again, ActionKind::Flat, Vec2::new(0.0, 30.0)).clicked() {
                *action = Some(Action::Again);
            }
        });
        if self.folder_error {
            ui.label(
                RichText::new(aurora_i18n::tr!("voice-test-folder-error"))
                    .size(12.5)
                    .color(p.danger),
            );
        }
        ui.add_space(6.0);
        for v in Variant::ROUND {
            ui.horizontal(|ui| {
                ui.set_min_height(26.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if choose {
                        let alone = aurora_i18n::tr!("voice-test-alone");
                        let clicked = ui
                            .push_id(v, |ui| {
                                widgets::action_button(ui, p, "", alone, ActionKind::Flat, Vec2::new(0.0, 22.0)).clicked()
                            })
                            .inner;
                        if clicked {
                            *action = Some(Action::Alone(v));
                        }
                    }
                    if let Some((_, r)) = s.results.iter().find(|(tried, _)| *tried == v) {
                        let (text, color) = result_text(p, *r);
                        ui.label(RichText::new(text).size(12.5).color(color));
                    }
                    // the name takes what is left, shortened if it must
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let name = RichText::new(format!("{}. {}", v.number(), way(v))).size(12.5).color(p.ink);
                        ui.add(egui::Label::new(name).truncate());
                    });
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_keeps_its_size() {
        crate::ui::widgets::steady_tests::assert_window_steady(
            WINDOW,
            &[Vec2::new(430.0, 480.0), Vec2::new(520.0, 520.0)],
            // the rows below it scroll when the text is large
            aurora_i18n::tr!("voice-test-open-folder"),
            VoiceTestUi::default,
            |ui, ctx, p| {
                ui.show(ctx, p, &sample(), true);
            },
        );
    }

    #[test]
    fn the_end_of_a_round_says_which_end() {
        let mut s = sample();
        let total = Variant::ROUND.len().to_string();
        let total = total.as_str();
        s.phase = Phase::Connected(Variant::PlainSocket);
        assert_eq!(status(&s), aurora_i18n::tr!("voice-test-connected", number = "2", total = total));
        s.phase = Phase::Failed;
        assert_eq!(status(&s), aurora_i18n::tr!("voice-test-failed", total = total));
        s.forced = Some(Variant::All);
        assert_eq!(status(&s), aurora_i18n::tr!("voice-test-failed-alone", number = total));
        s.results.push((Variant::SinglePath, AttemptResult::NotTried));
        assert_eq!(status(&s), aurora_i18n::tr!("voice-test-not-reached"));
    }
}
