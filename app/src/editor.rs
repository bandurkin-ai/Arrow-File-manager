//! Встроенный текстовый редактор в духе Notepad++: вкладки, подсветка синтаксиса,
//! поиск и замена, переход к строке, кодировки и окончания строк, безопасное сохранение.
//! Занимает место файловых панелей; шапка окна и полоса заданий остаются.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use egui::text::{CCursor, CCursorRange};
use egui::{Align2, CornerRadius, Event, FontId, Key, Margin, Modifiers, RichText, Shape, Stroke, TextBuffer, Ui};
use egui_phosphor::regular as ic;
use strela_core::textfile::{self, Encoding, Eol, SearchOpts};

use crate::highlight::{self, Lang, Overlay};
use crate::theme;

/// Больше вкладок не открываем.
pub const MAX_TABS: usize = 20;
/// Выше этого размера подсветка синтаксиса отключается: раскладка всего текста слишком дорога.
const HL_LIMIT: usize = 1_000_000;
/// Temporarily skip syntax tokenization while editing larger source files.
const INTERACTIVE_HL_LIMIT: usize = 256_000;
const HL_IDLE: std::time::Duration = std::time::Duration::from_millis(300);
/// Больше совпадений на экране не подсвечиваем (счётчик и переходы работают).
const PAINT_MATCHES: usize = 50_000;

/// Что редактор просит у окна.
#[derive(Debug, PartialEq)]
pub enum Event2 {
    /// Вернуться к файловым панелям.
    Leave,
    Toast(String, bool),
    /// Файл записан: панели стоит перечитать.
    Saved,
}

/// Настройки, которые запоминаются между запусками.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prefs {
    pub wrap: bool,
    /// Tab вставляет символ табуляции (иначе 4 пробела).
    pub tab_char: bool,
}

#[derive(PartialEq)]
struct GalleyKey {
    hl_ver: u64,
    wrap: u32,
    font: u32,
    dark: bool,
    lang: Lang,
    plain: bool,
}

struct GalleyCache {
    key: GalleyKey,
    galley: Arc<egui::Galley>,
}

struct Tab {
    uid: u64,
    path: PathBuf,
    text: String,
    /// Текст, как он записан на диске: по нему видно, изменён ли файл.
    base: String,
    encoding: Encoding,
    eol: Eol,
    mixed_eol: bool,
    /// Кодировку или окончания меняли — файл нужно записать заново, даже если текст прежний.
    meta_dirty: bool,
    /// Файл прочитан с потерями (символы-замены): поверх оригинала не пишем.
    lossy: bool,
    dirty: bool,
    mtime: Option<SystemTime>,
    lang: Lang,
    /// Растёт при каждой правке текста.
    rev: u64,
    matches: Vec<Range<usize>>,
    match_key: Option<(u64, SearchOpts)>,
    match_err: Option<String>,
    current: Option<Range<usize>>,
    hl_ver: u64,
    galley: Option<GalleyCache>,
    /// (rev, символов, строк)
    stats: Option<(u64, usize, usize)>,
    /// Выделение и положение курсора: (primary, secondary) в символах.
    cursor: (usize, usize),
    /// (rev, primary, byte offset, строка, столбец)
    pos_cache: Option<(u64, usize, usize, usize)>,
    scroll_to: Option<usize>,
    want_focus: bool,
    /// Первый кадр: поставить курсор в начало файла.
    init_cursor: bool,
    text_w: f32,
    last_edit: Option<std::time::Instant>,
}

impl Tab {
    fn id(&self) -> egui::Id {
        egui::Id::unique(("editor-text", self.uid))
    }

    fn title(&self) -> String {
        self.path
            .file_name()
            .map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    fn is_dirty(&self) -> bool {
        self.dirty || self.meta_dirty
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.touched();
    }

    /// Текст изменился (набором, заменой, перекодированием).
    fn touched(&mut self) {
        self.rev += 1;
        // Most edits change the byte length, so avoid comparing the entire
        // document on every keystroke. Equal lengths still need an exact check
        // to recognize when undo returns to the saved contents.
        self.dirty = self.text.len() != self.base.len() || self.text != self.base;
        self.last_edit = Some(std::time::Instant::now());
    }

    fn stats(&mut self) -> (usize, usize) {
        match self.stats {
            Some((r, c, l)) if r == self.rev => (c, l),
            Some((_, c, l)) if self.last_edit.is_some_and(|at| at.elapsed() < HL_IDLE) => (c, l),
            _ => {
                let c = self.text.chars().count();
                let l = self.text.bytes().filter(|&b| b == b'\n').count() + 1;
                self.stats = Some((self.rev, c, l));
                (c, l)
            }
        }
    }

    fn line_col(&mut self) -> (usize, usize) {
        let p = self.cursor.0;
        if let Some((r, cp, l, c)) = self.pos_cache {
            if r == self.rev && cp == p {
                return (l, c);
            }
        }
        let byte = self.byte_of(p);
        let (l, c) = textfile::line_col(&self.text, byte);
        self.pos_cache = Some((self.rev, p, l, c));
        (l, c)
    }

    fn byte_of(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(b, _)| b)
    }

    fn char_of(&self, byte: usize) -> usize {
        self.text[..byte.min(self.text.len())].chars().count()
    }

    fn selection_bytes(&self) -> Range<usize> {
        let (a, b) = (self.cursor.0.min(self.cursor.1), self.cursor.0.max(self.cursor.1));
        self.byte_of(a)..self.byte_of(b)
    }
}

#[derive(Default)]
struct Find {
    open: bool,
    replace: bool,
    opts: SearchOpts,
    focus: bool,
}

struct Goto {
    text: String,
    focus: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Nothing,
    CloseTab,
    Leave,
}

enum Dialog {
    /// Закрытие изменённой вкладки.
    CloseTab(usize),
    /// Выход из редактора с несохранёнными вкладками.
    Leave,
    /// Файл на диске изменили снаружи.
    External(usize, After),
    /// «Сохранить как»: имя, подтверждена ли перезапись.
    SaveAs { name: String, confirm: bool, focus: bool },
    /// Открыть заново в другой кодировке (правки пропадут).
    Reopen(Encoding),
}

#[derive(Debug, PartialEq, Eq)]
enum Saved {
    Done,
    /// Нужен вопрос пользователю (файл изменён снаружи).
    Ask,
    Failed,
}

pub struct Editor {
    tabs: Vec<Tab>,
    active: usize,
    next_uid: u64,
    find: Find,
    goto: Option<Goto>,
    dialog: Option<Dialog>,
    pub prefs: Prefs,
    events: Vec<Event2>,
    /// Окно просило закрыться, пока не всё сохранено.
    leave_requested: bool,
}

fn plural(n: usize, one: &str, few: &str, many: &str) -> String {
    let (a, b) = (n % 10, n % 100);
    let w = if a == 1 && b != 11 {
        one
    } else if (2..=4).contains(&a) && !(12..=14).contains(&b) {
        few
    } else {
        many
    };
    format!("{} {w}", group(n))
}

/// Число с пробелами между тысячами: `1 234 567`.
fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{A0}');
        }
        out.push(c);
    }
    out
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Допустимое имя файла без пути.
fn valid_name(name: &str) -> Result<(), &'static str> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Введите имя файла");
    }
    if n.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("В имени нельзя использовать \\ / : * ? \" < > |");
    }
    if n == "." || n == ".." || n.ends_with('.') {
        return Err("Имя не может заканчиваться точкой");
    }
    Ok(())
}

fn tool_button(ui: &mut Ui, icon: &str, text: &str, tip: &str, enabled: bool) -> egui::Response {
    let job = theme::icon_job(icon, text, theme::fs(12.5), theme::accent(), theme::text());
    ui.add_enabled(
        enabled,
        egui::Button::new(job)
            .fill(theme::surface())
            .min_size(egui::vec2(0.0, 26.0)),
    )
    .on_hover_text(tip)
}

