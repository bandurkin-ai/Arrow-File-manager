//! Меню «Инструменты»: утилиты Windows и «упрямое» удаление в одном окне.
//! Слева список по группам (первым — Robocopy), справа форма, внизу ход работы.

use std::path::PathBuf;

use egui::{Color32, CornerRadius, RichText, Stroke, Ui};
use egui_phosphor::regular as ic;
use strela_core::tools::{self, Action, Attrs, Compress, Danger, Filter, HashAlgo, LinkKind, Sink};

use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Robocopy,
    Sync,
    Link,
    CreateFile,
    Sparse,
    Hardlinks,
    CaseSens,
    Hashes,
    Compare,
    Select,
    Streams,
    DeleteStream,
    Zone,
    Attrib,
    TakeOwn,
    ResetAcl,
    Compact,
    Cipher,
    ForceDel,
    FastDel,
    DelFilter,
    Holders,
    CloseDel,
    Reboot,
    Wipe,
    Shadow,
    ListShadow,
    DelShadow,
    Defrag,
    Chkdsk,
    FsInfo,
    Short83,
    Dirty,
}

pub const GROUPS: &[(&str, &[Tool])] = &[
    ("Копирование", &[Tool::Robocopy, Tool::Sync, Tool::Shadow]),
    (
        "Ссылки и файлы",
        &[
            Tool::Link,
            Tool::CreateFile,
            Tool::Sparse,
            Tool::Hardlinks,
            Tool::CaseSens,
        ],
    ),
    (
        "Проверка",
        &[
            Tool::Hashes,
            Tool::Compare,
            Tool::Select,
            Tool::Streams,
            Tool::DeleteStream,
            Tool::Zone,
        ],
    ),
    (
        "Атрибуты и права",
        &[Tool::Attrib, Tool::TakeOwn, Tool::ResetAcl, Tool::Compact, Tool::Cipher],
    ),
    (
        "Упрямое удаление",
        &[
            Tool::ForceDel,
            Tool::FastDel,
            Tool::DelFilter,
            Tool::Holders,
            Tool::CloseDel,
            Tool::Reboot,
            Tool::Wipe,
        ],
    ),
    (
        "Диски",
        &[
            Tool::ListShadow,
            Tool::DelShadow,
            Tool::Defrag,
            Tool::Chkdsk,
            Tool::FsInfo,
            Tool::Short83,
            Tool::Dirty,
        ],
    ),
];

impl Tool {
    /// Инструмент по порядку в списке (для скриншотов).
    pub fn by_index(n: usize) -> Tool {
        GROUPS
            .iter()
            .flat_map(|(_, t)| t.iter().copied())
            .nth(n)
            .unwrap_or(Tool::Robocopy)
    }

