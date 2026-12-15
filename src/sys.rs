// Thin wrappers over the few libc calls std doesn't offer
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn fork() -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn getpgrp() -> i32;
    fn tcsetpgrp(fd: i32, pgrp: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn dup2(old: i32, new: i32) -> i32;
}

const SIGINT: i32 = 2;
const SIGTTOU: i32 = 22;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const WNOHANG: i32 = 1;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigint(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

// Ctrl+C should stop the running command, not the shell.
// Unlike ignoring it, a handler is reset back to default in children.
pub fn catch_sigint() {
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe
    unsafe { signal(SIGINT, on_sigint as extern "C" fn(i32) as usize) };
}

pub fn default_sigint() {
    // SAFETY: restoring the default action has no preconditions
    unsafe { signal(SIGINT, SIG_DFL) };
}

// Whether Ctrl+C was pressed since the last call
pub fn take_interrupt() -> bool {
    INTERRUPTED.swap(false, Ordering::Relaxed)
}

pub enum Fork {
    Parent(i32),
    Child,
}

pub fn fork_process() -> io::Result<Fork> {
    // SAFETY: the shell is single-threaded, so the child gets a consistent copy of it
    match unsafe { fork() } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(Fork::Child),
        pid => Ok(Fork::Parent(pid)),
    }
}

// Puts the process into its own group, so Ctrl+C in the terminal doesn't reach it
pub fn new_process_group(pid: i32) {
    // SAFETY: plain syscall, fails harmlessly if the process is gone
    unsafe { setpgid(pid, pid) };
}

// Makes `pgid` the foreground group of the terminal, so it gets Ctrl+C.
// Does nothing when stdin is not a terminal.
pub fn give_terminal(pgid: i32) {
    // A background process changing the foreground group gets SIGTTOU, which
    // stops it by default. That's the shell taking the terminal back.
    // SAFETY: plain syscalls, the old SIGTTOU action is put back right after
    unsafe {
        let old = signal(SIGTTOU, SIG_IGN);
        tcsetpgrp(0, pgid);
        signal(SIGTTOU, old);
    }
}

pub fn take_terminal() {
    // SAFETY: getpgrp always succeeds
    give_terminal(unsafe { getpgrp() });
}

// Status of a child if it has finished, without blocking
pub fn try_wait(pid: i32) -> io::Result<Option<ExitStatus>> {
    let mut status = 0;
    // SAFETY: `status` is a valid pointer for the duration of the call
    match unsafe { waitpid(pid, &mut status, WNOHANG) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(None),
        _ => Ok(Some(ExitStatus::from_raw(status))),
    }
}

pub fn stdin_from_null() -> io::Result<()> {
    let null = File::open("/dev/null")?;
    // SAFETY: both are valid descriptors, dup2 just makes 0 a copy of `null`
    if unsafe { dup2(null.as_raw_fd(), 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
