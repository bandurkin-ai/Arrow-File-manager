//! Действия, которым нужна Windows (и «упрямое» удаление, которое работает везде).
#![cfg_attr(not(windows), allow(dead_code))]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::exec::exec;
use super::{Action, Attrs, Compress, LinkKind, Sink};

fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Это действие доступно только в Windows",
    ))
}

// ---------- построение команд (чистые функции: проверяются тестами) ----------

/// «C», «c:», «C:\» → «C:».
pub(crate) fn norm_volume(v: &str) -> String {
    let c = v.trim().trim_end_matches(['\\', '/']).trim_end_matches(':');
    format!("{}:", c.to_uppercase())
}

pub(crate) fn compact_args(path: &Path, is_dir: bool, algo: Option<Compress>) -> Vec<String> {
    let p = path.display().to_string();
    let mut a: Vec<String> = Vec::new();
    match algo {
        Some(al) => {
            a.push("/C".into());
            if is_dir {
                a.push(format!("/S:{p}"));
                a.push("/I".into());
                a.push("/A".into());
            }
            match al {
                Compress::Ntfs => {}
                other => a.push(format!("/EXE:{}", other.arg())),
            }
        }
        None => {
            a.push("/U".into());
            if is_dir {
                a.push(format!("/S:{p}"));
                a.push("/I".into());
                a.push("/A".into());
            }
            a.push("/EXE".into());
        }
    }
    if !is_dir {
        a.push(p);
    }
    a
}

pub(crate) fn cipher_args(path: &Path, is_dir: bool, encrypt: bool) -> Vec<String> {
    let p = path.display().to_string();
    let mut a = vec![if encrypt { "/E".to_string() } else { "/D".to_string() }];
    if is_dir {
        a.push(format!("/S:{p}"));
        a.push("/I".into());
    }
    a.push("/A".into());
    if !is_dir {
        a.push(p);
    }
    a
}

/// SID группы «Администраторы» не зависит от языка системы.
const ADMINS: &str = "*S-1-5-32-544";

pub(crate) fn takeown_args(path: &Path) -> [Vec<String>; 2] {
    let p = path.display().to_string();
    [
        vec![
            p.clone(),
            "/setowner".into(),
            ADMINS.into(),
            "/T".into(),
            "/L".into(),
            "/C".into(),
            "/Q".into(),
        ],
        vec![
            p,
            "/grant".into(),
            format!("{ADMINS}:F"),
            "/T".into(),
            "/L".into(),
            "/C".into(),
            "/Q".into(),
        ],
    ]
}

pub(crate) fn reset_acl_args(path: &Path) -> Vec<String> {
    vec![
        path.display().to_string(),
        "/reset".into(),
        "/T".into(),
        "/L".into(),
        "/C".into(),
        "/Q".into(),
    ]
}

pub(crate) fn fast_delete_args(empty: &Path, target: &Path) -> Vec<String> {
    vec![
        empty.display().to_string(),
        target.display().to_string(),
        "/MIR".into(),
        "/NJH".into(),
        "/NJS".into(),
        "/NDL".into(),
        "/NFL".into(),
        "/NP".into(),
        "/R:1".into(),
        "/W:1".into(),
        "/MT:16".into(),
    ]
}

pub(crate) fn defrag_args(volume: &str, analyze: bool) -> Vec<String> {
    vec![
        norm_volume(volume),
        if analyze { "/A".into() } else { "/O".into() },
        "/U".into(),
        "/V".into(),
    ]
}

pub(crate) fn chkdsk_args(volume: &str, fix: bool) -> Vec<String> {
    let mut a = vec![norm_volume(volume)];
    if fix {
        a.push("/F".into());
    }
    a
}

pub(crate) fn vss_delete_args(volume: &str, oldest: bool) -> Vec<String> {
    let mut a = vec![
        "delete".into(),
        "shadows".into(),
        format!("/For={}", norm_volume(volume)),
    ];
    a.push(if oldest { "/Oldest".into() } else { "/All".into() });
    a.push("/Quiet".into());
    a
}

