//! Команды: одна таблица для горячих клавиш, палитры и нижней панели.

use egui::{Key, Modifiers};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cmd {
    Open,
    Up,
    Back,
    Forward,
    Home,
    Copy,
    Move,
    Rename,
    MkDir,
    Trash,
    Delete,
    Refresh,
    ToggleHidden,
    SwitchPanel,
    SwapPanels,
    SamePath,
    Filter,
    EditPath,
    SelectAll,
    InvertSelection,
    ClearSelection,
    SortName,
    SortExt,
    SortSize,
    SortTime,
    CopyPath,
    Explorer,
    Terminal,
    ExternalTerminal,
    Palette,
    Shortcuts,
    Favorite,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    MarkMeasure,
    MeasureAll,
    QuickView,
    Search,
    NewFile,
    Edit,
    NewTab,
    CloseTab,
    NextTab,
    Theme,
    Robocopy,
    Undo,
    MassRename,
    OpsSettings,
    Appearance,
    Customization,
    Journal,
    Connections,
    Disconnect,
    Tools,
    SyncDirs,
    Backup,
    Workspaces,
    Duplicates,
    DiskUsage,
    Pack,
    Unpack,
}

pub struct CmdInfo {
    pub cmd: Cmd,
    pub title: &'static str,
    pub icon: &'static str,
    /// Как показать сочетание пользователю.
    pub keys: &'static str,
    /// Доп. слова для поиска в палитре.
    pub aliases: &'static str,
}

macro_rules! cmd {
    ($c:ident, $t:expr, $i:ident, $k:expr, $a:expr) => {
        CmdInfo {
            cmd: Cmd::$c,
            title: $t,
            icon: egui_phosphor::regular::$i,
            keys: $k,
            aliases: $a,
        }
    };
}