impl Editor {
    pub fn new(prefs: Prefs) -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            next_uid: 1,
            find: Find::default(),
            goto: None,
            dialog: None,
            prefs,
            events: Vec::new(),
            leave_requested: false,
        }
    }

    /// Для скриншотов: открыть панель замены с готовым запросом.
    pub fn demo_find(&mut self, query: &str, replace: &str) {
        self.find.open = true;
        self.find.replace = true;
        self.find.focus = true;
        self.find.opts.query = query.into();
        self.find.opts.replace = replace.into();
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn has_unsaved(&self) -> bool {
        self.tabs.iter().any(Tab::is_dirty)
    }

    /// Открывает файл во вкладке (или переключается на уже открытую).
    pub fn open(&mut self, path: &Path) -> Result<(), String> {
        if let Some(i) = self.tabs.iter().position(|t| t.path == path) {
            self.active = i;
            self.tabs[i].want_focus = true;
            return Ok(());
        }
        if self.tabs.len() >= MAX_TABS {
            return Err(format!("Открыто максимум вкладок: {MAX_TABS}. Закройте ненужные"));
        }
        let file = textfile::load(path)?;
        let tab = self.new_tab(path.to_path_buf(), file);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        if self.tabs[self.active].mixed_eol {
            self.events.push(Event2::Toast(
                "В файле были разные окончания строк — при сохранении станут одинаковыми".into(),
                false,
            ));
        }
        Ok(())
    }

    fn new_tab(&mut self, path: PathBuf, file: textfile::TextFile) -> Tab {
        let uid = self.next_uid;
        self.next_uid += 1;
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        if file.lossy {
            self.events.push(Event2::Toast(
                "Часть байтов не подошла к кодировке — проверьте её внизу окна".into(),
                true,
            ));
        }
        let mut t = Tab {
            uid,
            mtime: mtime(&path),
            lang: if file.text.len() > HL_LIMIT {
                Lang::Plain
            } else {
                Lang::from_ext(&ext)
            },
            path,
            base: file.text.clone(),
            text: file.text,
            encoding: file.encoding,
            eol: file.eol,
            mixed_eol: file.mixed_eol,
            meta_dirty: file.mixed_eol,
            lossy: file.lossy,
            dirty: false,
            rev: 0,
            matches: Vec::new(),
            match_key: None,
            match_err: None,
            current: None,
            hl_ver: 0,
            galley: None,
            stats: None,
            cursor: (0, 0),
            pos_cache: None,
            scroll_to: None,
            want_focus: true,
            init_cursor: true,
            text_w: 0.0,
            last_edit: None,
        };
        // Смешанные окончания: файл «изменён» только если пользователь сохранит — не помечаем.
        t.meta_dirty = false;
        t
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.events.push(Event2::Toast(text.into(), error));
    }

    // ---------- вкладки и сохранение ----------

    fn write(&mut self, idx: usize, path: &Path) -> Result<(), String> {
        let t = &self.tabs[idx];
        textfile::save(path, &t.text, t.encoding, t.eol)
    }

    /// Сохраняет вкладку. Если файл изменили снаружи и `force` нет — просит подтверждения.
    fn save_tab(&mut self, idx: usize, force: bool) -> Saved {
        let path = self.tabs[idx].path.clone();
        if self.tabs[idx].lossy {
            self.toast(
                "Файл прочитан с потерями (не та кодировка): поверх оригинала не сохраняем. Выберите кодировку или «Сохранить как…»",
                true,
            );
            return Saved::Failed;
        }
        if !force {
            let known = self.tabs[idx].mtime;
            if let (Some(known), Some(now)) = (known, mtime(&path)) {
                if known != now {
                    return Saved::Ask;
                }
            }
        }
        match self.write(idx, &path) {
            Ok(()) => {
                let t = &mut self.tabs[idx];
                t.base = t.text.clone();
                t.dirty = false;
                t.meta_dirty = false;
                t.mtime = mtime(&path);
                self.events.push(Event2::Saved);
                self.toast(format!("Сохранено: {}", self.tabs[idx].title()), false);
                Saved::Done
            }
            Err(e) => {
                self.toast(e, true);
                Saved::Failed
            }
        }
    }

    fn save_as(&mut self, idx: usize, path: PathBuf) -> Saved {
        match self.write(idx, &path) {
            Ok(()) => {
                let t = &mut self.tabs[idx];
                t.lossy = false;
                t.lang = if t.text.len() > HL_LIMIT {
                    Lang::Plain
                } else {
                    Lang::from_ext(
                        &path
                            .extension()
                            .map(|e| e.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    )
                };
                t.path = path.clone();
                t.base = t.text.clone();
                t.dirty = false;
                t.meta_dirty = false;
                t.mtime = mtime(&path);
                t.hl_ver += 1;
                self.events.push(Event2::Saved);
                self.toast(format!("Сохранено: {}", self.tabs[idx].title()), false);
                Saved::Done
            }
            Err(e) => {
                self.toast(e, true);
                Saved::Failed
            }
        }
    }

    fn close_tab_now(&mut self, idx: usize) {
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.events.push(Event2::Leave);
            return;
        }
        if self.active > idx || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1).min(self.tabs.len() - 1);
        }
        self.tabs[self.active].want_focus = true;
    }

    fn request_close(&mut self, idx: usize) {
        if self.tabs[idx].is_dirty() {
            self.active = idx;
            self.dialog = Some(Dialog::CloseTab(idx));
        } else {
            self.close_tab_now(idx);
        }
    }

    fn request_leave(&mut self) {
        if self.has_unsaved() {
            self.dialog = Some(Dialog::Leave);
        } else {
            self.events.push(Event2::Leave);
        }
    }

    /// Окно просит закрыться: если есть несохранённое — сообщаем.
    pub fn note_close_attempt(&mut self) {
        self.leave_requested = true;
    }

    fn reopen(&mut self, idx: usize, enc: Encoding) {
        let path = self.tabs[idx].path.clone();
        match textfile::load_as(&path, enc) {
            Ok(f) => {
                let t = &mut self.tabs[idx];
                t.text = f.text;
                t.base = t.text.clone();
                t.encoding = enc;
                t.eol = f.eol;
                t.mixed_eol = f.mixed_eol;
                t.meta_dirty = false;
                t.lossy = f.lossy;
                t.mtime = mtime(&path);
                t.touched();
                t.hl_ver += 1;
                if f.lossy {
                    self.toast("Часть байтов не подошла к этой кодировке", true);
                }
            }
            Err(e) => self.toast(e, true),
        }
    }

    // ---------- поиск ----------

    fn tab(&mut self) -> &mut Tab {
        let a = self.active.min(self.tabs.len() - 1);
        &mut self.tabs[a]
    }

    /// Пересчитывает совпадения, если изменились текст или условия поиска.
    fn ensure_matches(&mut self) {
        let open = self.find.open;
        let opts = SearchOpts {
            replace: String::new(),
            ..self.find.opts.clone()
        };
        let t = self.tab();
        let want = (open && !opts.query.is_empty()).then(|| (t.rev, opts.clone()));
        if t.match_key == want {
            return;
        }
        t.match_key = want;
        t.match_err = None;
        let new = match &t.match_key {
            Some((_, o)) => match textfile::find_all(&t.text, o) {
                Ok(v) => v,
                Err(e) => {
                    t.match_err = Some(e);
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        if new != t.matches {
            t.matches = new;
            t.hl_ver += 1;
        }
        if t.current.as_ref().is_some_and(|c| !t.matches.contains(c)) {
            t.current = None;
            t.hl_ver += 1;
        }
    }

    fn select(&mut self, ctx: &egui::Context, range: Range<usize>, is_match: bool) {
        let t = self.tab();
        let a = t.char_of(range.start);
        let b = a + t.text[range.clone()].chars().count();
        let id = t.id();
        let mut st = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
        st.cursor
            .set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
        st.store(ctx, id);
        t.cursor = (b, a);
        t.init_cursor = false;
        t.scroll_to = Some(a);
        t.pos_cache = None;
        let new_cur = is_match.then_some(range);
        if t.current != new_cur {
            t.current = new_cur;
            t.hl_ver += 1;
        }
    }

    fn step(&mut self, ctx: &egui::Context, forward: bool) {
        if self.find.opts.query.is_empty() {
            self.find.open = true;
            self.find.focus = true;
            return;
        }
        self.ensure_matches();
        let t = self.tab();
        let sel = t.selection_bytes();
        let hit = if forward {
            textfile::next_in(&t.matches, sel.end)
        } else {
            textfile::prev_in(&t.matches, sel.start)
        };
        match hit {
            Some(r) => self.select(ctx, r, true),
            None => self.toast("Совпадений нет", false),
        }
    }

    fn replace_current(&mut self, ctx: &egui::Context) {
        self.ensure_matches();
        let opts = self.find.opts.clone();
        let t = self.tab();
        let sel = t.selection_bytes();
        // Заменяем выделенное совпадение; если выделено что-то другое — сначала переходим к совпадению.
        let target = if t.matches.contains(&sel) { Some(sel) } else { None };
        let Some(range) = target else {
            self.step(ctx, true);
            return;
        };
        let t = self.tab();
        match textfile::replace_one(&t.text, &opts, range) {
            Ok((new, end)) => {
                t.set_text(new);
                t.current = None;
                t.hl_ver += 1;
                self.ensure_matches();
                let t = self.tab();
                match textfile::next_in(&t.matches, end) {
                    Some(r) => self.select(ctx, r, true),
                    None => self.select(ctx, end..end, false),
                }
            }
            Err(e) => self.toast(e, true),
        }
    }

    fn replace_all(&mut self, ctx: &egui::Context) {
        let opts = self.find.opts.clone();
        let t = self.tab();
        match textfile::replace_all(&t.text, &opts) {
            Ok((_, 0)) => self.toast("Совпадений нет", false),
            Ok((new, n)) => {
                t.set_text(new);
                t.current = None;
                t.hl_ver += 1;
                self.select(ctx, 0..0, false);
                self.toast(format!("Заменено: {n}"), false);
            }
            Err(e) => self.toast(e, true),
        }
    }

    fn open_find(&mut self, ctx: &egui::Context, replace: bool) {
        self.find.open = true;
        self.find.replace |= replace;
        if !replace {
            self.find.replace = false;
        }
        self.find.focus = true;
        // Выделенное в одну строку подставляем в поле поиска.
        let t = self.tab();
        let sel = t.selection_bytes();
        if !sel.is_empty() && sel.len() < 200 && !t.text[sel.clone()].contains('\n') {
            self.find.opts.query = t.text[sel].to_string();
        }
        let _ = ctx;
    }

    // ---------- клавиши ----------

    fn keys(&mut self, ctx: &egui::Context) {
        if self.tabs.is_empty() || self.dialog.is_some() {
            return;
        }
        let m = |c: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(c, k));
        if m(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            self.open_save_as();
        }
        if m(Modifiers::COMMAND, Key::S) {
            let a = self.active;
            self.save_or_ask(a, After::Nothing);
        }
        if m(Modifiers::COMMAND, Key::F) {
            self.open_find(ctx, false);
        }
        if m(Modifiers::COMMAND, Key::H) {
            self.open_find(ctx, true);
        }
        if m(Modifiers::COMMAND, Key::G) {
            self.goto = Some(Goto {
                text: String::new(),
                focus: true,
            });
        }
        if m(Modifiers::COMMAND, Key::W) {
            let a = self.active;
            self.request_close(a);
            return;
        }
        if m(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab) {
            self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
            self.tab().want_focus = true;
        }
        if m(Modifiers::COMMAND, Key::Tab) {
            self.active = (self.active + 1) % self.tabs.len();
            self.tab().want_focus = true;
        }
        if m(Modifiers::SHIFT, Key::F3) {
            self.step(ctx, false);
        }
        if m(Modifiers::NONE, Key::F3) {
            self.step(ctx, true);
        }
        if m(Modifiers::NONE, Key::Escape) {
            if self.find.open {
                self.find.open = false;
                self.tab().want_focus = true;
            } else if self.goto.take().is_some() {
                self.tab().want_focus = true;
            } else {
                self.request_leave();
            }
        }
    }

    fn open_save_as(&mut self) {
        let name = self.tab().title();
        self.dialog = Some(Dialog::SaveAs {
            name,
            confirm: false,
            focus: true,
        });
    }

    /// Сохранить; если нужно подтверждение — показать вопрос.
    fn save_or_ask(&mut self, idx: usize, after: After) -> Saved {
        let r = self.save_tab(idx, false);
        match r {
            Saved::Ask => self.dialog = Some(Dialog::External(idx, after)),
            Saved::Done => self.after_save(idx, after),
            Saved::Failed => {}
        }
        r
    }

    fn after_save(&mut self, idx: usize, after: After) {
        match after {
            After::Nothing => {}
            After::CloseTab => self.close_tab_now(idx),
            After::Leave => self.finish_leave_save(),
        }
    }

    /// Сохраняет все изменённые вкладки и выходит, если всё прошло.
    fn finish_leave_save(&mut self) {
        for i in 0..self.tabs.len() {
            if self.tabs[i].is_dirty() {
                self.active = i;
                match self.save_tab(i, false) {
                    Saved::Done => {}
                    Saved::Ask => {
                        self.dialog = Some(Dialog::External(i, After::Leave));
                        return;
                    }
                    Saved::Failed => return,
                }
            }
        }
        self.events.push(Event2::Leave);
    }

    // ---------- отрисовка ----------

    /// Рисует редактор вместо файловых панелей. Возвращает запросы окну.
    pub fn show(&mut self, ui: &mut Ui) -> Vec<Event2> {
        let ctx = ui.ctx().clone();
        if self.tabs.is_empty() {
            return std::mem::take(&mut self.events);
        }
        self.active = self.active.min(self.tabs.len() - 1);
        if std::mem::take(&mut self.leave_requested) {
            self.toast("Есть несохранённые правки в редакторе", true);
        }
        self.keys(&ctx);
        if self.tabs.is_empty() {
            return std::mem::take(&mut self.events);
        }
        self.ensure_matches();
        self.toolbar(ui);
        self.tab_strip(ui);
        if self.tabs.is_empty() {
            return std::mem::take(&mut self.events);
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.find_bar(ui, &ctx);
        self.goto_bar(ui, &ctx);
        self.status_bar(ui);
        self.central(ui, &ctx);
        self.dialogs(&ctx);
        std::mem::take(&mut self.events)
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        egui::Panel::top("ed-toolbar")
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 2,
                bottom: 4,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                // В узком окне (редактор на месте одной панели) — только значки, подписи во всплывающих подсказках.
                let narrow = ui.available_width() < theme::fs(1000.0);
                let l = |t: &'static str| if narrow { "" } else { t };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if tool_button(ui, ic::ARROW_LEFT, l("К файлам"), "Вернуться к панелям (Esc)", true).clicked()
                    {
                        self.request_leave();
                    }
                    ui.separator();
                    let dirty = self.tab().is_dirty();
                    if tool_button(ui, ic::FLOPPY_DISK, l("Сохранить"), "Сохранить (Ctrl+S)", dirty).clicked()
                    {
                        let a = self.active;
                        self.save_or_ask(a, After::Nothing);
                    }
                    if tool_button(
                        ui,
                        ic::COPY,
                        l("Сохранить как…"),
                        "Сохранить под другим именем (Ctrl+Shift+S)",
                        true,
                    )
                    .clicked()
                    {
                        self.open_save_as();
                    }
                    ui.separator();
                    if tool_button(ui, ic::MAGNIFYING_GLASS, l("Найти"), "Поиск (Ctrl+F)", true).clicked() {
                        self.open_find(ui.ctx(), false);
                    }
                    if tool_button(ui, ic::SWAP, l("Заменить"), "Поиск и замена (Ctrl+H)", true).clicked()
                    {
                        self.open_find(ui.ctx(), true);
                    }
                    if tool_button(ui, ic::LIST_NUMBERS, l("К строке"), "Перейти к строке (Ctrl+G)", true).clicked()
                    {
                        self.goto = Some(Goto {
                            text: String::new(),
                            focus: true,
                        });
                    }
                    let remaining = ui.available_size_before_wrap().x;
                    let compact = remaining < theme::fs(280.0);
                    if remaining < theme::fs(180.) {
                        ui.end_row();
                    }
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true),
                        |ui| {
                            let tab_text = if compact {
                                if self.prefs.tab_char {
                                    "Tab: ⇥"
                                } else {
                                    "Tab: 4"
                                }
                            } else if self.prefs.tab_char {
                                "Tab: табуляция"
                            } else {
                                "Tab: 4 пробела"
                            };
                            if ui
                                .add(
                                    egui::Button::new(tab_text)
                                        .fill(theme::surface())
                                        .min_size(egui::vec2(0.0, 26.0)),
                                )
                                .on_hover_text(if self.prefs.tab_char {
                                    "Tab вставляет символ табуляции"
                                } else {
                                    "Tab вставляет 4 пробела"
                                })
                                .clicked()
                            {
                                self.prefs.tab_char = !self.prefs.tab_char;
                            }
                            let wrap = if compact {
                                "Перенос"
                            } else if self.prefs.wrap {
                                "Перенос: вкл"
                            } else {
                                "Перенос: выкл"
                            };
                            if ui
                                .add(
                                    egui::Button::new(wrap)
                                        .selected(compact && self.prefs.wrap)
                                        .min_size(egui::vec2(0.0, 26.0)),
                                )
                                .on_hover_text("Перенос длинных строк")
                                .clicked()
                            {
                                self.prefs.wrap = !self.prefs.wrap;
                                for t in &mut self.tabs {
                                    t.hl_ver += 1;
                                }
                            }
                        },
                    );
                });
            });
    }

    fn tab_strip(&mut self, ui: &mut Ui) {
        enum Act {
            Switch(usize),
            Close(usize),
        }
        let mut act = None;
        egui::Panel::top("ed-tabs")
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 0,
                bottom: 4,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                egui::ScrollArea::horizontal()
                    .id_salt("ed-tab-scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for (i, t) in self.tabs.iter().enumerate() {
                                let active = i == self.active;
                                let name = t.title();
                                let font = FontId::proportional(theme::fs(12.5));
                                let label = ui.fonts_mut(|f| {
                                    f.layout_no_wrap(
                                        name.clone(),
                                        font,
                                        if active { theme::text() } else { theme::text_dim() },
                                    )
                                });
                                let dot_w = if t.is_dirty() { 14.0 } else { 0.0 };
                                let w = (label.size().x + dot_w + 44.0).min(260.0);
                                let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click());
                                let fill = if active {
                                    theme::surface()
                                } else if resp.hovered() {
                                    theme::surface_2()
                                } else {
                                    theme::bg()
                                };
                                ui.painter().rect(
                                    rect,
                                    CornerRadius {
                                        nw: 8,
                                        ne: 8,
                                        sw: 0,
                                        se: 0,
                                    },
                                    fill,
                                    Stroke::new(1.0, if active { theme::border() } else { theme::bg() }),
                                    egui::StrokeKind::Inside,
                                );
                                let mut x = rect.left() + 10.0;
                                if t.is_dirty() {
                                    ui.painter().circle_filled(
                                        egui::pos2(x + 3.0, rect.center().y),
                                        3.0,
                                        theme::mark(),
                                    );
                                    x += 14.0;
                                }
                                let clip = ui.painter().with_clip_rect(egui::Rect::from_min_max(
                                    egui::pos2(x, rect.top()),
                                    egui::pos2(rect.right() - 28.0, rect.bottom()),
                                ));
                                clip.galley(
                                    egui::pos2(x, rect.center().y - label.size().y / 2.0),
                                    label,
                                    theme::text(),
                                );
                                let close = egui::Rect::from_center_size(
                                    egui::pos2(rect.right() - 14.0, rect.center().y),
                                    egui::vec2(20.0, 20.0),
                                );
                                let close_resp = ui
                                    .interact(close, egui::Id::unique(("ed-close", t.uid)), egui::Sense::click())
                                    .on_hover_text("Закрыть (Ctrl+W)");
                                if close_resp.hovered() {
                                    ui.painter().rect_filled(close, 5.0, theme::surface_3());
                                }
                                ui.painter().text(
                                    close.center(),
                                    Align2::CENTER_CENTER,
                                    ic::X,
                                    FontId::new(theme::fs(12.0), theme::icons()),
                                    if close_resp.hovered() {
                                        theme::text()
                                    } else {
                                        theme::text_dim()
                                    },
                                );
                                resp.clone().on_hover_text(t.path.display().to_string());
                                if close_resp.clicked() || resp.middle_clicked() {
                                    act = Some(Act::Close(i));
                                } else if resp.clicked() {
                                    act = Some(Act::Switch(i));
                                }
                            }
                        });
                    });
            });
        match act {
            Some(Act::Switch(i)) => {
                self.active = i;
                self.tabs[i].want_focus = true;
            }
            Some(Act::Close(i)) => self.request_close(i),
            None => {}
        }
    }

    fn find_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if !self.find.open {
            return;
        }
        let mut changed = self.find.focus && !self.find.opts.query.is_empty();
        let mut action: Option<&str> = None;
        let (count, cur_idx, err) = {
            let t = self.tab();
            let idx = t
                .current
                .as_ref()
                .and_then(|c| t.matches.iter().position(|m| m == c))
                .map(|i| i + 1);
            (t.matches.len(), idx, t.match_err.clone())
        };
        egui::Panel::top("ed-find")
            .frame(
                egui::Frame::new()
                    .fill(theme::surface_2())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                let width = ui.available_width();
                let field_width = (width - theme::fs(310.)).clamp(100., 260.);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Найти").size(theme::fs(12.5)).color(theme::text_dim()));
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.find.opts.query)
                            .id(egui::Id::unique("ed-find-query"))
                            .desired_width(field_width)
                            .hint_text("Что искать"),
                    );
                    if self.find.focus {
                        r.request_focus();
                        self.find.focus = false;
                    }
                    if r.changed() {
                        changed = true;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        action = Some(if ui.input(|i| i.modifiers.shift) {
                            "prev"
                        } else {
                            "next"
                        });
                        r.request_focus();
                    }
                    let status = if let Some(e) = &err {
                        RichText::new(e).color(theme::danger())
                    } else if self.find.opts.query.is_empty() {
                        RichText::new("").color(theme::text_dim())
                    } else if count == 0 {
                        RichText::new("Нет совпадений").color(theme::danger())
                    } else if let Some(i) = cur_idx {
                        RichText::new(format!("{i} из {count}")).color(theme::text_dim())
                    } else {
                        RichText::new(format!("Совпадений: {count}")).color(theme::text_dim())
                    };
                    let status_width = (ui.available_size_before_wrap().x - theme::fs(78.)).clamp(60., 150.);
                    ui.add_sized(
                        [status_width, 20.0],
                        egui::Label::new(status.size(theme::fs(12.0))).truncate(),
                    );
                    if ui.button("↑").on_hover_text("Назад (Shift+F3)").clicked() {
                        action = Some("prev");
                    }
                    if ui.button("↓").on_hover_text("Дальше (F3)").clicked() {
                        action = Some("next");
                    }
                    if ui.available_size_before_wrap().x < theme::fs(450.) {
                        ui.end_row();
                    }
                    changed |= ui.toggle_value(&mut self.find.opts.case_sensitive, "Регистр").changed();
                    changed |= ui
                        .toggle_value(&mut self.find.opts.whole_word, "Слово целиком")
                        .changed();
                    changed |= ui
                        .toggle_value(&mut self.find.opts.regex, "Регулярное выражение")
                        .changed();
                    if ui.button(theme::icon(ic::X)).on_hover_text("Закрыть (Esc)").clicked() {
                        action = Some("close");
                    }
                });
                if self.find.replace {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Заменить на")
                                .size(theme::fs(12.5))
                                .color(theme::text_dim()),
                        );
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.find.opts.replace)
                                .id(egui::Id::unique("ed-find-replace"))
                                .desired_width((width - theme::fs(350.)).clamp(100., 260.))
                                .hint_text("Чем заменить ($1 — группа в режиме регэкспа)"),
                        );
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            action = Some("replace");
                            r.request_focus();
                        }
                        if ui.button("Заменить").clicked() {
                            action = Some("replace");
                        }
                        if ui.button("Заменить всё").clicked() {
                            action = Some("replace_all");
                        }
                    });
                }
            });
        if changed {
            // Поиск по мере набора: сразу к ближайшему совпадению от курсора.
            self.ensure_matches();
            let t = self.tab();
            let from = t.selection_bytes().start;
            if let Some(r) = textfile::next_in(&t.matches, from) {
                self.select(ctx, r, true);
            } else {
                let t = self.tab();
                if t.current.take().is_some() {
                    t.hl_ver += 1;
                }
            }
        }
        match action {
            Some("next") => self.step(ctx, true),
            Some("prev") => self.step(ctx, false),
            Some("replace") => self.replace_current(ctx),
            Some("replace_all") => self.replace_all(ctx),
            Some("close") => {
                self.find.open = false;
                self.tab().want_focus = true;
            }
            _ => {}
        }
    }

    fn goto_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let Some(g) = &mut self.goto else {
            return;
        };
        // Переход к строке требует точного числа строк даже сразу после вставки.
        self.tabs[self.active].stats = None;
        let lines = self.tabs[self.active].stats().1;
        let mut go = false;
        let mut close = false;
        egui::Panel::top("ed-goto")
            .frame(
                egui::Frame::new()
                    .fill(theme::surface_2())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Перейти к строке (1–{})", group(lines)))
                            .size(theme::fs(12.5))
                            .color(theme::text_dim()),
                    );
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut g.text)
                            .id(egui::Id::unique("ed-goto-line"))
                            .desired_width(110.0),
                    );
                    if g.focus {
                        r.request_focus();
                        g.focus = false;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        go = true;
                    }
                    if ui.button("Перейти").clicked() {
                        go = true;
                    }
                    if ui.button(theme::icon(ic::X)).clicked() {
                        close = true;
                    }
                });
            });
        if go {
            let n = self.goto.as_ref().and_then(|g| g.text.trim().parse::<usize>().ok());
            match n {
                Some(n) if n >= 1 => {
                    let t = self.tab();
                    let off = textfile::line_start(&t.text, n);
                    self.goto = None;
                    self.select(ctx, off..off, false);
                    // Фокус — со следующего кадра, иначе Enter из поля уйдёт в текст.
                    self.tab().want_focus = true;
                }
                _ => self.toast("Введите номер строки", true),
            }
        } else if close {
            self.goto = None;
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        if self.tabs.is_empty() {
            return;
        }
        let (line, col) = self.tabs[self.active].line_col();
        let (chars, _) = self.tabs[self.active].stats();
        let t = &self.tabs[self.active];
        let sel = t.cursor.0.abs_diff(t.cursor.1);
        let mut left = format!("Стр {line}, Стлб {col}");
        if sel > 0 {
            left.push_str(&format!(" · выделено {}", group(sel)));
        }
        left.push_str(&format!(" · {}", plural(chars, "символ", "символа", "символов")));
        let (enc, eol, mixed) = (t.encoding, t.eol, t.mixed_eol);
        let lang = t.lang.title();
        let ext = t
            .path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_else(|| "без расширения".into());
        let idx = self.active;
        let mut reopen = None;
        let mut save_enc = None;
        let mut new_eol = None;
        egui::Panel::bottom("ed-status")
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(Margin {
                left: 14,
                right: 14,
                top: 4,
                bottom: 8,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Сначала отводим место кнопкам, затем выводим сведения о документе.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button(
                            RichText::new(format!("{}{}", eol.title(), if mixed { " (были разные)" } else { "" }))
                                .size(theme::fs(12.0))
                                .color(theme::accent()),
                            |ui| {
                                ui.label(RichText::new("Окончания строк").color(theme::text_dim()));
                                for e in Eol::ALL {
                                    if ui.selectable_label(e == eol, e.title()).clicked() {
                                        new_eol = Some(e);
                                        ui.close();
                                    }
                                }
                            },
                        );
                        ui.menu_button(
                            RichText::new(enc.title()).size(theme::fs(12.0)).color(theme::accent()),
                            |ui| {
                                ui.label(RichText::new("Открыть заново в…").color(theme::text_dim()));
                                for e in Encoding::ALL {
                                    if ui.selectable_label(false, e.title()).clicked() {
                                        reopen = Some(e);
                                        ui.close();
                                    }
                                }
                                ui.separator();
                                ui.label(RichText::new("Сохранять в…").color(theme::text_dim()));
                                for e in Encoding::ALL {
                                    if ui.selectable_label(e == enc, e.title()).clicked() {
                                        save_enc = Some(e);
                                        ui.close();
                                    }
                                }
                            },
                        );
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let detail = format!("{left} · {ext} · {lang}");
                            let label = RichText::new(&detail).size(theme::fs(12.0)).color(theme::text_dim());
                            ui.add(egui::Label::new(label).truncate()).on_hover_text(detail);
                        });
                    });
                });
            });
        if let Some(e) = new_eol {
            let t = &mut self.tabs[idx];
            if t.eol != e {
                t.eol = e;
                t.meta_dirty = true;
            }
        }
        if let Some(e) = save_enc {
            let t = &mut self.tabs[idx];
            if t.encoding != e {
                t.encoding = e;
                t.meta_dirty = true;
            }
        }
        if let Some(e) = reopen {
            if self.tabs[idx].is_dirty() {
                self.dialog = Some(Dialog::Reopen(e));
            } else {
                self.reopen(idx, e);
            }
        }
    }

    fn central(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let prefs = self.prefs;
        let find_open = self.find.open;
        let dialog_open = self.dialog.is_some();
        let a = self.active;
        // Tab вставляет 4 пробела: подменяем событие до того, как оно дойдёт до поля.
        let id = self.tabs[a].id();
        if !prefs.tab_char && !dialog_open && ctx.memory(|m| m.has_focus(id)) {
            ctx.input_mut(|i| {
                for e in &mut i.events {
                    if let Event::Key {
                        key: Key::Tab,
                        pressed: true,
                        modifiers,
                        ..
                    } = e
                    {
                        if *modifiers == Modifiers::NONE {
                            *e = Event::Text("    ".into());
                        }
                    }
                }
            });
        }
        let _ = find_open;
        let t = &mut self.tabs[a];
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::surface())
                    .stroke(Stroke::new(1.0, theme::border())),
            )
            .show(ui, |ui| {
                draw_text(ui, t, prefs, dialog_open);
            });
        if self.tabs[a].text_w.is_nan() {
            self.tabs[a].text_w = 0.0;
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::unique(("ed-dialog", std::mem::discriminant(&dialog))))
            .backdrop_color(egui::Color32::from_black_alpha(110))
            .frame(
                egui::Frame::new()
                    .fill(theme::surface())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(Margin::same(16)),
            );
        let mut keep = true;
        let mut next: Option<Dialog> = None;
        let resp = modal.show(ctx, |ui| {
            ui.set_width(460.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            match &mut dialog {
                Dialog::CloseTab(idx) => {
                    let idx = *idx;
                    let name = self.tabs[idx].title();
                    crate::app::heading_pub(ui, ic::WARNING, "Сохранить изменения?", theme::mark());
                    ui.label(RichText::new(format!("Файл «{name}» изменён.")).color(theme::text_dim()));
                    match three_buttons(ui, "Сохранить", "Не сохранять") {
                        Choice::Primary => {
                            keep = false;
                            self.active = idx;
                            self.save_or_ask(idx, After::CloseTab);
                        }
                        Choice::Second => {
                            keep = false;
                            self.close_tab_now(idx);
                        }
                        Choice::Cancel => keep = false,
                        Choice::None => {}
                    }
                }
                Dialog::Leave => {
                    let n = self.tabs.iter().filter(|t| t.is_dirty()).count();
                    crate::app::heading_pub(ui, ic::WARNING, "Несохранённые изменения", theme::mark());
                    ui.label(
                        RichText::new(format!(
                            "Изменено файлов: {n}. Сохранить их перед выходом из редактора?"
                        ))
                        .color(theme::text_dim()),
                    );
                    match three_buttons(ui, "Сохранить всё", "Не сохранять") {
                        Choice::Primary => {
                            keep = false;
                            self.finish_leave_save();
                        }
                        Choice::Second => {
                            keep = false;
                            self.events.push(Event2::Leave);
                        }
                        Choice::Cancel => keep = false,
                        Choice::None => {}
                    }
                }
                Dialog::External(idx, after) => {
                    let (idx, after) = (*idx, *after);
                    crate::app::heading_pub(ui, ic::WARNING, "Файл изменён другой программой", theme::danger());
                    ui.label(
                        RichText::new(format!(
                            "«{}» изменился на диске после открытия. Перезаписать его вашей версией?",
                            self.tabs[idx].title()
                        ))
                        .color(theme::text_dim()),
                    );
                    let mut ok = false;
                    let mut cancel = false;
                    dialog_buttons(ui, "Перезаписать", true, &mut ok, &mut cancel);
                    if ok {
                        keep = false;
                        if self.save_tab(idx, true) == Saved::Done {
                            self.after_save(idx, after);
                        }
                    } else if cancel {
                        keep = false;
                    }
                }
                Dialog::SaveAs { name, confirm, focus } => {
                    crate::app::heading_pub(ui, ic::COPY, "Сохранить как", theme::accent());
                    let dir = self.tabs[self.active]
                        .path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default();
                    ui.label(RichText::new(format!("Папка: {}", dir.display())).color(theme::text_dim()));
                    let r = ui.add(
                        egui::TextEdit::singleline(name)
                            .id(egui::Id::unique("ed-saveas-name"))
                            .desired_width(f32::INFINITY),
                    );
                    if std::mem::take(focus) {
                        r.request_focus();
                    }
                    if r.changed() {
                        *confirm = false;
                    }
                    let check = valid_name(name);
                    let target = dir.join(name.trim());
                    let exists = check.is_ok() && target.exists();
                    if let Err(e) = check {
                        ui.label(RichText::new(e).color(theme::danger()));
                    } else if exists && target != self.tabs[self.active].path {
                        ui.label(
                            RichText::new("Такой файл уже есть. Нажмите «Заменить», чтобы перезаписать его")
                                .color(theme::mark()),
                        );
                    }
                    let label = if exists && target != self.tabs[self.active].path {
                        "Заменить"
                    } else {
                        "Сохранить"
                    };
                    let mut ok = false;
                    let mut cancel = false;
                    dialog_buttons(ui, label, label == "Заменить", &mut ok, &mut cancel);
                    // Enter не перезаписывает чужой файл: для «Заменить» нужен щелчок по кнопке.
                    ok |= label != "Заменить" && r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if ok && check.is_ok() {
                        keep = false;
                        let a = self.active;
                        self.save_as(a, target);
                    } else if cancel {
                        keep = false;
                    }
                }
                Dialog::Reopen(enc) => {
                    let enc = *enc;
                    crate::app::heading_pub(ui, ic::WARNING, "Открыть заново?", theme::mark());
                    ui.label(
                        RichText::new(format!(
                            "Файл будет прочитан с диска в кодировке {}. Несохранённые правки пропадут.",
                            enc.title()
                        ))
                        .color(theme::text_dim()),
                    );
                    let mut ok = false;
                    let mut cancel = false;
                    dialog_buttons(ui, "Открыть заново", true, &mut ok, &mut cancel);
                    if ok {
                        keep = false;
                        let a = self.active;
                        self.reopen(a, enc);
                    } else if cancel {
                        keep = false;
                    }
                }
            }
        });
        if resp.should_close() {
            keep = false;
        }
        if keep {
            self.dialog = Some(dialog);
        }
        if let Some(d) = next.take() {
            self.dialog = Some(d);
        }
    }
}

