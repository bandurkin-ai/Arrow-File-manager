use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Drive {
    /// «C:\»
    pub root: PathBuf,
    /// «C:»
    pub label: String,
    pub free: Option<u64>,
    pub total: Option<u64>,
}

#[cfg(windows)]
pub fn list_drives() -> Vec<Drive> {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let letter = (b'A' + i) as char;
            let root = PathBuf::from(format!("{letter}:\\"));
            let (free, total) = space(&root);
            Drive {
                root,
                label: format!("{letter}:"),
                free,
                total,
            }
        })
        .collect()
}

#[cfg(not(windows))]
pub fn list_drives() -> Vec<Drive> {
    let mut v = vec![Drive {
        root: PathBuf::from("/"),
        label: "/".into(),
        free: None,
        total: None,
    }];
    if let Some(home) = std::env::var_os("HOME") {
        v.push(Drive {
            root: PathBuf::from(home),
            label: "~".into(),
            free: None,
            total: None,
        });
    }
    v
}

/// Свободно / всего на томе, где лежит путь.
#[cfg(windows)]
pub fn space(path: &std::path::Path) -> (Option<u64>, Option<u64>) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 {
        (Some(avail), Some(total))
    } else {
        (None, None)
    }
}

#[cfg(not(windows))]
pub fn space(_path: &std::path::Path) -> (Option<u64>, Option<u64>) {
    (None, None)
}
