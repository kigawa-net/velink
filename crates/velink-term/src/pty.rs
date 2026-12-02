//! PTY session backed by `forkpty`.
//!
//! The child process runs with the slave side as its controlling terminal,
//! so interactive shells get line editing, job control and signals. Only
//! async-signal-safe calls happen between fork and exec.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

impl PtySize {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.max(1),
            rows: rows.max(1),
        }
    }
}

/// A child process attached to a PTY. Reading is non-blocking; use `read`
/// opportunistically (e.g. once per UI frame).
pub struct PtySession {
    master: File,
    child: libc::pid_t,
}

impl PtySession {
    /// Spawn `argv[0]` with arguments on a new PTY of the given size.
    /// `argv` must be non-empty; the program is resolved via `PATH`.
    pub fn spawn(argv: &[&str], size: PtySize) -> io::Result<Self> {
        if argv.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "argv must not be empty",
            ));
        }
        // Prepare everything before forking; the child only execs.
        let program = CString::new(argv[0])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad program"))?;
        let args: Vec<CString> = argv
            .iter()
            .map(|arg| {
                CString::new(*arg)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad argument"))
            })
            .collect::<Result<_, _>>()?;
        let mut arg_ptrs: Vec<*const libc::c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
        arg_ptrs.push(std::ptr::null());

        let mut master_fd: libc::c_int = -1;
        let winsize = libc::winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: forkpty with null termios keeps the current settings; the
        // child path below only calls async-signal-safe execvp.
        let pid = unsafe {
            libc::forkpty(
                &mut master_fd,
                std::ptr::null_mut(),
                std::ptr::null(),
                &winsize,
            )
        };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            // Child: replace ourselves with the target program. Never return.
            unsafe {
                libc::execvp(program.as_ptr(), arg_ptrs.as_ptr());
                // Only reached on failure; _exit avoids running destructors.
                libc::_exit(127);
            }
        }
        // SAFETY: forkpty handed us ownership of the master side on success.
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let master = File::from(master);
        // Non-blocking reads so the UI thread never stalls on output.
        let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
        if flags >= 0 {
            unsafe {
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        // Close-on-exec so spawned grandchildren (cargo, tests) do not leak it.
        master.set_custom_flags(libc::FD_CLOEXEC)?;
        Ok(Self { master, child: pid })
    }

    /// Read available output. Returns an empty vec when nothing is waiting
    /// (rather than blocking).
    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        let mut chunk = [0_u8; 8192];
        let mut out = Vec::new();
        loop {
            match self.master.read(&mut chunk) {
                Ok(0) => break, // EOF: child closed the slave.
                Ok(read) => out.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if out.len() >= 8192 {
                break;
            }
        }
        Ok(out)
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.master.write_all(bytes)
    }

    /// Notify the foreground process group of a new window size.
    pub fn resize(&mut self, size: PtySize) -> io::Result<()> {
        let winsize = libc::winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCSWINSZ on our own master fd with a valid pointer.
        let result = unsafe {
            libc::ioctl(
                self.master.as_raw_fd(),
                libc::TIOCSWINSZ,
                &winsize as *const libc::winsize,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let mut status = 0;
        // SAFETY: waitpid on our own child with WNOHANG never blocks.
        let result = unsafe { libc::waitpid(self.child, &mut status, libc::WNOHANG) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        if result == 0 {
            return Ok(None);
        }
        Ok(Some(exit_status(status)))
    }

    /// Best-effort termination. Safe to call on an already exited child.
    pub fn terminate(&mut self) {
        unsafe {
            libc::kill(self.child, libc::SIGTERM);
        }
        // Give it a moment, then make sure it is gone.
        for _ in 0..20 {
            if self.reaped() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        unsafe {
            libc::kill(self.child, libc::SIGKILL);
        }
        let _ = self.reaped();
    }

    fn reaped(&mut self) -> bool {
        let mut status = 0;
        // SAFETY: waitpid on our own child with WNOHANG never blocks.
        let result = unsafe { libc::waitpid(self.child, &mut status, libc::WNOHANG) };
        result != 0
    }

    pub fn pid(&self) -> u32 {
        self.child as u32
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn exit_status(status: libc::c_int) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(status)
}

trait SetCustomFlags {
    fn set_custom_flags(&self, flags: libc::c_int) -> io::Result<()>;
}

impl SetCustomFlags for File {
    fn set_custom_flags(&self, flags: libc::c_int) -> io::Result<()> {
        let current = unsafe { libc::fcntl(self.as_raw_fd(), libc::F_GETFD) };
        if current < 0 {
            return Err(io::Error::last_os_error());
        }
        let result = unsafe { libc::fcntl(self.as_raw_fd(), libc::F_SETFD, current | flags) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl AsFd for PtySession {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.master.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn drain(session: &mut PtySession, needle: &[u8]) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut collected = Vec::new();
        loop {
            let chunk = session.read().unwrap();
            collected.extend_from_slice(&chunk);
            if collected.windows(needle.len()).any(|w| w == needle) {
                return collected;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for output; got: {:?}",
                String::from_utf8_lossy(&collected)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn shell_echoes_typed_input() {
        let mut session = PtySession::spawn(&["sh"], PtySize::new(80, 24)).unwrap();
        session.write(b"echo hello-pty\n").unwrap();
        // The typed line echoes back once and the command prints it again,
        // so two occurrences mean a full write/read round trip.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut collected = Vec::new();
        loop {
            collected.extend_from_slice(&session.read().unwrap());
            let count = collected
                .windows(b"hello-pty".len())
                .filter(|w| *w == b"hello-pty")
                .count();
            if count >= 2 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no round trip; got: {:?}",
                String::from_utf8_lossy(&collected)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn child_exit_is_observed() {
        let mut session = PtySession::spawn(&["true"], PtySize::new(80, 24)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = session.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(Instant::now() < deadline, "child did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn resize_reports_the_new_size() {
        let mut session =
            PtySession::spawn(&["sh", "-c", "stty size; sleep 30"], PtySize::new(100, 40)).unwrap();
        let output = drain(&mut session, b"40 100");
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("40 100"), "{text}");
        session.resize(PtySize::new(80, 24)).unwrap();
    }

    #[test]
    fn empty_argv_is_rejected() {
        assert!(PtySession::spawn(&[], PtySize::new(80, 24)).is_err());
    }
}
