//! Инструменты Windows в одном месте: ссылки, fsutil, compact, cipher, права, атрибуты, хэши,
//! сравнение, потоки NTFS, «упрямое» удаление, «кто держит файл», теневые копии, defrag/chkdsk.
//!
//! Каждое действие описано значением [`Action`]; [`run`] выполняет его в фоновом потоке и пишет
//! ход работы в [`Sink`]. Опасные действия помечены [`Action::danger`]: окно просит подтверждение.

mod exec;
mod files;
mod win;

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub use exec::{exec, oem_to_string};
pub use files::{compare_paths, first_difference, hash_file, hash_file_progress, select, Filter, HashAlgo};

/// Куда действие пишет строки хода работы; из окна можно отменить.
#[derive(Clone, Default)]
pub struct Sink {
    lines: Arc<Mutex<Vec<String>>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    progress: Arc<Mutex<Progress>>,
}

/// Ход работы для индикатора: доля (если известна) и текущий этап/файл.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// 0.0..=1.0; `None` — доля неизвестна (индикатор «бегает»).
    pub fraction: Option<f32>,
    /// Что делается сейчас: этап или имя файла.
    pub stage: String,
}

/// Достаёт процент из строки вывода системной программы: «45%», «45 percent complete», «Завершено 45 %».
pub fn parse_percent(line: &str) -> Option<f32> {
    let b = line.as_bytes();
    let mut best = None;
    for (i, &c) in b.iter().enumerate() {
        if !c.is_ascii_digit() || (i > 0 && (b[i - 1].is_ascii_digit() || b[i - 1] == b'.' || b[i - 1] == b',')) {
            continue;
        }
        let mut j = i;
        while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.' || b[j] == b',') {
            j += 1;
        }
        let Ok(v) = line[i..j].replace(',', ".").parse::<f32>() else {
            continue;
        };
        let rest = line[j..].trim_start();
        if (rest.starts_with('%') || rest.starts_with("percent")) && (0.0..=100.0).contains(&v) {
            best = Some(v / 100.0);
        }
    }
    best
}

