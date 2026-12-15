//! Системное контекстное меню Проводника (IContextMenu) для файлов и фона папки.
//!
//! Меню строится оболочкой Windows целиком: «Открыть с помощью», «Отправить»,
//! «Открыть в Терминале», расширения 7-Zip, Git и т. д. Сверху добавляются
//! собственные пункты Стрелы. С Shift — расширенные пункты
//! («Открыть окно PowerShell здесь», «Копировать как путь»).

use std::path::{Path, PathBuf};

/// Собственный пункт меню: `None` — разделитель.
pub type OwnItem = Option<(u32, String)>;

/// Что выбрал пользователь.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    /// Меню закрыто без выбора.
    None,
    /// Выбран собственный пункт с этим id.
    Own(u32),
    /// Выполнена команда оболочки — стоит перечитать панели.
    Shell,
}

/// Что показывать: выделенные объекты или фон папки.
pub enum Target<'a> {
    Items(&'a [PathBuf]),
    Background(&'a Path),
}

#[cfg(windows)]
pub use imp::{drag_files, drag_pointer, dump, show};

#[cfg(windows)]
mod imp {
    use super::{Choice, OwnItem, Target};
    use std::cell::RefCell;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use windows::core::{Interface, PCSTR, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        DefSubclassProc, IContextMenu, IContextMenu2, IContextMenu3, ILFindLastID, IShellFolder, RemoveWindowSubclass,
        SHBindToParent, SHGetDesktopFolder, SHParseDisplayName, SetWindowSubclass, CMF_EXTENDEDVERBS, CMF_NORMAL,
        CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, SEE_MASK_UNICODE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreatePopupMenu, DestroyMenu, GetCursorPos, GetMenuItemCount, GetMenuStringW, GetSubMenu, InsertMenuW,
        TrackPopupMenuEx, HMENU, MF_BYPOSITION, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
    };

    const SHELL_FIRST: u32 = 1;
    const SHELL_LAST: u32 = 0x7FFF;
    const OWN_BASE: u32 = 0x8000;
    const SUBCLASS_ID: usize = 0x5354_524C; // "STRL"

    thread_local! {
        /// Меню, которое сейчас открыто: подкласс окна пересылает ему сообщения,
        /// чтобы подменю «Отправить», «Открыть с помощью» заполнялись при открытии.
        static ACTIVE: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Абсолютный PIDL пути; освобождается в Drop.
    struct Pidl(*mut ITEMIDLIST);
    impl Pidl {
        fn parse(path: &Path) -> windows::core::Result<Self> {
            let w = wide(path.as_os_str());
            let mut p: *mut ITEMIDLIST = std::ptr::null_mut();
            unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut p, 0, None)? };
            Ok(Self(p))
        }
    }
    impl Drop for Pidl {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
            }
        }
    }

    /// OLE не посылает обычные MouseMove во время перетаскивания из Проводника.
    /// Координаты клиента переводим в точки egui с учётом DPI и масштаба окна.
    pub fn drag_pointer(hwnd: isize, scale: f32) -> Option<(egui::Pos2, bool, bool)> {
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_SHIFT};
        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt).ok()?;
            ScreenToClient(HWND(hwnd as _), &mut pt).ok().ok()?;
            let down =
                |key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| GetAsyncKeyState(key.0.into()) < 0;
            Some((
                egui::pos2(pt.x as f32 / scale, pt.y as f32 / scale),
                down(VK_SHIFT) && !down(VK_CONTROL),
                down(VK_LBUTTON),
            ))
        }
    }

    fn drag_data(paths: &[PathBuf]) -> windows::core::Result<windows::Win32::System::Com::IDataObject> {
        use windows::Win32::UI::Shell::{BHID_DataObject, SHCreateShellItemArrayFromIDLists};
        let ids = paths.iter().map(|p| Pidl::parse(p)).collect::<Result<Vec<_>, _>>()?;
        let ptrs: Vec<_> = ids.iter().map(|id| id.0.cast_const()).collect();
        unsafe {
            let items = SHCreateShellItemArrayFromIDLists(&ptrs)?;
            items.BindToHandler(None, &BHID_DataObject)
        }
    }

    #[test]
    fn explorer_can_read_files_and_folders_from_shell_data() {
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, CF_HDROP};
        use windows::Win32::UI::Shell::{IShellItemArray, SHCreateShellItemArrayFromDataObject};
        let root = tempfile::tempdir().unwrap();
        let paths = [root.path().join("Тест 1.txt"), root.path().join("Папка")];
        std::fs::write(&paths[0], b"test").unwrap();
        std::fs::create_dir(&paths[1]).unwrap();
        unsafe {
            OleInitialize(None).unwrap();
            let data = drag_data(&paths).unwrap();
            data.QueryGetData(&FORMATETC {
                cfFormat: CF_HDROP.0,
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
                ..Default::default()
            })
            .ok()
            .unwrap();
            let back: IShellItemArray = SHCreateShellItemArrayFromDataObject(&data).unwrap();
            assert_eq!(back.GetCount().unwrap(), 2);
            drop(back);
            drop(data);
            OleUninitialize();
        }
    }

    /// winit уже инициализировал OLE для окна. Оболочка владеет операцией
    /// после выхода за край окна, включая подтверждения и отмену по Escape.
    pub fn drag_files(hwnd: isize, paths: &[PathBuf], move_files: bool) -> windows::core::Result<()> {
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_MOVE};
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
        use windows::Win32::UI::Shell::SHDoDragDrop;

        let hwnd = HWND(hwnd as _);
        let data = drag_data(paths)?;
        let effect = if move_files { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
        unsafe {
            if GetCapture() == hwnd {
                ReleaseCapture()?;
            }
            SHDoDragDrop(Some(hwnd), &data, None, effect)?;
        }
        Ok(())
    }

    struct Menu(HMENU);
    impl Drop for Menu {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }

    fn context_menu(hwnd: HWND, target: &Target) -> windows::core::Result<IContextMenu> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            match target {
                Target::Items(paths) => {
                    let pidls: Vec<Pidl> = paths.iter().map(|p| Pidl::parse(p)).collect::<Result<_, _>>()?;
                    let first = pidls.first().ok_or_else(windows::core::Error::empty)?;
                    let parent: IShellFolder = SHBindToParent(first.0, None)?;
                    let children: Vec<*const ITEMIDLIST> =
                        pidls.iter().map(|p| ILFindLastID(p.0) as *const ITEMIDLIST).collect();
                    parent.GetUIObjectOf(hwnd, &children, None)
                }
                Target::Background(dir) => {
                    let pidl = Pidl::parse(dir)?;
                    let desktop = SHGetDesktopFolder()?;
                    let folder: IShellFolder = desktop.BindToObject(pidl.0, None)?;
                    folder.CreateViewObject(hwnd)
                }
            }
        }
    }

    fn build(
        hwnd: HWND,
        target: &Target,
        own: &[OwnItem],
        extended: bool,
    ) -> windows::core::Result<(IContextMenu, Menu)> {
        let cm = context_menu(hwnd, target)?;
        let menu = Menu(unsafe { CreatePopupMenu()? });
        let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { 0 };
        unsafe {
            let hr = cm.QueryContextMenu(menu.0, 0, SHELL_FIRST, SHELL_LAST, flags);
            hr.ok()?;
            // Свои пункты — сверху, в порядке перечисления, затем разделитель.
            let mut pos = 0u32;
            for item in own {
                match item {
                    Some((id, text)) => {
                        let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                        InsertMenuW(
                            menu.0,
                            pos,
                            MF_BYPOSITION | MF_STRING,
                            (OWN_BASE + id) as usize,
                            PCWSTR(w.as_ptr()),
                        )?;
                    }
                    None => {
                        InsertMenuW(menu.0, pos, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null())?;
                    }
                }
                pos += 1;
            }
            if pos > 0 && GetMenuItemCount(Some(menu.0)) > pos as i32 {
                InsertMenuW(menu.0, pos, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null())?;
            }
        }
        Ok((cm, menu))
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
            let handled = ACTIVE.with(|a| {
                let a = a.borrow();
                let cm = a.as_ref()?;
                if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                    let mut res = LRESULT(0);
                    if unsafe { cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut res)) }.is_ok() {
                        return Some(res);
                    }
                } else if let Ok(cm2) = cm.cast::<IContextMenu2>() {
                    if unsafe { cm2.HandleMenuMsg(msg, wparam, lparam) }.is_ok() {
                        return Some(LRESULT(0));
                    }
                }
                None
            });
            if let Some(r) = handled {
                return r;
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// Показать меню у курсора мыши и выполнить выбранную команду оболочки.
    pub fn show(hwnd: isize, target: Target, own: &[OwnItem], extended: bool) -> windows::core::Result<Choice> {
        let hwnd = HWND(hwnd as *mut _);
        let (cm, menu) = build(hwnd, &target, own, extended)?;
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt)? };

        ACTIVE.with(|a| *a.borrow_mut() = Some(cm.clone()));
        let subclassed = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0) }.as_bool();
        let cmd =
            unsafe { TrackPopupMenuEx(menu.0, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, hwnd, None) }.0 as u32;
        if subclassed {
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID);
            }
        }
        ACTIVE.with(|a| *a.borrow_mut() = None);

        if cmd == 0 {
            return Ok(Choice::None);
        }
        if cmd >= OWN_BASE {
            return Ok(Choice::Own(cmd - OWN_BASE));
        }
        let dir_w: Option<Vec<u16>> = match &target {
            Target::Background(d) => Some(wide(d.as_os_str())),
            Target::Items(p) => p.first().and_then(|p| p.parent()).map(|d| wide(d.as_os_str())),
        };
        let verb = (cmd - SHELL_FIRST) as usize;
        let mut info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd,
            lpVerb: PCSTR(verb as *const u8),
            lpVerbW: PCWSTR(verb as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: pt,
            ..Default::default()
        };
        if let Some(d) = &dir_w {
            info.lpDirectoryW = PCWSTR(d.as_ptr());
        }
        unsafe {
            cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO)?;
        }
        Ok(Choice::Shell)
    }

    fn dump_menu(menu: HMENU, depth: usize, out: &mut String) {
        let n = unsafe { GetMenuItemCount(Some(menu)) };
        for i in 0..n.max(0) as u32 {
            let mut buf = [0u16; 256];
            let len = unsafe { GetMenuStringW(menu, i, Some(&mut buf), MF_BYPOSITION) };
            let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
            let text = if text.is_empty() {
                "────".to_string()
            } else {
                text.replace('&', "")
            };
            out.push_str(&format!("{}{}\n", "  ".repeat(depth), text));
            let sub = unsafe { GetSubMenu(menu, i as i32) };
            if !sub.is_invalid() && depth < 2 {
                dump_menu(sub, depth + 1, out);
            }
        }
    }

    /// Текстовый слепок меню (для проверки в CI без показа на экране).
    pub fn dump(target: Target, own: &[OwnItem], extended: bool) -> windows::core::Result<String> {
        let (_cm, menu) = build(HWND::default(), &target, own, extended)?;
        let mut out = String::new();
        dump_menu(menu.0, 0, &mut out);
        Ok(out)
    }
}