    pub fn title(self) -> &'static str {
        match self {
            Tool::Robocopy => "Robocopy (все ключи)",
            Tool::Sync => "Синхронизировать папки панелей",
            Tool::Link => "Ссылки: символическая, жёсткая, junction",
            Tool::CreateFile => "Создать файл заданного размера",
            Tool::Sparse => "Разреженные файлы",
            Tool::Hardlinks => "Жёсткие ссылки файла",
            Tool::CaseSens => "Учёт регистра в папке",
            Tool::Hashes => "Контрольные суммы",
            Tool::Compare => "Сравнить файлы или папки",
            Tool::Select => "Найти по условиям",
            Tool::Streams => "Потоки NTFS (ADS)",
            Tool::DeleteStream => "Удалить поток NTFS",
            Tool::Zone => "Снять метку «из интернета»",
            Tool::Attrib => "Атрибуты файлов",
            Tool::TakeOwn => "Стать владельцем",
            Tool::ResetAcl => "Сбросить права доступа",
            Tool::Compact => "Сжатие NTFS",
            Tool::Cipher => "Шифрование EFS",
            Tool::ForceDel => "Удалить насовсем",
            Tool::FastDel => "Быстро удалить папку",
            Tool::DelFilter => "Удалить по условиям",
            Tool::Holders => "Кто держит файл",
            Tool::CloseDel => "Закрыть программы и удалить",
            Tool::Reboot => "Удалить при перезагрузке",
            Tool::Wipe => "Затереть свободное место",
            Tool::Shadow => "Копия занятых файлов (VSS)",
            Tool::ListShadow => "Теневые копии: список",
            Tool::DelShadow => "Теневые копии: удалить",
            Tool::Defrag => "Дефрагментация",
            Tool::Chkdsk => "Проверка диска",
            Tool::FsInfo => "Сведения о томе",
            Tool::Short83 => "Короткие имена 8.3",
            Tool::Dirty => "Флаг «грязного» тома",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Tool::Robocopy => ic::ROCKET_LAUNCH,
            Tool::Sync => ic::FOLDERS,
            Tool::Link => ic::LINK,
            Tool::CreateFile => ic::FILE_PLUS,
            Tool::Sparse => ic::FILE_DASHED,
            Tool::Hardlinks => ic::LINK_SIMPLE,
            Tool::CaseSens => ic::TEXT_AA,
            Tool::Hashes => ic::FINGERPRINT,
            Tool::Compare => ic::GIT_DIFF,
            Tool::Select => ic::MAGNIFYING_GLASS,
            Tool::Streams | Tool::DeleteStream => ic::STACK,
            Tool::Zone => ic::GLOBE_X,
            Tool::Attrib => ic::SLIDERS,
            Tool::TakeOwn => ic::KEY,
            Tool::ResetAcl => ic::SHIELD_CHECK,
            Tool::Compact => ic::FILE_ZIP,
            Tool::Cipher => ic::LOCK,
            Tool::ForceDel | Tool::DelFilter => ic::TRASH,
            Tool::FastDel => ic::LIGHTNING,
            Tool::Holders => ic::USERS,
            Tool::CloseDel => ic::X_CIRCLE,
            Tool::Reboot => ic::ARROW_CLOCKWISE,
            Tool::Wipe => ic::ERASER,
            Tool::Shadow | Tool::ListShadow | Tool::DelShadow => ic::CLOCK_COUNTER_CLOCKWISE,
            Tool::Defrag => ic::PUZZLE_PIECE,
            Tool::Chkdsk | Tool::Dirty => ic::HARD_DRIVE,
            Tool::FsInfo => ic::INFO,
            Tool::Short83 => ic::TEXT_T,
        }
    }

    fn help(self) -> &'static str {
        match self {
            Tool::Robocopy => "Копирование и зеркалирование со всеми ключами Robocopy.",
            Tool::Sync => {
                "Сравнить левую и правую панели построчно: что новее, чего не хватает, что лишнее — и выровнять (Ctrl+F10)."
            }
            Tool::Link => "Создаёт ссылку на файл или папку. Символические ссылки и junction в Windows могут требовать прав администратора.",
            Tool::CreateFile => "Создаёт файл нужного размера. Разреженный занимает на диске почти ничего, пока в него не запишут данные.",
            Tool::Sparse => "Включает или снимает признак «разреженный» у файлов.",
            Tool::Hardlinks => "Показывает все имена одного и того же файла на томе.",
            Tool::CaseSens => "Папка станет различать «A.txt» и «a.txt» (нужна Windows 10 1803+ и WSL-компонент).",
            Tool::Hashes => "MD5, SHA-1, SHA-256, SHA-512 у отмеченных файлов.",
            Tool::Compare => "Побайтовое сравнение двух файлов или двух папок.",
            Tool::Select => "Показывает файлы по маске, возрасту и размеру. Ничего не меняет.",
            Tool::Streams => "Скрытые потоки данных NTFS у файлов и папок.",
            Tool::DeleteStream => "Удаляет один поток, например «Zone.Identifier».",
            Tool::Zone => "Убирает предупреждение «этот файл загружен из интернета».",
            Tool::Attrib => "Только чтение, скрытый, системный, архивный. «Не менять» оставляет как есть.",
            Tool::TakeOwn => "Если «доступ запрещён»: владельцем станут «Администраторы» с полными правами.",
            Tool::ResetAcl => "Возвращает права, унаследованные от родительской папки.",
            Tool::Compact => "Сжимает файлы на месте, не меняя их содержимого.",
            Tool::Cipher => "Шифрует файлы ключом вашей учётной записи Windows.",
            Tool::ForceDel => "Удаляет файлы и папки, которые не удаляются обычно: «только чтение», длинные пути, имена с точкой в конце, con/nul. Ссылки снимаются, их цель не трогается.",
            Tool::FastDel => "Очень быстро удаляет папку с миллионами файлов (через пустую папку и robocopy /MIR).",
            Tool::DelFilter => "Удаляет файлы по маске, возрасту и размеру. Сначала нажмите «Показать, что найдётся».",
            Tool::Holders => "Какие программы держат файл открытым (Restart Manager).",
            Tool::CloseDel => "Закрывает держащие файл программы и удаляет файл.",
            Tool::Reboot => "Windows удалит файлы при следующей загрузке, пока они не заняты. Нужны права администратора.",
            Tool::Wipe => "Заполняет свободное место нулями, чтобы удалённое не восстановилось (cipher /W).",
            Tool::Shadow => "Копирует файлы, занятые другими программами, через теневую копию тома. Нужны права администратора.",
            Tool::ListShadow => "Все теневые копии и точки восстановления.",
            Tool::DelShadow => "Удаляет теневые копии тома и освобождает место.",
            Tool::Defrag => "Анализ или дефрагментация тома.",
            Tool::Chkdsk => "Проверка тома; с исправлением том блокируется.",
            Tool::FsInfo => "Свободное место, кластеры, версия NTFS и прочее (fsutil).",
            Tool::Short83 => "Короткие имена 8.3: узнать состояние или переключить.",
            Tool::Dirty => "Помечен ли том «грязным» (chkdsk запустится при загрузке).",
        }
    }

    /// Работает с отмеченными в панели объектами.
    fn multi(self) -> bool {
        matches!(
            self,
            Tool::Sparse
                | Tool::Hashes
                | Tool::Streams
                | Tool::Zone
                | Tool::Attrib
                | Tool::TakeOwn
                | Tool::ResetAcl
                | Tool::Compact
                | Tool::Cipher
                | Tool::ForceDel
                | Tool::Holders
                | Tool::CloseDel
                | Tool::Reboot
                | Tool::Shadow
        )
    }
}

/// Высота рабочей части окна (список слева, форма и журнал справа).
/// Постоянна, чтобы окно не дёргалось при смене инструмента.
const BODY_H: f32 = 400.0;
/// Поля формы длиннее этого прокручиваются.
const FIELDS_MAX_H: f32 = 200.0;
/// Журналу остаётся не меньше этого.
const LOG_MIN_H: f32 = 120.0;

/// Добирает высоту до `h` от `top`, чтобы раскладка не прыгала.
fn pad_to(ui: &mut Ui, top: f32, h: f32) {
    let used = ui.cursor().top() - top;
    if used < h {
        ui.add_space(h - used);
    }
}

const ATTR_CHOICES: [&str; 3] = ["не менять", "включить", "снять"];
const UNITS: [(&str, u64); 4] = [("байт", 1), ("КБ", 1 << 10), ("МБ", 1 << 20), ("ГБ", 1 << 30)];

#[derive(PartialEq)]
pub enum Outcome {
    Stay,
    Close,
    /// Открыть окно Robocopy.
    Robocopy,
    /// Открыть синхронизацию папок.
    Sync,
}

pub struct ToolsDialog {
    pub tool: Tool,
    /// Отмеченное в активной панели.
    sel: Vec<PathBuf>,
    dir: PathBuf,
    other_dir: PathBuf,
    // Поля форм.
    a: String,
    b: String,
    text: String,
    volume: String,
    kind: usize,
    flag: bool,
    flag2: bool,
    algos: [bool; 4],
    algo: usize,
    attrs: [usize; 4],
    mask: String,
    older: String,
    newer: String,
    min_size: String,
    max_size: String,
    size: String,
    unit: usize,
    // Ход работы.
    sink: Option<Sink>,
    log: Vec<String>,
    /// Действие, чей ход идёт на экране.
    running: Option<String>,
    confirmed: bool,
    /// Для какого действия поставлена галочка: смена поля сбрасывает согласие.
    confirm_desc: String,
    /// Сколько строк хода уже взято из `Sink` и сколько отброшено сверху.
    seen: usize,
    dropped: usize,
    error: String,
}

