//! Копирование через системный Robocopy: таблица всех ключей, сборка командной
//! строки, запуск с чтением вывода и отменой. Интерфейс строится по [`SWITCHES`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Copy,
    Select,
    Retry,
    Log,
    Job,
}

impl Group {
    pub const ALL: [Group; 5] = [Group::Copy, Group::Select, Group::Retry, Group::Log, Group::Job];

    pub fn title(self) -> &'static str {
        match self {
            Group::Copy => "Копирование",
            Group::Select => "Отбор файлов",
            Group::Retry => "Повторы и скорость",
            Group::Log => "Журнал",
            Group::Job => "Задания",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Просто включается.
    Flag,
    /// `/KEY:n`, число обязательно.
    Num { min: u64, max: u64 },
    /// `/KEY` или `/KEY:n`.
    OptNum { min: u64, max: u64 },
    /// `/KEY:ABC` — набор букв из перечня.
    Letters(&'static str),
    /// `/KEY:текст`, текст обязателен.
    Text,
    /// `/KEY` или `/KEY:текст`.
    OptText,
    /// `/KEY имя имя …` — имена через пробел, с пробелами внутри — в кавычках.
    List,
    /// `/KEY:путь к файлу`.
    File,
    /// `/KEY:вариант`.
    Choice(&'static [&'static str]),
}

impl Kind {
    pub fn has_value(self) -> bool {
        self != Kind::Flag
    }

