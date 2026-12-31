//! This Windows user's device key (#432): an ECDSA P-256 key in the Windows key
//! store, not exportable. A signed grant names its public half, and the game
//! checks that it can sign with the private one, so a grant copied to another
//! computer or Windows user is worth nothing.

use std::io;

/// The persisted key's name. The game opens the same one.
pub const DEVICE_KEY: &str = "Project Resurrected account device";

/// The key grants are made out to. Production: [`CngKey`].
pub trait DeviceKey: Send + Sync {
    /// The public key, `X || Y` as 86 characters of unpadded base64url. Made
    /// first when there is none.
    fn public(&self) -> io::Result<String>;
    /// Deletes the key for good; none is not an error.
    fn delete(&self) -> io::Result<()>;
}

/// A named key of the current user in the Microsoft software key storage provider.
pub struct CngKey(pub String);

/// The launcher ships for Windows only; elsewhere there is no key and no grant.
#[cfg(not(windows))]
impl DeviceKey for CngKey {
    fn public(&self) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn delete(&self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
mod cng {
    use std::io;
    use std::ptr::null;

    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use windows_sys::core::{HRESULT, PCWSTR};
    use windows_sys::Win32::Foundation::{
        NTE_BAD_DATA, NTE_BAD_KEY, NTE_BAD_KEYSET, NTE_BAD_KEY_STATE, NTE_DECRYPTION_FAILURE,
        NTE_KEYSET_ENTRY_BAD, NTE_NO_KEY, NTE_SILENT_CONTEXT, NTE_UI_REQUIRED,
    };
    use windows_sys::Win32::Security::Cryptography::{
        NCryptCreatePersistedKey, NCryptDeleteKey, NCryptExportKey, NCryptFinalizeKey,
        NCryptFreeObject, NCryptGetProperty, NCryptOpenKey, NCryptOpenStorageProvider,
        NCryptSignHash, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
        MS_KEY_STORAGE_PROVIDER, NCRYPT_ALGORITHM_PROPERTY, NCRYPT_ECDSA_P256_ALGORITHM,
        NCRYPT_EXPORT_POLICY_PROPERTY, NCRYPT_OVERWRITE_KEY_FLAG, NCRYPT_SILENT_FLAG,
    };

    use super::{CngKey, DeviceKey};

    /// A provider or key handle, freed once.
    pub(super) struct Handle(pub(super) usize);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a live handle this value owns.
            unsafe { NCryptFreeObject(self.0) };
        }
    }

    fn ok(result: HRESULT) -> io::Result<()> {
        if result < 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }

    fn property(key: &Handle, name: PCWSTR) -> io::Result<Vec<u8>> {
        let (mut value, mut len) = (vec![0u8; 512], 0);
        // SAFETY: a live key, a static name and a buffer of the stated size.
        ok(unsafe {
            NCryptGetProperty(
                key.0,
                name,
                value.as_mut_ptr(),
                value.len() as u32,
                &mut len,
                NCRYPT_SILENT_FLAG,
            )
        })?;
        value.truncate(len as usize);
        Ok(value)
    }

