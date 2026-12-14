//! Системные мелочи для файловых операций: тип диска, перенос без замены,
//! скрытый атрибут, фоновый приоритет ввода-вывода, «ПК занят».

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Тип накопителя: от него зависит число потоков копирования.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DiskKind {
    /// Не удалось определить — ведём себя как с SSD.
    #[default]
    Unknown,
    Hdd,
    Ssd,
    Nvme,
    Network,
}

impl DiskKind {
    pub fn title(self) -> &'static str {
        match self {
            DiskKind::Unknown => "диск",
            DiskKind::Hdd => "HDD",
            DiskKind::Ssd => "SSD",
            DiskKind::Nvme => "NVMe",
            DiskKind::Network => "сеть",
        }
    }

    /// Сколько файлов копировать одновременно.
    pub fn workers(self) -> usize {
        match self {
            // Головке HDD параллельные запросы только мешают: строго по одному.
            DiskKind::Hdd => 1,
            DiskKind::Ssd | DiskKind::Unknown => 4,
            // NVMe и сеть выигрывают от глубокой очереди.
            DiskKind::Nvme | DiskKind::Network => 8,
        }
    }

    /// Медленнейший из двух: копирование упирается в него.
    pub fn slowest(a: DiskKind, b: DiskKind) -> DiskKind {
        let rank = |k: DiskKind| match k {
            DiskKind::Hdd => 0,
            DiskKind::Network => 1,
            DiskKind::Unknown | DiskKind::Ssd => 2,
            DiskKind::Nvme => 3,
        };
        if rank(a) <= rank(b) {
            a
        } else {
            b
        }
    }
}

/// Запущены ли с правами администратора (тогда «Анализ места» читает MFT напрямую).
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut e: TOKEN_ELEVATION = std::mem::zeroed();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut e as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && e.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// Тип диска, на котором лежит путь. Результат кешируется по тому.
pub fn disk_kind(path: &Path) -> DiskKind {
    static CACHE: Mutex<Option<HashMap<PathBuf, DiskKind>>> = Mutex::new(None);
    let Some(root) = volume_root(path) else {
        return DiskKind::Unknown;
    };
    if let Some(k) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&root) {
        return *k;
    }
    let k = detect(&root);
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(root, k);
    k
}

#[cfg(windows)]
fn volume_root(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: строка завершена нулём, длина буфера передана верно.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

#[cfg(not(windows))]
fn volume_root(_path: &Path) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn detect(root: &Path) -> DiskKind {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        BusTypeNvme, CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
        IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let s = root.to_string_lossy();
    if s.starts_with("\\\\") && !s.starts_with("\\\\?\\") {
        return DiskKind::Network;
    }
    // «C:\» → «\\.\C:» — устройство тома.
    let letter = s.trim_start_matches("\\\\?\\").trim_end_matches('\\');
    if letter.len() != 2 || !letter.ends_with(':') {
        return DiskKind::Unknown;
    }
    let dev: Vec<u16> = format!("\\\\.\\{letter}").encode_utf16().chain(Some(0)).collect();
    // SAFETY: путь завершён нулём; доступ 0 — только запросы свойств.
    let h = unsafe {
        CreateFileW(
            dev.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return DiskKind::Unknown;
    }
    let query = |prop, out: *mut c_void, size: u32| -> bool {
        let q = STORAGE_PROPERTY_QUERY {
            PropertyId: prop,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut got = 0u32;
        // SAFETY: буферы живут во время вызова, размеры переданы верно.
        unsafe {
            DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as *const c_void,
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                out,
                size,
                &mut got,
                std::ptr::null_mut(),
            ) != 0
        }
    };
    // SAFETY: обе структуры — POD, нули допустимы.
    let mut dev_desc: STORAGE_DEVICE_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut seek: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let nvme = query(
        StorageDeviceProperty,
        &mut dev_desc as *mut _ as *mut c_void,
        std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32,
    ) && dev_desc.BusType == BusTypeNvme;
    let seek_ok = query(
        StorageDeviceSeekPenaltyProperty,
        &mut seek as *mut _ as *mut c_void,
        std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
    );
    // SAFETY: дескриптор открыт выше.
    unsafe { CloseHandle(h) };
    if nvme {
        DiskKind::Nvme
    } else if seek_ok && seek.IncursSeekPenalty {
        DiskKind::Hdd
    } else if seek_ok {
        DiskKind::Ssd
    } else {
        DiskKind::Unknown
    }
}

#[cfg(not(windows))]
fn detect(_root: &Path) -> DiskKind {
    DiskKind::Unknown
}

/// Переносит/переименовывает, но никогда не заменяет существующий файл или папку:
/// если цель появилась — ошибка `AlreadyExists`.
pub fn move_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let (a, b) = (wide(from), wide(to));
        // Флаги 0: без замены и без копирования между томами — только мгновенный перенос.
        // SAFETY: строки завершены нулём.
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        // ERROR_ALREADY_EXISTS (183) и ERROR_FILE_EXISTS (80).
        if matches!(e.raw_os_error(), Some(80) | Some(183)) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, e));
        }
        Err(e)
    }
    #[cfg(not(windows))]
    {
        if std::fs::symlink_metadata(to).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "цель уже существует"));
        }
        let md = std::fs::symlink_metadata(from)?;
        if md.is_file() {
            // link() не заменяет существующий файл — атомарная проверка.
            match std::fs::hard_link(from, to) {
                Ok(()) => return std::fs::remove_file(from),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
                Err(_) => {}
            }
        }
        std::fs::rename(from, to)
    }
}