    fn value_required(self) -> bool {
        !matches!(self, Kind::Flag | Kind::OptNum { .. } | Kind::OptText)
    }
}

pub struct Switch {
    /// Ключ без двоеточия: `/COPY`, `/A+`, `/XF`.
    pub key: &'static str,
    pub group: Group,
    pub kind: Kind,
    pub title: &'static str,
    /// Подсказка в пустом поле.
    pub hint: &'static str,
    /// Значение, которое подставляется при первом включении.
    pub default: &'static str,
}

const fn sw(
    key: &'static str,
    group: Group,
    kind: Kind,
    title: &'static str,
    hint: &'static str,
    default: &'static str,
) -> Switch {
    Switch {
        key,
        group,
        kind,
        title,
        hint,
        default,
    }
}

const fn flag(key: &'static str, group: Group, title: &'static str) -> Switch {
    sw(key, group, Kind::Flag, title, "", "")
}

const ATTRS: &str = "RASHCNET";
const ATTRS_O: &str = "RASHCNETO";
const BIG: u64 = 1_000_000_000;

use Group::{Copy as C, Job as J, Log as L, Retry as R, Select as S};

/// Все ключи Robocopy по справке Microsoft (Windows 11 / Server 2025).
pub const SWITCHES: &[Switch] = &[
    // Копирование
    flag("/S", C, "Вложенные папки, кроме пустых"),
    flag("/E", C, "Вложенные папки, включая пустые"),
    sw(
        "/LEV",
        C,
        Kind::Num { min: 1, max: 9999 },
        "Только верхние n уровней дерева папок",
        "",
        "1",
    ),
    flag("/Z", C, "Режим с докачкой: прерванный файл продолжится с места обрыва"),
    flag(
        "/B",
        C,
        "Режим архивации: обходит запреты доступа (нужны права оператора архива)",
    ),
    flag("/ZB", C, "Докачка; при отказе в доступе — режим архивации"),
    flag("/J", C, "Без буферизации ввода-вывода (для больших файлов)"),
    flag("/EFSRAW", C, "Зашифрованные файлы EFS — как есть, без расшифровки"),
    sw(
        "/COPY",
        C,
        Kind::Letters("DATXSOU"),
        "Что копировать у файлов (по умолчанию DAT)",
        "",
        "DAT",
    ),
    sw(
        "/DCOPY",
        C,
        Kind::Letters("DATEX"),
        "Что копировать у папок (по умолчанию DA)",
        "",
        "DAT",
    ),
    flag("/SEC", C, "Файлы вместе с правами доступа (то же, что /COPY:DATS)"),
    flag("/COPYALL", C, "Все сведения о файле (то же, что /COPY:DATSOU)"),
    flag("/NOCOPY", C, "Не копировать сведения о файлах (полезно с /PURGE)"),
    flag("/SECFIX", C, "Исправить права доступа у всех файлов, даже пропущенных"),
    flag("/TIMFIX", C, "Исправить время у всех файлов, даже пропущенных"),
    flag(
        "/PURGE",
        C,
        "Удалить в приёмнике файлы и папки, которых уже нет в источнике",
    ),
    flag(
        "/MIR",
        C,
        "Зеркало: /E плюс /PURGE — приёмник станет точной копией источника",
    ),
    flag("/MOV", C, "Перенести файлы: удалить их из источника после копирования"),
    flag(
        "/MOVE",
        C,
        "Перенести файлы и папки: удалить их из источника после копирования",
    ),
    sw(
        "/A+",
        C,
        Kind::Letters(ATTRS),
        "Добавить атрибуты скопированным файлам",
        "",
        "",
    ),
    sw(
        "/A-",
        C,
        Kind::Letters(ATTRS_O),
        "Снять атрибуты со скопированных файлов",
        "",
        "",
    ),
    flag("/CREATE", C, "Создать только дерево папок и файлы нулевой длины"),
    flag("/FAT", C, "Создавать файлы с короткими именами 8.3"),
    flag("/256", C, "Отключить поддержку путей длиннее 256 знаков"),
    sw(
        "/MON",
        C,
        Kind::Num { min: 1, max: BIG },
        "Следить за источником: повторить, когда изменений больше n",
        "",
        "1",
    ),
    sw(
        "/MOT",
        C,
        Kind::Num { min: 1, max: BIG },
        "Следить за источником: повторить через m минут, если были изменения",
        "",
        "5",
    ),
    sw(
        "/RH",
        C,
        Kind::Text,
        "Часы работы, когда можно начинать копирование",
        "ччмм-ччмм",
        "",
    ),
    flag(
        "/PF",
        C,
        "Проверять часы работы перед каждым файлом, а не перед проходом",
    ),
    sw(
        "/IPG",
        C,
        Kind::Num { min: 0, max: BIG },
        "Пауза между пакетами, мс (для медленных линий)",
        "",
        "50",
    ),
    flag("/SJ", C, "Копировать точки соединения как ссылки, а не их содержимое"),
    flag("/SL", C, "Копировать символические ссылки как ссылки, а не их цели"),
    sw(
        "/MT",
        C,
        Kind::OptNum { min: 1, max: 128 },
        "Многопоточное копирование, n потоков (1–128, по умолчанию 8)",
        "8",
        "8",
    ),
    flag("/NODCOPY", C, "Не копировать сведения о папках"),
    flag("/NOOFFLOAD", C, "Не использовать механизм Windows Copy Offload"),
    flag("/COMPRESS", C, "Сжатие при передаче по сети, если поддерживается"),
    sw(
        "/SPARSE",
        C,
        Kind::Choice(&["Y", "N"]),
        "Сохранять разреженность файлов",
        "",
        "Y",
    ),
    flag("/NOCLONE", C, "Не использовать клонирование блоков"),
    // Отбор файлов
    flag("/A", S, "Только файлы с атрибутом «Архивный»"),
    flag("/M", S, "Только файлы с атрибутом «Архивный», и снять его"),
    sw(
        "/IA",
        S,
        Kind::Letters(ATTRS_O),
        "Только файлы с любым из этих атрибутов",
        "",
        "",
    ),
    sw(
        "/XA",
        S,
        Kind::Letters(ATTRS_O),
        "Исключить файлы с любым из этих атрибутов",
        "",
        "",
    ),
    sw(
        "/XF",
        S,
        Kind::List,
        "Исключить файлы по именам, путям или маскам",
        "*.tmp thumbs.db",
        "",
    ),
    sw(
        "/XD",
        S,
        Kind::List,
        "Исключить папки по именам или путям",
        "node_modules .git",
        "",
    ),
    flag("/XC", S, "Исключить изменённые: то же время, другой размер"),
    flag("/XN", S, "Исключить файлы, которые в источнике новее, чем в приёмнике"),
    flag("/XO", S, "Исключить файлы, которые в источнике старше, чем в приёмнике"),
    flag("/XX", S, "Исключить лишние: есть в приёмнике, но нет в источнике"),
    flag("/XL", S, "Исключить одинокие: есть в источнике, но нет в приёмнике"),
    flag("/IM", S, "Включить изменённые файлы (другое время изменения записи)"),
    flag("/IS", S, "Включить одинаковые файлы (перезаписать)"),
    flag("/IT", S, "Включить файлы, отличающиеся только атрибутами"),
    sw(
        "/MAX",
        S,
        Kind::Num { min: 0, max: u64::MAX },
        "Наибольший размер файла, байт",
        "",
        "1048576",
    ),
    sw(
        "/MIN",
        S,
        Kind::Num { min: 0, max: u64::MAX },
        "Наименьший размер файла, байт",
        "",
        "1",
    ),
    sw(
        "/MAXAGE",
        S,
        Kind::Text,
        "Исключить файлы старше n дней или даты",
        "дней или ГГГГММДД",
        "",
    ),
    sw(
        "/MINAGE",
        S,
        Kind::Text,
        "Исключить файлы новее n дней или даты",
        "дней или ГГГГММДД",
        "",
    ),
    sw(
        "/MAXLAD",
        S,
        Kind::Text,
        "Исключить файлы, к которым не обращались с этой даты",
        "дней или ГГГГММДД",
        "",
    ),
    sw(
        "/MINLAD",
        S,
        Kind::Text,
        "Исключить файлы, к которым обращались после этой даты",
        "дней или ГГГГММДД",
        "",
    ),
    flag("/XJ", S, "Исключить точки соединения и символические ссылки"),
    flag("/FFT", S, "Сравнивать время с точностью 2 секунды (FAT, сетевые диски)"),
    flag("/DST", S, "Учитывать разницу в один час из-за летнего времени"),
    flag("/XJD", S, "Исключить точки соединения папок"),
    flag("/XJF", S, "Исключить точки соединения файлов"),
    // Повторы и скорость
    sw(
        "/R",
        R,
        Kind::Num { min: 0, max: BIG },
        "Число повторов при ошибке (по умолчанию миллион)",
        "",
        "2",
    ),
    sw(
        "/W",
        R,
        Kind::Num { min: 0, max: BIG },
        "Пауза между повторами, секунд (по умолчанию 30)",
        "",
        "3",
    ),
    flag("/REG", R, "Сохранить /R и /W в реестре как значения по умолчанию"),
    flag("/TBD", R, "Ждать, пока появится сетевая папка (ошибка 67)"),
    sw(
        "/LFSM",
        R,
        Kind::OptText,
        "Режим малого свободного места: пауза, когда места меньше порога",
        "10% или 500m",
        "",
    ),
    sw(
        "/IOMAXSIZE",
        R,
        Kind::Text,
        "Наибольший размер одной операции чтения или записи",
        "n, nk, nm, ng",
        "",
    ),
    sw(
        "/IORATE",
        R,
        Kind::Text,
        "Ограничить скорость ввода-вывода, в секунду",
        "n, nk, nm, ng",
        "",
    ),
    sw(
        "/THRESHOLD",
        R,
        Kind::Text,
        "Ограничивать скорость только для файлов крупнее",
        "n, nk, nm, ng",
        "",
    ),
    // Журнал
    flag(
        "/L",
        L,
        "Только показать, что будет сделано: ничего не копировать и не удалять",
    ),
    flag("/X", L, "Сообщать обо всех лишних файлах, а не только выбранных"),
    flag("/V", L, "Подробный вывод, включая пропущенные файлы"),
    flag("/TS", L, "Показывать время исходных файлов"),
    flag("/FP", L, "Показывать полные пути файлов"),
    flag("/BYTES", L, "Размеры в байтах"),
    flag("/NS", L, "Не показывать размеры файлов"),
    flag("/NC", L, "Не показывать классы файлов"),
    flag("/NFL", L, "Не показывать имена файлов"),
    flag("/NDL", L, "Не показывать имена папок"),
    flag("/NP", L, "Не показывать проценты копирования"),
    flag("/ETA", L, "Показывать ожидаемое время окончания"),
    sw(
        "/LOG",
        L,
        Kind::File,
        "Писать журнал в файл (перезаписать)",
        "C:\\Logs\\copy.log",
        "",
    ),
    sw(
        "/LOG+",
        L,
        Kind::File,
        "Писать журнал в файл (дописать в конец)",
        "C:\\Logs\\copy.log",
        "",
    ),
    sw(
        "/UNILOG",
        L,
        Kind::File,
        "Журнал в файл в Юникоде (перезаписать)",
        "C:\\Logs\\copy.log",
        "",
    ),
    sw(
        "/UNILOG+",
        L,
        Kind::File,
        "Журнал в файл в Юникоде (дописать в конец)",
        "C:\\Logs\\copy.log",
        "",
    ),
    flag("/TEE", L, "Выводить и в окно, и в файл журнала"),
    flag("/NJH", L, "Без заголовка задания"),
    flag("/NJS", L, "Без итоговой сводки"),
    flag(
        "/UNICODE",
        L,
        "Вывод в Юникоде: имена на любом языке видны в журнале Стрелы",
    ),
    // Задания
    sw(
        "/JOB",
        J,
        Kind::Text,
        "Взять параметры из файла задания",
        "имя задания",
        "",
    ),
    sw(
        "/SAVE",
        J,
        Kind::Text,
        "Сохранить параметры в файл задания",
        "имя задания",
        "",
    ),
    flag(
        "/QUIT",
        J,
        "Выйти после разбора командной строки (чтобы посмотреть параметры)",
    ),
    flag("/NOSD", J, "Источник не указан (берётся из задания)"),
    flag("/NODD", J, "Приёмник не указан (берётся из задания)"),
    sw("/IF", J, Kind::List, "Включить указанные файлы", "*.docx *.xlsx", ""),
];

pub fn switch(key: &str) -> Option<&'static Switch> {
    SWITCHES.iter().find(|s| s.key.eq_ignore_ascii_case(key))
}

