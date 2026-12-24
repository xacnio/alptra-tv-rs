//! Small Unix helpers in the shape of the Windows ones: processes by name, named locks and the daemon's
//! socket client.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Where per-user runtime files go: `$XDG_RUNTIME_DIR`, else the temporary folder.
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Process ids whose program file is named `name`.
#[cfg(target_os = "linux")]
pub fn processes_named(name: &str) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let line = std::fs::read(entry.path().join("cmdline")).ok()?;
            let program = line.split(|&b| b == 0).next()?;
            let program = std::path::Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(program));
            (program.file_name()? == name).then_some(pid)
        })
        .collect()
}

/// Process ids whose program file is named `name`.
#[cfg(not(target_os = "linux"))]
pub fn processes_named(name: &str) -> Vec<u32> {
    let Ok(out) = std::process::Command::new("ps").args(["-axo", "pid=,comm="]).output() else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, program) = line.trim().split_once(' ')?;
            let file = std::path::Path::new(program.trim()).file_name()?;
            (file == name).then(|| pid.parse().ok()).flatten()
        })
        .collect()
}

/// Kills a process and waits for it to go; false if it could not be signalled or did not exit.
pub fn terminate(pid: u32, wait: Duration) -> bool {
    let pid = pid as libc::pid_t;
    if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
        return false;
    }
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A lock file held for the life of the value, named like a Windows mutex.
pub struct NamedMutex {
    _file: std::fs::File,
}

impl NamedMutex {
    fn path(name: &str) -> PathBuf {
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        runtime_dir().join(format!("alptra-{name}.lock"))
    }

    /// Takes the lock without waiting. One left by a process that died is free again.
    pub fn try_acquire(name: &str) -> io::Result<Option<Self>> {
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(Self::path(name))?;
        let locked = unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&file), libc::LOCK_EX | libc::LOCK_NB) };
        if locked == 0 {
            return Ok(Some(Self { _file: file }));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Ok(None);
        }
        Err(error)
    }
}

/// The daemon's socket, read on one thread while another writes.
pub struct PipeClient {
    stream: UnixStream,
}

pub enum PipeOpen {
    Opened(PipeClient),
    Busy,
    Missing,
}

impl PipeClient {
    pub fn open(path: &str) -> io::Result<PipeOpen> {
        match UnixStream::connect(path) {
            Ok(stream) => Ok(PipeOpen::Opened(Self { stream })),
            Err(_) => Ok(PipeOpen::Missing),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn server_process_id(&self) -> Option<u32> {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let fd = std::os::fd::AsRawFd::as_raw_fd(&self.stream);
        let got = unsafe {
            libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut credentials as *mut libc::ucred).cast(), &mut size)
        };
        (got == 0).then_some(credentials.pid as u32)
    }

    #[cfg(target_os = "macos")]
    pub fn server_process_id(&self) -> Option<u32> {
        let mut pid: libc::pid_t = 0;
        let mut size = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        let fd = std::os::fd::AsRawFd::as_raw_fd(&self.stream);
        let got = unsafe {
            libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&mut pid as *mut libc::pid_t).cast(), &mut size)
        };
        (got == 0).then_some(pid as u32)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn server_process_id(&self) -> Option<u32> {
        None
    }

    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        (&self.stream).read(buffer)
    }

    pub fn write_all(&self, data: &[u8]) -> io::Result<()> {
        (&self.stream).write_all(data)
    }

    /// Wakes a blocked reader.
    pub fn cancel(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::NamedMutex;

    #[test]
    fn a_lock_is_held_once() {
        let name = format!(r"Local\AlptraTvTestLock{}", std::process::id());
        let first = NamedMutex::try_acquire(&name).unwrap();
        assert!(first.is_some());
        // flock is per open file, so a second open in this process is refused too.
        assert!(NamedMutex::try_acquire(&name).unwrap().is_none());
        drop(first);
        assert!(NamedMutex::try_acquire(&name).unwrap().is_some());
    }

    #[test]
    fn this_process_is_found() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_str().unwrap();
        assert!(super::processes_named(name).contains(&std::process::id()));
    }
}
