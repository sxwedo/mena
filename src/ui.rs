//! Small terminal-output helpers shared by the mena binary and controller.

use std::fmt::Display;
use std::io::{IsTerminal, stderr, stdout};
use std::process::ExitCode;

use anstyle::{AnsiColor, Style};
use anyhow::{Result, bail};

fn styled(value: &str, color: AnsiColor, stderr_output: bool) -> String {
    let is_tty = if stderr_output {
        stderr().is_terminal()
    } else {
        stdout().is_terminal()
    };
    let color_ok = is_tty
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("TERM").is_none_or(|t| t != "dumb");
    if color_ok {
        let style = Style::new().fg_color(Some(anstyle::Color::Ansi(color)));
        format!("{style}{value}{style:#}")
    } else {
        value.to_owned()
    }
}

/// Print a neutral status message.
pub fn info(message: impl Display) {
    println!("{} {message}", styled("mena:", AnsiColor::Cyan, false));
}

/// Print a successful operation message.
pub fn success(message: impl Display) {
    println!("{} {message}", styled("done:", AnsiColor::Green, false));
}

/// Convert a result into a conventional process exit code.
#[must_use]
pub fn exit_code(result: Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!(
                "{} {error:#}",
                styled("error:", AnsiColor::Red, true),
                error = err
            );
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn validate_filter(
    domain: &str,
    label: &str,
    value: Option<&str>,
    supported: &[&str],
    case_insensitive: bool,
) -> Result<()> {
    if let Some(value) = value
        && !supported.iter().any(|c| {
            if case_insensitive {
                c.eq_ignore_ascii_case(value)
            } else {
                *c == value
            }
        })
    {
        bail!(
            "unsupported {domain} {label} `{value}`; available: {}",
            supported.join(", ")
        );
    }
    Ok(())
}