/// Что означает буква в наборе ключа.
pub fn letter_title(key: &str, letter: char) -> &'static str {
    let copy = matches!(key, "/COPY" | "/DCOPY");
    match (copy, letter) {
        (true, 'D') => "Данные",
        (true, 'A') => "Атрибуты",
        (true, 'T') => "Время",
        (true, 'X') => "Пропустить альтернативные потоки данных",
        (true, 'S') => "Права доступа (ACL)",
        (true, 'O') => "Владелец",
        (true, 'U') => "Сведения аудита",
        (true, 'E') => "Расширенные атрибуты",
        (false, 'R') => "Только чтение",
        (false, 'A') => "Архивный",
        (false, 'S') => "Системный",
        (false, 'H') => "Скрытый",
        (false, 'C') => "Сжатый",
        (false, 'N') => "Не индексируется",
        (false, 'E') => "Зашифрованный",
        (false, 'T') => "Временный",
        (false, 'O') => "Автономный",
        _ => "",
    }
}

/// Выбранные ключи. Значение хранится и у выключенного ключа, чтобы не терялось.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoboOptions {
    pub on: BTreeSet<String>,
    pub values: BTreeMap<String, String>,
    /// Дополнительные параметры как есть — на случай ключей, которых нет в таблице.
    pub extra: String,
}

pub const PRESETS: &[(&str, &str)] = &[
    ("Копия", "Скопировать с вложенными папками"),
    (
        "Обновление",
        "Скопировать только новое и изменившееся, старые версии не трогать",
    ),
    (
        "Зеркало",
        "Сделать приёмник точной копией: лишнее в приёмнике удаляется",
    ),
    ("Перенос", "Скопировать и удалить из источника"),
    ("Проверка", "Только показать, что было бы сделано"),
];

impl RoboOptions {
    pub fn preset(name: &str) -> Self {
        let mut o = Self::default();
        for (k, v) in [
            ("/E", ""),
            ("/COPY", "DAT"),
            ("/DCOPY", "DAT"),
            ("/R", "2"),
            ("/W", "3"),
            ("/UNICODE", ""),
        ] {
            o.enable(k, v);
        }
        match name {
            "Обновление" => o.enable("/XO", ""),
            "Зеркало" => {
                o.set(switch("/E").unwrap(), false);
                o.enable("/MIR", "");
            }
            "Перенос" => o.enable("/MOVE", ""),
            "Проверка" => o.enable("/L", ""),
            _ => o.enable("/MT", "8"),
        }
        o
    }

    fn enable(&mut self, key: &str, value: &str) {
        self.on.insert(key.to_string());
        if !value.is_empty() {
            self.values.insert(key.to_string(), value.to_string());
        }
    }

    pub fn is_on(&self, key: &str) -> bool {
        self.on.contains(key)
    }

    pub fn set(&mut self, s: &Switch, on: bool) {
        if on {
            self.on.insert(s.key.to_string());
            if s.kind.has_value() && !self.values.contains_key(s.key) && !s.default.is_empty() {
                self.values.insert(s.key.to_string(), s.default.to_string());
            }
        } else {
            self.on.remove(s.key);
        }
    }

    pub fn value(&self, key: &str) -> &str {
        self.values.get(key).map(String::as_str).unwrap_or("")
    }

    pub fn set_value(&mut self, key: &str, v: impl Into<String>) {
        self.values.insert(key.to_string(), v.into());
    }

    pub fn count(&self, group: Group) -> usize {
        SWITCHES
            .iter()
            .filter(|s| s.group == group && self.is_on(s.key))
            .count()
    }

    /// Ключи в порядке таблицы, затем дополнительные параметры.
    pub fn args(&self) -> Vec<String> {
        let mut out = Vec::new();
        for s in SWITCHES {
            if !self.is_on(s.key) {
                continue;
            }
            let v = self.value(s.key).trim();
            match s.kind {
                Kind::Flag => out.push(s.key.to_string()),
                Kind::List => {
                    let items = split_args(v);
                    if !items.is_empty() {
                        out.push(s.key.to_string());
                        out.extend(items);
                    }
                }
                _ if v.is_empty() => {
                    if !s.kind.value_required() {
                        out.push(s.key.to_string());
                    }
                }
                _ => out.push(format!("{}:{}", s.key, v.trim_matches('"'))),
            }
        }
        out.extend(split_args(&self.extra));
        out
    }