pub const COMMANDS: &[CmdInfo] = &[
    cmd!(Copy, "Копировать в другую панель", COPY, "F5", "copy cp дублировать"),
    cmd!(
        Move,
        "Переместить в другую панель",
        ARROWS_LEFT_RIGHT,
        "F6",
        "move mv перенести"
    ),
    cmd!(
        Robocopy,
        "Копировать через Robocopy (все ключи)",
        ROCKET_LAUNCH,
        "Shift+F5",
        "robocopy mirror sync зеркало синхронизация резервная копия backup"
    ),
    cmd!(
        Pack,
        "Упаковать в архив",
        FILE_ZIP,
        "Alt+F5",
        "pack zip 7z rar tar gz zst архив архивировать упаковать сжать compress archive"
    ),
    cmd!(
        Unpack,
        "Распаковать архив в другую панель",
        PACKAGE,
        "Alt+F9",
        "unpack unzip extract распаковать разархивировать архив zip 7z rar tar gz zst"
    ),
    cmd!(Rename, "Переименовать", PENCIL_SIMPLE, "F2", "rename ren имя"),
    cmd!(
        MassRename,
        "Массовое переименование",
        TEXT_AA,
        "Ctrl+M",
        "multi rename batch маска счётчик exif регулярка переименовать много"
    ),
    cmd!(
        Undo,
        "Отменить последнее действие",
        ARROW_COUNTER_CLOCKWISE,
        "Ctrl+Z",
        "undo отмена вернуть назад"
    ),
    cmd!(
        OpsSettings,
        "Настройки операций",
        GEAR_SIX,
        "Ctrl+,",
        "settings options настройки скорость потоки очередь hdd ssd xxhash приоритет затирание"
    ),
    cmd!(
        Appearance,
        "Внешний вид: масштаб, шрифт, плотность",
        TEXT_AA,
        "Ctrl+Shift+,",
        "appearance zoom font scale size масштаб шрифт размер плотность dpi крупнее мельче"
    ),
    cmd!(
        Customization,
        "Клавиши, столбцы и цвета",
        SLIDERS_HORIZONTAL,
        "",
        "hotkeys shortcuts keys columns colors customization settings клавиши сочетания столбцы цвета настройка"
    ),
    cmd!(Duplicates, "Найти дубликаты файлов", COPY, "", "duplicates одинаковые файлы поиск копий"),
    cmd!(Backup, "Резервное копирование по расписанию", COPY, "", "ежедневная копия бэкап backup schedule"),
    cmd!(Workspaces, "Рабочие пространства", FOLDERS, "", "наборы вкладок рабочие области workspaces tabs"),
    cmd!(
        SyncDirs,
        "Синхронизировать папки левой и правой панели",
        FOLDERS,
        "Ctrl+F10",
        "sync synchronize compare diff сравнить синхронизация каталоги папки зеркало различия новее"
    ),
    cmd!(
        DiskUsage,
        "Анализ места: что занимает диск",
        CHART_PIE_SLICE,
        "Alt+F10",
        "disk usage space size treemap wiztree windirstat treesize место диск размер анализ крупные большие файлы освободить"
    ),
    cmd!(
        Tools,
        "Инструменты: ссылки, суммы, упрямое удаление, диски, Robocopy",
        WRENCH,
        "F10",
        "tools инструменты утилиты ссылки mklink hash сумма удаление принудительно unlocker теневая vss chkdsk defrag attrib icacls takeown junction ads поток robocopy"
    ),
    cmd!(
        Connections,
        "Подключения: FTP, FTPS, SFTP",
        CLOUD,
        "Ctrl+N",
        "ftp ftps sftp ssh server сервер подключение удалённый облако connect remote сайт хостинг"
    ),
    cmd!(
        Disconnect,
        "Отключиться от сервера",
        PLUGS,
        "",
        "disconnect отключить закрыть сервер ftp sftp"
    ),
    cmd!(
        Journal,
        "Журнал операций",
        CLOCK_COUNTER_CLOCKWISE,
        "Ctrl+J",
        "log journal history журнал история итоги ошибки"
    ),
    cmd!(
        MkDir,
        "Новая папка",
        FOLDER_PLUS,
        "F7",
        "mkdir new folder создать каталог"
    ),
    cmd!(Trash, "Удалить в корзину", TRASH, "F8 / Del", "delete trash recycle rm"),
    cmd!(
        Delete,
        "Удалить навсегда",
        WARNING,
        "Shift+Del",
        "delete permanent rm -rf стереть"
    ),
    cmd!(Open, "Открыть", ARROW_SQUARE_IN, "Enter", "open run запустить"),
    cmd!(Up, "Папка выше", ARROW_UP, "Backspace", "up parent родитель вверх"),
    cmd!(Back, "Назад", ARROW_LEFT, "Alt+←", "back history история"),
    cmd!(Forward, "Вперёд", ARROW_RIGHT, "Alt+→", "forward history история"),
    cmd!(Home, "Домашняя папка", HOUSE, "Ctrl+Home", "home профиль пользователь"),
    cmd!(
        Refresh,
        "Обновить",
        ARROWS_CLOCKWISE,
        "Ctrl+R",
        "refresh reload перечитать"
    ),
    cmd!(
        ToggleHidden,
        "Показать/скрыть скрытые файлы",
        EYE,
        "Ctrl+H",
        "hidden system скрытые"
    ),
    cmd!(
        SwitchPanel,
        "Другая панель",
        SQUARE_SPLIT_HORIZONTAL,
        "Tab",
        "switch panel переключить"
    ),
    cmd!(SwapPanels, "Поменять панели местами", SWAP, "Ctrl+U", "swap обмен"),
    cmd!(
        SamePath,
        "Та же папка в другой панели",
        COPY_SIMPLE,
        "Ctrl+E",
        "same path sync синхронизировать"
    ),
    cmd!(Filter, "Фильтр по имени", FUNNEL, "Ctrl+F", "filter find search поиск"),
    cmd!(
        EditPath,
        "Ввести путь",
        TEXT_T,
        "Ctrl+L",
        "path address адрес goto перейти"
    ),
    cmd!(SelectAll, "Выделить всё", CHECK_SQUARE, "Ctrl+A", "select all"),
    cmd!(
        InvertSelection,
        "Инвертировать выделение",
        SELECTION_INVERSE,
        "Ctrl+I",
        "invert"
    ),
    cmd!(
        ClearSelection,
        "Снять выделение",
        SELECTION_SLASH,
        "Ctrl+D",
        "deselect clear"
    ),
    cmd!(SortName, "Сортировать по имени", SORT_ASCENDING, "Ctrl+F3", "sort name"),
    cmd!(
        SortExt,
        "Сортировать по типу",
        SORT_ASCENDING,
        "Ctrl+F4",
        "sort ext type расширение"
    ),
    cmd!(
        SortTime,
        "Сортировать по дате",
        SORT_ASCENDING,
        "Ctrl+F5",
        "sort date time время"
    ),
    cmd!(
        SortSize,
        "Сортировать по размеру",
        SORT_ASCENDING,
        "Ctrl+F6",
        "sort size"
    ),
    cmd!(
        CopyPath,
        "Копировать путь",
        CLIPBOARD_TEXT,
        "Ctrl+Shift+C",
        "copy path clipboard буфер"
    ),
    cmd!(
        Explorer,
        "Открыть в Проводнике",
        FOLDER_OPEN,
        "Ctrl+Shift+E",
        "explorer проводник"
    ),
    cmd!(
        Terminal,
        "Терминал PowerShell внизу панели",
        TERMINAL_WINDOW,
        "Ctrl+`",
        "terminal cmd powershell pwsh консоль shell терминал встроенный"
    ),
    cmd!(
        ExternalTerminal,
        "Терминал в отдельном окне",
        TERMINAL,
        "Ctrl+Shift+`",
        "terminal cmd powershell wt windows terminal консоль окно"
    ),
    cmd!(
        Favorite,
        "Добавить/убрать папку из избранного",
        STAR,
        "Ctrl+B",
        "favorite bookmark закладка избранное"
    ),
    cmd!(
        ZoomIn,
        "Увеличить масштаб",
        MAGNIFYING_GLASS_PLUS,
        "Ctrl+= / Ctrl+колесо",
        "zoom in масштаб крупнее шрифт"
    ),
    cmd!(
        ZoomOut,
        "Уменьшить масштаб",
        MAGNIFYING_GLASS_MINUS,
        "Ctrl+−",
        "zoom out масштаб мельче шрифт"
    ),
    cmd!(
        ZoomReset,
        "Масштаб 100%",
        MAGNIFYING_GLASS,
        "Ctrl+0",
        "zoom reset масштаб сброс шрифт"
    ),
    cmd!(
        MarkMeasure,
        "Отметить; у папки — посчитать размер",
        CHECK,
        "Space",
        "mark size space пробел размер папки"
    ),
    cmd!(
        MeasureAll,
        "Посчитать размеры всех папок",
        CHART_BAR,
        "Alt+Shift+Enter",
        "size folders du размер папок занято место"
    ),
    cmd!(
        QuickView,
        "Быстрый просмотр файла",
        SIDEBAR_SIMPLE,
        "Ctrl+Q / F3",
        "quick view preview просмотр картинка текст"
    ),
    cmd!(
        Search,
        "Поиск файлов во вложенных папках",
        BINOCULARS,
        "Alt+F7",
        "search find поиск найти файл"
    ),
    cmd!(
        NewFile,
        "Новый файл",
        FILE_PLUS,
        "Shift+F4",
        "new file touch создать файл"
    ),
    cmd!(
        Edit,
        "Редактировать файл",
        PENCIL_LINE,
        "F4",
        "edit notepad блокнот правка текст редактор notepad++ изменить"
    ),
    cmd!(NewTab, "Новая вкладка", PLUS, "Ctrl+T", "tab new вкладка"),
    cmd!(CloseTab, "Закрыть вкладку", X, "Ctrl+W", "tab close вкладка"),
    cmd!(NextTab, "Следующая вкладка", TABS, "Ctrl+Tab", "tab next вкладка"),
    cmd!(
        Theme,
        "Тема: тёмная → светлая → как в Windows",
        CIRCLE_HALF,
        "F9",
        "theme dark light тема оформление светлая тёмная"
    ),
    cmd!(Shortcuts, "Горячие клавиши", KEYBOARD, "F1", "help keys справка помощь"),
    cmd!(Palette, "Палитра команд", COMMAND, "Ctrl+P", "palette commands команды"),
];

