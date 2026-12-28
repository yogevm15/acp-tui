//! Child process helpers shared by the agent connection and client-side terminals.

use tokio::process::{Child, Command};

/// Puts the child in its own process group so that [`kill_group`] also reaches its descendants,
/// and so that a `Ctrl+C` typed in the terminal is not delivered to it.
pub fn isolate_group(cmd: &mut Command) {
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Asks the child's process group to terminate (`SIGTERM`). Does nothing on other platforms.
pub fn terminate_group(child: &Child) {
    #[cfg(unix)]
    signal_group(child, unix::SIGTERM);
    #[cfg(not(unix))]
    let _ = child;
}

/// Kills the child and, on Unix, everything else in its process group.
pub fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    signal_group(child, unix::SIGKILL);
    let _ = child.start_kill();
}

/// Kills whatever is left of a process group whose leader (`pid`) was already reaped.
///
/// The kernel does not reuse a pid while a process group with that id exists, so this either
/// reaches leftover descendants or fails with `ESRCH`.
pub fn kill_leftover_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        unix::kill_pg(pid, unix::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(unix)]
fn signal_group(child: &Child, signal: i32) {
    // `id()` is `None` once the child was reaped, so a recycled pid is never signalled.
    if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok()) {
        unix::kill_pg(pid, signal);
    }
}

/// Symbolic name for the signals that commonly end a process.
#[cfg(unix)]
pub fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        other => return format!("signal {other}"),
    };
    name.to_string()
}

#[cfg(unix)]
mod unix {
    pub const SIGKILL: i32 = 9;
    pub const SIGTERM: i32 = 15;

    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    pub fn kill_pg(pgid: i32, signal: i32) {
        // 0 and 1 would address our own group and every process respectively.
        if pgid > 1 {
            // SAFETY: `kill` has no memory-safety preconditions.
            unsafe { kill(-pgid, signal) };
        }
    }
}
