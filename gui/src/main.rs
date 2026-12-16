//! Retag desktop application entrypoint.

use std::process::ExitCode;

fn main() -> ExitCode {
    if let Err(e) = retag_gui::run_gui() {
        rfd::MessageDialog::new()
            .set_title("Retag")
            .set_description(format!("Не удалось открыть окно: {e}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