fn volume_of(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        format!("{}:", (b[0] as char).to_ascii_uppercase())
    } else {
        "C:".into()
    }
}

impl ToolsDialog {
    pub fn new(sel: Vec<PathBuf>, dir: PathBuf, other_dir: PathBuf) -> Self {
        let mut d = Self {
            tool: Tool::Robocopy,
            sel,
            dir,
            other_dir,
            a: String::new(),
            b: String::new(),
            text: String::new(),
            volume: String::new(),
            kind: 0,
            flag: false,
            flag2: false,
            algos: [false, false, true, false],
            algo: 0,
            attrs: [0; 4],
            mask: String::new(),
            older: String::new(),
            newer: String::new(),
            min_size: String::new(),
            max_size: String::new(),
            size: "1".into(),
            unit: 2,
            sink: None,
            log: Vec::new(),
            running: None,
            confirmed: false,
            confirm_desc: String::new(),
            seen: 0,
            dropped: 0,
            error: String::new(),
        };
        d.pick(Tool::Robocopy);
        d
    }

    /// Выбирает инструмент и подставляет значения по умолчанию из панелей.
    pub fn pick(&mut self, tool: Tool) {
        if self.is_running() {
            return;
        }
        self.tool = tool;
        self.confirmed = false;
        self.seen = 0;
        self.dropped = 0;
        self.error.clear();
        self.log.clear();
        self.running = None;
        self.sink = None;
        let first = self.sel.first().cloned().unwrap_or_else(|| self.dir.clone());
        self.a = if self.sel.is_empty() && tool.multi() {
            String::new()
        } else {
            first.display().to_string()
        };
        self.b = self.other_dir.display().to_string();
        self.volume = volume_of(&self.dir);
        match tool {
            Tool::Link | Tool::CreateFile => {
                self.a = self
                    .dir
                    .join(if tool == Tool::Link {
                        "ссылка"
                    } else {
                        "файл.bin"
                    })
                    .display()
                    .to_string();
                self.b = first.display().to_string();
            }
            Tool::Shadow => self.b = self.other_dir.display().to_string(),
            Tool::Compare => {
                self.b = self.other_dir.display().to_string();
            }
            Tool::Select | Tool::DelFilter | Tool::Wipe | Tool::FastDel | Tool::CaseSens => {
                self.a = if matches!(tool, Tool::FastDel) {
                    first.display().to_string()
                } else {
                    self.dir.display().to_string()
                };
            }
            _ => {}
        }
    }

    fn is_running(&self) -> bool {
        self.sink.as_ref().is_some_and(|s| !s.is_done())
    }

    /// Закрытие окна отменяет работу.
    pub fn cancel(&self) {
        if let Some(s) = &self.sink {
            s.cancel();
        }
    }

    fn targets(&self) -> Vec<PathBuf> {
        if !self.sel.is_empty() {
            self.sel.clone()
        } else if self.a.trim().is_empty() {
            Vec::new()
        } else {
            vec![PathBuf::from(self.a.trim().trim_matches('"'))]
        }
    }

    fn path_a(&self) -> PathBuf {
        PathBuf::from(self.a.trim().trim_matches('"'))
    }

    fn path_b(&self) -> PathBuf {
        PathBuf::from(self.b.trim().trim_matches('"'))
    }

    fn num<T: std::str::FromStr>(s: &str, what: &str) -> Result<Option<T>, String> {
        let s = s.trim();
        if s.is_empty() {
            return Ok(None);
        }
        s.parse::<T>()
            .map(Some)
            .map_err(|_| format!("«{what}»: нужно целое число"))
    }

    fn filter(&self) -> Result<Filter, String> {
        let mult = |s: &str, what: &str| -> Result<Option<u64>, String> {
            let s = s.trim().replace(',', ".");
            if s.is_empty() {
                return Ok(None);
            }
            s.parse::<f64>()
                .ok()
                .filter(|v| *v >= 0.0)
                .map(|v| Some((v * 1_048_576.0) as u64))
                .ok_or_else(|| format!("«{what}»: нужно число (в МБ)"))
        };
        Ok(Filter {
            mask: self.mask.clone(),
            older_days: Self::num(&self.older, "старше, дней")?,
            newer_days: Self::num(&self.newer, "новее, дней")?,
            min_size: mult(&self.min_size, "не меньше, МБ")?,
            max_size: mult(&self.max_size, "не больше, МБ")?,
            recurse: self.flag,
        })
    }

    fn need_paths(&self) -> Result<Vec<PathBuf>, String> {
        let t = self.targets();
        if t.is_empty() {
            Err("Отметьте файлы в панели или впишите путь".into())
        } else {
            Ok(t)
        }
    }

    fn need_text(s: &str, what: &str) -> Result<(), String> {
        if s.trim().is_empty() {
            Err(format!("Заполните: {what}"))
        } else {
            Ok(())
        }
    }