pub(crate) fn sparse_args(path: &Path, on: bool) -> Vec<String> {
    vec![
        "sparse".into(),
        "setflag".into(),
        path.display().to_string(),
        if on { "1".into() } else { "0".into() },
    ]
}

/// cmd разбирает строку сам: эти знаки превратили бы имя папки в команду.
pub(crate) fn cmd_unsafe(p: &Path) -> bool {
    p.display()
        .to_string()
        .contains(['&', '|', '<', '>', '^', '%', '"', '(', ')', '!', '\n', '\r'])
}

pub(crate) fn mklink_junction_args(link: &Path, target: &Path) -> Vec<String> {
    vec![
        "/C".into(),
        "mklink".into(),
        "/J".into(),
        link.display().to_string(),
        target.display().to_string(),
    ]
}

/// PowerShell: создать теневую копию тома и вывести путь устройства и идентификатор.
pub(crate) fn shadow_create_script(volume: &str) -> String {
    format!(
        "$r=(Get-WmiObject -List Win32_ShadowCopy).Create('{v}\\','ClientAccessible'); \
         if($r.ReturnValue -ne 0){{ Write-Output ('ERR '+$r.ReturnValue); exit 1 }}; \
         $s=Get-WmiObject Win32_ShadowCopy | Where-Object {{ $_.ID -eq $r.ShadowID }}; \
         Write-Output ('DEV '+$s.DeviceObject); Write-Output ('ID '+$r.ShadowID)",
        v = norm_volume(volume)
    )
}

pub(crate) fn shadow_delete_script(id: &str) -> String {
    format!(
        "(Get-WmiObject Win32_ShadowCopy | Where-Object {{ $_.ID -eq '{}' }}).Delete()",
        id.replace('\'', "")
    )
}

// ---------- удаление, которое переживает «запрещённые» имена и длинные пути ----------

/// Путь в форме `\\?\…`: снимает ограничение в 260 символов и позволяет имена с точкой/пробелом
/// в конце, а также `con`, `nul`, `aux`. На других системах путь не меняется.
pub fn extended_path(p: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.display().to_string();
        if s.starts_with(r"\\?\") {
            return p.to_path_buf();
        }
        let abs = if p.is_absolute() {
            s
        } else {
            std::env::current_dir()
                .map(|d| d.join(p).display().to_string())
                .unwrap_or(s)
        };
        let abs = abs.replace('/', "\\");
        if let Some(rest) = abs.strip_prefix(r"\\") {
            PathBuf::from(format!(r"\\?\UNC\{rest}"))
        } else {
            PathBuf::from(format!(r"\\?\{abs}"))
        }
    }
    #[cfg(not(windows))]
    {
        p.to_path_buf()
    }
}

/// Папка по атрибутам (junction и ссылки на папки Rust не всегда считает папками).
fn is_dir_attr(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & 0x10 != 0
    }
    #[cfg(not(windows))]
    {
        md.is_dir()
    }
}

fn is_reparse(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

fn clear_readonly(p: &Path) {
    if let Ok(md) = fs::symlink_metadata(p) {
        let mut perm = md.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(p, perm);
        }
    }
}

/// Удаляет один файл (или ссылку), снимая «только чтение».
pub fn remove_file_force(p: &Path) -> io::Result<()> {
    let ep = extended_path(p);
    match fs::remove_file(&ep) {
        Ok(()) => Ok(()),
        Err(_) => {
            clear_readonly(&ep);
            fs::remove_file(&ep)
        }
    }
}