    /// Предупреждения для показа в диалоге: (текст, опасно ли).
    pub fn warnings(&self) -> Vec<(String, bool)> {
        let mut w = Vec::new();
        let on = |k: &str| self.is_on(k);
        if on("/MIR") || on("/PURGE") {
            w.push(("В приёмнике будет удалено всё, чего нет в источнике.".to_string(), true));
        }
        if on("/MOV") || on("/MOVE") {
            w.push(("После копирования файлы будут удалены из источника.".to_string(), true));
        }
        if on("/L") {
            w.push((
                "Включён /L: файлы не копируются, только показывается список.".to_string(),
                false,
            ));
        }
        if on("/QUIT") {
            w.push((
                "Включён /QUIT: Robocopy разберёт параметры и выйдет.".to_string(),
                false,
            ));
        }
        if on("/MON") || on("/MOT") {
            w.push((
                "Слежение (/MON, /MOT) работает, пока задачу не отменят.".to_string(),
                false,
            ));
        }
        if on("/MT") && (on("/IPG") || on("/EFSRAW")) {
            w.push(("/MT нельзя сочетать с /IPG и /EFSRAW.".to_string(), true));
        }
        if on("/LFSM") && (on("/MT") || on("/EFSRAW")) {
            w.push(("/LFSM нельзя сочетать с /MT и /EFSRAW.".to_string(), true));
        }
        if on("/SECFIX")
            && !(on("/COPYALL") || on("/SEC") || self.value("/COPY").contains(['S', 'O', 'U']) && on("/COPY"))
        {
            w.push((
                "Для /SECFIX укажите, что копировать: /SEC, /COPYALL или /COPY с S, O, U.".to_string(),
                false,
            ));
        }
        for s in SWITCHES {
            if on(s.key) && s.kind.value_required() && self.value(s.key).trim().is_empty() {
                w.push((
                    format!("У ключа {} не задано значение — он не будет передан.", s.key),
                    false,
                ));
            }
        }
        w
    }

    pub fn dangerous(&self) -> bool {
        ["/MIR", "/PURGE", "/MOV", "/MOVE"].iter().any(|k| self.is_on(k))
    }
}

/// Делит строку на слова; кавычки сохраняют пробелы внутри слова.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// Что копировать.
pub enum Scope<'a> {
    /// Отмеченные файлы и папки: файлы — одним вызовом, каждая папка — своим.
    Selected(&'a [PathBuf]),
    /// Содержимое папки целиком, с масками файлов (пусто — все файлы).
    Folder { src: &'a Path, masks: &'a str },
}

/// Командная строка длиннее не пройдёт в CreateProcess (предел 32767 знаков).
const MAX_NAMES_LEN: usize = 20_000;

