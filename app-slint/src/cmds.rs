//! Команды: общий список для палитры, справки и контекстного меню.

pub struct CmdInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub keys: &'static str,
    pub aliases: &'static str,
}

macro_rules! c {
    ($id:expr, $t:expr, $i:expr, $k:expr, $a:expr) => {
        CmdInfo { id: $id, title: $t, icon: $i, keys: $k, aliases: $a }
    };
}

pub const COMMANDS: &[CmdInfo] = &[
    c!("copy", "Копировать в другую панель", "\u{E1CA}", "F5", "copy cp дублировать"),
    c!("move", "Переместить в другую панель", "\u{E0A0}", "F6", "move mv перенести"),
    c!("rename", "Переименовать", "\u{E3B4}", "F2", "rename ren имя"),
    c!("mkdir", "Новая папка", "\u{E258}", "F7", "mkdir new folder создать каталог"),
    c!("trash", "Удалить в корзину", "\u{E4A6}", "F8 / Del", "delete trash recycle rm"),
    c!("delete", "Удалить навсегда", "\u{E4E0}", "Shift+Del", "delete permanent rm стереть"),
    c!("open", "Открыть", "\u{E5DC}", "Enter", "open run запустить"),
    c!("up", "Папка выше", "\u{E08E}", "Backspace", "up parent родитель вверх"),
    c!("back", "Назад", "\u{E058}", "Alt+←", "back history история"),
    c!("forward", "Вперёд", "\u{E06C}", "Alt+→", "forward history история"),
    c!("home", "Домашняя папка", "\u{E2C2}", "Ctrl+Home", "home профиль пользователь"),
    c!("refresh", "Обновить", "\u{E094}", "Ctrl+R", "refresh reload перечитать"),
    c!("hidden", "Показать/скрыть скрытые файлы", "\u{E220}", "Ctrl+H", "hidden system скрытые"),
    c!("switch", "Другая панель", "\u{E870}", "Tab", "switch panel переключить"),
    c!("swap", "Поменять панели местами", "\u{E83C}", "Ctrl+U", "swap обмен"),
    c!("same", "Та же папка в другой панели", "\u{E1CC}", "Ctrl+E", "same path sync синхронизировать"),
    c!("filter", "Фильтр по имени", "\u{E266}", "Ctrl+F", "filter find search поиск"),
    c!("path", "Ввести путь", "\u{E48A}", "Ctrl+L", "path address адрес goto перейти"),
    c!("select-all", "Выделить всё", "\u{E186}", "Ctrl+A", "select all"),
    c!("invert", "Инвертировать выделение", "\u{E744}", "Ctrl+I", "invert"),
    c!("deselect", "Снять выделение", "\u{E69E}", "Ctrl+D", "deselect clear"),
    c!("sort-name", "Сортировать по имени", "\u{E444}", "Ctrl+F3", "sort name"),
    c!("sort-ext", "Сортировать по типу", "\u{E444}", "Ctrl+F4", "sort ext type расширение"),
    c!("sort-time", "Сортировать по дате", "\u{E444}", "Ctrl+F5", "sort date time время"),
    c!("sort-size", "Сортировать по размеру", "\u{E444}", "Ctrl+F6", "sort size"),
    c!("copy-path", "Копировать путь", "\u{E198}", "Ctrl+Shift+C", "copy path clipboard буфер"),
    c!("explorer", "Открыть в Проводнике", "\u{E256}", "Ctrl+Shift+E", "explorer проводник"),
    c!("terminal", "Терминал здесь", "\u{EAE8}", "Ctrl+`", "terminal cmd powershell консоль shell"),
    c!("shortcuts", "Горячие клавиши", "\u{E2D8}", "F1", "help keys справка помощь"),
    c!("palette", "Палитра команд", "\u{E1C4}", "Ctrl+P", "palette commands команды"),
];

pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    use fuzzy_matcher::skim::SkimMatcherV2;
    use fuzzy_matcher::FuzzyMatcher;
    thread_local! {
        static M: SkimMatcherV2 = SkimMatcherV2::default().ignore_case();
    }
    if query.trim().is_empty() {
        return Some(0);
    }
    M.with(|m| m.fuzzy_match(text, query.trim()))
}

/// Ctrl+буква на русской раскладке приходит кириллицей — приводим к латинице.
pub fn latin(c: &str) -> String {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    let lower = c.to_lowercase();
    let mut ch = lower.chars();
    if let (Some(x), None) = (ch.next(), ch.next()) {
        if let Some(pos) = RU.chars().position(|r| r == x) {
            return EN.chars().nth(pos).unwrap().to_string();
        }
    }
    lower
}

/// Иконка (кодовая точка Phosphor) и цвет по расширению.
pub fn file_icon(ext: &str) -> (&'static str, slint::Color) {
    let rgb = slint::Color::from_rgb_u8;
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tif" | "tiff" | "heic" | "avif"
        | "raw" | "psd" => ("\u{EA24}", rgb(0x5B, 0xC0, 0xEB)),
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" => ("\u{EA22}", rgb(0xC7, 0x7D, 0xFF)),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "wma" | "opus" => ("\u{EA20}", rgb(0xFF, 0x7A, 0xB6)),
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "cab" | "iso" => {
            ("\u{E958}", rgb(0xF4, 0xA2, 0x61))
        }
        "rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "c" | "cpp" | "h" | "hpp" | "cs" | "go" | "java" | "kt"
        | "swift" | "rb" | "php" | "lua" | "sh" | "ps1" | "bat" | "cmd" | "html" | "css" | "scss" | "vue"
        | "sql" | "slint" => ("\u{E914}", rgb(0x7B, 0xD8, 0x8F)),
        "json" | "toml" | "yaml" | "yml" | "xml" | "ini" | "cfg" | "conf" | "lock" | "env" => {
            ("\u{E914}", rgb(0xA0, 0xC4, 0x7E))
        }
        "pdf" => ("\u{E702}", rgb(0xFF, 0x6B, 0x6B)),
        "doc" | "docx" | "odt" | "rtf" => ("\u{EB1E}", rgb(0x4C, 0x8D, 0xFF)),
        "xls" | "xlsx" | "ods" | "csv" => ("\u{EB22}", rgb(0x3D, 0xBE, 0x7A)),
        "ppt" | "pptx" | "odp" => ("\u{EB20}", rgb(0xFF, 0x8C, 0x5A)),
        "txt" | "md" | "log" | "nfo" => ("\u{E23A}", rgb(0xB8, 0xBC, 0xC6)),
        "exe" | "msi" | "dll" | "sys" | "appx" | "msix" => ("\u{E5DA}", rgb(0x9A, 0xA5, 0xB1)),
        "lnk" | "url" => ("\u{E5DE}", rgb(0x9A, 0xA5, 0xB1)),
        _ => ("\u{E230}", rgb(0x8E, 0x92, 0x9C)),
    }
}
