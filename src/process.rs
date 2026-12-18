//! Starting Chrome with its debugging pipe, and the profile lock.
//!
//! No debugging port is opened: on Unix Chrome reads file descriptor 3 and writes 4
//! (`--remote-debugging-pipe`); on Windows it takes two inherited handles
//! (`--remote-debugging-io-pipes=<read>,<write>`). Other programs and users of the machine
//! cannot connect.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// Lines of Chrome's stderr kept to explain a failed start.
const KEEP_LINES: usize = 40;

pub struct Process {
    child: Child,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl Process {
    /// The end of what Chrome wrote to stderr, for an error message.
    pub fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Ends Chrome if it is still running, and reaps it.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Whether Chrome has exited; reaps it if so.
    pub fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

/// Starts Chrome with `args`; the pipe to read its messages from and the one to write to.
pub fn spawn(program: &Path, args: &[String]) -> Result<(Process, PipeReader, PipeWriter), String> {
    let failed =
        |e: std::io::Error| format!("could not start the browser {}: {e}", program.display());
    // Chrome writes `ours`, reads `theirs`.
    let (ours, chrome_writes) = std::io::pipe().map_err(failed)?;
    let (chrome_reads, theirs) = std::io::pipe().map_err(failed)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    pass_pipe(&mut command, &chrome_reads, &chrome_writes).map_err(failed)?;
    let mut child = command.spawn().map_err(failed)?;
    // Chrome holds its own copies now; ours would keep the pipe open after it exits.
    drop((chrome_reads, chrome_writes));
    let stderr = Arc::new(Mutex::new(VecDeque::new()));
    let tail = stderr.clone();
    let output = child.stderr.take().expect("stderr is piped");
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else { break };
            let mut tail = tail.lock().unwrap();
            if tail.len() == KEEP_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    });
    Ok((Process { child, stderr }, ours, theirs))
}

#[cfg(unix)]
fn pass_pipe(command: &mut Command, read: &PipeReader, write: &PipeWriter) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let (read, write) = (read.as_raw_fd(), write.as_raw_fd());
    // SAFETY: between fork and exec only async-signal-safe calls (fcntl, dup2) run.
    unsafe {
        command.pre_exec(move || {
            // Copied above 3 and 4 first, so neither dup2 overwrites the other's source.
            let read = libc::fcntl(read, libc::F_DUPFD_CLOEXEC, 10);
            let write = libc::fcntl(write, libc::F_DUPFD_CLOEXEC, 10);
            if read < 0 || write < 0 || libc::dup2(read, 3) < 0 || libc::dup2(write, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.arg("--remote-debugging-pipe");
    Ok(())
}

#[cfg(windows)]
fn pass_pipe(command: &mut Command, read: &PipeReader, write: &PipeWriter) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let (read, write) = (read.as_raw_handle(), write.as_raw_handle());
    for handle in [read, write] {
        // Rust starts programs inheriting the handles marked inheritable: only these two of ours are.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // The pipe switch turns the pipe on; the handles say which pipe it is.
    command.arg("--remote-debugging-pipe").arg(format!(
        "--remote-debugging-io-pipes={},{}",
        read as usize, write as usize
    ));
    Ok(())
}

/// The file whose lock says a prowl process uses a profile folder. It also holds that
/// process's pid, for people looking at it.
pub const LOCK_FILE: &str = "prowl.lock";

/// A profile folder held by this process: the operating system's lock on `prowl.lock`,
/// released when this is dropped or the process ends, however it ends.
pub struct ProfileLock {
    _file: std::fs::File,
}

/// Takes a profile folder for this process, or None when another running prowl holds it.
/// The lock belongs to the open file, so a crash frees it and a reused pid cannot keep it.
pub fn lock_profile(dir: &Path) -> Result<Option<ProfileLock>, String> {
    use std::io::Write;
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let path = dir.join(LOCK_FILE);
    let failed = |e: std::io::Error| format!("could not lock {}: {e}", path.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => return Err(failed(e)),
    }
    file.set_len(0).map_err(failed)?;
    file.write_all(std::process::id().to_string().as_bytes())
        .map_err(failed)?;
    Ok(Some(ProfileLock { _file: file }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_a_held_lock_alone_and_takes_it_once_released() {
        let dir = std::env::temp_dir().join(format!("prowl-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let held = lock_profile(&dir).unwrap().unwrap();
        // Another prowl (here: another open file) finds it taken, wherever its pid points.
        assert!(lock_profile(&dir).unwrap().is_none());
        drop(held);
        // A file left behind with the pid of a process that is gone does not hold anything.
        std::fs::write(dir.join(LOCK_FILE), "999999999").unwrap();
        let taken = lock_profile(&dir).unwrap().unwrap();
        drop(taken);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
