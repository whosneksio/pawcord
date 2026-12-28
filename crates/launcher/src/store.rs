//! What is on disk and encrypted for this Windows user: the CA's key, and what plugins keep. The CA's certificate
//! is no secret.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use pawcord_cert::CertAuthority;
use pawcord_plugin_api::page::replace;
use pawcord_plugins::Vault;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::w;

/// Half of what the certificate is valid for.
const RENEW_AFTER: Duration = Duration::from_secs(5 * 365 * 24 * 60 * 60);

/// The CA from earlier, or a new one if there is none that works.
pub fn authority(certificate: &Path, key: &Path) -> Result<CertAuthority> {
    match load(certificate, key) {
        Ok(Some(authority)) => return Ok(authority),
        Ok(None) => {}
        Err(error) => tracing::warn!("making a new CA, the old one is not usable: {error:#}"),
    }
    let authority = CertAuthority::generate()?;
    let write = |file: &Path, content: &[u8]| {
        std::fs::write(file, content).with_context(|| format!("could not write {}", file.display()))
    };
    write(key, &protect(authority.private_key_der())?)?;
    write(certificate, authority.certificate_der())?;
    Ok(authority)
}

fn load(certificate: &Path, key: &Path) -> Result<Option<CertAuthority>> {
    if !certificate.exists() {
        return Ok(None);
    }
    let age = certificate
        .metadata()?
        .modified()?
        .elapsed()
        .unwrap_or_default();
    if age > RENEW_AFTER {
        return Ok(None);
    }
    let key = unprotect(&std::fs::read(key)?)?;
    Ok(Some(CertAuthority::load(
        std::fs::read(certificate)?,
        &key,
    )?))
}

/// One encrypted file.
pub struct SealedFile(pub PathBuf);

impl Vault for SealedFile {
    fn load(&self) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(&self.0) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            content => unprotect(&content?).map(Some).map_err(io::Error::other),
        }
    }

    fn save(&self, content: &[u8]) -> io::Result<()> {
        replace(&self.0, &protect(content).map_err(io::Error::other)?)
    }
}

fn blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Copies what Windows allocated, and frees it.
///
/// # Safety
/// `blob` must come from a successful call that leaves freeing to us.
unsafe fn take(blob: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: the caller's promise.
    unsafe {
        let data = std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(blob.pbData.cast())));
        data
    }
}

fn protect(data: &[u8]) -> Result<Vec<u8>> {
    let mut result = CRYPT_INTEGER_BLOB::default();
    let input = blob(data)?;
    // SAFETY: Windows only reads the input, and the output is ours to free.
    unsafe {
        let name = w!("pawcord");
        CryptProtectData(
            &input,
            name,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut result,
        )?;
        Ok(take(result))
    }
}

fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    let mut result = CRYPT_INTEGER_BLOB::default();
    let input = blob(data)?;
    // SAFETY: as above.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut result,
        )?;
        Ok(take(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_file_is_unreadable_without_windows() {
        let file = std::env::temp_dir().join(format!("pawcord-sealed-{}.bin", std::process::id()));
        let sealed = SealedFile(file.clone());
        assert!(sealed.load().unwrap().is_none());
        sealed.save(b"a deleted message").unwrap();
        assert_eq!(sealed.load().unwrap().unwrap(), b"a deleted message");
        let stored = std::fs::read(&file).unwrap();
        assert!(!stored.windows(7).any(|part| part == b"deleted"));
        std::fs::write(&file, b"broken").unwrap();
        assert!(sealed.load().is_err());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn the_ca_stays_the_same_until_it_is_damaged() {
        let folder = std::env::temp_dir().join(format!("pawcord-store-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (certificate, key) = (folder.join("ca.der"), folder.join("ca.key"));
        let get = || authority(&certificate, &key).unwrap();
        let first = get();
        assert_eq!(get().certificate_der(), first.certificate_der());
        let stored = std::fs::read(&key).unwrap();
        let secret = first.private_key_der();
        assert!(!stored.windows(secret.len()).any(|part| part == secret));
        // The key of another CA.
        std::fs::write(
            &key,
            protect(CertAuthority::generate().unwrap().private_key_der()).unwrap(),
        )
        .unwrap();
        let second = get();
        assert_ne!(second.certificate_der(), first.certificate_der());
        std::fs::write(&key, b"broken").unwrap();
        assert_ne!(get().certificate_der(), second.certificate_der());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
