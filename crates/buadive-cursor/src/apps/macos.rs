//! Application folders and the `open` command.
use super::{home, is_self_app_name, AppCatalog, InstalledApp};
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Finder lives outside the application folders.
pub(super) const BUILTINS: &[(&str, &str)] = &[("Finder", "/System/Library/CoreServices/Finder.app")];

fn app_folders() -> [PathBuf; 3] {
    ["/Applications".into(), "/System/Applications".into(), home().join("Applications")]
}

pub(super) fn scan_installed(map: &mut HashMap<String, InstalledApp>) {
    fn scan(dir: &Path, depth: usize, map: &mut HashMap<String, InstalledApp>) {
        for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) {
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                if is_self_app_name(name) || name.to_ascii_lowercase().contains("uninstall") {
                    continue;
                }
                map.entry(name.to_ascii_lowercase()).or_insert_with(|| InstalledApp {
                    name: name.to_string(),
                    launch_target: path.to_string_lossy().into_owned(),
                    source: "applications".to_string(),
                });
            } else if depth < 2 && path.is_dir() {
                scan(&path, depth + 1, map);
            }
        }
    }
    for folder in app_folders() {
        scan(&folder, 0, map);
    }
}

/// Includes the Windows names people may still use.
pub(super) fn alias(query: &str) -> Option<&'static str> {
    Some(match query {
        "calc" => "Calculator",
        "explorer" | "file explorer" | "files" => "Finder",
        "notepad" => "TextEdit",
        "chrome" => "Google Chrome",
        "edge" => "Microsoft Edge",
        "settings" | "windows settings" | "system preferences" | "control panel" => "System Settings",
        "cmd" | "command prompt" | "powershell" => "Terminal",
        "task manager" => "Activity Monitor",
        "vscode" | "vs code" => "Visual Studio Code",
        _ => return None,
    })
}

const PRIVATE_BROWSERS: &[(&str, &[&str], &str)] = &[
    ("Google Chrome", &["--incognito", "--new-window"], "Chrome Incognito"),
    ("Microsoft Edge", &["--inprivate", "--new-window"], "Edge InPrivate"),
    ("Brave Browser", &["--incognito", "--new-window"], "Brave Private"),
    ("Firefox", &["-private-window"], "Firefox Private"),
];

pub(super) fn open_private(url: &str) -> Result<Option<&'static str>> {
    for (app, flags, label) in PRIVATE_BROWSERS {
        if let Some(path) = app_folders().iter().map(|f| f.join(format!("{app}.app"))).find(|p| p.exists()) {
            // A new instance hands the flags to the browser that is already running.
            run(Command::new("/usr/bin/open").arg("-na").arg(path).arg("--args").args(*flags).arg(url))?;
            return Ok(Some(label));
        }
    }
    Ok(None)
}

pub(super) fn shell_execute(target: &str, args: Option<&str>) -> Result<()> {
    let is_url = target.contains("://") || ["mailto:", "x-apple."].iter().any(|p| target.starts_with(p));
    let is_app = target.ends_with(".app") || !(is_url || Path::new(target).exists());
    let mut open = Command::new("/usr/bin/open");
    if !is_app {
        return run(open.arg(target));
    }
    open.arg("-a").arg(target);
    if let Some(args) = args.map(str::trim).filter(|a| !a.is_empty()) {
        let path = AppCatalog::resolve_known_path(args);
        if path.exists() {
            open.arg(path);
        } else if args.contains("://") && !args.contains(' ') {
            open.arg(args);
        } else {
            open.arg("--args").args(args.split_whitespace());
        }
    }
    run(&mut open)
}

/// Graceful quit via AppleScript `quit` (same semantics as `NSRunningApplication::terminate`).
/// Does not force-quit; the app may still show its own unsaved-document sheet.
pub(super) fn quit_running_app(app_name: &str) -> Result<()> {
    let name = app_name.trim();
    if name.is_empty() {
        bail!("app name is empty");
    }
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("tell application \"{escaped}\" to quit");
    let out = Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .context("failed to run AppleScript quit")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // Fallback: quit by process name through System Events (covers some bundle mismatches).
        let fallback = format!(
            "tell application \"System Events\" to set procs to (every process whose name is \"{escaped}\" or name contains \"{escaped}\")\n\
             if (count of procs) > 0 then repeat with p in procs\ntry\nquit p\nend try\nend repeat\n\
             else error \"No running process named {escaped}\"\nend if"
        );
        let out2 = Command::new("/usr/bin/osascript")
            .args(["-e", &fallback])
            .output()
            .context("failed to run System Events quit")?;
        if !out2.status.success() {
            bail!(
                "{}",
                if err.is_empty() {
                    String::from_utf8_lossy(&out2.stderr).trim().to_string()
                } else {
                    err
                }
            );
        }
    }
    Ok(())
}

fn run(command: &mut Command) -> Result<()> {
    let out = command.output().context("failed to run the macOS open command")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}