/// Ошибка «другой том»: мгновенный перенос невозможен, нужно копировать.
pub fn is_cross_device(e: &io::Error) -> bool {
    // Windows: ERROR_NOT_SAME_DEVICE (17); Unix: EXDEV (18).
    e.kind() == io::ErrorKind::CrossesDevices
        || matches!(e.raw_os_error(), Some(17) if cfg!(windows))
        || matches!(e.raw_os_error(), Some(18) if cfg!(unix))
}

#[cfg(windows)]
pub(crate) fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let s = p.as_os_str();
    let long = s.len() >= 240
        && p.is_absolute()
        && !s.to_string_lossy().starts_with("\\\\")
        && !s.to_string_lossy().contains('/')
        && !p.components().any(|c| matches!(c, std::path::Component::ParentDir));
    let prefix: &[u16] = if long { &[92, 92, 63, 92] } else { &[] };
    prefix.iter().copied().chain(s.encode_wide()).chain(Some(0)).collect()
}

/// Идентичность файла: (том, номер файла) и число жёстких ссылок.
/// Разные пути (junction, subst, сетевой диск, имя 8.3, ссылка) к одному файлу дают одно и то же.
pub fn file_id(p: &Path) -> Option<((u64, u64), u64)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        let w = wide(p);
        // SAFETY: строка завершена нулём; открываем только для чтения атрибутов.
        unsafe {
            let h = CreateFileW(
                w.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            let ok = GetFileInformationByHandle(h, &mut info) != 0;
            CloseHandle(h);
            ok.then(|| {
                (
                    (
                        info.dwVolumeSerialNumber as u64,
                        ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
                    ),
                    info.nNumberOfLinks as u64,
                )
            })
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(p).ok()?;
        Some(((m.dev(), m.ino()), m.nlink()))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = p;
        None
    }
}

/// Два пути ведут к одному и тому же файлу или папке.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (file_id(a), file_id(b)) {
        (Some((x, _)), Some((y, _))) => x == y,
        _ => false,
    }
}

/// Ставит атрибут «скрытый» (Windows); на других системах ничего не делает.
pub fn set_hidden(p: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let w = wide(p);
        // SAFETY: строка завершена нулём.
        unsafe {
            let a = GetFileAttributesW(w.as_ptr());
            if a != u32::MAX {
                SetFileAttributesW(w.as_ptr(), a | FILE_ATTRIBUTE_HIDDEN);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = p;
}

/// Снимает атрибут «скрытый».
pub fn clear_hidden(p: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let w = wide(p);
        // SAFETY: строка завершена нулём.
        unsafe {
            let a = GetFileAttributesW(w.as_ptr());
            if a != u32::MAX {
                SetFileAttributesW(w.as_ptr(), a & !FILE_ATTRIBUTE_HIDDEN);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = p;
}

/// Фоновый режим текущего потока: низкий приоритет ввода-вывода и памяти,
/// как у Windows Update. Возвращает, удалось ли переключить.
pub fn set_background_io(on: bool) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
        };
        let mode = if on {
            THREAD_MODE_BACKGROUND_BEGIN
        } else {
            THREAD_MODE_BACKGROUND_END
        };
        // SAFETY: псевдодескриптор текущего потока.
        unsafe { SetThreadPriority(GetCurrentThread(), mode) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = on;
        false
    }
}

/// «ПК занят»: человек работает в другой программе или процессор загружен больше чем на 60 %.
/// Опрос не чаще раза в 2 секунды, между вызовами — прошлый ответ.
pub fn pc_busy() -> bool {
    struct State {
        at: Option<Instant>,
        busy: bool,
        cpu: Option<(u64, u64)>,
    }
    static ST: Mutex<State> = Mutex::new(State {
        at: None,
        busy: false,
        cpu: None,
    });
    let mut st = ST.lock().unwrap();
    if st.at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
        return st.busy;
    }
    st.at = Some(Instant::now());
    let (cpu_now, user_active) = sample();
    let cpu_busy = match (st.cpu, cpu_now) {
        (Some((idle0, total0)), Some((idle1, total1))) if total1 > total0 => {
            let busy = 1.0 - (idle1 - idle0) as f64 / (total1 - total0) as f64;
            busy > 0.6
        }
        _ => false,
    };
    st.cpu = cpu_now;
    st.busy = cpu_busy || user_active;
    st.busy
}

/// (простой, всего) времени процессора и «человек работает в другом окне».
#[cfg(windows)]
fn sample() -> (Option<(u64, u64)>, bool) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetSystemTimes};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: указатели на локальные структуры.
    let cpu =
        (unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0).then(|| (ft(idle), ft(kernel) + ft(user)));
    // SAFETY: простые вызовы без владения памятью.
    let active = unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        let recent = GetLastInputInfo(&mut lii) != 0 && GetTickCount().wrapping_sub(lii.dwTime) < 30_000;
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        recent && pid != GetCurrentProcessId()
    };
    (cpu, active)
}

