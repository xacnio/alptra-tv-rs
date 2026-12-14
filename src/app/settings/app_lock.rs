//! The application lock: only a slow password verifier is kept, sealed for the current Windows user in
//! `app-lock.dat` in the data folder. The password itself is never written anywhere.

use std::path::PathBuf;

use anyhow::Result;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use sha2::{Digest, Sha256};

const FILE_NAME: &str = "app-lock.dat";
const ITERATIONS: u32 = 210_000;
const ENTROPY: &[u8] = b"Alptra TV application lock v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verifier {
    pub salt: Vec<u8>,
    pub hash: Vec<u8>,
    pub windows_hello: bool,
}

fn path() -> PathBuf {
    alptra_engine::data_folder::root().join(FILE_NAME)
}

pub fn is_configured() -> bool {
    read_verifier().is_some()
}

pub fn windows_hello_enabled() -> bool {
    read_verifier().is_some_and(|v| v.windows_hello)
}

pub fn set_password(password: &str) -> bool {
    if password.chars().count() < 4 {
        return false;
    }
    let saved = alptra_engine::sync::google_oauth::random_bytes(16).and_then(|salt| {
        let hash = derive(password, &salt);
        write_verifier(&Verifier { salt, hash, windows_hello: windows_hello_enabled() })
    });
    if let Err(e) = &saved {
        log::warn!("app lock: password could not be saved: {e}");
    }
    saved.is_ok()
}

pub fn verify(password: &str) -> bool {
    read_verifier().is_some_and(|v| fixed_time_equals(&v.hash, &derive(password, &v.salt)))
}

pub fn disable() {
    let path = path();
    if path.exists() {
        if let Err(e) = std::fs::remove_file(&path) {
            log::warn!("app lock: password could not be removed: {e}");
        }
    }
}

pub fn set_windows_hello(enabled: bool) -> bool {
    let Some(verifier) = read_verifier() else { return false };
    match write_verifier(&Verifier { windows_hello: enabled, ..verifier }) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("app lock: Windows Hello preference could not be saved: {e}");
            false
        }
    }
}

/// Plain-text file format: "2", salt, hash and the Hello flag, one per line.
pub fn encode(verifier: &Verifier) -> String {
    ["2".to_owned(), STANDARD.encode(&verifier.salt), STANDARD.encode(&verifier.hash), (if verifier.windows_hello { "1" } else { "0" }).to_owned()]
        .join("\n")
}

pub fn decode(plain: &str) -> Option<Verifier> {
    let parts: Vec<&str> = plain.split('\n').collect();
    let bytes = |text: &str| STANDARD.decode(text).ok();
    match parts.as_slice() {
        ["1", salt, hash] => Some(Verifier { salt: bytes(salt)?, hash: bytes(hash)?, windows_hello: false }),
        ["2", salt, hash, hello] => Some(Verifier { salt: bytes(salt)?, hash: bytes(hash)?, windows_hello: *hello == "1" }),
        _ => None,
    }
}

fn write_verifier(verifier: &Verifier) -> Result<()> {
    let sealed = seal(encode(verifier).as_bytes())?;
    let root = alptra_engine::data_folder::root();
    std::fs::create_dir_all(&root)?;
    let part = root.join(format!("{FILE_NAME}.part"));
    std::fs::write(&part, sealed)?;
    std::fs::rename(&part, root.join(FILE_NAME))?;
    Ok(())
}

fn read_verifier() -> Option<Verifier> {
    let path = path();
    if !path.exists() {
        return None;
    }
    let read = std::fs::read(&path).map_err(anyhow::Error::from).and_then(|bytes| open(&bytes));
    match read {
        Ok(plain) => decode(&String::from_utf8_lossy(&plain)),
        Err(e) => {
            log::warn!("app lock: password verifier could not be read: {e}");
            None
        }
    }
}

fn seal(plain: &[u8]) -> Result<Vec<u8>> {
    alptra_engine::sync::token_store::protect(plain, ENTROPY)
}

fn open(sealed: &[u8]) -> Result<Vec<u8>> {
    alptra_engine::sync::token_store::unprotect(sealed, ENTROPY)
}

fn fixed_time_equals(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// PBKDF2-HMAC-SHA256, 32 bytes, matching .NET's Rfc2898DeriveBytes.Pbkdf2.
pub fn derive(password: &str, salt: &[u8]) -> Vec<u8> {
    pbkdf2_sha256(password.as_bytes(), salt, ITERATIONS)
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    // One block covers all 32 bytes.
    let mut u = hmac_sha256(password, &[salt, &1u32.to_be_bytes()]);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &[&u]);
        for (o, x) in out.iter_mut().zip(u) {
            *o ^= x;
        }
    }
    out.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn pbkdf2_matches_the_published_vectors() {
        // RFC 7914 section 11.
        assert_eq!(
            hex(&pbkdf2_sha256(b"passwd", b"salt", 1)),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
    }

    #[test]
    fn verifier_text_round_trips() {
        let verifier = Verifier { salt: vec![1, 2, 3], hash: vec![9; 32], windows_hello: true };
        assert_eq!(decode(&encode(&verifier)), Some(verifier.clone()));
        let old = format!("1\n{}\n{}", STANDARD.encode([1, 2, 3]), STANDARD.encode([9; 32]));
        assert_eq!(decode(&old), Some(Verifier { windows_hello: false, ..verifier }));
        assert_eq!(decode("3\nx\ny\n1"), None);
    }
}
