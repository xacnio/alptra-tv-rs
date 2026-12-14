//! The server's certificate: self-signed ECDSA P-256, CN = server id, valid 20 years, made once.
//!
//! On Windows the private key is a non-exportable named CNG key of the current user; TLS signs through CNG and
//! only the public DER certificate is a file. If either is lost or unusable both are remade, which changes the
//! fingerprint, so clients must pair again.

use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::Mutex;

#[cfg(windows)]
use anyhow::Context;
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Datelike, Duration as Days, NaiveDate, Utc};
use rustls::pki_types::CertificateDer;
use rustls::sign::{CertifiedKey, Signer, SigningKey};
use rustls::{SignatureAlgorithm, SignatureScheme};
#[cfg(windows)]
use sha2::{Digest, Sha256};
#[cfg(windows)]
use windows::core::{HRESULT, PCWSTR};
#[cfg(windows)]
use windows::Win32::Security::Cryptography::{
    NCryptCreatePersistedKey, NCryptDeleteKey, NCryptExportKey, NCryptFinalizeKey, NCryptFreeObject, NCryptGetProperty,
    NCryptOpenKey, NCryptOpenStorageProvider, NCryptSetProperty, NCryptSignHash, BCRYPT_ECCPUBLIC_BLOB,
    CERT_KEY_SPEC, MS_KEY_STORAGE_PROVIDER, NCRYPT_ALGORITHM_PROPERTY, NCRYPT_ALLOW_SIGNING_FLAG,
    NCRYPT_ECDSA_P256_ALGORITHM, NCRYPT_EXPORT_POLICY_PROPERTY, NCRYPT_FLAGS, NCRYPT_HANDLE, NCRYPT_KEY_HANDLE,
    NCRYPT_KEY_USAGE_PROPERTY, NCRYPT_PERSIST_FLAG, NCRYPT_PROV_HANDLE,
};
#[cfg(windows)]
use windows::Win32::Security::OBJECT_SECURITY_INFORMATION;

use super::share_protocol;
#[cfg(windows)]
use super::lock;
use super::Log;

pub const DEFAULT_KEY_NAME: &str = "Alptra.Tv.Share.ServerKey-1";

#[cfg(windows)]
const NTE_BAD_KEYSET: HRESULT = HRESULT(0x8009_0016_u32 as i32);

pub struct ShareIdentity {
    server_id: String,
    certificate: Vec<u8>,
    fingerprint: String,
    key_name: String,
    key: Arc<key::Key>,
}

impl fmt::Debug for ShareIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareIdentity").field("server_id", &self.server_id).field("fingerprint", &self.fingerprint).finish()
    }
}

impl ShareIdentity {
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// The DER certificate.
    pub fn certificate(&self) -> &[u8] {
        &self.certificate
    }

    /// SHA-256 of the DER certificate, lowercase hex, 64 characters.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn key_name(&self) -> &str {
        &self.key_name
    }

    /// The certificate with its signing key, for the TLS listener.
    pub(crate) fn certified_key(&self) -> Arc<CertifiedKey> {
        Arc::new(CertifiedKey::new(
            vec![CertificateDer::from(self.certificate.clone())],
            Arc::new(CngSigningKey(self.key.clone())),
        ))
    }

    /// The certificate for `server_id`, read from `certificate_file` or made.
    pub fn open_or_create(server_id: &str, certificate_file: &Path, key_name: &str, log: Option<Log>) -> Result<Self> {
        let log = log.unwrap_or_else(super::no_log);
        let (key, fresh) = key::open_or_create_key(key_name, &log)?;
        let key = Arc::new(key);
        let point = key.public_point()?;
        let identity = |certificate: Vec<u8>| Self {
            server_id: server_id.into(),
            fingerprint: share_protocol::fingerprint(&certificate),
            certificate,
            key_name: key_name.into(),
            key: key.clone(),
        };

        if !fresh && certificate_file.exists() {
            match fs::read(certificate_file).map_err(anyhow::Error::from).and_then(|bytes| {
                let parsed = der::parse_certificate(&bytes)?;
                Ok((bytes, parsed))
            }) {
                Ok((bytes, stored)) => {
                    if stored.ec_point.as_deref() == Some(&point[..])
                        && stored.common_name.as_deref() == Some(server_id)
                        && stored.not_after > Utc::now() + Days::days(30)
                    {
                        return Ok(identity(bytes));
                    }
                    log("share: the stored certificate does not match its key; making a new one");
                }
                Err(e) => log(&format!("share: the stored certificate is unreadable: {e}")),
            }
        }

        let now = Utc::now();
        let made = der::self_signed(server_id, &point, now - Days::days(1), add_years(now, 20), |tbs| key.sign_der(tbs))?;
        if let Some(parent) = certificate_file.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = certificate_file.with_extension("cer.tmp");
        fs::write(&temporary, &made)?;
        fs::rename(&temporary, certificate_file)?;
        log("share: a new server certificate was made");
        Ok(identity(made))
    }

    /// Deletes the key (the tests make one of their own and take it away after).
    pub fn delete_key(key_name: &str) {
        key::delete_key(key_name);
    }
}

