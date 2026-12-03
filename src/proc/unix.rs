//! macOS: openpty + `zsh -lc`, process groups, signals and lsof.

use super::{Listener, PtyChild, Target};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A command (git, bash, …) started from the app.
pub fn command(program: &str) -> Command {
    Command::new(program)
}

/// `script` run by the user's login shell (so PATH matches their terminal).
pub fn shell(script: &str) -> Command {
    let mut cmd = Command::new("zsh");
    cmd.args(["-lc", script]);
    cmd
}

/// Quotes a value for use inside a `shell` script.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Runs `zsh -lc <script>` with a pseudo-terminal as stdin/stdout/stderr, in its
/// own process group (so the whole npm → ng tree can be signalled at once), in `cwd`.
///
/// A terminal and not pipes: ng/webpack only print progress and colours to a tty,
/// and stdin must stay open (with /dev/null as stdin, ng exits right after the
/// npm banner).
pub fn spawn_in_pty(cwd: &Path, script: &str, cols: u16, rows: u16) -> io::Result<PtyChild> {
    // `cd` inside the script too: a login profile may change folders.
    let script = format!("cd {} && {script}", quote(&cwd.display().to_string()));
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: openpty fills two fds on success; we own them from here on.
    let rc = unsafe {
        libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size)
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    // Neither end may leak into other children; the slave is dup2'ed onto 0/1/2.
    set_cloexec(&master)?;
    set_cloexec(&slave)?;

    let mut cmd = shell(&script);
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .process_group(0);
    let mut child = cmd.spawn()?;
    // Dropping the Command closes our copies of the slave: once the child side is
    // gone too, reading the master ends (EIO) instead of blocking forever.
    drop(cmd);
    Ok(PtyChild {
        pid: child.id(),
        output: Box::new(File::from(master)),
        wait: Box::new(move || child.wait().ok().and_then(|s| s.code())),
    })
}

fn set_cloexec(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: plain fcntl on an fd we own.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// SIGTERM to each target, wait up to `grace` for all of them to be gone, then
/// SIGKILL whatever is left. Targets are process groups (`Group`) or single
/// processes (`Pid`). Blocks until done.
pub fn terminate(targets: &[Target], grace: Duration) {
    let alive = |t: &Target| unsafe { libc::kill(raw(*t), 0) } == 0;
    for t in targets {
        unsafe { libc::kill(raw(*t), libc::SIGTERM) };
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && targets.iter().any(alive) {
        thread::sleep(Duration::from_millis(100));
    }
    for t in targets.iter().filter(|t| alive(t)) {
        unsafe { libc::kill(raw(*t), libc::SIGKILL) };
    }
}

fn raw(t: Target) -> libc::pid_t {
    match t {
        Target::Group(p) => -(p as libc::pid_t),
        Target::Pid(p) => p as libc::pid_t,
    }
}

/// Is `pid` one of the processes we started (`owned` leaders) or their children?
pub fn belongs_to(pid: u32, owned: &[u32]) -> bool {
    // SAFETY: getpgid only reads process info.
    let g = unsafe { libc::getpgid(pid as libc::pid_t) };
    g > 0 && owned.contains(&(g as u32))
}

/// Working directory of a process (via lsof), to tell a project's dev server
/// started from a terminal from an unrelated app on the same port.
pub fn cwd_of(pid: u32) -> Option<std::path::PathBuf> {
    let out = Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix('n')).map(std::path::PathBuf::from)
}

/// Who listens on `port` (via lsof).
pub fn listeners(port: u16) -> Vec<Listener> {
    let Ok(out) = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"])
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    parse_lsof(&String::from_utf8_lossy(&out.stdout))
}

/// `lsof -Fpc` output: a `p<pid>` line, then `c<command>` for that process.
fn parse_lsof(raw: &str) -> Vec<Listener> {
    let mut found = Vec::new();
    let mut pid = None;
    for line in raw.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(c), Some(p)) = (line.strip_prefix('c'), pid) {
            if !found.iter().any(|l: &Listener| l.pid == p) {
                found.push(Listener { pid: p, command: c.to_string() });
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::GRACE;
    use std::io::Read;

    #[test]
    fn parses_lsof_fields() {
        let raw = "p123\ncnode\np456\ncPython\np123\ncnode\n";
        assert_eq!(parse_lsof(raw), vec![
            Listener { pid: 123, command: "node".into() },
            Listener { pid: 456, command: "Python".into() },
        ]);
        assert_eq!(cwd_of(std::process::id()), std::env::current_dir().ok(), "own cwd via lsof");
    }

    #[test]
    fn pty_child_sees_a_terminal_and_output_ends_on_exit() {
        let mut p = spawn_in_pty(Path::new("/"), "[ -t 0 ] && [ -t 1 ] && echo tty-ok; stty size", 120, 30).unwrap();
        let mut out = String::new();
        let _ = p.output.read_to_string(&mut out); // ends with EIO once the child is gone
        assert_eq!((p.wait)(), Some(0));
        assert!(out.contains("tty-ok"), "{out:?}");
        assert!(out.contains("30 120"), "{out:?}");
    }

    #[test]
    fn terminate_stops_a_group_that_ignores_nothing() {
        let p = spawn_in_pty(Path::new("/"), "sleep 30 & sleep 30; wait", 80, 24).unwrap();
        let pid = p.pid;
        let t0 = Instant::now();
        terminate(&[Target::Group(pid)], GRACE);
        (p.wait)();
        assert!(t0.elapsed() < GRACE, "SIGTERM should be enough here");
        assert_ne!(unsafe { libc::kill(-(pid as i32), 0) }, 0, "group gone");
    }

    #[test]
    fn terminate_escalates_to_sigkill() {
        let p = spawn_in_pty(Path::new("/"), "trap '' TERM; sleep 30", 80, 24).unwrap();
        let pid = p.pid;
        thread::sleep(Duration::from_millis(300)); // let the trap install
        terminate(&[Target::Group(pid)], Duration::from_millis(500));
        (p.wait)();
        assert_ne!(unsafe { libc::kill(-(pid as i32), 0) }, 0, "group gone after SIGKILL");
    }
}