pub fn info(cmd: Cmd) -> &'static CmdInfo {
    COMMANDS.iter().find(|c| c.cmd == cmd).expect("command info")
}

/// Сочетания клавиш. Более специфичные (с Shift) — раньше.
pub const BINDINGS: &[(Modifiers, Key, Cmd)] = &[
    (Modifiers::ALT.plus(Modifiers::SHIFT), Key::Enter, Cmd::MeasureAll),
    (Modifiers::ALT, Key::F7, Cmd::Search),
    (Modifiers::ALT, Key::F5, Cmd::Pack),
    (Modifiers::ALT, Key::F9, Cmd::Unpack),
    (Modifiers::SHIFT, Key::F4, Cmd::NewFile),
    (Modifiers::SHIFT, Key::F5, Cmd::Robocopy),
    (Modifiers::NONE, Key::F3, Cmd::QuickView),
    (Modifiers::NONE, Key::F4, Cmd::Edit),
    (Modifiers::COMMAND, Key::Q, Cmd::QuickView),
    (Modifiers::COMMAND, Key::T, Cmd::NewTab),
    (Modifiers::COMMAND, Key::W, Cmd::CloseTab),
    (Modifiers::COMMAND, Key::Tab, Cmd::NextTab),
    (Modifiers::NONE, Key::F9, Cmd::Theme),
    (Modifiers::COMMAND, Key::F10, Cmd::SyncDirs),
    (Modifiers::ALT, Key::F10, Cmd::DiskUsage),
    (Modifiers::NONE, Key::F10, Cmd::Tools),
    (Modifiers::SHIFT, Key::Delete, Cmd::Delete),
    (Modifiers::NONE, Key::Delete, Cmd::Trash),
    (Modifiers::NONE, Key::F8, Cmd::Trash),
    (Modifiers::NONE, Key::F2, Cmd::Rename),
    (Modifiers::COMMAND, Key::M, Cmd::MassRename),
    (Modifiers::COMMAND, Key::Z, Cmd::Undo),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Comma, Cmd::Appearance),
    (Modifiers::COMMAND, Key::Comma, Cmd::OpsSettings),
    (Modifiers::COMMAND, Key::J, Cmd::Journal),
    (Modifiers::COMMAND, Key::N, Cmd::Connections),
    (Modifiers::COMMAND, Key::F3, Cmd::SortName),
    (Modifiers::COMMAND, Key::F4, Cmd::SortExt),
    (Modifiers::COMMAND, Key::F5, Cmd::SortTime),
    (Modifiers::COMMAND, Key::F6, Cmd::SortSize),
    (Modifiers::NONE, Key::F5, Cmd::Copy),
    (Modifiers::NONE, Key::F6, Cmd::Move),
    (Modifiers::NONE, Key::F7, Cmd::MkDir),
    (Modifiers::NONE, Key::F1, Cmd::Shortcuts),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::P, Cmd::Palette),
    (Modifiers::COMMAND, Key::P, Cmd::Palette),
    (Modifiers::COMMAND, Key::R, Cmd::Refresh),
    (Modifiers::COMMAND, Key::H, Cmd::ToggleHidden),
    (Modifiers::COMMAND, Key::U, Cmd::SwapPanels),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::E, Cmd::Explorer),
    (Modifiers::COMMAND, Key::E, Cmd::SamePath),
    (Modifiers::COMMAND, Key::F, Cmd::Filter),
    (Modifiers::COMMAND, Key::L, Cmd::EditPath),
    (Modifiers::COMMAND, Key::A, Cmd::SelectAll),
    (Modifiers::COMMAND, Key::I, Cmd::InvertSelection),
    (Modifiers::COMMAND, Key::D, Cmd::ClearSelection),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::C, Cmd::CopyPath),
    (
        Modifiers::COMMAND.plus(Modifiers::SHIFT),
        Key::Backtick,
        Cmd::ExternalTerminal,
    ),
    (Modifiers::COMMAND, Key::Backtick, Cmd::Terminal),
    (Modifiers::COMMAND, Key::Home, Cmd::Home),
    (Modifiers::COMMAND, Key::B, Cmd::Favorite),
    (Modifiers::COMMAND, Key::Equals, Cmd::ZoomIn),
    (Modifiers::COMMAND, Key::Plus, Cmd::ZoomIn),
    (Modifiers::COMMAND, Key::Minus, Cmd::ZoomOut),
    (Modifiers::COMMAND, Key::Num0, Cmd::ZoomReset),
    (Modifiers::ALT, Key::ArrowLeft, Cmd::Back),
    (Modifiers::ALT, Key::ArrowRight, Cmd::Forward),
    (Modifiers::ALT, Key::ArrowUp, Cmd::Up),
    (Modifiers::NONE, Key::Backspace, Cmd::Up),
    (Modifiers::NONE, Key::Tab, Cmd::SwitchPanel),
];

/// Подбор по нечёткому совпадению; пустой запрос — всё по порядку.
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
