//! The refresh token on disk: `sync-token.dat` in the data folder, protected with DPAPI for the current Windows user
//! and the same entropy as the first Windows version, so a sign-in saved by it still reads.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;

use super::google_oauth::SyncTokenVault;
use crate::data_folder;

pub const FILE_NAME: &str = "sync-token.dat";

const ENTROPY: &[u8] = b"Alptra TV Google sync v1";

pub fn default_path() -> PathBuf {
    data_folder::root().join(FILE_NAME)
}

pub struct DpapiTokenVault {
    path: PathBuf,
    log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl DpapiTokenVault {
    /// The vault at `path`, or the data folder's for none.
    pub fn new(path: Option<PathBuf>, log: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        Self { path: path.unwrap_or_else(default_path), log }
    }

    fn try_write(&self, refresh_token: Option<&str>) -> Result<()> {
        let Some(token) = refresh_token else {
            match fs::remove_file(&self.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
                _ => return Ok(()),
            }
        };
        let protected = protect(token.as_bytes(), ENTROPY)?;
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }
        let mut temporary = self.path.clone().into_os_string();
        temporary.push(".part");
        fs::write(&temporary, protected)?;
        fs::rename(&temporary, &self.path)?;
        Ok(())
    }
}

impl SyncTokenVault for DpapiTokenVault {
    fn read(&self) -> Option<String> {
        if !self.path.exists() {
            return None;
        }
        match fs::read(&self.path).map_err(anyhow::Error::from).and_then(|bytes| unprotect(&bytes, ENTROPY)) {
            Ok(plain) => Some(String::from_utf8_lossy(&plain).into_owned()),
            Err(error) => {
                (self.log)(&format!("sync: saved sign-in unreadable: {error}"));
                None
            }
        }
    }

    fn write(&self, refresh_token: Option<&str>) {
        if let Err(error) = self.try_write(refresh_token) {
            (self.log)(&format!("sync: sign-in not saved: {error}"));
        }
    }
}

/// Encrypts for the current user, without any prompt.
#[cfg(windows)]
pub fn protect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    let input = blob(data);
    let salt = blob(entropy);
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input blobs point at live slices; the output is freed by `take`.
    unsafe {
        CryptProtectData(
            &input,
            windows::core::PCWSTR::null(),
            Some(&salt),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )?;
        Ok(take(output))
    }
}

#[cfg(windows)]
pub fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    let input = blob(data);
    let salt = blob(entropy);
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as above.
    unsafe {
        CryptUnprotectData(&input, None, Some(&salt), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)?;
        Ok(take(output))
    }
}

#[cfg(windows)]
fn blob(bytes: &[u8]) -> windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
    windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// Copies a blob the system allocated, and frees it.
#[cfg(windows)]
unsafe fn take(output: windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};

    if output.pbData.is_null() {
        return Vec::new();
    }
    let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
    LocalFree(Some(HLOCAL(output.pbData.cast())));
    bytes
}

#[cfg(unix)]
pub use crate::user_seal::protect;

#[cfg(unix)]
pub use crate::user_seal::unprotect;

#[cfg(all(test, windows))]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn keeps_reads_and_forgets_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(FILE_NAME);
        let logged = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = logged.clone();
        let vault =
            DpapiTokenVault::new(Some(path.clone()), Arc::new(move |line| sink.lock().unwrap().push(line.into())));

        assert_eq!(vault.read(), None);
        vault.write(Some("1//refresh-token"));
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(7).any(|window| window == b"refresh"));
        assert_eq!(vault.read().as_deref(), Some("1//refresh-token"));
        // Other entropy does not open it.
        assert!(unprotect(&bytes, b"other").is_err());
        assert_eq!(unprotect(&bytes, ENTROPY).unwrap(), b"1//refresh-token");

        vault.write(None);
        assert!(!path.exists());
        vault.write(None);

        fs::write(&path, b"not protected").unwrap();
        assert_eq!(vault.read(), None);
        assert!(logged.lock().unwrap().iter().any(|line| line.starts_with("sync: saved sign-in unreadable")));
    }
}