/// Удаляет файл или папку со всем содержимым. Ссылки и соединения папок снимаются сами,
/// их цель не трогается. Возвращает число удалённых объектов.
pub fn remove_tree_force(p: &Path, cancel: &dyn Fn() -> bool, depth: usize) -> io::Result<u64> {
    let ep = extended_path(p);
    let md = fs::symlink_metadata(&ep)?;
    if cancel() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
    }
    if is_reparse(&md) || !md.is_dir() {
        // Ссылка на папку на Windows снимается как папка, на других системах — как файл.
        let as_dir = is_dir_attr(&md);
        let r = if as_dir {
            fs::remove_dir(&ep)
        } else {
            fs::remove_file(&ep)
        };
        if r.is_err() {
            clear_readonly(&ep);
            if as_dir {
                fs::remove_dir(&ep)?
            } else {
                fs::remove_file(&ep)?
            }
        } else {
            r?
        }
        return Ok(1);
    }
    if depth > 200 {
        return Err(io::Error::other("Слишком глубокая вложенность"));
    }
    let mut n = 0;
    for e in fs::read_dir(&ep)? {
        let e = e?;
        n += remove_tree_force(&e.path(), cancel, depth + 1)?;
    }
    if fs::remove_dir(&ep).is_err() {
        clear_readonly(&ep);
        fs::remove_dir(&ep)?;
    }
    Ok(n + 1)
}

/// Отказ для корня диска, `.`/`..` и относительных путей.
fn guard_path(p: &Path) -> io::Result<()> {
    use std::path::Component;
    let bad = |m: &str| Err(io::Error::new(io::ErrorKind::InvalidInput, m.to_string()));
    if !p.is_absolute() {
        return bad("Нужен полный путь");
    }
    if p.components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return bad("В пути не должно быть «.» и «..»");
    }
    if p.parent().is_none() {
        return bad("Корень диска так удалять нельзя");
    }
    Ok(())
}

fn force_delete(paths: &[PathBuf], take_ownership: bool, sink: &Sink) -> io::Result<()> {
    let cancel = || sink.cancelled();
    let (mut ok, mut failed) = (0u64, 0usize);
    for (i, p) in paths.iter().enumerate() {
        if sink.cancelled() {
            sink.line("Отменено");
            break;
        }
        sink.set_stage(format!("Удаляю {} из {}: {}", i + 1, paths.len(), p.display()));
        sink.set_fraction(if paths.len() > 1 {
            Some(i as f32 / paths.len() as f32)
        } else {
            None
        });
        if let Err(e) = guard_path(p) {
            failed += 1;
            sink.line(format!("{}: {e}", p.display()));
            continue;
        }
        let mut res = remove_tree_force(p, &cancel, 0);
        let is_link = fs::symlink_metadata(extended_path(p))
            .map(|m| is_reparse(&m))
            .unwrap_or(false);
        if let Err(e) = &res {
            if e.kind() == io::ErrorKind::PermissionDenied && take_ownership && !is_link {
                sink.line(format!("{}: нет доступа, забираю права владельца…", p.display()));
                for args in takeown_args(&extended_path(p)) {
                    let _ = exec(sink, "icacls", &args);
                }
                res = remove_tree_force(p, &cancel, 0);
            }
        }
        match res {
            Ok(n) => {
                ok += n;
                sink.line(format!("Удалено: {} ({n} объектов)", p.display()));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                sink.line("Отменено");
                break;
            }
            Err(e) => {
                failed += 1;
                sink.line(format!("{}: {e}", p.display()));
            }
        }
    }
    sink.line(format!("Готово: удалено объектов {ok}, не удалось {failed}"));
    Ok(())
}

fn fast_delete(path: &Path, sink: &Sink) -> io::Result<()> {
    let md = fs::symlink_metadata(extended_path(path))?;
    if !md.is_dir() || is_reparse(&md) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Нужна обычная папка (не ссылка)",
        ));
    }
    guard_path(path)?;
    #[cfg(windows)]
    {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let empty = std::env::temp_dir().join(format!("strela-empty-{}-{stamp}", std::process::id()));
        fs::create_dir(&empty)?;
        let code = exec(sink, "robocopy", &fast_delete_args(&empty, path));
        let _ = fs::remove_dir(&empty);
        let code = code?;
        // У robocopy коды меньше 8 — успех.
        if code >= 8 {
            return Err(io::Error::other(format!("Robocopy вернул код {code}")));
        }
        fs::remove_dir(extended_path(path))?;
        sink.line(format!("Папка «{}» удалена", path.display()));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let n = remove_tree_force(path, &|| sink.cancelled(), 0)?;
        sink.line(format!("Папка «{}» удалена ({n} объектов)", path.display()));
        Ok(())
    }
}