#[cfg(not(windows))]
fn sample() -> (Option<(u64, u64)>, bool) {
    // /proc/stat: cpu user nice system idle iowait …
    let cpu = std::fs::read_to_string("/proc/stat").ok().and_then(|s| {
        let line = s.lines().next()?;
        let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
        (v.len() >= 4).then(|| (v[3] + v.get(4).copied().unwrap_or(0), v.iter().sum()))
    });
    (cpu, false)
}

/// Additional named data streams cannot be represented on FTP/SFTP.
pub(crate) fn ensure_single_stream(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if !named_streams(path)?.is_empty() {
        return Err(io::Error::other(
            "Файл содержит дополнительные потоки NTFS, оригинал оставлен",
        ));
    }
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn named_streams(path: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA,
    };
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let w = wide(path);
    // SAFETY: the path is NUL terminated, the output buffer lives through both calls.
    let h = unsafe { FindFirstStreamW(w.as_ptr(), FindStreamInfoStandard, (&raw mut data).cast(), 0) };
    if h == INVALID_HANDLE_VALUE {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
            return Ok(Vec::new());
        }
        return Err(e);
    }
    let mut streams = Vec::new();
    loop {
        let len = data
            .cStreamName
            .iter()
            .position(|&x| x == 0)
            .unwrap_or(data.cStreamName.len());
        let name = std::ffi::OsString::from_wide(&data.cStreamName[..len]);
        if name != "::$DATA" {
            streams.push(name);
        }
        // SAFETY: h is the valid stream search handle opened above.
        if unsafe { FindNextStreamW(h, (&raw mut data).cast()) } == 0 {
            let e = io::Error::last_os_error();
            unsafe {
                FindClose(h);
            }
            if e.raw_os_error() != Some(ERROR_HANDLE_EOF as i32) {
                return Err(e);
            }
            break;
        }
    }
    streams.sort();
    Ok(streams)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slowest_disk_decides() {
        assert_eq!(DiskKind::slowest(DiskKind::Nvme, DiskKind::Hdd), DiskKind::Hdd);
        assert_eq!(DiskKind::slowest(DiskKind::Nvme, DiskKind::Ssd), DiskKind::Ssd);
        assert_eq!(DiskKind::Hdd.workers(), 1);
        assert!(DiskKind::Nvme.workers() >= 8);
    }

    #[test]
    fn move_noreplace_never_overwrites() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        let e = move_noreplace(&a, &b).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&b).unwrap(), b"B");
        assert_eq!(std::fs::read(&a).unwrap(), b"A");
        let c = t.path().join("c");
        move_noreplace(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&c).unwrap(), b"A");
        // Папки тоже.
        std::fs::create_dir(t.path().join("d1")).unwrap();
        std::fs::create_dir(t.path().join("d2")).unwrap();
        assert!(move_noreplace(&t.path().join("d1"), &t.path().join("d2")).is_err());
        move_noreplace(&t.path().join("d1"), &t.path().join("d3")).unwrap();
        assert!(t.path().join("d3").is_dir());
    }

    #[test]
    fn same_file_sees_through_links() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(t.path().join("b"), b"x").unwrap();
        assert!(same_file(&a, &a));
        assert!(!same_file(&a, &t.path().join("b")));
        std::fs::hard_link(&a, t.path().join("h")).unwrap();
        assert!(same_file(&a, &t.path().join("h")));
        assert_eq!(file_id(&a).unwrap().1, 2);
        #[cfg(unix)]
        {
            std::fs::create_dir(t.path().join("d")).unwrap();
            std::os::unix::fs::symlink(t.path().join("d"), t.path().join("j")).unwrap();
            assert!(same_file(&t.path().join("d"), &t.path().join("j")));
        }
    }

    #[test]
    fn busy_probe_does_not_panic() {
        let _ = pc_busy();
        let _ = pc_busy();
    }
}
