use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Open an existing file at a one-based line when the selected editor supports it.
///
/// # Errors
///
/// Returns an error if `path` cannot be resolved as a regular file or the editor fails.
pub fn open_file_at_line(path: &Path, line: usize) -> Result<()> {
    open_with_editor(path, line, false)
}

/// Edit an existing file at a one-based line, preferring a terminal editor.
///
/// # Errors
///
/// Returns an error if `path` cannot be resolved as a regular file or the editor fails.
pub fn edit_file_at_line(path: &Path, line: usize) -> Result<()> {
    open_with_editor(path, line, true)
}

/// Open a directory without treating editor arguments as an executable name.
///
/// # Errors
///
/// Returns an error if `path` is not a directory or launching the opener fails.
pub fn open_directory(path: &Path) -> Result<()> {
    let path = path
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", path.display()))?;
    if !path.is_dir() {
        bail!("not a directory: {}", path.display());
    }
    if let Some((prog, args)) = configured_editor()? {
        return run_command(Command::new(&prog).args(args).arg(&path), &prog);
    }
    open_with_os(&path, true)
}

fn open_with_editor(path: &Path, line: usize, prefer_terminal: bool) -> Result<()> {
    let path = path
        .canonicalize()
        .with_context(|| format!("failed to resolve file {}", path.display()))?;
    if !path.is_file() {
        bail!("path is not a regular file: {}", path.display());
    }
    if let Some((prog, args)) = configured_editor()? {
        return run_command(
            Command::new(&prog).args(editor_arguments(&prog, &args, &path, line)),
            &prog,
        );
    }
    let candidates = if prefer_terminal {
        ["nvim", "vim", "vi", "code", "cursor"]
    } else {
        ["code", "cursor", "nvim", "vim", "vi"]
    };
    for prog in candidates {
        match Command::new(prog)
            .args(editor_arguments(prog, &[], &path, line))
            .status()
        {
            Ok(st) if st.success() => return Ok(()),
            Ok(st) => bail!("{prog} exited with status {st}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("failed to start {prog} for {}", path.display()));
            }
        }
    }
    open_with_os(&path, false)
}

fn open_with_os(path: &Path, is_dir: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    let (prog, prefix): (&str, &[&str]) = ("open", &[]);
    #[cfg(target_os = "windows")]
    let (prog, prefix): (&str, &[&str]) = if is_dir {
        ("explorer.exe", &[])
    } else {
        ("cmd", &["/c", "start", ""])
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let (prog, prefix): (&str, &[&str]) = ("xdg-open", &[]);
    #[cfg(not(target_os = "windows"))]
    let _ = is_dir;
    run_command(Command::new(prog).args(prefix).arg(path), prog)
}

fn run_command(command: &mut Command, program: &str) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("failed to start `{program}`"))?;
    if !status.success() {
        bail!("`{program}` exited with status {status}");
    }
    Ok(())
}

fn configured_editor() -> Result<Option<(String, Vec<String>)>> {
    for var in ["VISUAL", "EDITOR"] {
        let Some(cfg) = std::env::var_os(var) else {
            continue;
        };
        let parts = shlex::split(&cfg.to_string_lossy())
            .with_context(|| format!("{var} contains invalid shell-style quoting"))?;
        if let Some((prog, args)) = parts.split_first() {
            return Ok(Some((prog.clone(), args.to_vec())));
        }
    }
    Ok(None)
}

fn editor_arguments(
    program: &str,
    arguments: &[String],
    path: &Path,
    line: usize,
) -> Vec<OsString> {
    let name = Path::new(program)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    let mut argv: Vec<OsString> = arguments.iter().map(OsString::from).collect();
    match name.as_str() {
        "code" | "code-insiders" | "cursor" => {
            argv.extend([
                "--wait".into(),
                "--goto".into(),
                format!("{}:{line}:1", path.display()).into(),
            ]);
        }
        "vim" | "nvim" | "vi" | "view" => argv.extend([format!("+{line}").into(), path.into()]),
        "nano" => argv.extend([format!("+{line},1").into(), path.into()]),
        "emacs" | "emacsclient" => argv.extend([format!("+{line}:1").into(), path.into()]),
        "hx" | "helix" | "zed" | "subl" | "sublime_text" => {
            argv.push(format!("{}:{line}:1", path.display()).into());
        }
        "idea" | "webstorm" | "pycharm" | "rustrover" => {
            argv.extend(["--line".into(), line.to_string().into(), path.into()]);
        }
        _ => argv.push(path.into()),
    }
    argv
}

#[cfg(test)]
mod tests;