// ---------- действия только для Windows ----------

pub(super) fn set_sparse(path: &Path, on: bool, sink: &Sink) -> io::Result<()> {
    #[cfg(windows)]
    {
        let code = exec(sink, "fsutil", &sparse_args(path, on))?;
        if code != 0 {
            return Err(io::Error::other(format!("fsutil вернул код {code}")));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (path, on, sink);
        unsupported()
    }
}

fn create_link(kind: LinkKind, link: &Path, target: &Path, sink: &Sink) -> io::Result<()> {
    if link.exists() || fs::symlink_metadata(link).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "По этому пути уже что-то есть",
        ));
    }
    match kind {
        LinkKind::Hard => {
            if target.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Жёсткая ссылка возможна только на файл",
                ));
            }
            fs::hard_link(target, link)?;
        }
        LinkKind::Symlink => {
            #[cfg(windows)]
            {
                if target.is_dir() {
                    std::os::windows::fs::symlink_dir(target, link)
                } else {
                    std::os::windows::fs::symlink_file(target, link)
                }
                .map_err(|e| {
                    if e.raw_os_error() == Some(1314) {
                        io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Нет права создавать символические ссылки: запустите от администратора или включите «Режим разработчика» в Windows",
                        )
                    } else {
                        e
                    }
                })?;
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, link)?;
            }
        }
        LinkKind::Junction => {
            #[cfg(windows)]
            {
                if !target.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Соединение делается только на папку",
                    ));
                }
                if cmd_unsafe(link) || cmd_unsafe(target) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "В путях для соединения папок не должно быть знаков & | < > ^ % \" ( ) !",
                    ));
                }
                let code = exec(sink, "cmd", &mklink_junction_args(link, target))?;
                if code != 0 {
                    return Err(io::Error::other(format!("mklink вернул код {code}")));
                }
            }
            #[cfg(not(windows))]
            {
                let _ = sink;
                return unsupported();
            }
        }
    }
    sink.line(format!("Создано: «{}» → «{}»", link.display(), target.display()));
    Ok(())
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::Storage::FileSystem::{
        DeleteFileW, FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, MoveFileExW,
        SetFileAttributesW, MOVEFILE_DELAY_UNTIL_REBOOT, WIN32_FIND_STREAM_DATA,
    };
    use windows_sys::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmShutdown, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO,
    };

    pub fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Потоки данных файла: (имя без «::$DATA», размер).
    pub fn streams(path: &Path) -> io::Result<Vec<(String, u64)>> {
        let p = wide(&extended_path(path));
        let mut data: WIN32_FIND_STREAM_DATA = unsafe { std::mem::zeroed() };
        let h = unsafe { FindFirstStreamW(p.as_ptr(), FindStreamInfoStandard, &mut data as *mut _ as *mut _, 0) };
        if h as isize == -1 {
            let e = io::Error::last_os_error();
            // 38 = конец файла: у файла нет потоков (например, у папки).
            return if e.raw_os_error() == Some(38) {
                Ok(Vec::new())
            } else {
                Err(e)
            };
        }
        let mut out = Vec::new();
        loop {
            let end = data
                .cStreamName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cStreamName.len());
            let name = String::from_utf16_lossy(&data.cStreamName[..end]);
            out.push((name, data.StreamSize as u64));
            if unsafe { FindNextStreamW(h, &mut data as *mut _ as *mut _) } == 0 {
                break;
            }
        }
        unsafe { FindClose(h) };
        Ok(out)
    }

    pub fn delete_stream(path: &Path, name: &str) -> io::Result<()> {
        let full = format!("{}:{}", extended_path(path).display(), name.trim_start_matches(':'));
        let w = wide_str(&full);
        if unsafe { DeleteFileW(w.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn delete_on_reboot(path: &Path) -> io::Result<()> {
        let w = wide(&extended_path(path));
        if unsafe { MoveFileExW(w.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn set_attrs(path: &Path, attrs: Attrs) -> io::Result<()> {
        use std::os::windows::fs::MetadataExt;
        let ep = extended_path(path);
        let mut a = fs::symlink_metadata(&ep)?.file_attributes();
        for (flag, v) in [
            (1u32, attrs.readonly),
            (2, attrs.hidden),
            (4, attrs.system),
            (0x20, attrs.archive),
        ] {
            match v {
                Some(true) => a |= flag,
                Some(false) => a &= !flag,
                None => {}
            }
        }
        let w = wide(&ep);
        if unsafe { SetFileAttributesW(w.as_ptr(), a) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub struct Holder {
        pub pid: u32,
        pub name: String,
        pub service: String,
    }

    fn session<T>(paths: &[PathBuf], f: impl FnOnce(u32) -> io::Result<T>) -> io::Result<T> {
        let mut handle = 0u32;
        let mut key = vec![0u16; CCH_RM_SESSION_KEY as usize + 1];
        let r = unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) };
        if r != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        let wides: Vec<Vec<u16>> = paths.iter().map(|p| wide(&extended_path(p))).collect();
        let ptrs: Vec<*const u16> = wides.iter().map(|w| w.as_ptr()).collect();
        let r = unsafe {
            RmRegisterResources(
                handle,
                ptrs.len() as u32,
                ptrs.as_ptr(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
            )
        };
        let out = if r == ERROR_SUCCESS {
            f(handle)
        } else {
            Err(io::Error::from_raw_os_error(r as i32))
        };
        unsafe { RmEndSession(handle) };
        out
    }

    pub fn holders(paths: &[PathBuf]) -> io::Result<Vec<Holder>> {
        session(paths, |h| {
            let (mut needed, mut have, mut reasons) = (0u32, 0u32, 0u32);
            let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
            loop {
                let r = unsafe { RmGetList(h, &mut needed, &mut have, list.as_mut_ptr(), &mut reasons) };
                if r == ERROR_MORE_DATA {
                    list = (0..needed).map(|_| unsafe { std::mem::zeroed() }).collect();
                    have = needed;
                    continue;
                }
                if r != ERROR_SUCCESS {
                    return Err(io::Error::from_raw_os_error(r as i32));
                }
                break;
            }
            let u16s = |a: &[u16]| {
                let end = a.iter().position(|&c| c == 0).unwrap_or(a.len());
                String::from_utf16_lossy(&a[..end])
            };
            Ok(list
                .iter()
                .take(needed.min(have) as usize)
                .map(|p| Holder {
                    pid: p.Process.dwProcessId,
                    name: u16s(&p.strAppName),
                    service: u16s(&p.strServiceShortName),
                })
                .collect())
        })
    }

    /// Просит программы закрыться; `force` — закрыть принудительно.
    pub fn shutdown_holders(paths: &[PathBuf], force: bool) -> io::Result<()> {
        session(paths, |h| {
            let r = unsafe { RmShutdown(h, if force { 1 } else { 0 }, None) };
            if r != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(r as i32));
            }
            Ok(())
        })
    }
}

fn run_streams(paths: &[PathBuf], sink: &Sink) -> io::Result<()> {
    #[cfg(windows)]
    {
        for p in paths {
            sink.line(format!("{}", p.display()));
            match sys::streams(p) {
                Ok(list) if list.is_empty() => sink.line("   (потоков нет)"),
                Ok(list) => {
                    for (n, s) in list {
                        let shown = if n == "::$DATA" {
                            "(основные данные)".to_string()
                        } else {
                            n
                        };
                        sink.line(format!("   {shown} — {} байт", s));
                    }
                }
                Err(e) => sink.line(format!("   ошибка: {e}")),
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, sink);
        unsupported()
    }
}

fn run_remove_zone(paths: &[PathBuf], sink: &Sink) -> io::Result<()> {
    #[cfg(windows)]
    {
        let (mut removed, mut none) = (0, 0);
        for p in paths {
            match sys::delete_stream(p, "Zone.Identifier") {
                Ok(()) => {
                    removed += 1;
                    sink.line(format!("Снято: {}", p.display()));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => none += 1,
                Err(e) => sink.line(format!("{}: {e}", p.display())),
            }
        }
        sink.line(format!("Готово: снято {removed}, метки не было у {none}"));
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, sink);
        unsupported()
    }
}

fn walk_attrs(path: &Path, attrs: Attrs, recurse: bool, sink: &Sink, n: &mut u64, depth: usize) {
    #[cfg(windows)]
    {
        if sink.cancelled() {
            return;
        }
        match sys::set_attrs(path, attrs) {
            Ok(()) => *n += 1,
            Err(e) => sink.line(format!("{}: {e}", path.display())),
        }
        if recurse && depth < 64 {
            if let Ok(md) = fs::symlink_metadata(extended_path(path)) {
                if md.is_dir() && !is_reparse(&md) {
                    if let Ok(rd) = fs::read_dir(extended_path(path)) {
                        for e in rd.flatten() {
                            walk_attrs(&e.path(), attrs, recurse, sink, n, depth + 1);
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, attrs, recurse, sink, n, depth);
    }
}

fn run_holders(paths: &[PathBuf], sink: &Sink) -> io::Result<()> {
    #[cfg(windows)]
    {
        let files: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
        if files.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Выберите файлы (для папок список не строится)",
            ));
        }
        let list = sys::holders(&files)?;
        if list.is_empty() {
            sink.line("Файлы никто не держит (по данным Диспетчера перезапуска)");
        }
        for h in list {
            let svc = if h.service.is_empty() {
                String::new()
            } else {
                format!(" · служба {}", h.service)
            };
            sink.line(format!("{} · PID {}{svc}", h.name, h.pid));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, sink);
        unsupported()
    }
}

fn run_close_and_delete(paths: &[PathBuf], sink: &Sink) -> io::Result<()> {
    #[cfg(windows)]
    {
        let files: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
        if !files.is_empty() {
            for h in sys::holders(&files).unwrap_or_default() {
                sink.line(format!("Закрываю: {} (PID {})", h.name, h.pid));
            }
            if let Err(e) = sys::shutdown_holders(&files, true) {
                sink.line(format!("Закрыть программы не удалось: {e}"));
            }
        }
        force_delete(paths, false, sink)
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, sink);
        unsupported()
    }
}

fn run_shadow_copy(sources: &[PathBuf], dest: &Path, sink: &Sink) -> io::Result<()> {
    #[cfg(windows)]
    {
        fs::create_dir_all(dest)?;
        // Копируем с каждого тома по отдельной теневой копии.
        let mut by_vol: std::collections::BTreeMap<String, Vec<&PathBuf>> = Default::default();
        for s in sources {
            let v = s.display().to_string();
            let vol = v.get(..2).filter(|x| x.ends_with(':')).map(|x| x.to_uppercase());
            match vol {
                Some(vol) => by_vol.entry(vol).or_default().push(s),
                None => sink.line(format!("{}: путь без буквы диска, пропущено", s.display())),
            }
        }
        for (vol, items) in by_vol {
            sink.line(format!("Создаю теневую копию тома {vol}…"));
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &shadow_create_script(&vol)])
                .stdin(std::process::Stdio::null())
                .creation_flags_hidden()
                .output()?;
            let text = super::exec::oem_to_string(&out.stdout);
            let dev = text
                .lines()
                .find_map(|l| l.strip_prefix("DEV "))
                .map(|s| s.trim().to_string());
            let id = text
                .lines()
                .find_map(|l| l.strip_prefix("ID "))
                .map(|s| s.trim().to_string());
            let (Some(dev), Some(id)) = (dev, id) else {
                return Err(io::Error::other(format!(
                    "Теневая копия не создана (нужны права администратора): {}",
                    text.trim()
                )));
            };
            for src in items {
                if sink.cancelled() {
                    break;
                }
                let rel = src.display().to_string()[2..].to_string();
                let shadow = PathBuf::from(format!("{}{}", dev.trim_end_matches('\\'), rel));
                let name = src.file_name().map(|n| n.to_os_string()).unwrap_or_default();
                let target = dest.join(&name);
                let res = if shadow.is_dir() {
                    copy_dir(&shadow, &target)
                } else {
                    fs::copy(&shadow, &target).map(|_| ())
                };
                match res {
                    Ok(()) => sink.line(format!("Скопировано: {}", src.display())),
                    Err(e) => sink.line(format!("{}: {e}", src.display())),
                }
            }
            let del = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &shadow_delete_script(&id)])
                .stdin(std::process::Stdio::null())
                .creation_flags_hidden()
                .output();
            match del {
                Ok(o) if o.status.success() => sink.line("Теневая копия удалена"),
                _ => sink.line(format!(
                    "Внимание: теневую копию {id} удалите вручную (vssadmin delete shadows)"
                )),
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (sources, dest, sink);
        unsupported()
    }
}

#[cfg(windows)]
trait HiddenWindow {
    fn creation_flags_hidden(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl HiddenWindow for std::process::Command {
    fn creation_flags_hidden(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x0800_0000)
    }
}

#[cfg(windows)]
fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let t = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &t)?;
        } else {
            fs::copy(e.path(), &t)?;
        }
    }
    Ok(())
}

