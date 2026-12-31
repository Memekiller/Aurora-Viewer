//! The voice connection test's window in the app (`ui/voice_test.rs`): a
//! test build, or `AURORA_VOICE_TEST` (issue #3364).

use super::*;
use crate::ui::voice_test::Action;

impl App {
    pub(super) fn voice_test_window(&mut self, ctx: &egui::Context, p: &crate::theme::Palette) {
        let Some(test) = self.voice.test().cloned() else { return };
        let variable = std::env::var_os("AURORA_VOICE_TEST");
        let snapshot = if self.demo && variable.as_ref().is_some_and(|v| v == "demo") {
            crate::ui::voice_test::sample()
        } else {
            test.snapshot()
        };
        match self.voice_test_ui.show(ctx, p, &snapshot, variable.is_some()) {
            Some(Action::OpenFolder) => {
                let opened = crate::logging::open_directory(test.folder());
                if let Err(e) = &opened {
                    log::warn!("voice test: cannot open the report's folder: {e}");
                }
                self.voice_test_ui.folder_error = opened.is_err();
            }
            Some(Action::Again) => self.voice.test_again(None),
            Some(Action::Alone(variant)) => self.voice.test_again(Some(variant)),
            None => {}
        }
    }
}