fn add_years(at: DateTime<Utc>, years: i32) -> DateTime<Utc> {
    // 29 February moves to 28 February, matching the other implementation.
    at.with_year(at.year() + years).unwrap_or_else(|| {
        (at - Days::days(1)).with_year(at.year() + years).expect("a date twenty years on")
    })
}

/// The key in CNG, never exportable.
#[cfg(windows)]
mod key {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    pub(super) struct Provider(NCRYPT_PROV_HANDLE);

    impl Provider {
        pub(super) fn open() -> Result<Self> {
            let mut handle = NCRYPT_PROV_HANDLE::default();
            unsafe { NCryptOpenStorageProvider(&mut handle, MS_KEY_STORAGE_PROVIDER, 0) }
                .context("the key storage provider could not be opened")?;
            Ok(Self(handle))
        }

        /// The named key of the current user; None when there is none.
        pub(super) fn open_key(&self, name: &str) -> Result<Option<Key>> {
            let name = wide(name);
            let mut handle = NCRYPT_KEY_HANDLE::default();
            match unsafe { NCryptOpenKey(self.0, &mut handle, PCWSTR(name.as_ptr()), CERT_KEY_SPEC(0), NCRYPT_FLAGS(0)) } {
                Ok(()) => Ok(Some(Key { handle: Mutex::new(handle), deleted: false })),
                Err(e) if e.code() == NTE_BAD_KEYSET => Ok(None),
                Err(e) => Err(anyhow!("the server key could not be opened: {e}")),
            }
        }

        /// A persisted P-256 signing key that can never be exported.
        fn create_key(&self, name: &str) -> Result<Key> {
            let name = wide(name);
            let mut handle = NCRYPT_KEY_HANDLE::default();
            unsafe {
                NCryptCreatePersistedKey(
                    self.0,
                    &mut handle,
                    NCRYPT_ECDSA_P256_ALGORITHM,
                    PCWSTR(name.as_ptr()),
                    CERT_KEY_SPEC(0),
                    NCRYPT_FLAGS(0),
                )
                .context("the server key could not be made")?;
            }
            let key = Key { handle: Mutex::new(handle), deleted: false };
            let object = NCRYPT_HANDLE(handle.0);
            unsafe {
                NCryptSetProperty(object, NCRYPT_EXPORT_POLICY_PROPERTY, &0u32.to_le_bytes(), NCRYPT_PERSIST_FLAG)?;
                NCryptSetProperty(
                    object,
                    NCRYPT_KEY_USAGE_PROPERTY,
                    &NCRYPT_ALLOW_SIGNING_FLAG.to_le_bytes(),
                    NCRYPT_PERSIST_FLAG,
                )?;
                NCryptFinalizeKey(handle, NCRYPT_FLAGS(0)).context("the server key could not be finished")?;
            }
            Ok(key)
        }
    }

    impl Drop for Provider {
        fn drop(&mut self) {
            unsafe {
                let _ = NCryptFreeObject(NCRYPT_HANDLE(self.0 .0));
            }
        }
    }

    pub(super) fn open_or_create_key(name: &str, log: &Log) -> Result<(Key, bool)> {
        let provider = Provider::open()?;
        if let Some(existing) = provider.open_key(name)? {
            if existing.algorithm()? == "ECDSA_P256" && existing.export_policy()? == 0 {
                return Ok((existing, false));
            }
            // An exportable key put there by someone else would let the server be impersonated.
            log("share: the server key was refused (exportable or not P-256); making a new one");
            existing.delete();
        }
        Ok((provider.create_key(name)?, true))
    }

