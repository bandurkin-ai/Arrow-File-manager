//! Пункты меню значка Стрелы в панели задач (правая кнопка мыши).
//!
//! «Запуск от имени администратора» запускает `Strela.exe --elevate`; такой процесс
//! сразу перезапускает себя через `runas` (окно UAC) и выходит.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Ключ командной строки для перезапуска с правами администратора.
pub const ELEVATE_ARG: &str = "--elevate";

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Аргумент для командной строки Windows в кавычках, если нужно.
fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Если запущены с `--elevate`, перезапускается от имени администратора (остальные
/// аргументы передаются как есть) и возвращает `true`: этот процесс надо завершить.
pub fn relaunch_elevated_if_asked() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == ELEVATE_ARG) {
        return false;
    }
    let rest: Vec<String> = args.into_iter().filter(|a| a != ELEVATE_ARG).collect();
    run_elevated(&rest);
    true
}

/// Запустить Стрелу от имени администратора (окно UAC) с этими аргументами.
/// `false` — отказались в окне UAC или запустить не удалось.
pub fn run_elevated(args: &[String]) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let params = args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let (verb, file, params, dir) = (wide("runas"), wide(&exe), wide(&params), wide(&dir));
    // Отказ в окне UAC — не ошибка: просто ничего не открываем.
    let h = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR(dir.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    h.0 as isize > 32
}

/// Обновляет список задач значка в фоне; ошибки не мешают работе.
pub fn install() {
    std::thread::spawn(|| unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return;
        }
        let _ = build();
        CoUninitialize();
    });
}

unsafe fn build() -> windows::core::Result<()> {
    let exe = std::env::current_exe().map_err(|_| windows::core::Error::empty())?;
    let list: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
    let mut slots = 0u32;
    let _removed: IObjectArray = list.BeginList(&mut slots)?;
    let tasks: IObjectCollection = CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;

    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
    let path = wide(&exe);
    let args = wide(ELEVATE_ARG);
    let desc = wide("Открыть Стрелу с правами администратора");
    link.SetPath(PCWSTR(path.as_ptr()))?;
    link.SetArguments(PCWSTR(args.as_ptr()))?;
    link.SetIconLocation(PCWSTR(path.as_ptr()), 0)?;
    link.SetDescription(PCWSTR(desc.as_ptr()))?;
    if let Some(dir) = exe.parent() {
        let dir = wide(dir);
        link.SetWorkingDirectory(PCWSTR(dir.as_ptr()))?;
    }
    // Подпись пункта в меню — свойство Title ярлыка. Строку выделяем через CoTaskMemAlloc
    // и не освобождаем сами: оболочка забирает её себе и освобождает. Буфер из Vec здесь
    // приводил к двойному освобождению и падению при запуске (0xC0000374, 0.2.18).
    let src = wide("Запуск от имени администратора");
    let title = CoTaskMemAlloc(src.len() * 2) as *mut u16;
    if title.is_null() {
        return Err(windows::core::Error::empty());
    }
    std::ptr::copy_nonoverlapping(src.as_ptr(), title, src.len());
    let store: IPropertyStore = link.cast()?;
    let pv = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                Anonymous: PROPVARIANT_0_0_0 { pwszVal: PWSTR(title) },
                ..Default::default()
            }),
        },
    };
    store.SetValue(&PKEY_Title, &pv)?;
    store.Commit()?;

    tasks.AddObject(&link)?;
    let arr: IObjectArray = tasks.cast()?;
    list.AddUserTasks(&arr)?;
    list.CommitList()
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn quotes_args() {
        assert_eq!(quote("C:\\x"), "C:\\x");
        assert_eq!(quote("C:\\Program Files\\"), "\"C:\\Program Files\\\\\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote(""), "\"\"");
    }
}
