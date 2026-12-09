//! Пароли серверов: в хранилище учётных данных Windows (Credential Manager), не в файлах Стрелы.
//! Не на Windows хранилища нет: пароль спрашивается каждый раз.

/// Имя записи в хранилище: одна на подключение.
#[cfg(windows)]
fn target(profile_id: u64) -> String {
    format!("Strela/{profile_id}")
}

#[cfg(windows)]
mod imp {
    use super::target;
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

    pub fn save(id: u64, user: &str, password: &str) -> std::io::Result<()> {
        let mut name = wide(&target(id));
        let mut user_w = wide(user);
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
        Ok(())
    }

    pub fn load(id: u64) -> Option<String> {
        let name = wide(&target(id));
        let mut p: *mut CREDENTIALW = null_mut();
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) } == FALSE {
            return None;
        }
        let text = unsafe {
            let c = &*p;
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        };
        unsafe { CredFree(p as *const _) };
        Some(text)
    }

    pub fn delete(id: u64) {
        let name = wide(&target(id));
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == FALSE {
            let _ = unsafe { GetLastError() } == ERROR_NOT_FOUND;
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn available() -> bool {
        false
    }
    pub fn save(_: u64, _: &str, _: &str) -> std::io::Result<()> {
        Err(std::io::Error::other("Хранилище паролей есть только в Windows"))
    }
    pub fn load(_: u64) -> Option<String> {
        None
    }
    pub fn delete(_: u64) {}
}

/// Есть ли на этой системе хранилище паролей.
pub fn available() -> bool {
    imp::available()
}

/// Сохраняет пароль подключения.
pub fn save(profile_id: u64, user: &str, password: &str) -> std::io::Result<()> {
    imp::save(profile_id, user, password)
}

/// Читает сохранённый пароль.
pub fn load(profile_id: u64) -> Option<String> {
    imp::load(profile_id)
}

/// Забывает пароль.
pub fn delete(profile_id: u64) {
    imp::delete(profile_id)
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn password_roundtrip_in_credential_manager() {
        let id = 9_000_000_000 + std::process::id() as u64;
        super::delete(id);
        assert_eq!(super::load(id), None);
        super::save(id, "mike", "пароль p@ss ✓").unwrap();
        assert_eq!(super::load(id).as_deref(), Some("пароль p@ss ✓"));
        super::save(id, "mike", "второй").unwrap();
        assert_eq!(super::load(id).as_deref(), Some("второй"));
        super::delete(id);
        assert_eq!(super::load(id), None);
    }
}