impl Sink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn line(&self, s: impl Into<String>) {
        self.lines.lock().unwrap().push(s.into());
    }

    pub fn lines_from(&self, from: usize) -> Vec<String> {
        let g = self.lines.lock().unwrap();
        g.get(from..).map(<[String]>::to_vec).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.lines.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn text(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }

    pub fn set_stage(&self, s: impl Into<String>) {
        self.progress.lock().unwrap().stage = s.into();
    }

    pub fn set_fraction(&self, f: Option<f32>) {
        self.progress.lock().unwrap().fraction = f.map(|x| x.clamp(0.0, 1.0));
    }

    /// Сделано `done` из `total` (если `total` = 0, доля неизвестна).
    pub fn set_steps(&self, done: u64, total: u64) {
        self.set_fraction((total > 0).then(|| done as f32 / total as f32));
    }

    pub fn progress(&self) -> Progress {
        self.progress.lock().unwrap().clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    fn finish(&self) {
        self.set_fraction(Some(1.0));
        self.done.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// Символическая ссылка (файл или папка — по цели).
    Symlink,
    /// Жёсткая ссылка (только файлы, тот же том).
    Hard,
    /// Соединение папок (junction).
    Junction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compress {
    /// Обычное сжатие NTFS (LZNT1).
    Ntfs,
    Xpress4k,
    Xpress8k,
    Xpress16k,
    Lzx,
}

impl Compress {
    pub const ALL: [Compress; 5] = [
        Compress::Ntfs,
        Compress::Xpress4k,
        Compress::Xpress8k,
        Compress::Xpress16k,
        Compress::Lzx,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Compress::Ntfs => "NTFS обычное (LZNT1)",
            Compress::Xpress4k => "XPRESS 4K (быстро)",
            Compress::Xpress8k => "XPRESS 8K",
            Compress::Xpress16k => "XPRESS 16K",
            Compress::Lzx => "LZX (сильнее всего)",
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn arg(self) -> &'static str {
        match self {
            Compress::Ntfs => "",
            Compress::Xpress4k => "xpress4k",
            Compress::Xpress8k => "xpress8k",
            Compress::Xpress16k => "xpress16k",
            Compress::Lzx => "lzx",
        }
    }
}

/// Атрибуты файлов, которые умеет менять «attrib».
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs {
    pub readonly: Option<bool>,
    pub hidden: Option<bool>,
    pub system: Option<bool>,
    pub archive: Option<bool>,
}

/// Одно действие меню «Инструменты».
#[derive(Clone, Debug)]
pub enum Action {
    Link {
        kind: LinkKind,
        link: PathBuf,
        target: PathBuf,
    },
    CreateFile {
        path: PathBuf,
        size: u64,
        sparse: bool,
    },
    SparseFlag {
        paths: Vec<PathBuf>,
        on: bool,
    },
    Compact {
        paths: Vec<PathBuf>,
        algo: Option<Compress>,
    },
    Cipher {
        paths: Vec<PathBuf>,
        encrypt: bool,
    },
    WipeFree {
        dir: PathBuf,
    },
    TakeOwnership {
        paths: Vec<PathBuf>,
    },
    ResetAcl {
        paths: Vec<PathBuf>,
    },
    Attrib {
        paths: Vec<PathBuf>,
        attrs: Attrs,
        recurse: bool,
    },
    Hashes {
        paths: Vec<PathBuf>,
        algos: Vec<HashAlgo>,
    },
    Compare {
        a: PathBuf,
        b: PathBuf,
    },
    Select {
        root: PathBuf,
        filter: Filter,
    },
    DeleteByFilter {
        root: PathBuf,
        filter: Filter,
    },
    Streams {
        paths: Vec<PathBuf>,
    },
    DeleteStream {
        path: PathBuf,
        name: String,
    },
    RemoveZone {
        paths: Vec<PathBuf>,
    },
    ForceDelete {
        paths: Vec<PathBuf>,
        take_ownership: bool,
    },
    FastDelete {
        path: PathBuf,
    },
    DeleteOnReboot {
        paths: Vec<PathBuf>,
    },
    Holders {
        paths: Vec<PathBuf>,
    },
    CloseHoldersAndDelete {
        paths: Vec<PathBuf>,
    },
    ShadowCopy {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    ListShadows,
    DeleteShadows {
        volume: String,
        oldest_only: bool,
    },
    Defrag {
        volume: String,
        analyze_only: bool,
    },
    Chkdsk {
        volume: String,
        fix: bool,
    },
    FsInfo {
        volume: String,
    },
    Short8dot3 {
        disable: Option<bool>,
    },
    DirtyQuery {
        volume: String,
    },
    CaseSensitive {
        dir: PathBuf,
        on: bool,
    },
    HardlinkList {
        path: PathBuf,
    },
}

/// Насколько действие опасно.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Danger {
    /// Ничего не меняет или легко отменяется.
    Safe,
    /// Меняет или удаляет данные: нужно явное подтверждение.
    Confirm(&'static str),
}

impl Action {
    pub fn danger(&self) -> Danger {
        use Danger::*;
        match self {
            Action::Link { .. }
            | Action::CreateFile { .. }
            | Action::Hashes { .. }
            | Action::Compare { .. }
            | Action::Select { .. }
            | Action::Streams { .. }
            | Action::Holders { .. }
            | Action::ListShadows
            | Action::FsInfo { .. }
            | Action::DirtyQuery { .. }
            | Action::HardlinkList { .. }
            | Action::SparseFlag { .. } => Safe,
            Action::Defrag { analyze_only: true, .. } => Safe,
            Action::Defrag { .. } => Confirm("Дефрагментация идёт долго и нагружает диск."),
            Action::Chkdsk { fix: false, .. } => Safe,
            Action::Chkdsk { .. } => Confirm("Проверка с исправлением может изменить файловую систему; том будет заблокирован или проверка пойдёт при перезагрузке."),
            Action::Compact { .. } => Confirm("Сжатие NTFS меняет файлы на диске (содержимое сохраняется)."),
            Action::Cipher { encrypt: true, .. } => Confirm("Шифрование EFS: без сертификата и ключа вашей учётной записи файлы не открыть. Сделайте резервную копию ключа."),
            Action::Cipher { .. } => Confirm("Снятие шифрования EFS."),
            Action::WipeFree { .. } => Confirm("Затирание свободного места занимает много времени и временно забивает диск."),
            Action::TakeOwnership { .. } => Confirm("Владельцем станет группа «Администраторы», ей выдадут полный доступ. Нужны права администратора."),
            Action::ResetAcl { .. } => Confirm("Права доступа будут сброшены на унаследованные от папки."),
            Action::Attrib { .. } => Confirm("Атрибуты изменятся у всех выбранных файлов."),
            Action::DeleteByFilter { .. } => Confirm("Найденные файлы будут удалены БЕЗ корзины."),
            Action::DeleteStream { .. } => Confirm("Поток данных будет удалён безвозвратно."),
            Action::RemoveZone { .. } => Confirm("С файлов снимется пометка «загружено из интернета»."),
            Action::ForceDelete { .. } => Confirm("Файлы и папки будут удалены БЕЗ корзины и без возможности вернуть."),
            Action::FastDelete { .. } => Confirm("Папка будет удалена БЕЗ корзины и без возможности вернуть."),
            Action::DeleteOnReboot { .. } => Confirm("Файлы исчезнут при следующей перезагрузке. Нужны права администратора."),
            Action::CloseHoldersAndDelete { .. } => Confirm("Программы, держащие файл, будут закрыты принудительно: их несохранённые данные пропадут. Затем файлы удалятся без корзины."),
            Action::ShadowCopy { .. } => Confirm("Создаётся теневая копия тома (нужны права администратора), потом она удаляется."),
            Action::DeleteShadows { .. } => Confirm("Старые точки восстановления и теневые копии будут удалены. Нужны права администратора."),
            Action::Short8dot3 { disable: Some(_) } => Confirm("Меняется настройка всей системы; нужны права администратора."),
            Action::Short8dot3 { disable: None } => Safe,
            Action::CaseSensitive { .. } => Confirm("Включение учёта регистра в имени папки может сломать программы, рассчитанные на Windows."),
        }
    }

    /// Требует ли действие прав администратора (подсказка в окне).
    pub fn needs_admin(&self) -> bool {
        matches!(
            self,
            Action::TakeOwnership { .. }
                | Action::DeleteOnReboot { .. }
                | Action::ShadowCopy { .. }
                | Action::DeleteShadows { .. }
                | Action::ListShadows
                | Action::Defrag { .. }
                | Action::Chkdsk { .. }
                | Action::Short8dot3 { disable: Some(_) }
                | Action::DirtyQuery { .. }
                | Action::FsInfo { .. }
                | Action::CloseHoldersAndDelete { .. }
                | Action::WipeFree { .. }
        )
    }

    /// Что будет сделано, одной строкой для окна подтверждения.
    pub fn describe(&self) -> String {
        fn names(p: &[PathBuf]) -> String {
            match p {
                [one] => format!("«{}»", one.display()),
                _ => format!("{} объектов", p.len()),
            }
        }
        match self {
            Action::Link { kind, link, target } => {
                let k = match kind {
                    LinkKind::Symlink => "Символическая ссылка",
                    LinkKind::Hard => "Жёсткая ссылка",
                    LinkKind::Junction => "Соединение папок",
                };
                format!("{k} «{}» → «{}»", link.display(), target.display())
            }
            Action::CreateFile { path, size, sparse } => format!(
                "Создать файл «{}» размером {} байт{}",
                path.display(),
                size,
                if *sparse { " (разреженный)" } else { "" }
            ),
            Action::SparseFlag { paths, on } => {
                format!(
                    "{} признак «разреженный» у {}",
                    if *on { "Включить" } else { "Снять" },
                    names(paths)
                )
            }
            Action::Compact { paths, algo } => match algo {
                Some(a) => format!("Сжать {} алгоритмом {}", names(paths), a.title()),
                None => format!("Распаковать (снять NTFS-сжатие) у {}", names(paths)),
            },
            Action::Cipher { paths, encrypt } => {
                format!(
                    "{} {} (EFS)",
                    if *encrypt {
                        "Зашифровать"
                    } else {
                        "Расшифровать"
                    },
                    names(paths)
                )
            }
            Action::WipeFree { dir } => format!("Затереть свободное место на томе папки «{}»", dir.display()),
            Action::TakeOwnership { paths } => format!("Стать владельцем и получить полный доступ: {}", names(paths)),
            Action::ResetAcl { paths } => format!("Сбросить права доступа: {}", names(paths)),
            Action::Attrib { paths, recurse, .. } => format!(
                "Изменить атрибуты: {}{}",
                names(paths),
                if *recurse { " и всё внутри" } else { "" }
            ),
            Action::Hashes { paths, .. } => format!("Контрольные суммы: {}", names(paths)),
            Action::Compare { a, b } => format!("Сравнить «{}» и «{}»", a.display(), b.display()),
            Action::Select { root, .. } => format!("Найти файлы в «{}» по условиям", root.display()),
            Action::DeleteByFilter { root, .. } => format!("Удалить файлы в «{}» по условиям", root.display()),
            Action::Streams { paths } => format!("Потоки NTFS: {}", names(paths)),
            Action::DeleteStream { path, name } => format!("Удалить поток «{name}» у «{}»", path.display()),
            Action::RemoveZone { paths } => format!("Снять метку интернета (Zone.Identifier): {}", names(paths)),
            Action::ForceDelete { paths, take_ownership } => format!(
                "Удалить насовсем: {}{}",
                names(paths),
                if *take_ownership {
                    " (с получением прав владельца)"
                } else {
                    ""
                }
            ),
            Action::FastDelete { path } => format!("Быстро удалить папку «{}» через robocopy /MIR", path.display()),
            Action::DeleteOnReboot { paths } => format!("Удалить при перезагрузке: {}", names(paths)),
            Action::Holders { paths } => format!("Кто держит: {}", names(paths)),
            Action::CloseHoldersAndDelete { paths } => format!("Закрыть программы и удалить: {}", names(paths)),
            Action::ShadowCopy { sources, dest } => {
                format!(
                    "Скопировать {} в «{}» через теневую копию",
                    names(sources),
                    dest.display()
                )
            }
            Action::ListShadows => "Список теневых копий".into(),
            Action::DeleteShadows { volume, oldest_only } => format!(
                "Удалить {} теневые копии тома {volume}",
                if *oldest_only {
                    "самую старую"
                } else {
                    "все"
                }
            ),
            Action::Defrag { volume, analyze_only } => {
                format!(
                    "{} тома {volume}",
                    if *analyze_only {
                        "Анализ фрагментации"
                    } else {
                        "Дефрагментация"
                    }
                )
            }
            Action::Chkdsk { volume, fix } => {
                format!(
                    "Проверка диска {volume}{}",
                    if *fix {
                        " с исправлением ошибок"
                    } else {
                        " (только чтение)"
                    }
                )
            }
            Action::FsInfo { volume } => format!("Сведения о томе {volume}"),
            Action::Short8dot3 { disable } => match disable {
                None => "Узнать, включены ли короткие имена 8.3".into(),
                Some(true) => "Отключить короткие имена 8.3".into(),
                Some(false) => "Включить короткие имена 8.3".into(),
            },
            Action::DirtyQuery { volume } => format!("Проверить флаг «грязного» тома {volume}"),
            Action::CaseSensitive { dir, on } => format!(
                "{} учёт регистра в имени папки «{}»",
                if *on { "Включить" } else { "Выключить" },
                dir.display()
            ),
            Action::HardlinkList { path } => format!("Жёсткие ссылки на «{}»", path.display()),
        }
    }
}

/// Запускает действие в фоновом потоке. Результат — в `sink`; `sink.is_done()` станет true.
pub fn start(action: Action) -> Sink {
    let sink = Sink::new();
    let s = sink.clone();
    std::thread::spawn(move || {
        sink_run(&action, &s);
        s.finish();
    });
    sink
}

/// Выполняет действие в текущем потоке (тесты и фон).
pub fn sink_run(action: &Action, sink: &Sink) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(action, sink)));
    match r {
        Ok(Ok(())) => {}
        Ok(Err(e)) => sink.line(format!("Ошибка: {e}")),
        Err(_) => sink.line("Ошибка: внутренний сбой, действие прервано"),
    }
}

/// Само действие.
pub fn run(action: &Action, sink: &Sink) -> io::Result<()> {
    match action {
        Action::Hashes { paths, algos } => files::run_hashes(paths, algos, sink),
        Action::Compare { a, b } => files::run_compare(a, b, sink),
        Action::Select { root, filter } => files::run_select(root, filter, sink),
        Action::DeleteByFilter { root, filter } => files::run_delete_by_filter(root, filter, sink),
        Action::CreateFile { path, size, sparse } => files::run_create_file(path, *size, *sparse, sink),
        other => win::run(other, sink),
    }
}

#[cfg(test)]
mod tests;