    /// Действие по состоянию формы. `preview` — вместо удаления только показать найденное.
    pub fn action(&self, preview: bool) -> Result<Action, String> {
        Ok(match self.tool {
            Tool::Robocopy => return Err("Откройте Robocopy кнопкой".into()),
            Tool::Sync => return Err("Откройте синхронизацию кнопкой".into()),
            Tool::Link => {
                Self::need_text(&self.a, "имя ссылки")?;
                Self::need_text(&self.b, "на что указывает")?;
                let kind = [LinkKind::Symlink, LinkKind::Hard, LinkKind::Junction][self.kind.min(2)];
                Action::Link {
                    kind,
                    link: self.path_a(),
                    target: self.path_b(),
                }
            }
            Tool::CreateFile => {
                Self::need_text(&self.a, "имя файла")?;
                let v = self.size.trim().replace(',', ".");
                let n: f64 = v.parse().map_err(|_| "Размер: нужно число".to_string())?;
                if n < 0.0 {
                    return Err("Размер не может быть отрицательным".into());
                }
                Action::CreateFile {
                    path: self.path_a(),
                    size: (n * UNITS[self.unit].1 as f64) as u64,
                    sparse: self.flag,
                }
            }
            Tool::Sparse => Action::SparseFlag {
                paths: self.need_paths()?,
                on: !self.flag,
            },
            Tool::Hardlinks => {
                Self::need_text(&self.a, "файл")?;
                Action::HardlinkList { path: self.path_a() }
            }
            Tool::CaseSens => {
                Self::need_text(&self.a, "папка")?;
                Action::CaseSensitive {
                    dir: self.path_a(),
                    on: !self.flag,
                }
            }
            Tool::Hashes => {
                let algos: Vec<HashAlgo> = HashAlgo::ALL
                    .iter()
                    .zip(self.algos)
                    .filter(|(_, on)| *on)
                    .map(|(a, _)| *a)
                    .collect();
                if algos.is_empty() {
                    return Err("Отметьте хотя бы один алгоритм".into());
                }
                Action::Hashes {
                    paths: self.need_paths()?,
                    algos,
                }
            }
            Tool::Compare => {
                Self::need_text(&self.a, "первый путь")?;
                Self::need_text(&self.b, "второй путь")?;
                Action::Compare {
                    a: self.path_a(),
                    b: self.path_b(),
                }
            }
            Tool::Select | Tool::DelFilter => {
                Self::need_text(&self.a, "папка")?;
                let filter = self.filter()?;
                if self.tool == Tool::Select || preview {
                    Action::Select {
                        root: self.path_a(),
                        filter,
                    }
                } else {
                    if !filter.is_restrictive() {
                        return Err("Задайте хотя бы одно условие: иначе удалится всё".into());
                    }
                    Action::DeleteByFilter {
                        root: self.path_a(),
                        filter,
                    }
                }
            }
            Tool::Streams => Action::Streams {
                paths: self.need_paths()?,
            },
            Tool::DeleteStream => {
                Self::need_text(&self.a, "файл")?;
                Self::need_text(&self.text, "имя потока")?;
                Action::DeleteStream {
                    path: self.path_a(),
                    name: self.text.trim().trim_start_matches(':').to_string(),
                }
            }
            Tool::Zone => Action::RemoveZone {
                paths: self.need_paths()?,
            },
            Tool::Attrib => {
                let t = |i: usize| match self.attrs[i] {
                    1 => Some(true),
                    2 => Some(false),
                    _ => None,
                };
                let attrs = Attrs {
                    readonly: t(0),
                    hidden: t(1),
                    system: t(2),
                    archive: t(3),
                };
                if attrs == Attrs::default() {
                    return Err("Выберите, что менять".into());
                }
                Action::Attrib {
                    paths: self.need_paths()?,
                    attrs,
                    recurse: self.flag,
                }
            }
            Tool::TakeOwn => Action::TakeOwnership {
                paths: self.need_paths()?,
            },
            Tool::ResetAcl => Action::ResetAcl {
                paths: self.need_paths()?,
            },
            Tool::Compact => {
                let algo = if self.flag {
                    None
                } else {
                    Some(Compress::ALL[self.algo.min(4)])
                };
                Action::Compact {
                    paths: self.need_paths()?,
                    algo,
                }
            }
            Tool::Cipher => Action::Cipher {
                paths: self.need_paths()?,
                encrypt: !self.flag,
            },
            Tool::ForceDel => Action::ForceDelete {
                paths: self.need_paths()?,
                take_ownership: self.flag,
            },
            Tool::FastDel => {
                Self::need_text(&self.a, "папка")?;
                Action::FastDelete { path: self.path_a() }
            }
            Tool::Holders => Action::Holders {
                paths: self.need_paths()?,
            },
            Tool::CloseDel => Action::CloseHoldersAndDelete {
                paths: self.need_paths()?,
            },
            Tool::Reboot => Action::DeleteOnReboot {
                paths: self.need_paths()?,
            },
            Tool::Wipe => {
                Self::need_text(&self.a, "папка на нужном диске")?;
                Action::WipeFree { dir: self.path_a() }
            }
            Tool::Shadow => {
                Self::need_text(&self.b, "куда копировать")?;
                Action::ShadowCopy {
                    sources: self.need_paths()?,
                    dest: self.path_b(),
                }
            }
            Tool::ListShadow => Action::ListShadows,
            Tool::DelShadow => {
                Self::need_text(&self.volume, "диск")?;
                Action::DeleteShadows {
                    volume: self.volume.clone(),
                    oldest_only: self.flag,
                }
            }
            Tool::Defrag => {
                Self::need_text(&self.volume, "диск")?;
                Action::Defrag {
                    volume: self.volume.clone(),
                    analyze_only: !self.flag,
                }
            }
            Tool::Chkdsk => {
                Self::need_text(&self.volume, "диск")?;
                Action::Chkdsk {
                    volume: self.volume.clone(),
                    fix: self.flag,
                }
            }
            Tool::FsInfo => {
                Self::need_text(&self.volume, "диск")?;
                Action::FsInfo {
                    volume: self.volume.clone(),
                }
            }
            Tool::Short83 => Action::Short8dot3 {
                disable: match self.kind {
                    1 => Some(true),
                    2 => Some(false),
                    _ => None,
                },
            },
            Tool::Dirty => {
                Self::need_text(&self.volume, "диск")?;
                Action::DirtyQuery {
                    volume: self.volume.clone(),
                }
            }
        })
    }

    fn start(&mut self, preview: bool) {
        match self.action(preview) {
            Err(e) => self.error = e,
            Ok(a) => {
                self.error.clear();
                self.log.clear();
                self.seen = 0;
                self.dropped = 0;
                self.running = Some(a.describe());
                self.sink = Some(tools::start(a));
                self.confirmed = false;
            }
        }
    }

