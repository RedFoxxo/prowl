//! Starting Chrome with its debugging pipe, and the profile lock.
//!
//! No debugging port is opened: on Unix Chrome reads file descriptor 3 and writes 4
//! (`--remote-debugging-pipe`); on Windows it takes two inherited handles
//! (`--remote-debugging-io-pipes=<read>,<write>`). Other programs and users of the machine
//! cannot connect.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter};
use std::path::{Path, PathBuf};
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

/// Holds the pid of the prowl process using a profile folder.
pub const LOCK_FILE: &str = "prowl.lock";

/// Takes a profile folder for this process: the lock file, or None when a running prowl
/// process holds it. A lock left by a process that is gone (a crash) is taken over.
pub fn lock_profile(dir: &Path) -> Result<Option<PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let file = dir.join(LOCK_FILE);
    let mine = std::process::id().to_string();
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, mine.as_bytes()));
    if created.is_ok() {
        return Ok(Some(file));
    }
    let holder: u32 = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    if holder > 0 && holder != std::process::id() && running(holder) {
        return Ok(None);
    }
    std::fs::write(&file, mine).map_err(|e| format!("could not write {}: {e}", file.display()))?;
    Ok(Some(file))
}

/// Whether a process with this id runs (one we may not signal runs too).
#[cfg(unix)]
pub fn running(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(windows)]
pub fn running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the handle is checked and closed; the exit code is written into a local.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        CloseHandle(handle);
        alive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_a_free_or_abandoned_lock_and_leaves_a_live_one() {
        let dir = std::env::temp_dir().join(format!("prowl-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lock = lock_profile(&dir).unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(&lock).unwrap(),
            std::process::id().to_string()
        );
        // A pid no process has: taken over.
        std::fs::write(&lock, "999999999").unwrap();
        assert!(lock_profile(&dir).unwrap().is_some());
        // A running process (the test runner's parent stands in for another prowl): left alone.
        #[cfg(unix)]
        {
            std::fs::write(&lock, unsafe { libc::getppid() }.to_string()).unwrap();
            assert!(lock_profile(&dir).unwrap().is_none());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