    /// A CNG key handle. Calls on it are serialized.
    pub(super) struct Key {
        handle: Mutex<NCRYPT_KEY_HANDLE>,
        deleted: bool,
    }

    // The handle is only used under its mutex.
    unsafe impl Send for Key {}
    unsafe impl Sync for Key {}

    impl Key {
        fn property(&self, name: PCWSTR) -> Result<Vec<u8>> {
            let handle = lock(&self.handle);
            let object = NCRYPT_HANDLE(handle.0);
            let mut size = 0u32;
            unsafe {
                NCryptGetProperty(object, name, None, &mut size, OBJECT_SECURITY_INFORMATION(0))?;
                let mut value = vec![0u8; size as usize];
                NCryptGetProperty(object, name, Some(&mut value), &mut size, OBJECT_SECURITY_INFORMATION(0))?;
                value.truncate(size as usize);
                Ok(value)
            }
        }

        fn algorithm(&self) -> Result<String> {
            let bytes = self.property(NCRYPT_ALGORITHM_PROPERTY)?;
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            Ok(String::from_utf16_lossy(&units).trim_end_matches('\0').to_string())
        }

        fn export_policy(&self) -> Result<u32> {
            let bytes = self.property(NCRYPT_EXPORT_POLICY_PROPERTY)?;
            let bytes: [u8; 4] = bytes.get(..4).and_then(|b| b.try_into().ok()).ok_or_else(|| anyhow!("no export policy"))?;
            Ok(u32::from_le_bytes(bytes))
        }

        /// The public key as an uncompressed point: 04 | X | Y.
        pub(super) fn public_point(&self) -> Result<Vec<u8>> {
            let handle = lock(&self.handle);
            let mut size = 0u32;
            let mut blob = vec![0u8; 256];
            unsafe {
                NCryptExportKey(*handle, None, BCRYPT_ECCPUBLIC_BLOB, None, Some(&mut blob), &mut size, NCRYPT_FLAGS(0))
                    .context("the server key's public half could not be read")?;
            }
            // BCRYPT_ECCKEY_BLOB: magic, key length, then X and Y.
            let length = u32::from_le_bytes(blob[4..8].try_into()?) as usize;
            if length != 32 || size as usize != 8 + 2 * length {
                bail!("the server key is not P-256");
            }
            let mut point = vec![4u8];
            point.extend_from_slice(&blob[8..8 + 2 * length]);
            Ok(point)
        }

        /// An ECDSA signature of SHA-256(message): r | s, 32 bytes each.
        fn sign_raw(&self, message: &[u8]) -> Result<Vec<u8>> {
            let hash = Sha256::digest(message);
            let handle = lock(&self.handle);
            let mut signature = vec![0u8; 64];
            let mut size = 0u32;
            unsafe {
                NCryptSignHash(*handle, None, &hash, Some(&mut signature), &mut size, NCRYPT_FLAGS(0))
                    .context("the server key could not sign")?;
            }
            if size != 64 {
                bail!("the server key gave a signature of {size} bytes");
            }
            Ok(signature)
        }

        /// An ECDSA signature as X.509 and TLS carry it: SEQUENCE { INTEGER r, INTEGER s }.
        pub(super) fn sign_der(&self, message: &[u8]) -> Result<Vec<u8>> {
            let raw = self.sign_raw(message)?;
            Ok(der::sequence(&[der::integer(&raw[..32]), der::integer(&raw[32..])]))
        }

        pub(super) fn delete(mut self) {
            let handle = *lock(&self.handle);
            // Deleting frees the handle too.
            if unsafe { NCryptDeleteKey(handle, 0) }.is_ok() {
                self.deleted = true;
            }
        }
    }

    impl Drop for Key {
        fn drop(&mut self) {
            if !self.deleted {
                let handle = *lock(&self.handle);
                unsafe {
                    let _ = NCryptFreeObject(NCRYPT_HANDLE(handle.0));
                }
            }
        }
    }

    /// Deletes the named key, if there is one.
    pub(super) fn delete_key(name: &str) {
        if let Ok(provider) = Provider::open() {
            if let Ok(Some(key)) = provider.open_key(name) {
                key.delete();
            }
        }
    }
}

/// The key in a PKCS#8 file only the user can read, in the data folder.
#[cfg(unix)]
mod key {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;

    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    use super::*;