    fn poll(&mut self) {
        if let Some(s) = &self.sink {
            let new = s.lines_from(self.seen);
            self.seen += new.len();
            self.log.extend(new);
            // Журнал большой работы не должен подвесить окно: показываем хвост.
            if self.log.len() > 3000 {
                let cut = self.log.len() - 2000;
                self.log.drain(..cut);
                self.dropped += cut;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Outcome {
        self.poll();
        let mut out = Outcome::Stay;
        crate::app::heading_pub(ui, ic::WRENCH, "Инструменты", theme::accent());
        let running = self.is_running();
        if running {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.vertical(|ui| {
                ui.set_width(230.0);
                egui::ScrollArea::vertical()
                    .id_salt("tools-list")
                    .max_height(BODY_H)
                    .min_scrolled_height(BODY_H)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(226.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (group, items) in GROUPS {
                            ui.add_space(4.0);
                            ui.label(RichText::new(*group).size(theme::fs(11.5)).color(theme::text_faint()));
                            for &t in *items {
                                let on = self.tool == t;
                                let job = theme::icon_job(
                                    t.icon(),
                                    t.title(),
                                    theme::fs(13.0),
                                    if on { theme::accent() } else { theme::text_dim() },
                                    theme::text(),
                                );
                                let r = ui.add_enabled(
                                    !running || on,
                                    egui::Button::selectable(on, job).min_size(egui::vec2(222.0, 0.0)),
                                );
                                if r.clicked() {
                                    self.pick(t);
                                }
                            }
                        }
                    });
            });
            ui.vertical(|ui| {
                ui.set_width(600.0);
                let top = ui.cursor().top();
                self.form(ui, &mut out, running);
                // Журнал занимает остаток колонки: ни пустот под формой, ни отдельной панели снизу.
                let rest = top + BODY_H - ui.cursor().top();
                if !matches!(self.tool, Tool::Robocopy | Tool::Sync) {
                    self.log_ui(ui, rest.max(LOG_MIN_H));
                }
                pad_to(ui, top, BODY_H);
            });
        });
        theme::right_row(ui, |ui| {
            if ui
                .add(egui::Button::new("Закрыть").min_size(egui::vec2(90.0, 32.0)))
                .clicked()
            {
                out = Outcome::Close;
            }
        });
        out
    }

    fn form(&mut self, ui: &mut Ui, out: &mut Outcome, running: bool) {
        let tool = self.tool;
        ui.label(
            RichText::new(tool.title())
                .family(theme::semibold())
                .size(theme::fs(15.0))
                .color(theme::text()),
        );
        // После запуска описание сворачивается в одну строку (полное — во всплывающей подсказке):
        // место нужнее журналу.
        let help = egui::Label::new(
            RichText::new(tool.help())
                .size(theme::fs(12.5))
                .color(theme::text_dim()),
        );
        if self.sink.is_some() {
            ui.add(help.truncate()).on_hover_text(tool.help());
        } else {
            ui.add(help);
        }
        egui::ScrollArea::vertical()
            .id_salt("tools-form")
            .max_height(FIELDS_MAX_H)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.set_width(590.0);
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.add_enabled_ui(!running, |ui| self.fields(ui));
            });
        if tool == Tool::Robocopy {
            if ui
                .button(theme::icon_job(
                    ic::ROCKET_LAUNCH,
                    "Открыть Robocopy…",
                    theme::fs(13.0),
                    theme::accent(),
                    theme::text(),
                ))
                .clicked()
            {
                *out = Outcome::Robocopy;
            }
            return;
        }
        if tool == Tool::Sync {
            if ui
                .button(theme::icon_job(
                    ic::FOLDERS,
                    "Открыть синхронизацию…",
                    theme::fs(13.0),
                    theme::accent(),
                    theme::text(),
                ))
                .clicked()
            {
                *out = Outcome::Sync;
            }
            return;
        }
        if !self.error.is_empty() {
            ui.label(RichText::new(&self.error).size(theme::fs(12.5)).color(theme::danger()));
        }
        let action = self.action(false).ok();
        let danger = action.as_ref().map(Action::danger).unwrap_or(Danger::Safe);
        let desc = action.as_ref().map(Action::describe).unwrap_or_default();
        if self.confirm_desc != desc {
            self.confirm_desc = desc;
            self.confirmed = false;
        }
        if let Some(a) = &action {
            if a.needs_admin() {
                ui.label(
                    RichText::new("Нужны права администратора: запустите Стрелу от его имени.".to_string())
                        .size(theme::fs(12.0))
                        .color(theme::text_dim()),
                );
            }
        }
        let needs_ok = matches!(danger, Danger::Confirm(_));
        let ready = action.is_some() && (!needs_ok || self.confirmed);
        // Кнопка запуска; в опасном случае стоит в одной строке с подтверждением.
        let go = |ui: &mut Ui, this: &mut Self| {
            if running {
                if ui.button("Остановить").clicked() {
                    this.cancel();
                }
                ui.spinner();
                return;
            }
            let (label, color) = if needs_ok {
                ("Выполнить", theme::danger())
            } else {
                ("Запустить", theme::accent())
            };
            if ui
                .add_enabled(
                    ready,
                    egui::Button::new(RichText::new(label).color(Color32::WHITE).strong()).fill(color),
                )
                .clicked()
            {
                this.start(false);
            }
            if matches!(tool, Tool::DelFilter) && ui.button("Показать, что найдётся").clicked() {
                this.start(true);
            }
        };
        if let (Danger::Confirm(reason), Some(a)) = (danger, &action) {
            // Компактно: что делаем (одной строкой) и «понимаю» рядом с кнопкой.
            egui::Frame::new()
                .fill(theme::danger().gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, theme::danger().gamma_multiply(0.6)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(576.0);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let what = a.describe();
                    ui.add(
                        egui::Label::new(RichText::new(&what).size(theme::fs(12.5)).color(theme::text())).truncate(),
                    )
                    .on_hover_text(what);
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 130.0).max(80.0);
                        ui.allocate_ui(egui::vec2(w, 22.0), |ui| {
                            ui.checkbox(
                                &mut self.confirmed,
                                RichText::new("Понимаю, выполнить").color(theme::text()),
                            )
                            .on_hover_text(reason);
                            ui.add(
                                egui::Label::new(RichText::new(reason).size(theme::fs(12.0)).color(theme::danger()))
                                    .truncate(),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| go(ui, self));
                    });
                });
        } else {
            ui.horizontal(|ui| go(ui, self));
        }
    }

    fn path_row(ui: &mut Ui, label: &str, v: &mut String, hint: &str) {
        ui.horizontal(|ui| {
            ui.add_sized(
                [110.0, 20.0],
                egui::Label::new(RichText::new(label).color(theme::text_dim())),
            );
            ui.add(
                egui::TextEdit::singleline(v)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY),
            );
        });
    }

    fn paths_row(&mut self, ui: &mut Ui) {
        if self.sel.is_empty() {
            Self::path_row(ui, "Путь", &mut self.a, "отметьте файлы в панели или впишите путь");
        } else {
            let names: Vec<String> = self
                .sel
                .iter()
                .take(3)
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
                .collect();
            let more = if self.sel.len() > 3 {
                format!(" и ещё {}", self.sel.len() - 3)
            } else {
                String::new()
            };
            ui.label(RichText::new(format!("Отмечено в панели: {}{more}", names.join(", "))).color(theme::text_dim()));
        }
    }

    fn fields(&mut self, ui: &mut Ui) {
        match self.tool {
            Tool::Robocopy | Tool::Sync => {}
            Tool::Link => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Вид").color(theme::text_dim()));
                    for (i, t) in ["Символическая", "Жёсткая (файл)", "Junction (папка)"]
                        .iter()
                        .enumerate()
                    {
                        ui.selectable_value(&mut self.kind, i, *t);
                    }
                });
                Self::path_row(ui, "Имя ссылки", &mut self.a, "полный путь новой ссылки");
                Self::path_row(ui, "Указывает на", &mut self.b, "существующий файл или папка");
            }
            Tool::CreateFile => {
                Self::path_row(ui, "Файл", &mut self.a, "полный путь нового файла");
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Размер").color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(&mut self.size).desired_width(90.0));
                    egui::ComboBox::from_id_salt("tools-unit")
                        .selected_text(UNITS[self.unit].0)
                        .width(70.0)
                        .show_ui(ui, |ui| {
                            for (i, u) in UNITS.iter().enumerate() {
                                ui.selectable_value(&mut self.unit, i, u.0);
                            }
                        });
                    ui.checkbox(&mut self.flag, "разреженный");
                });
            }
            Tool::Sparse => {
                self.paths_row(ui);
                ui.checkbox(&mut self.flag, "снять признак (по умолчанию — включить)");
            }
            Tool::Hardlinks | Tool::DeleteStream | Tool::CaseSens | Tool::Wipe | Tool::FastDel => {
                let label = match self.tool {
                    Tool::Hardlinks | Tool::DeleteStream => "Файл",
                    _ => "Папка",
                };
                Self::path_row(ui, label, &mut self.a, "путь");
                match self.tool {
                    Tool::DeleteStream => Self::path_row(ui, "Поток", &mut self.text, "например Zone.Identifier"),
                    Tool::CaseSens => {
                        ui.checkbox(&mut self.flag, "выключить учёт регистра (по умолчанию — включить)");
                    }
                    _ => {}
                }
            }
            Tool::Hashes => {
                self.paths_row(ui);
                ui.horizontal(|ui| {
                    for (i, a) in HashAlgo::ALL.iter().enumerate() {
                        ui.checkbox(&mut self.algos[i], a.title());
                    }
                });
            }
            Tool::Compare => {
                Self::path_row(ui, "Первый", &mut self.a, "файл или папка");
                Self::path_row(ui, "Второй", &mut self.b, "файл или папка");
            }
            Tool::Select | Tool::DelFilter => {
                Self::path_row(ui, "Папка", &mut self.a, "где искать");
                Self::path_row(ui, "Маски", &mut self.mask, "*.tmp;*.log (пусто — любые)");
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Старше, дней").color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(&mut self.older).desired_width(60.0));
                    ui.label(RichText::new("новее, дней").color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(&mut self.newer).desired_width(60.0));
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Размер от, МБ").color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(&mut self.min_size).desired_width(60.0));
                    ui.label(RichText::new("до, МБ").color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(&mut self.max_size).desired_width(60.0));
                });
                ui.checkbox(&mut self.flag, "включая вложенные папки");
            }
            Tool::Streams
            | Tool::Zone
            | Tool::TakeOwn
            | Tool::ResetAcl
            | Tool::Holders
            | Tool::CloseDel
            | Tool::Reboot => {
                self.paths_row(ui);
            }
            Tool::Attrib => {
                self.paths_row(ui);
                egui::Grid::new("tools-attr")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for (i, name) in ["Только чтение", "Скрытый", "Системный", "Архивный"].iter().enumerate()
                        {
                            ui.label(*name);
                            egui::ComboBox::from_id_salt(("tools-attr-c", i))
                                .selected_text(ATTR_CHOICES[self.attrs[i]])
                                .width(130.0)
                                .show_ui(ui, |ui| {
                                    for (k, c) in ATTR_CHOICES.iter().enumerate() {
                                        ui.selectable_value(&mut self.attrs[i], k, *c);
                                    }
                                });
                            ui.end_row();
                        }
                    });
                ui.checkbox(&mut self.flag, "и всё внутри папок");
            }
            Tool::Compact => {
                self.paths_row(ui);
                ui.add_enabled_ui(!self.flag, |ui| {
                    egui::ComboBox::from_id_salt("tools-algo")
                        .selected_text(Compress::ALL[self.algo].title())
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for (i, c) in Compress::ALL.iter().enumerate() {
                                ui.selectable_value(&mut self.algo, i, c.title());
                            }
                        });
                });
                ui.checkbox(&mut self.flag, "наоборот: распаковать (снять сжатие)");
            }
            Tool::Cipher => {
                self.paths_row(ui);
                ui.checkbox(&mut self.flag, "наоборот: расшифровать");
            }
            Tool::ForceDel => {
                self.paths_row(ui);
                ui.checkbox(
                    &mut self.flag,
                    "если «нет доступа» — забрать права владельца и повторить",
                );
            }
            Tool::Shadow => {
                self.paths_row(ui);
                Self::path_row(ui, "Куда", &mut self.b, "папка назначения");
            }
            Tool::ListShadow => {}
            Tool::DelShadow | Tool::Defrag | Tool::Chkdsk | Tool::FsInfo | Tool::Dirty => {
                Self::path_row(ui, "Диск", &mut self.volume, "C:");
                match self.tool {
                    Tool::DelShadow => {
                        ui.checkbox(&mut self.flag, "только самую старую (иначе все)");
                    }
                    Tool::Defrag => {
                        ui.checkbox(&mut self.flag, "выполнить дефрагментацию (иначе только анализ)");
                    }
                    Tool::Chkdsk => {
                        ui.checkbox(&mut self.flag, "исправлять ошибки (/F)");
                    }
                    _ => {}
                }
            }
            Tool::Short83 => {
                ui.horizontal(|ui| {
                    for (i, t) in ["Узнать состояние", "Отключить", "Включить"].iter().enumerate()
                    {
                        ui.selectable_value(&mut self.kind, i, *t);
                    }
                });
            }
        }
        let _ = self.flag2;
    }

    /// Тонкая полоса хода работы: доля, если известна, иначе бегущий отрезок.
    fn progress_bar(&self, ui: &mut Ui) {
        let (running, prog) = match &self.sink {
            Some(s) => (!s.is_done(), s.progress()),
            None => (false, Default::default()),
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
        let r = CornerRadius::same(2);
        let p = ui.painter_at(rect);
        p.rect_filled(rect, r, theme::surface());
        match prog.fraction {
            Some(f) if self.sink.is_some() => {
                let mut fill = rect;
                fill.set_width(rect.width() * f.clamp(0.0, 1.0));
                p.rect_filled(fill, r, theme::accent());
            }
            None if running => {
                let t = ui.input(|i| i.time) as f32;
                let w = rect.width() * 0.28;
                let ph = (t * 0.9).fract();
                let tri = if ph < 0.5 { ph * 2.0 } else { (1.0 - ph) * 2.0 };
                let x = rect.left() + (rect.width() - w) * tri;
                let seg = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height()));
                p.rect_filled(seg, r, theme::accent());
                ui.ctx().request_repaint();
            }
            None if self.sink.is_some() => {
                // Работа без доли закончилась: полоса заполнена.
                p.rect_filled(rect, r, theme::accent().gamma_multiply(0.5));
            }
            _ => {}
        }
    }

    /// Журнал ровно высотой `h`, вместе с рамкой. Заголовок и полоса хода — в одну
    /// строку, всё остальное место отдано строкам журнала.
    fn log_ui(&mut self, ui: &mut Ui, h: f32) {
        const PAD: i8 = 8;
        let errors = self
            .log
            .iter()
            .filter(|l| line_kind(l) == LineKind::Error && !l.to_lowercase().starts_with("готово"))
            .count();
        egui::Frame::new()
            .fill(theme::surface_2())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(PAD))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(h - 2.0 * (f32::from(PAD) + 1.0));
                ui.spacing_mut().item_spacing.y = 4.0;
                let (running, prog) = match &self.sink {
                    Some(s) => (!s.is_done(), s.progress()),
                    None => (false, Default::default()),
                };
                // Слева — состояние, справа — счётчик ошибок, процент и «Скопировать».
                let (state, color) = match (&self.sink, running) {
                    (None, _) => ("Журнал".to_string(), theme::text_dim()),
                    (Some(_), true) if !prog.stage.is_empty() => (prog.stage.clone(), theme::text_dim()),
                    (Some(_), true) => ("Выполняется…".to_string(), theme::text_dim()),
                    (Some(_), false) if errors > 0 => (format!("Готово, ошибок: {errors}"), theme::danger()),
                    (Some(_), false) => ("Готово".to_string(), theme::success()),
                };
                let can_copy = self.sink.as_ref().is_some_and(Sink::is_done) && !self.log.is_empty();
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 190.0).max(40.0);
                    ui.allocate_ui(egui::vec2(w, 18.0), |ui| {
                        let r = ui
                            .add(egui::Label::new(RichText::new(&state).size(theme::fs(12.5)).color(color)).truncate());
                        if let Some(d) = &self.running {
                            r.on_hover_text(d);
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(can_copy, egui::Button::new("Скопировать").small())
                            .on_hover_text("Скопировать журнал в буфер обмена")
                            .clicked()
                        {
                            ui.ctx().copy_text(self.log.join("\n"));
                        }
                        if running {
                            if let Some(f) = prog.fraction {
                                ui.label(
                                    RichText::new(format!("{:.0} %", f * 100.0))
                                        .size(theme::fs(12.0))
                                        .color(theme::text()),
                                );
                            }
                        }
                    });
                });
                self.progress_bar(ui);
                let rest = ui.available_height().max(20.0);
                egui::ScrollArea::vertical()
                    .id_salt("tools-log")
                    .max_height(rest)
                    .min_scrolled_height(rest)
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 3.0;
                        if self.dropped > 0 {
                            ui.label(
                                RichText::new(format!("… ещё {} строк выше скрыто", self.dropped))
                                    .color(theme::text_faint()),
                            );
                        }
                        if self.log.is_empty() {
                            ui.label(RichText::new("Здесь будет ход работы").color(theme::text_faint()));
                        }
                        for l in &self.log {
                            let kind = line_kind(l);
                            let c = match kind {
                                LineKind::Error => theme::danger(),
                                LineKind::Done => theme::success(),
                                LineKind::Plain => theme::text(),
                            };
                            ui.label(RichText::new(l).monospace().size(theme::fs(12.0)).color(c));
                            if kind == LineKind::Error {
                                if let Some(hint) = error_hint(l) {
                                    ui.label(
                                        RichText::new(format!("   ↳ {hint}"))
                                            .size(theme::fs(12.0))
                                            .color(theme::text_dim()),
                                    );
                                }
                            }
                        }
                    });
            });
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum LineKind {
    Plain,
    Error,
    Done,
}

