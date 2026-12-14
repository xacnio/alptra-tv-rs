//! Small Win32 helpers: processes by name, named mutexes and an overlapped pipe client.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_PIPE_BUSY, HANDLE, WAIT_ABANDONED,
    WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    OPEN_EXISTING,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenProcess, ReleaseMutex, TerminateProcess, WaitForSingleObject, INFINITE,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

pub fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

/// Process ids whose image name is `name` (without `.exe`, case-insensitive).
pub fn processes_named(name: &str) -> Vec<u32> {
    let wanted = format!("{name}.exe").to_lowercase();
    let mut found = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase() == wanted {
                found.push(entry.th32ProcessID);
            }
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    found
}

/// Terminates a process and waits for it to go; false if it could not be opened or did not exit.
pub fn terminate(pid: u32, wait: Duration) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let _ = TerminateProcess(process, 1);
        let done = WaitForSingleObject(process, wait.as_millis() as u32) == WAIT_OBJECT_0;
        let _ = CloseHandle(process);
        done
    }
}

/// A named mutex held for the life of the value.
pub struct NamedMutex {
    handle: HANDLE,
    owned: bool,
}

unsafe impl Send for NamedMutex {}
unsafe impl Sync for NamedMutex {}

impl NamedMutex {
    /// Takes the mutex without waiting. An abandoned one counts as taken.
    pub fn try_acquire(name: &str) -> io::Result<Option<Self>> {
        let name = wide(name);
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).map_err(io::Error::other)?;
            let wait = WaitForSingleObject(handle, 0);
            if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                return Ok(Some(Self { handle, owned: true }));
            }
            let _ = CloseHandle(handle);
            Ok(None)
        }
    }

    /// Creates or opens the mutex without owning it; true in `existed` if another process made it.
    pub fn open(name: &str) -> io::Result<(Self, bool)> {
        let name = wide(name);
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).map_err(io::Error::other)?;
            let existed = GetLastError() == ERROR_ALREADY_EXISTS;
            Ok((Self { handle, owned: false }, existed))
        }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        unsafe {
            if self.owned {
                let _ = ReleaseMutex(self.handle);
            }
            let _ = CloseHandle(self.handle);
        }
    }
}

/// A pipe client opened for overlapped I/O, so one thread can block in a read
/// while another writes on the same handle.
pub struct PipeClient {
    handle: HANDLE,
}

unsafe impl Send for PipeClient {}
unsafe impl Sync for PipeClient {}

pub enum PipeOpen {
    Opened(PipeClient),
    Busy,
    Missing,
}

impl PipeClient {
    pub fn open(path: &str) -> io::Result<PipeOpen> {
        let path = wide(path);
        unsafe {
            match CreateFileW(
                PCWSTR(path.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            ) {
                Ok(handle) => Ok(PipeOpen::Opened(Self { handle })),
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => Ok(PipeOpen::Busy),
                Err(_) => Ok(PipeOpen::Missing),
            }
        }
    }

    pub fn server_process_id(&self) -> Option<u32> {
        let mut pid = 0u32;
        unsafe { GetNamedPipeServerProcessId(self.handle, &mut pid).ok().map(|_| pid) }
    }

    fn io(&self, op: impl FnOnce(&mut OVERLAPPED) -> windows::core::Result<()>) -> io::Result<usize> {
        unsafe {
            let event = CreateEventW(None, true, false, None).map_err(io::Error::other)?;
            let mut overlapped = OVERLAPPED { hEvent: event, ..Default::default() };
            let started = op(&mut overlapped);
            let result = match started {
                Ok(()) => Ok(()),
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => Ok(()),
                Err(e) => Err(io::Error::from_raw_os_error(e.code().0 & 0xFFFF)),
            };
            let outcome = result.and_then(|_| {
                let mut transferred = 0u32;
                if WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0 {
                    return Err(io::Error::other("wait failed"));
                }
                GetOverlappedResult(self.handle, &overlapped, &mut transferred, false)
                    .map(|_| transferred as usize)
                    .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
            });
            let _ = CloseHandle(event);
            outcome
        }
    }

    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let handle = self.handle;
        self.io(|o| unsafe { ReadFile(handle, Some(buffer), None, Some(o)) })
    }

    pub fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        let handle = self.handle;
        while !data.is_empty() {
            let chunk = data;
            let written = self.io(|o| unsafe { WriteFile(handle, Some(chunk), None, Some(o)) })?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            data = &data[written..];
        }
        Ok(())
    }

    /// Wakes a blocked reader.
    pub fn cancel(&self) {
        unsafe {
            let _ = CancelIoEx(self.handle, None);
        }
    }
}

impl Drop for PipeClient {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