    pub(super) struct Key {
        pair: EcdsaKeyPair,
    }

    fn path(name: &str) -> PathBuf {
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
        crate::data_folder::root().join("keys").join(format!("{name}.p8"))
    }

    fn read(file: &Path) -> Result<Key> {
        if fs::metadata(file)?.permissions().mode() & 0o077 != 0 {
            bail!("the key file can be read by others");
        }
        let bytes = fs::read(file)?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &bytes, &SystemRandom::new())
            .map_err(|e| anyhow!("{e}"))?;
        Ok(Key { pair })
    }

    pub(super) fn open_or_create_key(name: &str, log: &Log) -> Result<(Key, bool)> {
        let file = path(name);
        if file.exists() {
            match read(&file) {
                Ok(key) => return Ok((key, false)),
                Err(e) => log(&format!("share: the server key was refused ({e}); making a new one")),
            }
            let _ = fs::remove_file(&file);
        }
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| anyhow!("the server key could not be made"))?;
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file)?;
        std::io::Write::write_all(&mut out, pkcs8.as_ref())?;
        Ok((read(&file)?, true))
    }

    impl Key {
        /// The public key as an uncompressed point: 04 | X | Y.
        pub(super) fn public_point(&self) -> Result<Vec<u8>> {
            Ok(self.pair.public_key().as_ref().to_vec())
        }

        /// An ECDSA signature as X.509 and TLS carry it: SEQUENCE { INTEGER r, INTEGER s }.
        pub(super) fn sign_der(&self, message: &[u8]) -> Result<Vec<u8>> {
            let signature = self.pair.sign(&SystemRandom::new(), message).map_err(|_| anyhow!("the server key could not sign"))?;
            Ok(signature.as_ref().to_vec())
        }
    }

    pub(super) fn delete_key(name: &str) {
        let _ = fs::remove_file(path(name));
    }
}

/// TLS signing through the server key (on Windows the private key is never in this process).
struct CngSigningKey(Arc<key::Key>);

impl fmt::Debug for CngSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CngSigningKey")
    }
}

impl SigningKey for CngSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256)
            .then(|| Box::new(CngSigner(self.0.clone())) as Box<dyn Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

struct CngSigner(Arc<key::Key>);

impl fmt::Debug for CngSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CngSigner")
    }
}

impl Signer for CngSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        self.0.sign_der(message).map_err(|e| rustls::Error::General(e.to_string()))
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

/// The few DER structures a self-signed P-256 certificate needs.
pub(crate) mod der {
    use super::*;

    const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
    const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
    const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
    const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
    const OID_EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
    const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

    pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let length = content.len();
        if length < 0x80 {
            out.push(length as u8);
        } else {
            let bytes: Vec<u8> = length.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
            out.push(0x80 | bytes.len() as u8);
            out.extend(bytes);
        }
        out.extend_from_slice(content);
        out
    }

    pub fn sequence(items: &[Vec<u8>]) -> Vec<u8> {
        tlv(0x30, &items.concat())
    }

    /// A non-negative INTEGER from big-endian bytes.
    pub fn integer(bytes: &[u8]) -> Vec<u8> {
        let mut digits: Vec<u8> = bytes.iter().copied().skip_while(|&b| b == 0).collect();
        if digits.is_empty() || digits[0] & 0x80 != 0 {
            digits.insert(0, 0);
        }
        tlv(0x02, &digits)
    }

    fn oid(bytes: &[u8]) -> Vec<u8> {
        tlv(0x06, bytes)
    }

    fn time(at: DateTime<Utc>) -> Vec<u8> {
        // RFC 5280: UTCTime through 2049, GeneralizedTime from 2050.
        if at.year() < 2050 {
            tlv(0x17, at.format("%y%m%d%H%M%SZ").to_string().as_bytes())
        } else {
            tlv(0x18, at.format("%Y%m%d%H%M%SZ").to_string().as_bytes())
        }
    }

    fn name(common_name: &str) -> Vec<u8> {
        let printable = common_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" '()+,-./:=?".contains(&b));
        let value = tlv(if printable { 0x13 } else { 0x0c }, common_name.as_bytes());
        sequence(&[tlv(0x31, &sequence(&[oid(OID_COMMON_NAME), value]))])
    }

    fn extension(id: &[u8], critical: bool, value: Vec<u8>) -> Vec<u8> {
        let mut items = vec![oid(id)];
        if critical {
            items.push(tlv(0x01, &[0xff]));
        }
        items.push(tlv(0x04, &value));
        sequence(&items)
    }

    /// A self-signed certificate as the format makes it: CN = the server id, not a CA,
    /// digital signature only, for server authentication.
    pub fn self_signed(
        common_name: &str,
        point: &[u8],
        not_before: DateTime<Utc>,
        not_after: DateTime<Utc>,
        sign: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let algorithm = sequence(&[oid(OID_ECDSA_SHA256)]);
        let serial: [u8; 8] = share_protocol::random_bytes();
        let public_key = sequence(&[
            sequence(&[oid(OID_EC_PUBLIC_KEY), oid(OID_P256)]),
            tlv(0x03, &[&[0u8][..], point].concat()),
        ]);
        let extensions = sequence(&[
            extension(OID_BASIC_CONSTRAINTS, true, sequence(&[])),
            extension(OID_KEY_USAGE, true, tlv(0x03, &[0x07, 0x80])),
            extension(OID_EXTENDED_KEY_USAGE, false, sequence(&[oid(OID_SERVER_AUTH)])),
        ]);
        let tbs = sequence(&[
            tlv(0xa0, &integer(&[2])),
            integer(&serial),
            algorithm.clone(),
            name(common_name),
            sequence(&[time(not_before), time(not_after)]),
            name(common_name),
            public_key,
            tlv(0xa3, &extensions),
        ]);
        let signature = sign(&tbs)?;
        Ok(sequence(&[tbs, algorithm, tlv(0x03, &[&[0u8][..], &signature].concat())]))
    }

    /// What reusing a stored certificate needs from it.
    pub struct Parsed {
        pub common_name: Option<String>,
        pub not_after: DateTime<Utc>,
        /// The P-256 public key as an uncompressed point; None for any other key.
        pub ec_point: Option<Vec<u8>>,
    }

    struct Reader<'a>(&'a [u8]);

    impl<'a> Reader<'a> {
        fn next(&mut self) -> Result<(u8, &'a [u8])> {
            let input = self.0;
            if input.len() < 2 {
                bail!("DER cut short");
            }
            let tag = input[0];
            let (length, header) = if input[1] < 0x80 {
                (input[1] as usize, 2)
            } else {
                let count = (input[1] & 0x7f) as usize;
                if count == 0 || count > 4 || input.len() < 2 + count {
                    bail!("bad DER length");
                }
                (input[2..2 + count].iter().fold(0usize, |n, &b| (n << 8) | b as usize), 2 + count)
            };
            if input.len() < header + length {
                bail!("DER cut short");
            }
            self.0 = &input[header + length..];
            Ok((tag, &input[header..header + length]))
        }

        fn expect(&mut self, tag: u8) -> Result<&'a [u8]> {
            let (found, content) = self.next()?;
            if found != tag {
                bail!("unexpected DER tag {found:#x}");
            }
            Ok(content)
        }
    }

    fn parse_time(tag: u8, content: &[u8]) -> Result<DateTime<Utc>> {
        let text = std::str::from_utf8(content)?;
        let full = match tag {
            0x17 => {
                let year: i32 = text.get(..2).ok_or_else(|| anyhow!("bad time"))?.parse()?;
                format!("{}{}", if year < 50 { 20 } else { 19 }, text)
            }
            0x18 => text.to_string(),
            _ => bail!("not a time"),
        };
        let digits = full.strip_suffix('Z').ok_or_else(|| anyhow!("not a UTC time"))?;
        let (date, rest) = digits.split_at_checked(8).ok_or_else(|| anyhow!("bad time"))?;
        let date = NaiveDate::parse_from_str(date, "%Y%m%d")?;
        let number = |range: std::ops::Range<usize>| -> Result<u32> {
            Ok(rest.get(range).map(str::parse).transpose()?.unwrap_or(0))
        };
        let at = date.and_hms_opt(number(0..2)?, number(2..4)?, number(4..6)?).ok_or_else(|| anyhow!("bad time"))?;
        Ok(at.and_utc())
    }

    fn text_value(tag: u8, content: &[u8]) -> Option<String> {
        match tag {
            0x0c | 0x13 | 0x16 => std::str::from_utf8(content).ok().map(String::from),
            0x14 => Some(content.iter().map(|&b| b as char).collect()),
            0x1e => {
                let units: Vec<u16> = content.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
                String::from_utf16(&units).ok()
            }
            _ => None,
        }
    }

    pub fn parse_certificate(der: &[u8]) -> Result<Parsed> {
        let mut certificate = Reader(Reader(der).expect(0x30)?);
        let mut tbs = Reader(certificate.expect(0x30)?);
        let (mut tag, _) = tbs.next()?;
        if tag == 0xa0 {
            tag = tbs.next()?.0;
        }
        if tag != 0x02 {
            bail!("no serial number");
        }
        tbs.expect(0x30)?;
        tbs.expect(0x30)?;
        let mut validity = Reader(tbs.expect(0x30)?);
        validity.next()?;
        let (tag, content) = validity.next()?;
        let not_after = parse_time(tag, content)?;

        let mut subject = Reader(tbs.expect(0x30)?);
        let mut common_name = None;
        while !subject.0.is_empty() && common_name.is_none() {
            let mut set = Reader(subject.expect(0x31)?);
            while !set.0.is_empty() {
                let mut attribute = Reader(set.expect(0x30)?);
                let id = attribute.expect(0x06)?;
                let (tag, value) = attribute.next()?;
                if id == OID_COMMON_NAME {
                    common_name = text_value(tag, value);
                    break;
                }
            }
        }

        let mut spki = Reader(tbs.expect(0x30)?);
        let mut algorithm = Reader(spki.expect(0x30)?);
        let key_type = algorithm.expect(0x06)?;
        let curve = algorithm.next().ok();
        let bits = spki.expect(0x03)?;
        let ec_point = (key_type == OID_EC_PUBLIC_KEY
            && curve.is_some_and(|(t, c)| t == 0x06 && c == OID_P256)
            && bits.len() == 66
            && bits[0] == 0
            && bits[1] == 4)
            .then(|| bits[1..].to_vec());
        Ok(Parsed { common_name, not_after, ec_point })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_round_trip_through_the_parser() {
        let point: Vec<u8> = std::iter::once(4).chain((0..64).map(|i| i as u8)).collect();
        let now = Utc::now();
        let made = der::self_signed("abcdefghijklmnopqrstuvwxyz", &point, now, add_years(now, 30), |_| {
            Ok(der::sequence(&[der::integer(&[0x80; 32]), der::integer(&[1; 32])]))
        })
        .unwrap();
        let parsed = der::parse_certificate(&made).unwrap();
        assert_eq!(parsed.common_name.as_deref(), Some("abcdefghijklmnopqrstuvwxyz"));
        assert_eq!(parsed.ec_point.as_deref(), Some(&point[..]));
        assert!(parsed.not_after > now + Days::days(365 * 29));
        assert!(der::parse_certificate(&made[..made.len() - 10]).is_err());
    }

    #[test]
    fn identity_is_kept_and_remade_by_the_rules() {
        let key_name = "Alptra.Tv.Share.RustTestKeyIdentity";
        ShareIdentity::delete_key(key_name);
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("server.cer");
        let id = share_protocol::new_id();
        let first = ShareIdentity::open_or_create(&id, &file, key_name, None).unwrap();
        assert_eq!(first.fingerprint().len(), 64);
        assert_eq!(first.fingerprint(), share_protocol::fingerprint(&fs::read(&file).unwrap()));
        drop(first);

        // The same key and file: the same fingerprint.
        let again = ShareIdentity::open_or_create(&id, &file, key_name, None).unwrap();
        let fingerprint = again.fingerprint().to_string();
        drop(again);
        assert_eq!(ShareIdentity::open_or_create(&id, &file, key_name, None).unwrap().fingerprint(), fingerprint);

        // Another server id: a new certificate for the same key.
        let other = ShareIdentity::open_or_create(&share_protocol::new_id(), &file, key_name, None).unwrap();
        assert_ne!(other.fingerprint(), fingerprint);
        drop(other);

        // The key gone: a new key and certificate.
        ShareIdentity::delete_key(key_name);
        let fresh = ShareIdentity::open_or_create(&id, &file, key_name, None).unwrap();
        assert_ne!(fresh.fingerprint(), fingerprint);
        drop(fresh);
        ShareIdentity::delete_key(key_name);
    }
}