enum Choice {
    None,
    Primary,
    Second,
    Cancel,
}

fn three_buttons(ui: &mut Ui, primary: &str, second: &str) -> Choice {
    let mut c = Choice::None;
    ui.add_space(4.0);
    theme::right_row(ui, |ui| {
        if ui
            .add(
                egui::Button::new(
                    RichText::new(primary)
                        .color(egui::Color32::WHITE)
                        .family(theme::semibold()),
                )
                .fill(theme::accent())
                .min_size(egui::vec2(120.0, 32.0)),
            )
            .clicked()
        {
            c = Choice::Primary;
        }
        if ui
            .add(egui::Button::new(second).min_size(egui::vec2(120.0, 32.0)))
            .clicked()
        {
            c = Choice::Second;
        }
        if ui
            .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
            .clicked()
        {
            c = Choice::Cancel;
        }
    });
    c
}

fn dialog_buttons(ui: &mut Ui, ok_text: &str, danger: bool, ok: &mut bool, cancel: &mut bool) {
    ui.add_space(4.0);
    theme::right_row(ui, |ui| {
        let fill = if danger {
            egui::Color32::from_rgb(0xC9, 0x3C, 0x3C)
        } else {
            theme::accent()
        };
        if ui
            .add(
                egui::Button::new(
                    RichText::new(ok_text)
                        .color(egui::Color32::WHITE)
                        .family(theme::semibold()),
                )
                .fill(fill)
                .min_size(egui::vec2(120.0, 32.0)),
            )
            .clicked()
        {
            *ok = true;
        }
        if ui
            .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
            .clicked()
        {
            *cancel = true;
        }
    });
}

