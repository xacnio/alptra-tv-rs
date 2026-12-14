//! Per-user sealing where there is no DPAPI: AES-256-GCM under a key in a user-only file, made on first use.
//! The entropy is bound in as associated data, so a blob opens only for the purpose it was sealed for.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{anyhow, bail, Context, Result};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};

const MAGIC: &[u8; 4] = b"ATS1";

static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);

fn key_file() -> PathBuf {
    crate::data_folder::root().join("keys").join("user.key")
}

fn key() -> Result<LessSafeKey> {
    let mut slot = KEY.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(load_or_make()?);
    }
    let bytes = slot.expect("key");
    Ok(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| anyhow!("bad key"))?))
}

fn load_or_make() -> Result<[u8; 32]> {
    let file = key_file();
    if let Ok(meta) = fs::metadata(&file) {
        if meta.permissions().mode() & 0o077 != 0 {
            bail!("{} can be read by others", file.display());
        }
        let bytes = fs::read(&file)?;
        return bytes.try_into().map_err(|_| anyhow!("{} is not a key", file.display()));
    }
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| anyhow!("no random numbers"))?;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .with_context(|| format!("{} could not be made", file.display()))?;
    out.write_all(&bytes)?;
    Ok(bytes)
}

/// Encrypts for the current user, without any prompt.
pub fn protect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    let key = key()?;
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).map_err(|_| anyhow!("no random numbers"))?;
    let mut sealed = data.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(entropy), &mut sealed)
        .map_err(|_| anyhow!("could not seal"))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    let rest = data.strip_prefix(MAGIC.as_slice()).context("not sealed here")?;
    if rest.len() < NONCE_LEN {
        bail!("too short");
    }
    let (nonce, sealed) = rest.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| anyhow!("bad nonce"))?;
    let mut buffer = sealed.to_vec();
    let plain = key()?.open_in_place(nonce, Aad::from(entropy), &mut buffer).map_err(|_| anyhow!("could not open"))?;
    Ok(plain.to_vec())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sealed_opens_only_with_its_entropy() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ALPTRA_TV_DATA", dir.path());
        let sealed = super::protect(b"secret", b"one").unwrap();
        assert_eq!(super::unprotect(&sealed, b"one").unwrap(), b"secret");
        assert!(super::unprotect(&sealed, b"two").is_err());
    }
}