fn check(code: i32, what: &str) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("{what} вернул код {code}")))
    }
}

pub(super) fn run(action: &Action, sink: &Sink) -> io::Result<()> {
    match action {
        Action::Link { kind, link, target } => create_link(*kind, link, target, sink),
        Action::ForceDelete { paths, take_ownership } => force_delete(paths, *take_ownership, sink),
        Action::FastDelete { path } => fast_delete(path, sink),
        Action::Streams { paths } => run_streams(paths, sink),
        Action::RemoveZone { paths } => run_remove_zone(paths, sink),
        Action::Holders { paths } => run_holders(paths, sink),
        Action::CloseHoldersAndDelete { paths } => run_close_and_delete(paths, sink),
        Action::ShadowCopy { sources, dest } => run_shadow_copy(sources, dest, sink),
        Action::DeleteStream { path, name } => {
            #[cfg(windows)]
            {
                sys::delete_stream(path, name)?;
                sink.line(format!("Поток «{name}» удалён у «{}»", path.display()));
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = (path, name);
                unsupported()
            }
        }
        Action::DeleteOnReboot { paths } => {
            #[cfg(windows)]
            {
                for p in paths {
                    match sys::delete_on_reboot(p) {
                        Ok(()) => sink.line(format!("Будет удалено при перезагрузке: {}", p.display())),
                        Err(e) => sink.line(format!("{}: {e} (нужны права администратора)", p.display())),
                    }
                }
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = paths;
                unsupported()
            }
        }
        Action::Attrib { paths, attrs, recurse } => {
            #[cfg(windows)]
            {
                let mut n = 0;
                for p in paths {
                    walk_attrs(p, *attrs, *recurse, sink, &mut n, 0);
                }
                sink.line(format!("Атрибуты изменены у {n} объектов"));
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = (
                    paths,
                    attrs,
                    recurse,
                    &walk_attrs as &dyn Fn(&Path, Attrs, bool, &Sink, &mut u64, usize),
                );
                unsupported()
            }
        }
        _ => run_commands(action, sink),
    }
}

