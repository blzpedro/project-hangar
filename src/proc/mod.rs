//! Dev-server processes: start them on a pseudo-terminal, stop them gently, and
//! find who listens on a port. One implementation per OS, same functions.

use std::io::Read;
use std::time::Duration;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// How long a dev server gets to exit after a polite stop before it is killed.
pub const GRACE: Duration = Duration::from_secs(3);

pub struct PtyChild {
    pub pid: u32,
    /// Everything the process writes (stdout and stderr share the terminal).
    pub output: Box<dyn Read + Send>,
    /// Blocks until the process exits; its exit code, if it has one.
    pub wait: Box<dyn FnOnce() -> Option<i32> + Send>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A process we started, with everything it spawned (by the leader's pid).
    Group(u32),
    Pid(u32),
}

/// A process listening on a TCP port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    pub pid: u32,
    pub command: String,
}
