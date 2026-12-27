#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! `glassalt` — Day 1 scaffold.
//! Day 2 will add the dedicated `WH_KEYBOARD_LL` hook thread and atomic
//! `Idle <-> AppCycle <-> WindowCycle` state machine.

mod hook;
mod icons;
mod overlay;
mod state;
mod windows;

use std::env;

#[derive(Debug, PartialEq, Eq)]
enum CliMode {
    Run,
    Try,
    Bench,
    Doctor,
    Version,
    Help,
}

fn parse_args<I, S>(args: I) -> Result<CliMode, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut mode = CliMode::Run;
    for arg in args.into_iter().skip(1) {
        match arg.as_ref() {
            "--try" => mode = CliMode::Try,
            "--bench" => mode = CliMode::Bench,
            "--doctor" => mode = CliMode::Doctor,
            "--version" | "-V" => mode = CliMode::Version,
            "--help" | "-h" => mode = CliMode::Help,
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(mode)
}

fn main() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        hook::HookHandle::request_reset();
        default_hook(info);
    }));

    let mode = match parse_args(env::args()) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("glassalt: {err}");
            std::process::exit(2);
        }
    };

    match mode {
        CliMode::Version => println!("glassalt {}", env!("CARGO_PKG_VERSION")),
        CliMode::Help => {
            println!("glassalt {}", env!("CARGO_PKG_VERSION"));
            println!("Usage: glassalt [--try | --bench | --doctor | --version | --help]");
        }
        CliMode::Try => {
            println!("glassalt --try: zero-write mode scaffolded (hook thread lands in Day 2).");
        }
        CliMode::Bench => {
            println!("glassalt --bench: harness scaffolded (QPC + RAM lands in Day 7).");
        }
        CliMode::Doctor => {
            println!("glassalt --doctor: diagnostics scaffolded (hook/DPI/UIPI lands in Day 6).");
        }
        CliMode::Run => {
            println!(
                "glassalt {}: Day 1 scaffold ready.",
                env!("CARGO_PKG_VERSION")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_flags() {
        assert_eq!(parse_args(["glassalt"]), Ok(CliMode::Run));
        assert_eq!(parse_args(["glassalt", "--try"]), Ok(CliMode::Try));
        assert_eq!(parse_args(["glassalt", "--bench"]), Ok(CliMode::Bench));
        assert_eq!(parse_args(["glassalt", "--doctor"]), Ok(CliMode::Doctor));
        assert_eq!(parse_args(["glassalt", "--version"]), Ok(CliMode::Version));
        assert_eq!(parse_args(["glassalt", "-h"]), Ok(CliMode::Help));
    }

    #[test]
    fn rejects_unknown_flag() {
        assert!(parse_args(["glassalt", "--bogus"]).is_err());
    }
}