fn dir_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Вызовы Robocopy (без имени программы) для выбранного набора.
pub fn plan(opts: &RoboOptions, scope: &Scope, dest: &Path) -> Vec<Vec<String>> {
    let args = opts.args();
    let has = |k: &str| args.iter().any(|a| a.eq_ignore_ascii_case(k));
    let no_src = has("/NOSD");
    let no_dst = has("/NODD");
    let paths = |src: &Path, dst: &Path| {
        let mut v = Vec::new();
        if !no_src {
            v.push(dir_arg(src));
        }
        if !no_dst {
            v.push(dir_arg(dst));
        }
        v
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    match scope {
        Scope::Folder { src, masks } => {
            let mut v = paths(src, dest);
            if !no_src {
                v.extend(split_args(masks));
            }
            v.extend(args.iter().cloned());
            out.push(v);
        }
        Scope::Selected(sources) => {
            // Файлы: вложенные папки и чистка приёмника к ним не относятся,
            // иначе Robocopy захватил бы всю папку панели.
            let file_args: Vec<String> = args
                .iter()
                .filter(|a| {
                    let u = a.to_ascii_uppercase();
                    !(matches!(u.as_str(), "/S" | "/E" | "/MIR" | "/PURGE") || u.starts_with("/LEV:"))
                })
                .map(|a| {
                    if a.eq_ignore_ascii_case("/MOVE") {
                        "/MOV".to_string()
                    } else {
                        a.clone()
                    }
                })
                .collect();
            let mut by_parent: Vec<(PathBuf, Vec<String>)> = Vec::new();
            let mut dirs = Vec::new();
            for s in *sources {
                if s.is_dir() {
                    dirs.push(s);
                    continue;
                }
                let (Some(parent), Some(name)) = (s.parent(), s.file_name()) else {
                    continue;
                };
                let name = name.to_string_lossy().into_owned();
                match by_parent.iter_mut().find(|(p, _)| p == parent) {
                    Some((_, names)) => names.push(name),
                    None => by_parent.push((parent.to_path_buf(), vec![name])),
                }
            }
            for (parent, names) in by_parent {
                let mut chunk: Vec<String> = Vec::new();
                let mut len = 0;
                let mut flush = |chunk: &mut Vec<String>| {
                    if chunk.is_empty() {
                        return;
                    }
                    let mut v = paths(&parent, dest);
                    v.append(chunk);
                    v.extend(file_args.iter().cloned());
                    out.push(v);
                };
                for n in names {
                    if len + n.len() + 3 > MAX_NAMES_LEN {
                        flush(&mut chunk);
                        len = 0;
                    }
                    len += n.len() + 3;
                    chunk.push(n);
                }
                flush(&mut chunk);
            }
            for d in dirs {
                let Some(name) = d.file_name() else { continue };
                let mut v = paths(d, &dest.join(name));
                v.extend(args.iter().cloned());
                out.push(v);
            }
        }
    }
    // Второй и следующие вызовы дописывают журнал, а не затирают его.
    for v in out.iter_mut().skip(1) {
        for a in v.iter_mut() {
            let u = a.to_ascii_uppercase();
            if u.starts_with("/LOG:") {
                *a = format!("/LOG+:{}", &a[5..]);
            } else if u.starts_with("/UNILOG:") {
                *a = format!("/UNILOG+:{}", &a[8..]);
            }
        }
    }
    out
}

/// Командная строка для показа пользователю и копирования в буфер.
pub fn display(args: &[String]) -> String {
    let mut s = String::from("robocopy");
    for a in args {
        s.push(' ');
        if a.is_empty() || a.contains(char::is_whitespace) {
            s.push('"');
            s.push_str(a);
            // Обратная черта перед кавычкой иначе «съест» её.
            if a.ends_with('\\') {
                s.push('\\');
            }
            s.push('"');
        } else {
            s.push_str(a);
        }
    }
    s
}

/// Расшифровка кода возврата Robocopy; `true` — были ошибки.
pub fn describe_exit(code: u32) -> (String, bool) {
    if code == 0 {
        return ("Нечего копировать: всё уже на месте".to_string(), false);
    }
    let mut parts = Vec::new();
    if code & 1 != 0 {
        parts.push("файлы скопированы");
    }
    if code & 2 != 0 {
        parts.push("в приёмнике есть лишние файлы");
    }
    if code & 4 != 0 {
        parts.push("есть несовпадающие файлы или папки");
    }
    if code & 8 != 0 {
        parts.push("часть файлов не удалось скопировать");
    }
    if code & 16 != 0 {
        parts.push("серьёзная ошибка: ничего не скопировано");
    }
    let mut s = parts.join(", ");
    if let Some(c) = s.chars().next() {
        s = c.to_uppercase().collect::<String>() + &s[c.len_utf8()..];
    }
    (s, code >= 8)
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Начался вызов с этим номером (с нуля).
    Started(usize),
    Line(String),
    /// Процент копирования текущего файла.
    Percent(f32),
}

/// Превращает поток байтов Robocopy в строки журнала и проценты.
///
/// Кодировку определяем сами, по байтам: Robocopy с ключом /UNICODE пишет в канал вперемешку —
/// часть строк в UTF-16LE (иногда со сдвигом на байт), а часть в кодировке консоли (OEM, cp866 на
/// русской Windows). Без /UNICODE — только OEM. Признак UTF-16 — нулевой старший байт (латиница)
/// или 0x04 (кириллица): в тексте OEM таких байтов не бывает.
#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    /// Байты OEM, ещё не переведённые в текст.
    oem: Vec<u8>,
    /// Знаки UTF-16, ещё не переведённые в текст (может ждать вторая половина суррогатной пары).
    units: Vec<u16>,
    /// Сейчас идёт участок UTF-16.
    wide: bool,
    line: String,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Event>) {
        self.pending.extend_from_slice(bytes);
        let data = std::mem::take(&mut self.pending);
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            let Some(&next) = data.get(i + 1) else {
                // Последний байт может оказаться половиной знака UTF-16 — ждём следующую порцию.
                // Но конец строки в OEM отдаём сразу, иначе журнал отстаёт на одну запись.
                if !self.wide && matches!(b, b'\r' | b'\n') {
                    self.oem.push(b);
                    i += 1;
                }
                break;
            };
            if !self.wide && b != 0 && matches!(next, 0xD8..=0xDB) && data.len() < i + 4 {
                break; // ждём вторую половину суррогатной пары
            }
            if b == 0xFF && next == 0xFE {
                // Метка BOM.
                i += 2;
                continue;
            }
            let is_unit = if self.wide {
                // Внутри участка UTF-16 принимаем любой знак (№, тире, польские буквы, NFD…),
                // пока пара байтов не похожа на два знака ASCII — так Robocopy возвращается к OEM.
                // Цена: часть иероглифов CJK неотличима от ASCII и читается как OEM.
                let ascii = |x: u8| matches!(x, b'\t' | b'\n' | b'\r' | 0x20..=0x7E);
                !(b == 0 && next == 0) && !(ascii(b) && ascii(next) && next != 0)
            } else {
                // Начало участка UTF-16: латиница и кириллица (старший байт 00…05) или
                // суррогатная пара (эмодзи). В тексте OEM таких сочетаний не бывает.
                let surrogate =
                    matches!(next, 0xD8..=0xDB) && data.get(i + 3).is_some_and(|h| matches!(h, 0xDC..=0xDF));
                b != 0 && (next <= 0x05 || surrogate)
            };
            if is_unit {
                self.flush_oem(out, true);
                self.wide = true;
                self.units.push(u16::from_le_bytes([b, next]));
                i += 2;
                continue;
            }
            if self.wide {
                self.flush_units(out, true);
                self.wide = false;
            }
            if b != 0 {
                self.oem.push(b);
            }
            i += 1;
        }
        self.pending.extend_from_slice(&data[i..]);
        self.flush_units(out, false);
        self.flush_oem(out, false);
    }

    pub fn finish(&mut self, out: &mut Vec<Event>) {
        let rest = std::mem::take(&mut self.pending);
        if self.wide {
            self.flush_units(out, true);
        }
        self.oem.extend(rest.into_iter().filter(|&b| b != 0));
        self.flush_oem(out, true);
        self.flush_units(out, true);
        self.flush(out);
    }

    /// Переводит накопленные знаки UTF-16. Без `all` оставляет непарную первую половину суррогата.
    fn flush_units(&mut self, out: &mut Vec<Event>, all: bool) {
        let mut units = std::mem::take(&mut self.units);
        if !all && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
            self.units.push(units.pop().unwrap());
        }
        let text = String::from_utf16_lossy(&units);
        self.push_text(&text, out);
    }

    /// Переводит накопленные байты OEM. Без `all` — только до последнего байта ASCII, чтобы не
    /// разорвать двухбайтовый знак (кодовые страницы CJK).
    fn flush_oem(&mut self, out: &mut Vec<Event>, all: bool) {
        let cut = if all {
            self.oem.len()
        } else {
            self.oem.iter().rposition(|b| b.is_ascii()).map_or(0, |i| i + 1)
        };
        if cut == 0 {
            return;
        }
        let part: Vec<u8> = self.oem.drain(..cut).collect();
        let text = decode_oem(&part);
        self.push_text(&text, out);
    }

    fn push_text(&mut self, text: &str, out: &mut Vec<Event>) {
        for c in text.chars() {
            if c == '\r' || c == '\n' {
                self.flush(out);
            } else if c != '\u{feff}' && c != '\0' {
                self.line.push(c);
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<Event>) {
        let line = std::mem::take(&mut self.line);
        let t = line.trim();
        if t.is_empty() {
            return;
        }
        // С /MT в одной строке бывает несколько процентов: «  6%  12%».
        let pcts: Option<Vec<f32>> = t
            .split_whitespace()
            .map(|w| {
                w.strip_suffix('%')
                    .and_then(|n| n.replace(',', ".").parse::<f32>().ok())
            })
            .collect();
        if let Some(pcts) = pcts {
            for p in pcts {
                out.push(Event::Percent(p.clamp(0.0, 100.0)));
            }
            return;
        }
        out.push(Event::Line(line.trim_end().to_string()));
    }
}

#[cfg(windows)]
fn decode_oem(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    if bytes.is_empty() {
        return String::new();
    }
    let mut buf = vec![0u16; bytes.len()];
    // SAFETY: буферы живы и их длины переданы верно; результат не длиннее входа.
    let n = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[cfg(not(windows))]
fn decode_oem(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn program() -> PathBuf {
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        let p = PathBuf::from(root).join("System32").join("robocopy.exe");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("robocopy")
}

/// Запускает вызовы по очереди. Возвращает объединённый код возврата.
pub fn run(calls: &[Vec<String>], cancel: &AtomicBool, mut on_event: impl FnMut(Event)) -> io::Result<u32> {
    let mut code = 0u32;
    for (i, args) in calls.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        on_event(Event::Started(i));
        on_event(Event::Line(format!("> {}", display(args))));
        let mut cmd = Command::new(program());
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("Не удалось запустить Robocopy: {e}")))?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let mut dec = Decoder::new();
        let mut events = Vec::new();
        let mut killed = false;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(bytes) => dec.feed(&bytes, &mut events),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            for e in events.drain(..) {
                on_event(e);
            }
            if !killed && cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                killed = true;
            }
        }
        dec.finish(&mut events);
        for e in events.drain(..) {
            on_event(e);
        }
        let _ = reader.join();
        let status = child.wait()?;
        if killed {
            break;
        }
        // Нет кода — процесс убит сигналом (не Windows): считаем серьёзной ошибкой.
        code |= status.code().map_or(16, |c| c as u32);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(keys: &[(&str, &str)]) -> RoboOptions {
        let mut o = RoboOptions::default();
        for (k, v) in keys {
            let s = switch(k).unwrap_or_else(|| panic!("нет ключа {k}"));
            o.set(s, true);
            if !v.is_empty() {
                o.set_value(k, *v);
            }
        }
        o
    }

    #[test]
    fn table_has_no_duplicates_and_every_valued_key_is_buildable() {
        let mut seen = BTreeSet::new();
        for s in SWITCHES {
            assert!(seen.insert(s.key.to_ascii_uppercase()), "повтор {}", s.key);
            assert!(s.key.starts_with('/') && !s.key.contains(':'), "{}", s.key);
            assert!(!s.title.is_empty());
            let mut o = RoboOptions::default();
            o.set(s, true);
            o.set_value(s.key, "X");
            let a = o.args();
            match s.kind {
                Kind::Flag => assert_eq!(a, [s.key]),
                Kind::List => assert_eq!(a, [s.key, "X"]),
                _ => assert_eq!(a, [format!("{}:X", s.key)]),
            }
        }
        assert_eq!(SWITCHES.len(), 96);
    }

    #[test]
    fn args_follow_robocopy_syntax() {
        let o = opts(&[
            ("/E", ""),
            ("/COPY", "DATS"),
            ("/MT", "16"),
            ("/XF", "*.tmp \"my file.txt\""),
            ("/R", "2"),
            ("/LOG", "C:\\My Logs\\a.log"),
            ("/A+", "RH"),
        ]);
        assert_eq!(
            o.args(),
            [
                "/E",
                "/COPY:DATS",
                "/A+:RH",
                "/MT:16",
                "/XF",
                "*.tmp",
                "my file.txt",
                "/R:2",
                "/LOG:C:\\My Logs\\a.log"
            ]
        );
    }

    #[test]
    fn optional_value_may_be_empty_but_required_one_drops_the_key() {
        let mut o = opts(&[("/MT", ""), ("/LFSM", ""), ("/LEV", "")]);
        o.set_value("/MT", "");
        o.set_value("/LEV", " ");
        assert_eq!(o.args(), ["/MT", "/LFSM"]);
        assert!(o.warnings().iter().any(|(w, _)| w.contains("/LEV")));
    }

    #[test]
    fn value_survives_switching_off_and_default_is_filled_once() {
        let mut o = RoboOptions::default();
        let r = switch("/R").unwrap();
        o.set(r, true);
        assert_eq!(o.args(), ["/R:2"]);
        o.set_value("/R", "7");
        o.set(r, false);
        assert!(o.args().is_empty());
        o.set(r, true);
        assert_eq!(o.args(), ["/R:7"]);
    }

    #[test]
    fn extra_parameters_are_appended() {
        let mut o = opts(&[("/S", "")]);
        o.extra = "/FUTURE:1 \"two words\"".into();
        assert_eq!(o.args(), ["/S", "/FUTURE:1", "two words"]);
    }

    #[test]
    fn selected_files_go_in_one_call_and_each_folder_in_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        std::fs::write(src.join("b c.txt"), "b").unwrap();
        let dest = tmp.path().join("dst");
        let o = opts(&[
            ("/E", ""),
            ("/MIR", ""),
            ("/MOVE", ""),
            ("/LEV", "2"),
            ("/R", "1"),
            ("/LOG", "x.log"),
        ]);
        let sources = [src.join("a.txt"), src.join("sub"), src.join("b c.txt")];
        let calls = plan(&o, &Scope::Selected(&sources), &dest);
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(calls.len(), 2);
        // Для файлов нельзя ни зеркалить, ни уносить всю папку панели.
        assert_eq!(
            calls[0],
            [
                s(&src),
                s(&dest),
                "a.txt".into(),
                "b c.txt".into(),
                "/MOV".into(),
                "/R:1".into(),
                "/LOG:x.log".into()
            ]
        );
        assert_eq!(
            calls[1],
            [
                s(&src.join("sub")),
                s(&dest.join("sub")),
                "/E".into(),
                "/LEV:2".into(),
                "/MIR".into(),
                "/MOVE".into(),
                "/R:1".into(),
                "/LOG+:x.log".into()
            ]
        );
    }

    #[test]
    fn whole_folder_takes_masks() {
        let o = opts(&[("/S", "")]);
        let calls = plan(
            &o,
            &Scope::Folder {
                src: Path::new("C:\\Data"),
                masks: "*.jpg *.png",
            },
            Path::new("D:\\Backup"),
        );
        assert_eq!(calls, [["C:\\Data", "D:\\Backup", "*.jpg", "*.png", "/S"]]);
    }

    #[test]
    fn many_files_are_split_to_fit_the_command_line() {
        let tmp = tempfile::tempdir().unwrap();
        let sources: Vec<PathBuf> = (0..3000)
            .map(|i| tmp.path().join(format!("file-with-a-long-name-{i:05}.dat")))
            .collect();
        let calls = plan(&RoboOptions::default(), &Scope::Selected(&sources), Path::new("D:\\x"));
        assert!(calls.len() > 1);
        assert!(calls.iter().all(|c| display(c).len() < 32_000));
        assert_eq!(calls.iter().map(|c| c.len() - 2).sum::<usize>(), 3000);
    }

    #[test]
    fn display_quotes_spaces_and_trailing_backslash() {
        let args = ["C:\\My Docs\\".to_string(), "D:\\x".to_string(), "/E".to_string()];
        assert_eq!(display(&args), "robocopy \"C:\\My Docs\\\\\" D:\\x /E");
    }

    #[test]
    fn exit_codes() {
        assert_eq!(describe_exit(1), ("Файлы скопированы".to_string(), false));
        assert!(!describe_exit(3).1);
        assert!(describe_exit(8).1);
        assert!(describe_exit(16).0.contains("ерьёзная"));
    }

    #[test]
    fn decoder_separates_progress_from_log_lines() {
        let mut d = Decoder::new();
        let mut ev = Vec::new();
        d.feed(b"  New File  \t 10\ta.txt\r  0%\r 50", &mut ev);
        d.feed(b".5%\r100%  \r\n\r\n   Total", &mut ev);
        d.finish(&mut ev);
        assert_eq!(
            ev,
            [
                Event::Line("  New File  \t 10\ta.txt".into()),
                Event::Percent(0.0),
                Event::Percent(50.5),
                Event::Percent(100.0),
                Event::Line("   Total".into()),
            ]
        );
    }

    #[test]
    fn decoder_reads_mixed_oem_and_utf16_like_robocopy_unicode() {
        // Так Robocopy /UNICODE /MT пишет в канал на русской Windows: шапка и строки файлов в OEM,
        // а параметры — в UTF-16LE, причём с нечётного байта. Раньше весь поток читался как
        // UTF-16, и журнал превращался в иероглифы.
        fn w(t: &str) -> Vec<u8> {
            t.encode_utf16().flat_map(u16::to_le_bytes).collect()
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\r\n------\r\n   ROBOCOPY     ::     Robust File Copy for Windows\r\n\r\n");
        bytes.extend_from_slice(b"  Source : C:\\tmp\\\r\n   Files : ");
        bytes.extend(w("*.*\r\n"));
        bytes.extend_from_slice(b" Options : ");
        bytes.extend(w("*.* /UNICODE /S /E /MT:8 /R:2 \r\n"));
        bytes.extend_from_slice(b"------\r\n\t  New File  \t   89.1 m\tC:\\tmp\\a.dll\r  0%  \r100%  \r\n");
        bytes.extend(w("\tNew File\t\t 5\tC:\\tmp\\отчёт 😀.txt\r\n"));
        bytes.extend_from_slice(b"   Files :         4         4\r\n");
        for chunk in [1, 2, 3, 5, 7, 4096] {
            let mut d = Decoder::new();
            let mut ev = Vec::new();
            for part in bytes.chunks(chunk) {
                d.feed(part, &mut ev);
            }
            d.finish(&mut ev);
            let lines: Vec<String> = ev
                .iter()
                .filter_map(|e| match e {
                    Event::Line(l) => Some(l.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                lines,
                [
                    "------",
                    "   ROBOCOPY     ::     Robust File Copy for Windows",
                    "  Source : C:\\tmp\\",
                    "   Files : *.*",
                    " Options : *.* /UNICODE /S /E /MT:8 /R:2",
                    "------",
                    "\t  New File  \t   89.1 m\tC:\\tmp\\a.dll",
                    "\tNew File\t\t 5\tC:\\tmp\\отчёт 😀.txt",
                    "   Files :         4         4",
                ],
                "порции по {chunk}"
            );
            assert!(ev.contains(&Event::Percent(100.0)));
        }
    }

    #[test]
    fn decoder_reads_real_robocopy_unicode_mt_output() {
        // Настоящий вывод `robocopy ... /MT:8 /UNICODE` с Windows (CI), из-за которого журнал шёл
        // иероглифами: начинается с "\r" в UTF-16, дальше OEM, параметры — снова UTF-16.
        let bytes = include_bytes!("../testdata/robocopy-unicode-mt.bin");
        for chunk in [1, 3, 4096] {
            let mut d = Decoder::new();
            let mut ev = Vec::new();
            for part in bytes.chunks(chunk) {
                d.feed(part, &mut ev);
            }
            d.finish(&mut ev);
            let all: Vec<String> = ev
                .iter()
                .filter_map(|e| match e {
                    Event::Line(l) => Some(l.clone()),
                    _ => None,
                })
                .collect();
            let all = all.join("\n");
            for want in [
                "ROBOCOPY",
                "Robust File Copy for Windows",
                "/UNICODE /S /E /DCOPY:DAT",
                "New File",
                "Total",
            ] {
                assert!(all.contains(want), "нет «{want}»:\n{all}");
            }
            assert!(
                !all.chars().any(|c| ('\u{2C00}'..='\u{D7FF}').contains(&c)),
                "иероглифы:\n{all}"
            );
        }
    }

    fn lines_of(bytes: &[u8], chunk: usize) -> (Vec<String>, Vec<f32>) {
        let mut d = Decoder::new();
        let mut ev = Vec::new();
        for part in bytes.chunks(chunk) {
            d.feed(part, &mut ev);
        }
        d.finish(&mut ev);
        let mut lines = Vec::new();
        let mut pcts = Vec::new();
        for e in ev {
            match e {
                Event::Line(l) => lines.push(l),
                Event::Percent(p) => pcts.push(p),
                Event::Started(_) => {}
            }
        }
        (lines, pcts)
    }

    #[test]
    fn decoder_keeps_any_char_inside_utf16_run() {
        // Ревью: №, тире, польские буквы, NFD и эмодзи в начале участка UTF-16 портились.
        let mut bytes = b"  Dest : ".to_vec();
        let name = "😀 №5 — zażółć й\u{306}.txt";
        bytes.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        bytes.extend(b"\r\n".iter().flat_map(|&b| [b, 0]));
        bytes.extend_from_slice(b"------\r\n");
        for chunk in [1, 2, 3, 4, 5, 4096] {
            let (lines, _) = lines_of(&bytes, chunk);
            assert_eq!(
                lines,
                [format!("  Dest : {name}"), "------".into()],
                "порции по {chunk}"
            );
        }
    }

    #[test]
    fn decoder_reads_several_percents_and_does_not_lag() {
        // С /MT в одной строке несколько процентов; строка отдаётся сразу, без ожидания.
        let (lines, pcts) = lines_of(b"\tNew File\t 5\ta.zip\r  0%  \r  6%  12%  \r 95%  \r100%  \n", 4096);
        assert_eq!(lines, ["\tNew File\t 5\ta.zip"]);
        assert_eq!(pcts, [0.0, 6.0, 12.0, 95.0, 100.0]);
        let mut d = Decoder::new();
        let mut ev = Vec::new();
        d.feed(b"\tNew File\t 5\ta.zip\r", &mut ev);
        assert_eq!(ev, [Event::Line("\tNew File\t 5\ta.zip".into())]);
        ev.clear();
        d.feed(b" 50%  \r", &mut ev);
        assert_eq!(ev, [Event::Percent(50.0)]);
    }

    #[test]
    fn decoder_reads_utf16_split_at_any_byte() {
        let text = "Новый файл\t😀 отчёт.txt\r 42%\r\n";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for chunk in [1, 2, 3, 5, 7] {
            let mut d = Decoder::new();
            let mut ev = Vec::new();
            for part in bytes.chunks(chunk) {
                d.feed(part, &mut ev);
            }
            d.finish(&mut ev);
            assert_eq!(
                ev,
                [Event::Line("Новый файл\t😀 отчёт.txt".into()), Event::Percent(42.0)],
                "порции по {chunk}"
            );
        }
    }

    #[test]
    fn presets_are_sane() {
        for (name, _) in PRESETS {
            let o = RoboOptions::preset(name);
            assert!(o.is_on("/UNICODE"), "{name}");
            assert!(o.args().iter().any(|a| a == "/R:2"), "{name}");
        }
        assert!(RoboOptions::preset("Зеркало").dangerous());
        assert!(!RoboOptions::preset("Зеркало").is_on("/E"));
        assert!(!RoboOptions::preset("Копия").dangerous());
    }

    /// Настоящий Robocopy: проверяем, что ключи, пути с пробелами и вывод понимаются верно.
    #[cfg(windows)]
    #[test]
    fn real_robocopy_copies_and_reports() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("исходная папка");
        std::fs::create_dir_all(src.join("sub dir")).unwrap();
        std::fs::write(src.join("отчёт за год.txt"), vec![b'x'; 300_000]).unwrap();
        std::fs::write(src.join("skip.tmp"), "t").unwrap();
        std::fs::write(src.join("sub dir").join("in.txt"), "in").unwrap();
        let dest = tmp.path().join("dest");
        let log = tmp.path().join("my log.txt");

        let mut o = RoboOptions::preset("Копия");
        o.set(switch("/XF").unwrap(), true);
        o.set_value("/XF", "*.tmp");
        o.set(switch("/LOG").unwrap(), true);
        o.set_value("/LOG", log.to_string_lossy());
        o.set(switch("/TEE").unwrap(), true);
        let sources = [src.join("отчёт за год.txt"), src.join("sub dir"), src.join("skip.tmp")];
        let calls = plan(&o, &Scope::Selected(&sources), &dest);
        let mut lines = Vec::new();
        let cancel = AtomicBool::new(false);
        let code = run(&calls, &cancel, |e| {
            if let Event::Line(l) = e {
                lines.push(l)
            }
        })
        .unwrap();
        let all = lines.join("\n");
        assert!(code < 8, "код {code}\n{all}");
        assert_eq!(code & 1, 1, "{all}");
        assert_eq!(std::fs::read(dest.join("отчёт за год.txt")).unwrap().len(), 300_000);
        assert_eq!(
            std::fs::read_to_string(dest.join("sub dir").join("in.txt")).unwrap(),
            "in"
        );
        assert!(!dest.join("skip.tmp").exists());
        assert!(
            all.contains("отчёт за год.txt"),
            "имя в Юникоде должно читаться:\n{all}"
        );
        assert!(log.is_file());

        // Как у пользователя: /UNICODE /MT без журнала в файл — вывод приходит вперемешку
        // OEM и UTF-16, журнал не должен превращаться в иероглифы.
        let dest3 = tmp.path().join("dest3");
        let mut o3 = RoboOptions::default();
        for k in ["/E", "/UNICODE"] {
            o3.set(switch(k).unwrap(), true);
        }
        for (k, v) in [
            ("/COPY", "DAT"),
            ("/DCOPY", "DAT"),
            ("/MT", "8"),
            ("/R", "2"),
            ("/W", "3"),
        ] {
            o3.set(switch(k).unwrap(), true);
            o3.set_value(k, v);
        }
        let calls = plan(&o3, &Scope::Folder { src: &src, masks: "" }, &dest3);
        let mut lines3 = Vec::new();
        run(&calls, &cancel, |e| {
            if let Event::Line(l) = e {
                lines3.push(l)
            }
        })
        .unwrap();
        let all3 = lines3.join("\n");
        assert!(all3.contains("ROBOCOPY"), "{all3}");
        assert!(all3.contains("/MT:8"), "{all3}");
        assert!(
            !all3.chars().any(|c| ('\u{2C00}'..='\u{D7FF}').contains(&c)),
            "иероглифы в журнале:\n{all3}"
        );

        // Без /UNICODE вывод в кодировке консоли тоже разбирается.
        let dest2 = tmp.path().join("dest2");
        let mut o2 = RoboOptions::default();
        o2.set(switch("/E").unwrap(), true);
        let calls = plan(
            &o2,
            &Scope::Folder {
                src: &src.join("sub dir"),
                masks: "",
            },
            &dest2,
        );
        let mut lines = Vec::new();
        let code = run(&calls, &cancel, |e| {
            if let Event::Line(l) = e {
                lines.push(l)
            }
        })
        .unwrap();
        assert_eq!(code, 1);
        assert!(lines.iter().any(|l| l.contains("in.txt")), "{lines:?}");
    }
}
