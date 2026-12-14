//! Пароли серверов: в хранилище учётных данных Windows (Credential Manager), не в файлах Стрелы.
//! Не на Windows хранилища нет: пароль спрашивается каждый раз.

use super::Profile;
use sha2::{Digest, Sha256};

/// Endpoint identity is encoded without ambiguity; legacy ID-only credentials are never read.
#[cfg_attr(not(any(test, windows)), allow(dead_code))]
fn target(p: &Profile) -> String {
    let endpoint =
        serde_json::to_vec(&(p.protocol.scheme(), p.host.to_lowercase(), p.port, &p.user)).expect("endpoint");
    let digest = Sha256::digest(endpoint);
    format!("Strela/{}/{digest:x}", p.id)
}

#[cfg(windows)]
mod imp {
    use super::{target, Profile};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND, FALSE};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn available() -> bool {
        true
    }

    pub fn save(p: &Profile, password: &str) -> std::io::Result<()> {
        let mut name = wide(&target(p));
        let mut user_w = wide(&p.user);
        // Пароль хранится как UTF-16 без завершающего нуля.
        let blob: Vec<u8> = password.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            Comment: null_mut(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_ptr() as *mut u8,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: null_mut(),
            TargetAlias: null_mut(),
            UserName: user_w.as_mut_ptr(),
        };
        if unsafe { CredWriteW(&cred, 0) } == FALSE {
            return Err(std::io::Error::last_os_error());
        }
        delete_target(&format!("Strela/{}", p.id))
    }

    pub fn load(p: &Profile) -> std::io::Result<Option<String>> {
        let name = wide(&target(p));
        let mut p: *mut CREDENTIALW = null_mut();
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) } == FALSE {
            return if unsafe { GetLastError() } == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(std::io::Error::last_os_error())
            };
        }
        let result = unsafe {
            let c = &*p;
            if c.CredentialBlobSize % 2 != 0 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Неверный формат сохранённого пароля",
                ))
            } else if c.CredentialBlobSize == 0 {
                Ok(String::new())
            } else {
                let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect();
                String::from_utf16(&units).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Неверная кодировка сохранённого пароля",
                    )
                })
            }
        };
        unsafe { CredFree(p as *const _) };
        result.map(Some)
    }

    fn delete_target(target: &str) -> std::io::Result<()> {
        let name = wide(target);
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == FALSE
            && unsafe { GetLastError() } != ERROR_NOT_FOUND
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn delete(p: &Profile) -> std::io::Result<()> {
        delete_target(&target(p))?;
        delete_target(&format!("Strela/{}", p.id))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Profile;
    pub fn available() -> bool {
        false
    }
    pub fn save(_: &Profile, _: &str) -> std::io::Result<()> {
        Err(std::io::Error::other("Хранилище паролей есть только в Windows"))
    }
    pub fn load(_: &Profile) -> std::io::Result<Option<String>> {
        Ok(None)
    }
    pub fn delete(_: &Profile) -> std::io::Result<()> {
        Ok(())
    }
}

/// Есть ли на этой системе хранилище паролей.
pub fn available() -> bool {
    imp::available()
}

/// Сохраняет пароль подключения.
pub fn save(profile: &Profile, password: &str) -> std::io::Result<()> {
    imp::save(profile, password)
}

/// Читает сохранённый пароль.
pub fn load(profile: &Profile) -> std::io::Result<Option<String>> {
    imp::load(profile)
}

/// Забывает пароль.
pub fn delete(profile: &Profile) -> std::io::Result<()> {
    imp::delete(profile)
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn password_roundtrip_in_credential_manager() {
        let id = 9_000_000_000 + std::process::id() as u64;
        let p = super::Profile {
            id,
            user: "mike".into(),
            ..Default::default()
        };
        super::delete(&p).unwrap();
        assert_eq!(super::load(&p).unwrap(), None);
        super::save(&p, "пароль p@ss ✓").unwrap();
        assert_eq!(super::load(&p).unwrap().as_deref(), Some("пароль p@ss ✓"));
        super::save(&p, "второй").unwrap();
        assert_eq!(super::load(&p).unwrap().as_deref(), Some("второй"));
        super::delete(&p).unwrap();
        assert_eq!(super::load(&p).unwrap(), None);
    }
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;
    #[test]
    fn password_targets_bind_all_endpoint_fields() {
        let p = Profile {
            id: 10,
            host: "example.org".into(),
            ..Default::default()
        };
        let original = target(&p);
        for changed in [
            Profile {
                host: "attacker.org".into(),
                ..p.clone()
            },
            Profile { port: 22, ..p.clone() },
            Profile {
                user: "other".into(),
                ..p.clone()
            },
            Profile {
                protocol: super::super::Protocol::Ftp,
                ..p.clone()
            },
        ] {
            assert_ne!(original, target(&changed));
        }
    }
}
