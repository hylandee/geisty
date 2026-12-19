//! The `geisty` binary: command-line parsing and app start-up.

use std::process::ExitCode;

#[expect(
    clippy::print_stderr,
    reason = "start-up errors are reported on the terminal"
)]
fn main() -> ExitCode {
    match geisty_gui::mac::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("geisty: {message}");
            ExitCode::FAILURE
        }
    }
}