    /// An ECDSA P-256 key that Windows never exports.
    fn stays_here(key: &Handle) -> io::Result<bool> {
        let p256: Vec<u8> = "ECDSA_P256\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        Ok(property(key, NCRYPT_ALGORITHM_PROPERTY)? == p256
            && property(key, NCRYPT_EXPORT_POLICY_PROPERTY)? == 0u32.to_le_bytes())
    }

    /// The key still signs without asking anyone, as the game needs. `false` only
    /// for the answers that say this key never will, such as after a forced
    /// password reset; any other failure may pass and is an error.
    fn signs(key: &Handle) -> io::Result<bool> {
        let (mut challenge, mut signature, mut len) = ([0u8; 32], [0u8; 64], 0);
        getrandom::fill(&mut challenge).map_err(|_| io::Error::other("no system randomness"))?;
        // SAFETY: a live key and buffers of the stated sizes.
        let result = unsafe {
            NCryptSignHash(
                key.0,
                null(),
                challenge.as_ptr(),
                challenge.len() as u32,
                signature.as_mut_ptr(),
                signature.len() as u32,
                &mut len,
                NCRYPT_SILENT_FLAG,
            )
        };
        if let NTE_BAD_KEY_STATE
        | NTE_KEYSET_ENTRY_BAD
        | NTE_BAD_KEY
        | NTE_NO_KEY
        | NTE_BAD_DATA
        | NTE_DECRYPTION_FAILURE
        | NTE_SILENT_CONTEXT
        | NTE_UI_REQUIRED = result
        {
            return Ok(false);
        }
        ok(result).map(|()| true)
    }

    impl CngKey {
        fn name(&self) -> Vec<u16> {
            self.0.encode_utf16().chain(Some(0)).collect()
        }

        fn provider() -> io::Result<Handle> {
            let mut provider = 0;
            // SAFETY: a static name and a live out pointer.
            ok(unsafe { NCryptOpenStorageProvider(&mut provider, MS_KEY_STORAGE_PROVIDER, 0) })?;
            Ok(Handle(provider))
        }

        /// The stored key, `None` when there is none.
        pub(super) fn open(&self, provider: &Handle) -> io::Result<Option<Handle>> {
            let mut key = 0;
            // SAFETY: a live provider, a NUL-terminated name and a live out pointer.
            let result = unsafe {
                NCryptOpenKey(
                    provider.0,
                    &mut key,
                    self.name().as_ptr(),
                    0,
                    NCRYPT_SILENT_FLAG,
                )
            };
            if result == NTE_BAD_KEYSET {
                return Ok(None);
            }
            ok(result)?;
            Ok(Some(Handle(key)))
        }

        /// A new key in place of any other. One whose stored properties no longer
        /// read is there for this call only: `open` finds none.
        fn create(&self, provider: &Handle) -> io::Result<Handle> {
            let mut key = 0;
            // SAFETY: as in `open`. The export policy stays the default: never.
            ok(unsafe {
                NCryptCreatePersistedKey(
                    provider.0,
                    &mut key,
                    NCRYPT_ECDSA_P256_ALGORITHM,
                    self.name().as_ptr(),
                    0,
                    NCRYPT_OVERWRITE_KEY_FLAG,
                )
            })?;
            let key = Handle(key);
            // SAFETY: the live key made above; only this call stores it.
            ok(unsafe { NCryptFinalizeKey(key.0, NCRYPT_SILENT_FLAG) })?;
            Ok(key)
        }
    }

    impl DeviceKey for CngKey {
        fn public(&self) -> io::Result<String> {
            let provider = Self::provider()?;
            let key = match self.open(&provider)? {
                Some(key) if stays_here(&key)? && signs(&key)? => key,
                // Copied elsewhere perhaps, broken, or none at all.
                _ => self.create(&provider)?,
            };
            // BCRYPT_ECCKEY_BLOB: the magic, the coordinate size, X, Y.
            let (mut blob, mut len) = ([0u8; 72], 0);
            // SAFETY: a live key and a buffer of the stated size.
            ok(unsafe {
                NCryptExportKey(
                    key.0,
                    0,
                    BCRYPT_ECCPUBLIC_BLOB,
                    null(),
                    blob.as_mut_ptr(),
                    blob.len() as u32,
                    &mut len,
                    0,
                )
            })?;
            let (head, xy) = blob.split_at(8);
            if len != 72
                || head[..4] != BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes()
                || head[4..] != 32u32.to_le_bytes()
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(URL_SAFE_NO_PAD.encode(xy))
        }

        fn delete(&self) -> io::Result<()> {
            let provider = Self::provider()?;
            let Some(key) = self.open(&provider)? else {
                return Ok(());
            };
            // SAFETY: a live key; a successful delete frees the handle itself.
            ok(unsafe { NCryptDeleteKey(key.0, NCRYPT_SILENT_FLAG) })?;
            std::mem::forget(key);
            Ok(())
        }
    }

    /// The real key store, under a name of this test process only: the key keeps
    /// its identity, signs what its public half verifies, never leaves the store,
    /// and is another one after a delete. One made beforehand that is exportable or
    /// of another kind is replaced, and so is one that broke.
    #[cfg(test)]
    #[test]
    fn the_real_key_signs_for_its_public_half_until_deleted() {
        use std::ptr::null_mut;
        use windows_sys::Win32::Security::Cryptography::{
            BCryptDestroyKey, BCryptImportKeyPair, BCryptVerifySignature, NCryptSetProperty,
            BCRYPT_ECCPRIVATE_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE, NCRYPT_ALLOW_EXPORT_FLAG,
            NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG, NCRYPT_ECDSA_P384_ALGORITHM,
            NCRYPT_UNIQUE_NAME_PROPERTY,
        };
        struct Gone(CngKey);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = self.0.delete();
            }
        }
        let name = format!("Project Resurrected test {}", std::process::id());
        let key = Gone(CngKey(name.clone()));
        let key = &key.0;
        key.delete().unwrap();
        let first = key.public().unwrap();
        assert_eq!(first.len(), 86);
        assert_eq!(CngKey(name).public().unwrap(), first, "kept in the store");

        let provider = CngKey::provider().unwrap();
        let open = key.open(&provider).unwrap().unwrap();
        let (hash, mut sig, mut len) = ([7u8; 32], [0u8; 64], 0);
        let mut public = BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes().to_vec();
        public.extend(32u32.to_le_bytes());
        public.extend(URL_SAFE_NO_PAD.decode(&first).unwrap());
        let mut theirs = null_mut();
        // SAFETY: live handles and buffers of the stated sizes throughout.
        unsafe {
            let signed = NCryptSignHash(
                open.0,
                null(),
                hash.as_ptr(),
                32,
                sig.as_mut_ptr(),
                64,
                &mut len,
                NCRYPT_SILENT_FLAG,
            );
            assert_eq!((signed, len), (0, 64));
            let imported = BCryptImportKeyPair(
                BCRYPT_ECDSA_P256_ALG_HANDLE,
                null_mut(),
                BCRYPT_ECCPUBLIC_BLOB,
                &mut theirs,
                public.as_ptr(),
                public.len() as u32,
                0,
            );
            assert_eq!(imported, 0);
            let verify = |sig: &[u8; 64]| {
                BCryptVerifySignature(theirs, null(), hash.as_ptr(), 32, sig.as_ptr(), 64, 0)
            };
            assert_eq!(verify(&sig), 0);
            sig[0] ^= 1;
            assert_ne!(verify(&sig), 0);
            BCryptDestroyKey(theirs);
            let mut private = [0u8; 256];
            let exported = NCryptExportKey(
                open.0,
                0,
                BCRYPT_ECCPRIVATE_BLOB,
                null(),
                private.as_mut_ptr(),
                private.len() as u32,
                &mut len,
                0,
            );
            assert!(exported < 0, "the private half is not exportable");
        }
        drop(open);

        key.delete().unwrap();
        key.delete().unwrap();
        assert!(key.open(&provider).unwrap().is_none());
        let second = key.public().unwrap();
        assert_ne!(second, first);

        let exportable = NCRYPT_ALLOW_EXPORT_FLAG | NCRYPT_ALLOW_PLAINTEXT_EXPORT_FLAG;
        for (algorithm, policy) in [
            (NCRYPT_ECDSA_P256_ALGORITHM, exportable),
            (NCRYPT_ECDSA_P384_ALGORITHM, 0),
        ] {
            key.delete().unwrap();
            let mut made = 0;
            // SAFETY: live handles, a NUL-terminated name and a 4-byte value.
            unsafe {
                let name = key.name();
                let created =
                    NCryptCreatePersistedKey(provider.0, &mut made, algorithm, name.as_ptr(), 0, 0);
                assert_eq!(created, 0);
                let set = NCryptSetProperty(
                    made,
                    NCRYPT_EXPORT_POLICY_PROPERTY,
                    policy.to_le_bytes().as_ptr(),
                    4,
                    0,
                );
                assert_eq!(set, 0);
                assert_eq!(NCryptFinalizeKey(made, NCRYPT_SILENT_FLAG), 0);
            }
            let made = Handle(made);
            assert!(!stays_here(&made).unwrap());
            drop(made);
            let fresh = key.public().unwrap();
            let open = key.open(&provider).unwrap().unwrap();
            assert!(stays_here(&open).unwrap());
            assert_eq!(key.public().unwrap(), fresh, "replaced once");
        }

        // Damage this test's own key file as a lost password would: Windows can no
        // longer open the private key, or not even the properties before it.
        const DPAPI: [u8; 8] = [0xd0, 0x8c, 0x9d, 0xdf, 0x01, 0x15, 0xd1, 0x11];
        for (properties, opens) in [(false, true), (true, false)] {
            // A fresh one: Windows still signs from memory with a key it has used.
            key.delete().unwrap();
            let before = key.public().unwrap();
            let open = key.open(&provider).unwrap().unwrap();
            let file = property(&open, NCRYPT_UNIQUE_NAME_PROPERTY).unwrap();
            drop(open);
            let file: Vec<u16> = file
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|c| *c != 0)
                .collect();
            let file = std::path::Path::new(&std::env::var_os("APPDATA").unwrap())
                .join(r"Microsoft\Crypto\Keys")
                .join(String::from_utf16(&file).unwrap());
            let mut bytes = std::fs::read(&file).unwrap();
            if properties {
                let sealed = bytes.windows(8).position(|w| w == DPAPI).unwrap();
                bytes[sealed + 20] ^= 1;
            } else {
                *bytes.last_mut().unwrap() ^= 1;
            }
            // In place: Windows refuses to truncate a hidden system file.
            let mut open = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
            std::io::Write::write_all(&mut open, &bytes).unwrap();
            drop(open);
            let broken = key.open(&provider).unwrap();
            assert_eq!(broken.is_some(), opens);
            assert!(broken.is_none_or(|k| !signs(&k).unwrap()));
            let fresh = key.public().unwrap();
            assert_ne!(fresh, before);
            assert_eq!(key.public().unwrap(), fresh, "replaced once");
        }
    }
}