/// Builds one simple text section for large unmarked documents. The regular
/// highlighter splits the whole file into lines and token runs, which makes
/// each TextEdit relayout unnecessarily expensive while typing.
fn editor_layout_job(
    lang: Lang,
    text: &str,
    font: FontId,
    wrap_width: f32,
    overlay: &Overlay,
    plain: bool,
) -> egui::text::LayoutJob {
    let plain = plain || text.len() > HL_LIMIT;
    if plain {
        plain_layout_job(text, font, wrap_width, overlay)
    } else {
        highlight::build_job(lang, text, font, wrap_width, overlay)
    }
}

fn plain_layout_job(text: &str, font: FontId, wrap_width: f32, overlay: &Overlay) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob {
        text: String::with_capacity(text.len()),
        ..Default::default()
    };
    job.wrap.max_width = wrap_width;
    let hit_bg = theme::mark().gamma_multiply(0.38);
    let current_bg = theme::accent().gamma_multiply(0.6);
    let format = |background| egui::text::TextFormat {
        font_id: font.clone(),
        color: theme::text(),
        background,
        ..Default::default()
    };
    let matches: Vec<_> = overlay
        .matches
        .iter()
        .filter(|m| m.end <= text.len() && text.is_char_boundary(m.start) && text.is_char_boundary(m.end))
        .collect();
    let mut pos = 0;
    for m in matches {
        if m.end <= pos {
            continue;
        }
        if m.start > pos {
            job.append(&text[pos..m.start], 0.0, format(egui::Color32::TRANSPARENT));
        }
        let start = m.start.max(pos);
        let background = if overlay.current.as_ref() == Some(m) {
            current_bg
        } else {
            hit_bg
        };
        job.append(&text[start..m.end], 0.0, format(background));
        pos = m.end;
    }
    if pos < text.len() {
        job.append(&text[pos..], 0.0, format(egui::Color32::TRANSPARENT));
    }
    if job.sections.is_empty() {
        job.append("", 0.0, format(egui::Color32::TRANSPARENT));
    }
    job
}

