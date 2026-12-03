//! The small things each OS does its own way: folders, dialogs, the browser, the
//! editor, env scripts and the clock.

use crate::proc;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Where the single-instance lock lives. Fixed: TMPDIR differs between Finder
/// and terminal launches.
pub fn cache_dir() -> PathBuf {
    let dir = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        home().map(|h| h.join("Library/Caches"))
    };
    dir.filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir)
}

/// The app's own folder, used for the workspace of a fresh install.
pub fn data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Project Hangar"))
    } else {
        Some(home()?.join("Library/Application Support/Project Hangar"))
    }
}

/// Local time as HH:MM:SS.
#[cfg(unix)]
pub fn clock() -> String {
    // SAFETY: localtime_r only fills the tm we pass.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

#[cfg(windows)]
pub fn clock() -> String {
    // SAFETY: GetLocalTime only fills the struct we pass.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

/// Opens an http(s) URL in the default browser.
pub fn open_url(url: &str) {
    if cfg!(windows) {
        let _ = proc::command("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    } else {
        let _ = Command::new("open").arg(url).status();
    }
}

/// Shows a file in Finder / Explorer.
pub fn reveal(path: &Path) {
    if cfg!(windows) {
        let _ = Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    } else {
        let _ = Command::new("open").arg("-R").arg(path).status();
    }
}

/// Native folder picker; None when cancelled.
#[cfg(not(windows))]
pub fn pick_folder() -> Option<String> {
    let out = Command::new("osascript")
        .args(["-e", "POSIX path of (choose folder with prompt \"Choose a project folder\")"])
        .output()
        .ok()?;
    if !out.status.success() { return None; }
    Some(String::from_utf8_lossy(&out.stdout).trim().trim_end_matches('/').to_string())
}

#[cfg(windows)]
pub fn pick_folder() -> Option<String> {
    rfd::FileDialog::new().set_title("Choose a project folder").pick_folder().map(|p| p.display().to_string())
}

/// Native alert; a GUI launch has no visible stderr.
#[cfg(not(windows))]
pub fn alert(title: &str, message: &str) {
    eprintln!("{title}: {message}");
    let _ = Command::new("osascript")
        .args([
            "-e", "on run argv",
            "-e", "display alert (item 1 of argv) message (item 2 of argv) as critical",
            "-e", "end run",
            title, message,
        ])
        .status();
}

#[cfg(windows)]
pub fn alert(title: &str, message: &str) {
    eprintln!("{title}: {message}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(message)
        .show();
}

/// The command that runs a project's env script: by extension on Windows
/// (PowerShell, batch, or Git Bash for shell scripts), bash elsewhere.
#[cfg(not(windows))]
pub fn script_command(script: &Path) -> Command {
    let mut cmd = Command::new("bash");
    cmd.arg(script);
    cmd
}

#[cfg(windows)]
pub fn script_command(script: &Path) -> Command {
    let ext = script.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "ps1" => {
            let mut cmd = proc::command("powershell.exe");
            cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(script);
            cmd
        }
        "cmd" | "bat" => {
            let mut cmd = proc::command("cmd.exe");
            cmd.args(["/d", "/c"]).arg(script);
            cmd
        }
        _ => {
            // Git Bash by path: the `bash` on PATH is often WSL's, which can't read C:\ paths.
            let git_bash = ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"].iter()
                .filter_map(std::env::var_os)
                .flat_map(|d| [PathBuf::from(&d).join("Git/bin/bash.exe"), PathBuf::from(&d).join("Programs/Git/bin/bash.exe")])
                .find(|p| p.is_file());
            let mut cmd = proc::command(&git_bash.map(|p| p.display().to_string()).unwrap_or_else(|| "bash.exe".into()));
            cmd.arg(script.display().to_string().replace('\\', "/"));
            cmd
        }
    }
}

/// Shell script that opens `file` (at a line) in `editor`.
pub fn editor_script(editor: &str, custom: &str, file: &str, line: u32, col: u32) -> String {
    let at = if line > 0 { format!("{file}:{line}:{col}") } else { file.to_string() };
    let (file_q, at_q) = (proc::quote(file), proc::quote(&at));
    let line_s = line.max(1).to_string();
    let custom = || custom.replace("{file}", &file_q).replace("{line}", &line_s).replace("{col}", &col.to_string());
    if cfg!(windows) {
        let explorer = format!("explorer {}", proc::quote(&file.replace('/', "\\")));
        match editor {
            "cursor" => format!("cursor -g {at_q}"),
            "code" => format!("code -g {at_q}"),
            "zed" => format!("zed {at_q}"),
            "webstorm" => format!("webstorm --line {line_s} {file_q}"),
            "idea" => format!("idea --line {line_s} {file_q}"),
            "finder" => explorer,
            "custom" => custom(),
            _ => format!(
                "where cursor >nul 2>nul && (cursor -g {at_q}) || (where code >nul 2>nul && (code -g {at_q}) || {explorer})"
            ),
        }
    } else {
        match editor {
            "cursor" => format!("exec cursor -g {at_q}"),
            "code" => format!("exec code -g {at_q}"),
            "zed" => format!("exec zed {at_q}"),
            "webstorm" => format!("exec webstorm --line {line_s} {file_q} 2>/dev/null || exec open -a WebStorm {file_q}"),
            "idea" => format!("exec idea --line {line_s} {file_q} 2>/dev/null || exec open -a 'IntelliJ IDEA' {file_q}"),
            "finder" => format!("exec open {file_q}"),
            "custom" => custom(),
            _ => format!(
                "if command -v cursor >/dev/null 2>&1; then exec cursor -g {at_q}; fi; \
                 if command -v code >/dev/null 2>&1; then exec code -g {at_q}; fi; \
                 exec open {file_q}"
            ),
        }
    }
}
