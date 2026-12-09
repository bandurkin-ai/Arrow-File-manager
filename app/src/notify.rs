//! Уведомление Windows по окончании долгого задания: всплывающее сообщение из области
//! уведомлений (в Windows 10/11 — обычное уведомление) и мигание кнопки на панели задач.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_LARGE_ICON, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FlashWindowEx, LoadIconW, FLASHWINFO, FLASHW_TIMERNOFG, FLASHW_TRAY, IDI_APPLICATION,
};

const ICON_ID: u32 = 0x5732;

fn copy_into(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

fn data(hwnd: isize) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(hwnd as *mut _),
        uID: ICON_ID,
        ..Default::default()
    }
}

/// Показать уведомление. Возвращает true, если значок добавлен (его потом убирает `remove`).
pub fn show(hwnd: isize, title: &str, text: &str, error: bool) -> bool {
    let mut d = data(hwnd);
    d.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
    // SAFETY: значок из ресурсов этого .exe (winresource кладёт его под номером 1).
    d.hIcon = unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok().map(|m| HINSTANCE(m.0));
        LoadIconW(module, PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    };
    copy_into(&mut d.szTip, "Стрела");
    copy_into(&mut d.szInfoTitle, title);
    copy_into(&mut d.szInfo, text);
    d.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO | NIIF_LARGE_ICON };
    // SAFETY: структура заполнена, окно принадлежит этому процессу.
    let ok = unsafe {
        if Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            true
        } else {
            // Значок остался с прошлого раза — обновляем.
            Shell_NotifyIconW(NIM_MODIFY, &d).as_bool()
        }
    };
    // Кнопка на панели задач мигает, пока окно не активно.
    let fw = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd: HWND(hwnd as *mut _),
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 3,
        dwTimeout: 0,
    };
    // SAFETY: структура заполнена.
    unsafe {
        let _ = FlashWindowEx(&fw);
    }
    ok
}

/// Убрать значок уведомления.
pub fn remove(hwnd: isize) {
    let d = data(hwnd);
    // SAFETY: удаляем только свой значок.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &d);
    }
}