/// Текстовое поле с номерами строк, подсветкой текущей строки и синтаксиса.
fn draw_text(ui: &mut Ui, t: &mut Tab, prefs: Prefs, dialog_open: bool) {
    let ctx = ui.ctx().clone();
    let font = FontId::monospace(theme::fs(13.0));
    let digits = (t.stats().1.to_string().len()).max(3);
    let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
    let gw = (digits as f32 * char_w + 22.0).ceil();
    let id = t.id();
    let lang = t.lang;
    let dark = theme::is_dark();
    let wrap = prefs.wrap;
    let want_focus = std::mem::take(&mut t.want_focus) && !dialog_open;
    let scroll_to = t.scroll_to.take();
    if std::mem::take(&mut t.init_cursor) {
        let mut st = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
        st.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(0))));
        st.store(&ctx, id);
        t.cursor = (0, 0);
    }
    let text_w = t.text_w;
    let idle_for = t.last_edit.map(|at| at.elapsed());
    let pending_edit = ctx.input(|i| {
        i.events.iter().any(|event| match event {
            Event::Text(_) | Event::Paste(_) => true,
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                matches!(key, Key::Backspace | Key::Delete | Key::Enter | Key::Tab)
                    || (modifiers.command && matches!(key, Key::Z | Key::V | Key::X | Key::Y))
            }
            _ => false,
        })
    });
    let typing_big =
        t.text.len() > INTERACTIVE_HL_LIMIT && (pending_edit || idle_for.is_some_and(|elapsed| elapsed < HL_IDLE));
    if let Some(elapsed) = idle_for.filter(|elapsed| *elapsed < HL_IDLE) {
        ctx.request_repaint_after(HL_IDLE.saturating_sub(elapsed));
    }
    if typing_big {
        if idle_for.is_none() {
            ctx.request_repaint_after(HL_IDLE);
        }
    }

    let scroll = if wrap {
        egui::ScrollArea::vertical()
    } else {
        egui::ScrollArea::both()
    };
    let out = scroll
        .id_salt(("ed-scroll", t.uid))
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            let slot = ui.painter().add(Shape::Noop);
            let Tab {
                text,
                galley: galley_cache,
                matches,
                current,
                hl_ver,
                ..
            } = &mut *t;
            let hl_ver = *hl_ver;
            let mut layouter = |ui: &Ui, buf: &dyn TextBuffer, wrap_w: f32| -> Arc<egui::Galley> {
                let s = buf.as_str();
                let ww = if wrap { wrap_w } else { f32::INFINITY };
                let key = GalleyKey {
                    hl_ver,
                    wrap: ww.to_bits(),
                    font: font.size.to_bits(),
                    dark,
                    lang,
                    plain: typing_big || s.len() > HL_LIMIT,
                };
                if let Some(c) = galley_cache.as_ref() {
                    if c.key == key && c.galley.job.text == s {
                        return c.galley.clone();
                    }
                }
                let overlay = Overlay {
                    matches: if matches.len() > PAINT_MATCHES { &[] } else { matches },
                    current: current.clone(),
                };
                let job = editor_layout_job(lang, s, font.clone(), ww, &overlay, typing_big);
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                *galley_cache = Some(GalleyCache {
                    key,
                    galley: galley.clone(),
                });
                galley
            };
            let view_w = viewport.width();
            let width = if wrap {
                (view_w - gw).max(40.0)
            } else {
                (view_w - gw).max(text_w + 24.0)
            };
            let mut out = None;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(gw);
                let te = egui::TextEdit::multiline(text)
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .margin(Margin::symmetric(6, 2))
                    .font(font.clone())
                    .lock_focus(true)
                    .desired_width(width)
                    .min_size(egui::vec2(if wrap { 0. } else { width }, viewport.height()))
                    .layouter(&mut layouter);
                let o = te.show(ui);
                out = Some(o);
            });
            let o = out.expect("поле показано");
            if !wrap {
                // Оставляем место для каретки и полосы прокрутки в конце длинной строки.
                ui.set_min_width(gw + o.galley.size().x + 24.);
            }
            // ScrollArea считывает цель прокрутки при выходе из show_viewport.
            if let Some(ci) = scroll_to {
                let origin = o.galley_pos - egui::vec2(o.galley.rect.left(), 0.0);
                let r = o.galley.pos_from_cursor(CCursor::new(ci)).translate(origin.to_vec2());
                ui.scroll_to_rect_animation(r, Some(egui::Align::Center), egui::style::ScrollAnimation::none());
            }
            (slot, o)
        });
    let (slot, o) = out.inner;
    if want_focus {
        ctx.memory_mut(|m| m.request_focus(id));
    }
    if o.response.changed() {
        t.touched();
    }
    t.text_w = o.galley.size().x;
    if let Some(r) = &o.cursor_range {
        t.cursor = (r.primary.index.0, r.secondary.index.0);
    }
    let galley = o.galley.clone();
    let origin = o.galley_pos - egui::vec2(galley.rect.left(), 0.0);
    let clip = ui.clip_rect();
    // Текущая строка.
    let cur_rect = galley
        .pos_from_cursor(CCursor::new(t.cursor.0))
        .translate(origin.to_vec2());
    ui.painter().set(
        slot,
        Shape::rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(clip.left(), cur_rect.top()),
                egui::pos2(clip.right().max(clip.left() + 1.0), cur_rect.bottom()),
            ),
            0.0,
            theme::cursor_bg().gamma_multiply(0.4),
        ),
    );
    // Номера строк: приклеены к левому краю видимой области.
    let gutter = egui::Rect::from_min_max(
        egui::pos2(clip.left(), clip.top()),
        egui::pos2(clip.left() + gw, clip.bottom()),
    );
    let p = ui.painter().with_clip_rect(gutter);
    p.rect_filled(gutter, 0.0, theme::surface_2());
    p.line_segment(
        [gutter.right_top(), gutter.right_bottom()],
        Stroke::new(1.0, theme::border()),
    );
    let num_font = FontId::monospace(theme::fs(12.0));
    let cur_row_top = cur_rect.top();
    let mut line_no = 1usize;
    let mut new_para = true;
    for row in &galley.rows {
        let y = origin.y + row.pos.y;
        let h = row.size.y;
        if y > clip.bottom() {
            break;
        }
        if new_para && y + h >= clip.top() {
            let current =
                (y + row.pos.y.signum() * 0.0 - cur_row_top).abs() < 0.5 || (cur_row_top >= y && cur_row_top < y + h);
            p.text(
                egui::pos2(gutter.right() - 9.0, y + h / 2.0),
                Align2::RIGHT_CENTER,
                line_no.to_string(),
                num_font.clone(),
                if current { theme::text() } else { theme::text_faint() },
            );
        }
        if row.ends_with_newline {
            line_no += 1;
            new_para = true;
        } else {
            new_para = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, RawInput, Rect};

    const W: f32 = 1100.0;
    const H: f32 = 700.0;

    struct Harness {
        ctx: egui::Context,
        ed: Editor,
        events: Vec<Event2>,
        time: f64,
        width: f32,
        caret: Option<(Rect, Pos2)>,
        labels: Vec<(String, Rect)>,
    }

    impl Harness {
        fn new() -> Self {
            let ctx = egui::Context::default();
            theme::setup_fonts(&ctx);
            theme::apply(&ctx);
            Self {
                ctx,
                ed: Editor::new(Prefs::default()),
                events: Vec::new(),
                time: 0.0,
                width: W,
                caret: None,
                labels: vec![],
            }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(self.width, H))),
                events,
                time: Some(self.time),
                ..Default::default()
            };
            let ed = &mut self.ed;
            let evs = &mut self.events;
            let mut full = self.ctx.run_ui(input, |ui| {
                evs.extend(ed.show(ui));
            });
            full.textures_delta.clear();
            self.caret = None;
            self.labels.clear();
            for shape in &full.shapes {
                if let Shape::Text(txt) = &shape.shape {
                    if let Some(t) = ed.tabs.get(ed.active).filter(|t| t.text == txt.galley.job.text) {
                        let cursor = txt.galley.pos_from_cursor(CCursor::new(t.cursor.0));
                        self.caret = Some((shape.clip_rect, cursor.center() + txt.pos.to_vec2()));
                    } else if txt.galley.job.text.len() < 80 {
                        self.labels.push((
                            txt.galley.job.text.clone(),
                            Rect::from_min_size(txt.pos, txt.galley.size()),
                        ));
                    }
                }
            }
        }

        fn settle(&mut self) {
            for _ in 0..4 {
                self.frame(vec![]);
            }
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            let e = |pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            };
            self.frame(vec![e(true), e(false)]);
            self.frame(vec![]);
        }

        fn type_text(&mut self, s: &str) {
            self.frame(vec![Event::Text(s.into())]);
            self.frame(vec![]);
        }

        fn toasts(&self) -> Vec<&str> {
            self.events
                .iter()
                .filter_map(|e| match e {
                    Event2::Toast(t, _) => Some(t.as_str()),
                    _ => None,
                })
                .collect()
        }

        fn open(&mut self, path: &Path) {
            self.ed.open(path).unwrap();
            self.settle();
        }
    }

    fn file(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn open_type_and_ctrl_s_writes_to_disk() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", "первая\nвторая\n".as_bytes());
        let mut h = Harness::new();
        h.open(&p);
        assert_eq!(h.ed.tabs[0].text, "первая\nвторая\n");
        assert!(!h.ed.has_unsaved());
        h.type_text("Привет ");
        assert!(h.ed.has_unsaved(), "после набора вкладка изменена");
        assert!(h.ed.tabs[0].text.starts_with("Привет ") || h.ed.tabs[0].text.contains("Привет "));
        h.key(Key::S, Modifiers::COMMAND);
        assert!(!h.ed.has_unsaved());
        let on_disk = std::fs::read_to_string(&p).unwrap();
        assert!(on_disk.contains("Привет "), "{on_disk:?}");
        assert!(on_disk.contains("вторая"));
        assert!(h.events.contains(&Event2::Saved));
    }

    #[test]
    fn save_keeps_encoding_and_line_endings() {
        let t = tempfile::tempdir().unwrap();
        let cp: Vec<u8> = vec![0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2, 0x0D, 0x0A, 0xEC, 0xE8, 0xF0];
        let p = file(t.path(), "a.txt", &cp);
        let mut h = Harness::new();
        h.open(&p);
        assert_eq!(h.ed.tabs[0].encoding, Encoding::Windows1251);
        assert_eq!(h.ed.tabs[0].eol, Eol::CrLf);
        h.type_text("!");
        h.key(Key::S, Modifiers::COMMAND);
        let bytes = std::fs::read(&p).unwrap();
        assert!(bytes.windows(2).any(|w| w == [0x0D, 0x0A]), "CRLF сохранён: {bytes:?}");
        assert!(bytes.contains(&0xCF), "cp1251 сохранена");
    }

    #[test]
    fn unsupported_chars_block_saving_with_a_message() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", &[0xCF, 0xF0, 0xE8]);
        let mut h = Harness::new();
        h.open(&p);
        h.type_text("😀");
        h.key(Key::S, Modifiers::COMMAND);
        assert_eq!(std::fs::read(&p).unwrap(), vec![0xCF, 0xF0, 0xE8], "файл не тронут");
        assert!(h.ed.has_unsaved());
        assert!(
            h.toasts().iter().any(|t| t.contains("Windows-1251")),
            "{:?}",
            h.toasts()
        );
    }

    #[test]
    fn search_reveals_offscreen_matches_in_both_directions() {
        let dir = tempfile::tempdir().unwrap();
        for wrap in [false, true] {
            let text = format!(
                "ключ\n{}{}ключ\n{}",
                "строка\n".repeat(180),
                "abc ".repeat(140),
                "конец\n".repeat(80)
            );
            let mut h = Harness::new();
            h.width = 540.;
            h.ed.prefs.wrap = wrap;
            h.open(&file(dir.path(), "search.txt", text.as_bytes()));
            h.key(Key::F, Modifiers::COMMAND);
            h.type_text("ключ");
            for (key, modifiers, hit) in [
                (Key::Enter, Modifiers::NONE, 1),
                (Key::F3, Modifiers::SHIFT, 0),
                (Key::F3, Modifiers::NONE, 1),
            ] {
                h.key(key, modifiers);
                h.settle();
                let t = &h.ed.tabs[0];
                assert_eq!(t.current.as_ref(), Some(&t.matches[hit]));
                let (clip, pos) = h.caret.unwrap();
                assert!(
                    clip.contains(pos),
                    "wrap={wrap} match={hit} cursor={pos:?} clip={clip:?}"
                );
            }
        }
    }

    #[test]
    fn typing_search_reveals_the_only_hit_without_enter() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("{}gui_log_window: true", "комментарий\n".repeat(150));
        let mut h = Harness::new();
        h.open(&file(dir.path(), "example.yml", text.as_bytes()));
        h.key(Key::F, Modifiers::COMMAND);
        h.type_text("gui_log_window");
        h.settle();
        let t = &h.ed.tabs[0];
        assert_eq!(&t.text[t.current.clone().unwrap()], "gui_log_window");
        let (clip, pos) = h.caret.unwrap();
        assert!(clip.contains(pos));
        assert!(h.ctx.memory(|m| m.has_focus(egui::Id::unique("ed-find-query"))));
    }

    #[test]
    fn narrow_search_and_replace_controls_fit() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::new();
        h.open(&file(dir.path(), "example.txt", b"hello"));
        h.key(Key::H, Modifiers::COMMAND);
        for w in [540., 380., 740., 1100.] {
            h.width = w;
            h.settle();
            for label in ["Слово целиком", "Регулярное выражение", "Заменить всё"]
            {
                let (_, r) = h
                    .labels
                    .iter()
                    .find(|(s, _)| s == label)
                    .unwrap_or_else(|| panic!("missing {label} at {w}"));
                assert!(r.right() <= w && r.left() >= 0., "{label} at {w}: {r:?}");
            }
        }
    }

    #[test]
    fn find_replace_and_counter() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"cat dog cat bird CAT");
        let mut h = Harness::new();
        h.open(&p);
        h.key(Key::H, Modifiers::COMMAND);
        h.ed.find.opts.query = "cat".into();
        h.ed.find.opts.replace = "fox".into();
        h.settle();
        assert_eq!(h.ed.tabs[0].matches.len(), 3);
        h.ed.find.opts.case_sensitive = true;
        h.settle();
        assert_eq!(h.ed.tabs[0].matches.len(), 2);
        h.ed.replace_all(&h.ctx.clone());
        h.settle();
        assert_eq!(h.ed.tabs[0].text, "fox dog fox bird CAT");
        assert!(h.ed.has_unsaved());
        // Esc закрывает панель поиска, а не редактор.
        h.key(Key::Escape, Modifiers::NONE);
        assert!(!h.ed.find.open);
        assert!(!h.events.contains(&Event2::Leave));
    }

    #[test]
    fn replace_one_steps_through_matches() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"a-a-a");
        let mut h = Harness::new();
        h.open(&p);
        h.key(Key::H, Modifiers::COMMAND);
        h.ed.find.opts.query = "a".into();
        h.ed.find.opts.replace = "bb".into();
        h.settle();
        let ctx = h.ctx.clone();
        h.ed.replace_current(&ctx);
        h.settle();
        h.ed.replace_current(&ctx);
        h.settle();
        h.ed.replace_current(&ctx);
        h.settle();
        assert_eq!(h.ed.tabs[0].text, "bb-bb-a");
    }

    #[test]
    fn go_to_line_moves_the_cursor() {
        let t = tempfile::tempdir().unwrap();
        let text: String = (1..=50).map(|i| format!("строка {i}\n")).collect();
        let p = file(t.path(), "a.txt", text.as_bytes());
        let mut h = Harness::new();
        h.open(&p);
        h.key(Key::G, Modifiers::COMMAND);
        assert!(h.ed.goto.is_some());
        h.ed.goto.as_mut().unwrap().text = "20".into();
        h.key(Key::Enter, Modifiers::NONE);
        h.settle();
        assert!(h.ed.goto.is_none(), "панель закрылась");
        assert_eq!(h.ed.tabs[0].line_col().0, 20);
    }

    #[test]
    fn closing_a_modified_tab_asks_first() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"one");
        let q = file(t.path(), "b.txt", b"two");
        let mut h = Harness::new();
        h.open(&p);
        h.open(&q);
        assert_eq!(h.ed.tabs.len(), 2);
        h.type_text("X");
        h.key(Key::W, Modifiers::COMMAND);
        assert!(matches!(h.ed.dialog, Some(Dialog::CloseTab(1))));
        assert_eq!(h.ed.tabs.len(), 2, "вкладка пока открыта");
        // Не сохранять: вкладка закрыта, файл прежний.
        h.ed.dialog = None;
        h.ed.close_tab_now(1);
        h.settle();
        assert_eq!(std::fs::read_to_string(&q).unwrap(), "two");
        assert_eq!(h.ed.tabs.len(), 1);
        // Чистую вкладку закрывает без вопросов, и это был последний файл — выход.
        h.key(Key::W, Modifiers::COMMAND);
        assert!(h.events.contains(&Event2::Leave));
    }

    #[test]
    fn leaving_with_unsaved_tabs_asks_and_esc_leaves_clean_editor() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"one");
        let mut h = Harness::new();
        h.open(&p);
        h.type_text("X");
        h.key(Key::Escape, Modifiers::NONE);
        assert!(matches!(h.ed.dialog, Some(Dialog::Leave)));
        assert!(!h.events.contains(&Event2::Leave));
        h.ed.dialog = None;
        h.key(Key::S, Modifiers::COMMAND);
        h.key(Key::Escape, Modifiers::NONE);
        assert!(h.events.contains(&Event2::Leave));
    }

    #[test]
    fn changing_encoding_does_not_corrupt_the_file() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", "Привет, мир".as_bytes());
        let mut h = Harness::new();
        h.open(&p);
        assert_eq!(h.ed.tabs[0].encoding, Encoding::Utf8);
        // «Сохранять в…» cp1251: текст прежний, на диске — cp1251.
        h.ed.tabs[0].encoding = Encoding::Windows1251;
        h.ed.tabs[0].meta_dirty = true;
        assert!(h.ed.has_unsaved());
        h.key(Key::S, Modifiers::COMMAND);
        assert_eq!(std::fs::read(&p).unwrap()[..6], [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]);
        // «Открыть заново в UTF-8» неверно декодирует cp1251, но диск не меняется.
        h.ed.reopen(0, Encoding::Utf8);
        assert_eq!(std::fs::read(&p).unwrap()[..6], [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]);
        h.ed.reopen(0, Encoding::Windows1251);
        assert_eq!(h.ed.tabs[0].text, "Привет, мир");
        assert!(!h.ed.has_unsaved());
    }

    #[test]
    fn external_change_asks_before_overwriting() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"one");
        let mut h = Harness::new();
        h.open(&p);
        h.type_text("X");
        // Другая программа переписала файл позже.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&p, b"changed elsewhere").unwrap();
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(newer)
            .unwrap();
        h.key(Key::S, Modifiers::COMMAND);
        assert!(matches!(h.ed.dialog, Some(Dialog::External(0, _))));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "changed elsewhere");
        assert_eq!(h.ed.save_tab(0, true), Saved::Done);
        assert!(std::fs::read_to_string(&p).unwrap().contains('X'));
    }

    #[test]
    fn save_as_creates_a_new_file_and_renames_the_tab() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"data");
        let mut h = Harness::new();
        h.open(&p);
        h.key(Key::S, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(matches!(h.ed.dialog, Some(Dialog::SaveAs { .. })));
        h.ed.dialog = None;
        assert_eq!(h.ed.save_as(0, t.path().join("b.rs")), Saved::Done);
        assert_eq!(std::fs::read_to_string(t.path().join("b.rs")).unwrap(), "data");
        assert_eq!(h.ed.tabs[0].title(), "b.rs");
        assert_eq!(h.ed.tabs[0].lang, Lang::Rust);
        assert!(valid_name("a/b").is_err() && valid_name("  ").is_err() && valid_name("ok.txt").is_ok());
    }

    #[test]
    fn refuses_binary_big_and_too_many_tabs() {
        let t = tempfile::tempdir().unwrap();
        let bin = file(t.path(), "x.bin", &[0u8; 300]);
        let mut ed = Editor::new(Prefs::default());
        assert!(ed.open(&bin).unwrap_err().contains("двоичный"));
        for i in 0..MAX_TABS {
            let p = file(t.path(), &format!("f{i}.txt"), b"x");
            ed.open(&p).unwrap();
        }
        let extra = file(t.path(), "extra.txt", b"x");
        assert!(ed.open(&extra).unwrap_err().contains("максимум"));
        // Повторное открытие того же файла переключает вкладку.
        ed.open(&t.path().join("f3.txt")).unwrap();
        assert_eq!(ed.active, 3);
    }

    #[test]
    fn large_document_uses_one_plain_layout_section_and_keeps_dirty_exact() {
        let large = "x".repeat(HL_LIMIT + 1);
        let job = editor_layout_job(
            Lang::Rust,
            &large,
            FontId::monospace(13.0),
            f32::INFINITY,
            &Overlay::default(),
            false,
        );
        assert_eq!(job.text, large);
        assert_eq!(job.sections.len(), 1, "large plain text avoids per-token sections");

        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), "large.rs", b"saved");
        let mut ed = Editor::new(Prefs::default());
        ed.open(&path).unwrap();
        {
            let tab = &mut ed.tabs[0];
            tab.text.push('!');
            tab.touched();
            assert!(tab.is_dirty());
            tab.text.pop();
            tab.touched();
            assert!(!tab.is_dirty(), "equal-length restoration still checks exact contents");
        }
    }

    #[test]
    fn large_files_keep_highlighting_when_idle_and_current_match_overlay_when_plain() {
        let medium = "fn main() { let value = 42; }\n".repeat(12_000);
        assert!(medium.len() > INTERACTIVE_HL_LIMIT && medium.len() < HL_LIMIT);
        let highlighted = editor_layout_job(
            Lang::Rust,
            &medium,
            FontId::monospace(13.0),
            f32::INFINITY,
            &Overlay::default(),
            false,
        );
        assert!(
            highlighted.sections.len() > 1,
            "idle medium files retain syntax coloring"
        );

        let hit = 2..4;
        let overlay = Overlay {
            matches: std::slice::from_ref(&hit),
            current: Some(hit.clone()),
        };
        let plain = editor_layout_job(
            Lang::Rust,
            "abcdef",
            FontId::monospace(13.0),
            f32::INFINITY,
            &overlay,
            true,
        );
        assert_eq!(plain.text, "abcdef");
        assert_eq!(plain.sections.len(), 3);
        assert_ne!(plain.sections[1].format.background, egui::Color32::TRANSPARENT);
    }

    #[test]
    fn cursor_tracks_inserts_and_replaced_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), "cursor.txt", b"abc");
        let mut ed = Editor::new(Prefs::default());
        ed.open(&path).unwrap();
        let tab = &mut ed.tabs[0];
        tab.cursor = (3, 3);
        assert_eq!(tab.line_col(), (1, 4));
        tab.text.insert_str(3, "я");
        tab.cursor = (4, 4);
        tab.touched();
        assert_eq!(tab.line_col(), (1, 5));
        tab.text.insert(5, '\n');
        tab.cursor = (5, 5);
        tab.touched();
        assert_eq!(tab.line_col(), (2, 1));
        tab.text = "abcdef".into();
        tab.cursor = (6, 6);
        tab.touched();
        assert_eq!(tab.line_col(), (1, 7));
    }

    #[test]
    fn tab_key_inserts_four_spaces_or_a_tab_character() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"");
        let mut h = Harness::new();
        h.open(&p);
        h.key(Key::Tab, Modifiers::NONE);
        assert_eq!(h.ed.tabs[0].text, "    ");
        h.ed.prefs.tab_char = true;
        h.key(Key::Tab, Modifiers::NONE);
        assert!(h.ed.tabs[0].text.ends_with('\t'), "{:?}", h.ed.tabs[0].text);
    }

    #[test]
    fn ctrl_z_undoes_typing_inside_the_editor() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "a.txt", b"base");
        let mut h = Harness::new();
        h.open(&p);
        h.type_text("XYZ");
        assert!(h.ed.tabs[0].text.contains("XYZ"));
        // Дать отменяльщику отделить правку от начального состояния.
        h.time += 2.0;
        h.frame(vec![]);
        h.key(Key::Z, Modifiers::COMMAND);
        assert!(!h.ed.tabs[0].text.contains("XYZ"), "{:?}", h.ed.tabs[0].text);
        assert!(!h.ed.has_unsaved(), "вернулись к сохранённому тексту");
    }

    /// Для замера: `cargo test --release -p strela -- --ignored --nocapture big_file`.
    #[test]
    #[ignore]
    fn big_file_frame_time_stays_small() {
        use std::time::Instant;
        let t = tempfile::tempdir().unwrap();
        let line = "fn main() { let s = \"строка текста\"; // комментарий 12345\n";
        let text: String = line.repeat(3 * 1024 * 1024 / line.len());
        let p = file(t.path(), "big.rs", text.as_bytes());
        let mut h = Harness::new();
        let s = Instant::now();
        h.ed.open(&p).unwrap();
        h.settle();
        eprintln!("открытие и первые кадры (3 МБ): {:?}", s.elapsed());
        let s = Instant::now();
        for _ in 0..20 {
            h.frame(vec![]);
        }
        let per = s.elapsed() / 20;
        eprintln!("кадр без правок: {per:?}");
        assert!(per < std::time::Duration::from_millis(40), "кадр {per:?}");
        let s = Instant::now();
        h.type_text("x");
        let typed = s.elapsed();
        eprintln!("кадр с набором символа: {typed:?}");
        assert!(typed < std::time::Duration::from_millis(250), "набор в 3 МБ: {typed:?}");
        // Файл чуть меньше предела подсветки: правка с полной подсветкой синтаксиса.
        let hl_text: String = line.repeat(900_000 / line.len());
        let hp = file(t.path(), "hl.rs", hl_text.as_bytes());
        h.ed.open(&hp).unwrap();
        h.settle();
        let s = Instant::now();
        h.type_text("y");
        let typed = s.elapsed();
        eprintln!("кадр с набором символа (900 КБ, временно без подсветки): {typed:?}");
        assert!(
            typed < std::time::Duration::from_millis(250),
            "набор в 900 КБ: {typed:?}"
        );
        let s = Instant::now();
        h.key(Key::F, Modifiers::COMMAND);
        h.ed.find.opts.query = "комментарий".into();
        h.frame(vec![]);
        eprintln!("поиск по 3 МБ: {:?}", s.elapsed());
    }
}
