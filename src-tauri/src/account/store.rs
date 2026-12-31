//! The session at rest: one DPAPI-sealed file in the per-user app data folder.

use std::io;
use std::path::PathBuf;

/// Where the reusable session lives between launches. Production: [`DpapiFile`].
pub trait SecretStore: Send + Sync {
    /// The stored secret, `None` when there is none.
    fn load(&self) -> io::Result<Option<Vec<u8>>>;
    /// Replaces the stored secret.
    fn save(&self, secret: &[u8]) -> io::Result<()>;
    /// Removes the stored secret; nothing stored is not an error.
    fn clear(&self) -> io::Result<()>;
}

/// Binds sealed blobs to this purpose: another DPAPI blob of the same user does not open here.
const ENTROPY: &[u8] = b"resurrected-launcher/project-account/v1";

/// A file sealed with Windows DPAPI under the current user (not the machine), so
/// only this Windows user on this computer opens it, and DPAPI's MAC refuses
/// tampered bytes.
pub struct DpapiFile(pub PathBuf);

impl SecretStore for DpapiFile {
    fn load(&self) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(&self.0) {
            Ok(sealed) => dpapi::unprotect(&sealed).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn save(&self, secret: &[u8]) -> io::Result<()> {
        let sealed = dpapi::protect(secret)?;
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Written beside and renamed over, so a crash leaves the old or the new session.
        let tmp = self.0.with_extension("tmp");
        std::fs::write(&tmp, sealed)?;
        std::fs::rename(&tmp, &self.0)
    }

    fn clear(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.0) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(windows)]
mod dpapi {
    use std::io;

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::ENTROPY;

    fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
        Ok(CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidInput)?,
            pbData: bytes.as_ptr().cast_mut(),
        })
    }

    /// Copies DPAPI's output and frees it with LocalFree, as CryptProtectData requires.
    fn take(ok: i32, out: CRYPT_INTEGER_BLOB) -> io::Result<Vec<u8>> {
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success DPAPI returns cbData readable bytes at pbData, owned by us.
        let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        // SAFETY: pbData was allocated by DPAPI with LocalAlloc and is freed once.
        unsafe { LocalFree(out.pbData.cast()) };
        Ok(bytes)
    }

    pub fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
        let (input, entropy) = (blob(plain)?, blob(ENTROPY)?);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: the input blobs borrow live slices; DPAPI does not write through them.
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        take(ok, out)
    }

    pub fn unprotect(sealed: &[u8]) -> io::Result<Vec<u8>> {
        let (input, entropy) = (blob(sealed)?, blob(ENTROPY)?);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in protect; no description is requested.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        take(ok, out)
    }
}

/// The launcher ships for Windows only; elsewhere nothing is ever stored.
#[cfg(not(windows))]
mod dpapi {
    use std::io;

    pub fn protect(_: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn unprotect(_: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn dpapi_file_round_trips_and_refuses_tampering() {
        // A disposable folder, never the launcher's real app data.
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiFile(dir.path().join("account").join("session.bin"));
        assert!(store.load().unwrap().is_none());
        store.save(b"secret-refresh-token").unwrap();
        let sealed = std::fs::read(&store.0).unwrap();
        assert!(!sealed
            .windows(b"secret-refresh-token".len())
            .any(|w| w == b"secret-refresh-token"));
        assert_eq!(store.load().unwrap().unwrap(), b"secret-refresh-token");

        let mut bad = sealed.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        std::fs::write(&store.0, bad).unwrap();
        assert!(store.load().is_err(), "tampered blob must not open");

        std::fs::write(&store.0, sealed).unwrap();
        assert!(store.load().unwrap().is_some());
        store.clear().unwrap();
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
    }
}