/// Вид строки журнала по её тексту: ошибки — красным, итоги без ошибок — зелёным.
fn line_kind(l: &str) -> LineKind {
    let low = l.to_lowercase();
    if low.starts_with("готово") || low.starts_with("удалено:") {
        return if low.contains("не удалось 0") || !low.contains("не удалось") {
            LineKind::Done
        } else {
            LineKind::Error
        };
    }
    const BAD: [&str; 6] = [
        "os error",
        "ошибка",
        "отказано в доступе",
        "не удалось",
        "не найден",
        "access is denied",
    ];
    if BAD.iter().any(|b| low.contains(b)) {
        LineKind::Error
    } else {
        LineKind::Plain
    }
}

/// Что делать с частыми системными ошибками.
fn error_hint(l: &str) -> Option<&'static str> {
    if l.contains("os error 5)") {
        Some("Файл запущен (программа/установщик работает) или защищён. Закройте его или откройте «Кто держит файл».")
    } else if l.contains("os error 32)") {
        Some("Файл открыт другой программой. Посмотрите «Кто держит файл» или «Закрыть программы и удалить».")
    } else if l.contains("os error 2)") || l.contains("os error 3)") {
        Some("Пути уже нет: возможно, он удалён раньше.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, RawInput, Rect};

    fn frame(ctx: &egui::Context, d: &mut ToolsDialog) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 700.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            d.ui(ui);
        });
        full.textures_delta.clear();
    }

    #[test]
    fn every_tool_draws_without_panic() {
        let t = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::setup_fonts(&ctx);
        for sel in [vec![], vec![t.path().join("x.txt")]] {
            let mut d = ToolsDialog::new(sel, t.path().into(), t.path().into());
            for (_, items) in GROUPS {
                for &tool in *items {
                    d.pick(tool);
                    frame(&ctx, &mut d);
                    frame(&ctx, &mut d);
                }
            }
        }
    }

    #[test]
    fn dangerous_tools_need_confirmation_and_paths() {
        let t = tempfile::tempdir().unwrap();
        let mut d = ToolsDialog::new(vec![], t.path().into(), t.path().into());
        d.pick(Tool::ForceDel);
        assert!(d.action(false).is_err(), "без объектов удалять нечего");
        let mut d = ToolsDialog::new(vec![t.path().join("a")], t.path().into(), t.path().into());
        d.pick(Tool::ForceDel);
        let a = d.action(false).unwrap();
        assert!(matches!(a.danger(), Danger::Confirm(_)));
        // Удаление по условиям без условий отказывается, предпросмотр — нет.
        d.pick(Tool::DelFilter);
        assert!(d.action(false).is_err());
        assert!(matches!(d.action(true), Ok(Action::Select { .. })));
        d.mask = "*.tmp".into();
        assert!(matches!(d.action(false), Ok(Action::DeleteByFilter { .. })));
        d.older = "abc".into();
        assert!(d.action(false).is_err());
    }

    #[test]
    fn runs_hashes_and_shows_log() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.txt");
        std::fs::write(&f, "abc").unwrap();
        let mut d = ToolsDialog::new(vec![f], t.path().into(), t.path().into());
        d.pick(Tool::Hashes);
        d.start(false);
        for _ in 0..200 {
            d.poll();
            if !d.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        d.poll();
        assert!(d.log.join("\n").contains("ba7816bf"), "{:?}", d.log);
    }

    fn height(ctx: &egui::Context, d: &mut ToolsDialog) -> f32 {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 900.0))),
            ..Default::default()
        };
        let mut h = 0.0;
        let mut full = ctx.run_ui(input, |ui| {
            d.ui(ui);
            h = ui.min_rect().height();
        });
        full.textures_delta.clear();
        h
    }

    #[test]
    fn dialog_height_does_not_jump() {
        let t = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        theme::setup_fonts(&ctx);
        let mut d = ToolsDialog::new(vec![t.path().join("x")], t.path().into(), t.path().into());
        d.pick(Tool::ForceDel);
        height(&ctx, &mut d);
        let base = height(&ctx, &mut d);
        for tool in [
            Tool::Hashes,
            Tool::Attrib,
            Tool::DelFilter,
            Tool::Chkdsk,
            Tool::Link,
            Tool::ListShadow,
        ] {
            d.pick(tool);
            height(&ctx, &mut d);
            let h = height(&ctx, &mut d);
            assert!((h - base).abs() < 1.0, "{tool:?}: {h} против {base}");
        }
        // Работа и длинный журнал высоту не меняют.
        d.pick(Tool::Hashes);
        d.log = (0..500).map(|i| format!("строка {i}")).collect();
        d.running = Some("что-то долгое".into());
        let h = height(&ctx, &mut d);
        assert!((h - base).abs() < 1.0, "{h} против {base}");
    }

    #[test]
    fn log_lines_are_classified() {
        let err = "C:\\x.exe: Отказано в доступе. (os error 5)";
        assert_eq!(line_kind(err), LineKind::Error);
        assert!(error_hint(err).is_some());
        assert_eq!(line_kind("Готово: удалено объектов 0, не удалось 1"), LineKind::Error);
        assert_eq!(line_kind("Готово: удалено объектов 3, не удалось 0"), LineKind::Done);
        assert_eq!(line_kind("Удалено: C:\\a (3 объектов)"), LineKind::Done);
        assert_eq!(line_kind("SHA-256  ba7816bf"), LineKind::Plain);
    }

    #[test]
    fn indexes_cover_all_tools() {
        let all: Vec<Tool> = GROUPS.iter().flat_map(|(_, t)| t.iter().copied()).collect();
        assert_eq!(all.len(), 33);
        assert_eq!(Tool::by_index(0), Tool::Robocopy);
        assert_eq!(Tool::by_index(999), Tool::Robocopy);
    }
}
