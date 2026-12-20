//! The `geisty` binary: command-line parsing and app start-up.

use std::ffi::OsString;
use std::process::ExitCode;

use geisty_gui::load::Source;

const USAGE: &str = "usage: geisty [FILE.csv | -]

Opens FILE.csv (a new file if it doesn't exist yet), or CSV from standard
input with `-`. With no argument, opens an empty sheet.";

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Args {
    Open(Source),
    Help,
    Version,
}

fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut source = None;
    for arg in args {
        let parsed = match arg.to_str() {
            Some("-h" | "--help") => return Ok(Args::Help),
            Some("-V" | "--version") => return Ok(Args::Version),
            Some("-") => Source::Stdin,
            Some(flag) if flag.starts_with('-') => return Err(format!("unknown option {flag}")),
            _ => Source::File(arg.into()),
        };
        if source.replace(parsed).is_some() {
            return Err("only one file can be opened at a time (for now)".to_owned());
        }
    }
    Ok(Args::Open(source.unwrap_or(Source::New)))
}

#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "a command-line program reports on the terminal"
)]
fn main() -> ExitCode {
    let source = match parse(std::env::args_os().skip(1)) {
        Ok(Args::Open(source)) => source,
        Ok(Args::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Args::Version) => {
            println!("geisty {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("geisty: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match geisty_gui::mac::run(source) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("geisty: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(list.iter().map(OsString::from))
    }

    #[test]
    fn parses_sources() {
        assert_eq!(args(&[]), Ok(Args::Open(Source::New)));
        assert_eq!(args(&["-"]), Ok(Args::Open(Source::Stdin)));
        assert_eq!(
            args(&["data.csv"]),
            Ok(Args::Open(Source::File("data.csv".into())))
        );
    }

    #[test]
    fn parses_flags_and_rejects_the_rest() {
        assert_eq!(args(&["--help"]), Ok(Args::Help));
        assert_eq!(args(&["-V"]), Ok(Args::Version));
        assert!(args(&["--wait"]).is_err());
        assert!(args(&["a.csv", "b.csv"]).is_err());
    }
}
