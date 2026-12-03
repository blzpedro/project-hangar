//! Windows: ConPTY + `cmd`, process trees, and the system's TCP table.

use super::{Listener, PtyChild, Target};
use netstat2::{get_sockets_info, AddressFamilyFlags, ProtocolFlags, ProtocolSocketInfo, TcpState};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::collections::HashMap;
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Keeps a console window from flashing up for every child of a GUI app.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A command (git, bash, …) started from the app.
pub fn command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// `script` run by cmd.exe, passed through untouched (cmd has its own quoting).
pub fn shell(script: &str) -> Command {
    let mut cmd = command("cmd.exe");
    cmd.raw_arg(format!("/d /s /c \"{script}\""));
    cmd
}

/// Quotes a value for use inside a `shell` script (paths can't contain quotes).
pub fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', ""))
}

type Input = Arc<Mutex<Box<dyn Write + Send>>>;

/// The terminal input of each running child, to send it Ctrl+C.
fn inputs() -> &'static Mutex<HashMap<u32, Input>> {
    static INPUTS: OnceLock<Mutex<HashMap<u32, Input>>> = OnceLock::new();
    INPUTS.get_or_init(Default::default)
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Runs `script` with cmd.exe on a pseudo console (dev servers only print
/// progress and colours to a terminal), in `cwd`.
pub fn spawn_in_pty(cwd: &Path, script: &str, cols: u16, rows: u16) -> io::Result<PtyChild> {
    let pair = native_pty_system()
        .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .map_err(other)?;
    let mut cmd = CommandBuilder::new("cmd.exe");
    // Through a variable: cmd expands it before parsing, so quotes and && in the
    // service's command arrive as written.
    cmd.args(["/d", "/c", "%HANGAR_CMD%"]);
    cmd.env("HANGAR_CMD", script);
    cmd.cwd(cwd);
    let mut child = pair.slave.spawn_command(cmd).map_err(other)?;
    drop(pair.slave);
    let pid = child.process_id().ok_or_else(|| other("no process id"))?;
    let output = pair.master.try_clone_reader().map_err(other)?;
    let input: Input = Arc::new(Mutex::new(pair.master.take_writer().map_err(other)?));
    {
        // The pseudo console asks where the cursor is and waits for the answer.
        let mut w = input.lock().unwrap();
        let _ = w.write_all(b"\x1b[1;1R");
        let _ = w.flush();
    }
    inputs().lock().unwrap().insert(pid, input);
    let master = pair.master;
    let wait = Box::new(move || {
        let code = child.wait().ok().map(|s| s.exit_code() as i32);
        inputs().lock().unwrap().remove(&pid);
        // Closing the console is what ends the reader; give the last output a moment.
        thread::sleep(Duration::from_millis(300));
        drop(master);
        code
    });
    Ok(PtyChild { pid, output, wait })
}

fn processes() -> Option<System> {
    // An unsupported system just yields no processes.
    let Ok(mut sys) = System::new() else { return None };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    );
    Some(sys)
}

fn pid_of(t: &Target) -> u32 {
    match t {
        Target::Group(p) | Target::Pid(p) => *p,
    }
}

/// Ctrl+C to the processes we started, wait up to `grace`, then end whatever is
/// left together with its children. Blocks until done.
pub fn terminate(targets: &[Target], grace: Duration) {
    for t in targets {
        let input = inputs().lock().unwrap().get(&pid_of(t)).cloned();
        if let Some(input) = input {
            let mut w = input.lock().unwrap();
            let _ = w.write_all(b"\x03");
            let _ = w.flush();
        } else {
            // Not ours: ask it to close (console programs may ignore this).
            let _ = taskkill(pid_of(t), false);
        }
    }
    let alive = |t: &Target| processes().is_some_and(|s| s.process(Pid::from_u32(pid_of(t))).is_some());
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && targets.iter().any(alive) {
        thread::sleep(Duration::from_millis(150));
    }
    for t in targets.iter().filter(|t| alive(t)) {
        let _ = taskkill(pid_of(t), true);
    }
}

fn taskkill(pid: u32, force: bool) -> io::Result<()> {
    let mut cmd = command("taskkill");
    cmd.args(["/T", "/PID", &pid.to_string()]);
    if force {
        cmd.arg("/F");
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().map(|_| ())
}

/// Is `pid` one of the processes we started (`owned`) or a descendant of one?
pub fn belongs_to(pid: u32, owned: &[u32]) -> bool {
    let Some(sys) = processes() else { return false };
    let mut at = Some(Pid::from_u32(pid));
    // Bounded: reused pids could otherwise form a loop.
    for _ in 0..64 {
        let Some(p) = at else { break };
        if owned.contains(&p.as_u32()) {
            return true;
        }
        at = sys.process(p).and_then(|x| x.parent());
    }
    false
}

/// Working directory of a process, to tell a project's dev server started from a
/// terminal from an unrelated app on the same port.
pub fn cwd_of(pid: u32) -> Option<PathBuf> {
    processes()?.process(Pid::from_u32(pid)).and_then(|p| p.cwd()).map(Path::to_path_buf)
}

/// Who listens on `port`.
pub fn listeners(port: u16) -> Vec<Listener> {
    let families = AddressFamilyFlags::IPV4 | AddressFamilyFlags::IPV6;
    let Ok(sockets) = get_sockets_info(families, ProtocolFlags::TCP) else { return Vec::new() };
    let sys = processes();
    let mut found: Vec<Listener> = Vec::new();
    for s in sockets {
        let ProtocolSocketInfo::Tcp(tcp) = &s.protocol_socket_info else { continue };
        if tcp.local_port != port || tcp.state != TcpState::Listen {
            continue;
        }
        for &pid in &s.associated_pids {
            if found.iter().any(|l| l.pid == pid) {
                continue;
            }
            let command = sys
                .as_ref()
                .and_then(|s| s.process(Pid::from_u32(pid)))
                .map(|p| p.name().to_string_lossy().into_owned())
                .unwrap_or_else(|| "unknown".into());
            found.push(Listener { pid, command });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::super::GRACE;
    use super::*;
    use std::io::Read;

    #[test]
    fn pty_child_output_ends_on_exit_and_keeps_quotes() {
        let mut p = spawn_in_pty(&std::env::temp_dir(), "echo \"tty ok\" && exit 0", 120, 30).unwrap();
        let wait = p.wait;
        let waiter = thread::spawn(move || wait());
        let mut out = String::new();
        let _ = p.output.read_to_string(&mut out);
        assert_eq!(waiter.join().unwrap(), Some(0));
        assert!(out.contains("tty ok"), "{out:?}");
    }

    #[test]
    fn terminate_stops_a_tree() {
        let p = spawn_in_pty(&std::env::temp_dir(), "ping -n 30 127.0.0.1", 80, 24).unwrap();
        let (pid, mut output, wait) = (p.pid, p.output, p.wait);
        thread::spawn(move || { let mut b = Vec::new(); let _ = output.read_to_end(&mut b); });
        let waiter = thread::spawn(move || wait());
        thread::sleep(Duration::from_millis(800));
        let t0 = Instant::now();
        terminate(&[Target::Group(pid)], GRACE);
        waiter.join().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn finds_our_own_listener_and_cwd() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let me = std::process::id();
        assert!(listeners(port).iter().any(|x| x.pid == me));
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(cwd_of(me).and_then(|c| c.canonicalize().ok()), Some(here));
    }
}