/// Действия, которые сводятся к запуску системных программ.
fn run_commands(action: &Action, sink: &Sink) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        let _ = sink;
        let _ = action;
        unsupported()
    }
    #[cfg(windows)]
    {
        match action {
            Action::SparseFlag { paths, on } => {
                for p in paths {
                    check(exec(sink, "fsutil", &sparse_args(p, *on))?, "fsutil")?;
                }
                Ok(())
            }
            Action::Compact { paths, algo } => {
                for p in paths {
                    let c = exec(sink, "compact", &compact_args(p, p.is_dir(), *algo))?;
                    check(c, "compact")?;
                }
                Ok(())
            }
            Action::Cipher { paths, encrypt } => {
                for p in paths {
                    let c = exec(sink, "cipher", &cipher_args(p, p.is_dir(), *encrypt))?;
                    check(c, "cipher")?;
                }
                Ok(())
            }
            Action::WipeFree { dir } => {
                sink.line("Затирание идёт в три прохода и может занять часы. «Отмена» прервёт его.");
                check(exec(sink, "cipher", &[format!("/W:{}", dir.display())])?, "cipher")
            }
            Action::TakeOwnership { paths } => {
                for p in paths {
                    for args in takeown_args(p) {
                        check(exec(sink, "icacls", &args)?, "icacls")?;
                    }
                }
                Ok(())
            }
            Action::ResetAcl { paths } => {
                for p in paths {
                    check(exec(sink, "icacls", &reset_acl_args(p))?, "icacls")?;
                }
                Ok(())
            }
            Action::ListShadows => check(exec(sink, "vssadmin", &["list".into(), "shadows".into()])?, "vssadmin"),
            Action::DeleteShadows { volume, oldest_only } => check(
                exec(sink, "vssadmin", &vss_delete_args(volume, *oldest_only))?,
                "vssadmin",
            ),
            Action::Defrag { volume, analyze_only } => {
                check(exec(sink, "defrag", &defrag_args(volume, *analyze_only))?, "defrag")
            }
            Action::Chkdsk { volume, fix } => {
                let c = exec(sink, "chkdsk", &chkdsk_args(volume, *fix))?;
                if c != 0 {
                    sink.line(format!(
                        "chkdsk завершился с кодом {c} (1 — исправлены ошибки, 2 — нужна очистка, 3 — есть ошибки)"
                    ));
                }
                Ok(())
            }
            Action::FsInfo { volume } => {
                let v = norm_volume(volume);
                for args in [["fsinfo", "volumeinfo"], ["fsinfo", "ntfsinfo"]] {
                    let a = vec![args[0].to_string(), args[1].to_string(), v.clone()];
                    exec(sink, "fsutil", &a)?;
                }
                Ok(())
            }
            Action::Short8dot3 { disable } => {
                let a: Vec<String> = match disable {
                    None => ["behavior", "query", "disable8dot3"].map(String::from).to_vec(),
                    Some(d) => ["behavior", "set", "disable8dot3", if *d { "1" } else { "0" }]
                        .map(String::from)
                        .to_vec(),
                };
                check(exec(sink, "fsutil", &a)?, "fsutil")
            }
            Action::DirtyQuery { volume } => {
                let a = vec!["dirty".to_string(), "query".to_string(), norm_volume(volume)];
                check(exec(sink, "fsutil", &a)?, "fsutil")
            }
            Action::CaseSensitive { dir, on } => {
                let a = vec![
                    "file".to_string(),
                    "setCaseSensitiveInfo".to_string(),
                    dir.display().to_string(),
                    if *on { "enable".into() } else { "disable".into() },
                ];
                check(exec(sink, "fsutil", &a)?, "fsutil")
            }
            Action::HardlinkList { path } => {
                let a = vec!["hardlink".to_string(), "list".to_string(), path.display().to_string()];
                check(exec(sink, "fsutil", &a)?, "fsutil")
            }
            _ => unsupported(),
        }
    }
}
