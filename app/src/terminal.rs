//! Встроенный терминал внизу панели (кнопка «cmd» в подвале, Ctrl+`).
//!
//! Оболочка — PowerShell 7 (`pwsh.exe`), если его нет — Windows PowerShell 5.
//! Работает через псевдоконсоль (ConPTY на Windows, pty на Linux), экран
//! разбирает `vt100`. Дочерний процесс наследует права Стрелы: если она запущена
//! от имени администратора, терминал тоже администраторский.

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use egui::{Color32, Event, FontId, Key, Modifiers, Rect, Sense, Stroke, Ui};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

use crate::theme;

/// Строк в истории прокрутки.
const SCROLLBACK: usize = 5000;

/// Какую оболочку запускать.
#[derive(Clone, Debug)]
pub struct Shell {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Как назвать в заголовке.
    pub label: String,
}

/// PowerShell 7, если установлен, иначе Windows PowerShell 5.
#[cfg(windows)]
pub fn pick_shell() -> Shell {
    let ps7 = find_in_path("pwsh.exe").or_else(|| {
        let mut c = Vec::new();
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some(p) = std::env::var_os(var) {
                c.push(PathBuf::from(p).join(r"PowerShell\7\pwsh.exe"));
            }
        }
        if let Some(p) = std::env::var_os("LOCALAPPDATA") {
            c.push(PathBuf::from(p).join(r"Microsoft\WindowsApps\pwsh.exe"));
        }
        c.into_iter().find(|p| p.is_file())
    });
    match ps7 {
        Some(program) => Shell {
            program,
            args: vec!["-NoLogo".into()],
            label: "PowerShell 7".into(),
        },
        None => Shell {
            program: find_in_path("powershell.exe").unwrap_or_else(|| "powershell.exe".into()),
            args: vec!["-NoLogo".into()],
            label: "Windows PowerShell".into(),
        },
    }
}

/// Не на Windows (сборка для проверок и скриншотов): pwsh, если есть, иначе $SHELL.
#[cfg(not(windows))]
pub fn pick_shell() -> Shell {
    if let Some(program) = find_in_path("pwsh") {
        return Shell {
            program,
            args: vec!["-NoLogo".into()],
            label: "PowerShell 7".into(),
        };
    }
    let program = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "/bin/sh".into());
    let label = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sh".into());
    Shell {
        program,
        args: Vec::new(),
        label,
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Состояние одного сеанса ConPTY. Храним только префикс запроса, без копии входного буфера.
/// В unhandled_csi параметры уже нормализованы, а ESC внутри OSC/DCS может начать новый CSI.
#[derive(Default, Clone, Copy)]
enum ReplyScanner {
    #[default]
    Ground,
    Escape,
    Csi,
    Csi6,
    Csi0,
    ControlString {
        osc: bool,
        escape: bool,
    },
}

impl ReplyScanner {
    fn process(&mut self, parser: &mut vt100::Parser, chunk: &[u8]) -> Vec<u8> {
        use ReplyScanner::*;

        let mut out = Vec::new();
        let mut parsed = 0;
        for (i, &byte) in chunk.iter().enumerate() {
            *self = match (*self, byte) {
                (Ground, 0x1b) => Escape,
                (Ground, _) => continue,
                // CAN и SUB прерывают команду. OSC завершается BEL или ST, DCS — только ST.
                (_, 0x18 | 0x1a) => Ground,
                (ControlString { osc: true, .. }, 0x07) | (ControlString { escape: true, .. }, b'\\') => Ground,
                (ControlString { osc, .. }, _) => ControlString {
                    osc,
                    escape: byte == 0x1b,
                },
                (_, 0x1b) => Escape,
                (Escape, b']' | b'P') => ControlString {
                    osc: byte == b']',
                    escape: false,
                },
                (Escape, b'[') => Csi,
                (Csi, b'6') => Csi6,
                (Csi, b'0') => Csi0,
                (Csi | Csi0, b'c') => {
                    out.extend_from_slice(b"\x1b[?1;2c");
                    Ground
                }
                (Csi6, b'n') => {
                    // Только DSR требует остановить VT-парсер до последующего текста.
                    parser.process(&chunk[parsed..=i]);
                    parsed = i + 1;
                    let (row, col) = parser.screen().cursor_position();
                    write!(out, "\x1b[{};{}R", row + 1, col + 1).expect("запись в Vec");
                    Ground
                }
                _ => Ground,
            };
        }
        if parsed < chunk.len() {
            parser.process(&chunk[parsed..]);
        }
        out
    }
}

/// Позиция на экране (строка, столбец) в видимой области.
type Pos = (u16, u16);

pub struct Terminal {
    parser: Arc<Mutex<vt100::Parser>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    exited: Arc<AtomicBool>,
    pub shell: Shell,
    pub cwd: PathBuf,
    pub elevated: bool,
    size: (u16, u16),
    /// Насколько строк прокручено назад (0 — живой экран).
    scroll: usize,
    wheel: f32,
    sel: Option<(Pos, Pos)>,
}

impl Terminal {
    /// Запускает оболочку в папке `cwd`. `repaint` зовётся из фонового потока,
    /// когда пришёл новый вывод.
    pub fn spawn(cwd: &Path, repaint: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        Self::spawn_shell(pick_shell(), cwd, repaint)
    }

    pub fn spawn_shell(shell: Shell, cwd: &Path, repaint: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        Self::start(shell, cwd, repaint).map_err(|e| e.to_string())
    }

    fn start(
        shell: Shell,
        cwd: &Path,
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let (rows, cols) = (24u16, 80u16);
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;
        let mut cmd = CommandBuilder::new(&shell.program);
        cmd.args(&shell.args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("{}: {e}", shell.label))?;
        drop(pair.slave);
        let master = pair.master;
        let mut reader = master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(master.take_writer().map_err(|e| e.to_string())?));
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            NonZeroU16::new(rows).unwrap(),
            NonZeroU16::new(cols).unwrap(),
            SCROLLBACK,
        )));
        let exited = Arc::new(AtomicBool::new(false));
        {
            let (parser, writer, exited) = (parser.clone(), writer.clone(), exited.clone());
            std::thread::Builder::new()
                .name("strela-terminal".into())
                .spawn(move || {
                    let mut scanner = ReplyScanner::default();
                    let mut buf = vec![0u8; 16 * 1024];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let answer = scanner.process(&mut parser.lock().unwrap(), &buf[..n]);
                                if !answer.is_empty() {
                                    let mut w = writer.lock().unwrap();
                                    let _ = w.write_all(&answer);
                                    let _ = w.flush();
                                }
                                repaint();
                            }
                        }
                    }
                    exited.store(true, Ordering::Relaxed);
                    repaint();
                })?;
        }
        Ok(Self {
            parser,
            writer,
            master,
            child,
            exited,
            shell,
            cwd: cwd.to_path_buf(),
            elevated: strela_core::sys::is_elevated(),
            size: (rows, cols),
            scroll: 0,
            wheel: 0.0,
            sel: None,
        })
    }

    /// Оболочка завершилась (например, набрали `exit`).
    pub fn has_exited(&mut self) -> bool {
        self.exited.load(Ordering::Relaxed) || matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut w = self.writer.lock().unwrap();
        let _ = w.write_all(bytes);
        let _ = w.flush();
    }

    /// Текст живого экрана (для проверок).
    #[cfg(test)]
    pub fn contents(&self) -> String {
        self.parser.lock().unwrap().screen().contents()
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        if (rows, cols) == self.size || rows == 0 || cols == 0 {
            return;
        }
        self.size = (rows, cols);
        self.sel = None;
        self.parser
            .lock()
            .unwrap()
            .set_size(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap());
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    fn selected_text(&self) -> Option<String> {
        let ((r0, c0), (r1, c1)) = self.sel?;
        let ((r0, c0), (r1, c1)) = if (r0, c0) <= (r1, c1) {
            ((r0, c0), (r1, c1))
        } else {
            ((r1, c1), (r0, c0))
        };
        let p = self.parser.lock().unwrap();
        let t = p.screen().contents_between(r0, c0, r1, c1 + 1);
        (!t.is_empty()).then_some(t)
    }

    /// Обрабатывает ввод с клавиатуры, пока терминал в фокусе. Забирает события
    /// из ввода egui, чтобы горячие клавиши Стрелы их не видели. Ctrl+` оставляет.
    pub fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input_mut(|i| {
            let mut taken = Vec::new();
            i.events.retain(|e| {
                let keep = matches!(
                    e,
                    Event::Key { key: Key::Backtick, modifiers, .. } if modifiers.command
                );
                let take = !keep
                    && matches!(
                        e,
                        Event::Text(_) | Event::Key { .. } | Event::Paste(_) | Event::Copy | Event::Cut
                    );
                if take {
                    taken.push(e.clone());
                }
                !take
            });
            taken
        });
        let (app_cursor, bracketed) = {
            let p = self.parser.lock().unwrap();
            (p.screen().application_cursor(), p.screen().bracketed_paste())
        };
        let mut out = Vec::new();
        for e in events {
            match e {
                Event::Copy => match self.selected_text() {
                    Some(t) => {
                        ctx.copy_text(t);
                        self.sel = None;
                    }
                    None => out.push(0x03),
                },
                Event::Cut => out.push(0x18),
                Event::Paste(s) => append_paste(&mut out, &s, bracketed),
                Event::Text(t) => out.extend_from_slice(t.as_bytes()),
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if key == Key::C && modifiers.command && modifiers.shift {
                        if let Some(t) = self.selected_text() {
                            ctx.copy_text(t);
                        }
                        continue;
                    }
                    out.extend(key_bytes(key, modifiers, app_cursor));
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            // Ввод возвращает к живому экрану.
            self.scroll = 0;
            self.sel = None;
            self.parser.lock().unwrap().screen_mut().set_scrollback(0);
            self.write(&out);
        }
    }

    /// Рисует терминал в `rect`. Возвращает, что сделал пользователь мышью.
    pub fn ui(&mut self, ui: &mut Ui, rect: Rect, salt: usize, focused: bool) -> TermResponse {
        use egui_phosphor::regular as ic;
        let mut res = TermResponse::default();
        let painter = ui.painter_at(rect);
        let bg = Color32::from_rgb(0x12, 0x13, 0x16);
        painter.rect_filled(rect, 10.0, bg);
        let border = if focused {
            theme::accent().gamma_multiply(0.65)
        } else {
            theme::border()
        };
        painter.rect_stroke(rect, 10.0, Stroke::new(1.0, border), egui::StrokeKind::Inside);

        // Заголовок: оболочка, папка, «Администратор», закрыть.
        let head_h = theme::fs(24.0);
        let head = Rect::from_min_size(rect.min, egui::vec2(rect.width(), head_h));
        let small = FontId::proportional(theme::fs(11.5));
        let mut x = head.left() + 10.0;
        let y = head.center().y;
        let iconf = FontId::new(theme::fs(13.0), theme::icons());
        let put = |x: &mut f32, text: &str, font: &FontId, color: Color32| {
            let g = painter.layout_no_wrap(text.to_string(), font.clone(), color);
            painter.galley(egui::pos2(*x, y - g.size().y / 2.0), g.clone(), color);
            *x += g.size().x + 6.0;
        };
        put(&mut x, ic::TERMINAL_WINDOW, &iconf, theme::text());
        put(&mut x, &self.shell.label, &small, theme::text());
        x += 4.0;
        if self.elevated {
            put(&mut x, ic::SHIELD_CHECK, &iconf, theme::danger());
            put(&mut x, "Администратор", &small, theme::danger());
            x += 4.0;
        }
        let close = Rect::from_center_size(egui::pos2(head.right() - 16.0, y), egui::vec2(22.0, 20.0));
        let cwd = self.cwd.display().to_string();
        let max_w = (close.left() - 8.0 - x).max(0.0);
        let g = painter.layout(cwd, small.clone(), theme::text_dim(), f32::INFINITY);
        if g.size().x <= max_w {
            painter.galley(egui::pos2(x, y - g.size().y / 2.0), g, theme::text_dim());
        }
        let cr = ui
            .interact(close, egui::Id::unique(("term-close", salt)), Sense::click())
            .on_hover_text("Закрыть терминал (Ctrl+`)");
        let cc = if cr.hovered() { theme::text() } else { theme::text_dim() };
        painter.text(
            close.center(),
            egui::Align2::CENTER_CENTER,
            ic::X,
            FontId::new(theme::fs(13.0), theme::icons()),
            cc,
        );
        if cr.clicked() {
            res.close = true;
        }
        painter.line_segment(
            [head.left_bottom(), head.right_bottom()],
            Stroke::new(1.0, theme::border()),
        );

        // Сетка символов.
        let font = FontId::monospace(theme::fs(12.5));
        let (cw, chh) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let grid = Rect::from_min_max(
            egui::pos2(rect.left() + 8.0, head.bottom() + 4.0),
            egui::pos2(rect.right() - 8.0, rect.bottom() - 6.0),
        );
        let rows = ((grid.height() / chh).floor() as u16).max(2);
        let cols = ((grid.width() / cw).floor() as u16).max(10);
        self.resize(rows, cols);

        let resp = ui.interact(grid, egui::Id::unique(("term-grid", salt)), Sense::click_and_drag());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        let to_cell = |p: egui::Pos2| -> Pos {
            let r = ((p.y - grid.top()) / chh).floor().clamp(0.0, rows as f32 - 1.0) as u16;
            let c = ((p.x - grid.left()) / cw).floor().clamp(0.0, cols as f32 - 1.0) as u16;
            (r, c)
        };
        if resp.drag_started() {
            if let Some(p) = resp.interact_pointer_pos() {
                let c = to_cell(p);
                self.sel = Some((c, c));
            }
        }
        if resp.dragged() {
            if let (Some(p), Some((a, _))) = (resp.interact_pointer_pos(), self.sel) {
                self.sel = Some((a, to_cell(p)));
            }
        }
        if resp.clicked() {
            self.sel = None;
        }
        if resp.clicked() || resp.drag_started() || cr.clicked() {
            res.focus = true;
        }
        // Правый щелчок: есть выделение — копировать, нет — вставить (как в консоли Windows).
        if resp.secondary_clicked() {
            res.focus = true;
            if let Some(t) = self.selected_text() {
                ui.ctx().copy_text(t);
                self.sel = None;
            } else {
                res.paste = true;
            }
        }
        if resp.clicked_elsewhere() {
            res.blur = true;
        }
        if resp.hovered() {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            if dy != 0.0 {
                self.wheel += dy / chh;
                let lines = self.wheel.trunc();
                if lines != 0.0 {
                    self.wheel -= lines;
                    let want = (self.scroll as i64 + lines as i64).max(0) as usize;
                    let mut p = self.parser.lock().unwrap();
                    p.screen_mut().set_scrollback(want);
                    self.scroll = p.screen().scrollback();
                    self.sel = None;
                }
            }
        }

        let p = self.parser.lock().unwrap();
        let screen = p.screen();
        let sel = self.sel.map(|(a, b)| if a <= b { (a, b) } else { (b, a) });
        let in_sel = |r: u16, c: u16| sel.is_some_and(|(a, b)| (r, c) >= a && (r, c) <= b);
        let default_fg = Color32::from_rgb(0xCC, 0xCC, 0xCC);
        for r in 0..rows {
            let y = grid.top() + r as f32 * chh;
            let mut c = 0u16;
            while c < cols {
                let Some(cell) = screen.cell(r, c) else { break };
                if cell.is_wide_continuation() {
                    c += 1;
                    continue;
                }
                let start = c;
                let attrs = Attrs::of(cell);
                let wide = cell.is_wide();
                let mut text = String::new();
                let selected = in_sel(r, c);
                loop {
                    let Some(cell) = screen.cell(r, c) else { break };
                    if c != start && (Attrs::of(cell) != attrs || cell.is_wide() || in_sel(r, c) != selected) {
                        break;
                    }
                    if cell.has_contents() {
                        text.push_str(cell.contents());
                    } else {
                        text.push(' ');
                    }
                    c += if cell.is_wide() { 2 } else { 1 };
                    if wide || c >= cols {
                        break;
                    }
                }
                let (mut fg, mut bgc) = (color(attrs.fg, default_fg), color(attrs.bg, Color32::TRANSPARENT));
                if attrs.bold {
                    if let vt100::Color::Idx(i) = attrs.fg {
                        if i < 8 {
                            fg = color(vt100::Color::Idx(i + 8), default_fg);
                        }
                    }
                }
                if attrs.inverse {
                    let b = if bgc == Color32::TRANSPARENT { bg } else { bgc };
                    (fg, bgc) = (b, fg);
                }
                if selected {
                    bgc = theme::accent().gamma_multiply(0.45);
                }
                let x0 = grid.left() + start as f32 * cw;
                let w = (c - start) as f32 * cw;
                if bgc != Color32::TRANSPARENT {
                    painter.rect_filled(Rect::from_min_size(egui::pos2(x0, y), egui::vec2(w, chh)), 0.0, bgc);
                }
                if !text.trim().is_empty() {
                    painter.text(egui::pos2(x0, y), egui::Align2::LEFT_TOP, &text, font.clone(), fg);
                }
                if attrs.underline {
                    painter.line_segment(
                        [egui::pos2(x0, y + chh - 1.5), egui::pos2(x0 + w, y + chh - 1.5)],
                        Stroke::new(1.0, fg),
                    );
                }
            }
        }
        // Курсор.
        if self.scroll == 0 && !screen.hide_cursor() {
            let (r, c) = screen.cursor_position();
            if r < rows && c < cols {
                let cur = Rect::from_min_size(
                    egui::pos2(grid.left() + c as f32 * cw, grid.top() + r as f32 * chh),
                    egui::vec2(cw, chh),
                );
                if focused {
                    painter.rect_filled(cur, 1.0, theme::accent().gamma_multiply(0.7));
                } else {
                    painter.rect_stroke(cur, 1.0, Stroke::new(1.0, theme::text_dim()), egui::StrokeKind::Inside);
                }
            }
        }
        if self.scroll > 0 {
            let t = format!("↑ {} строк · колесо вниз или любая клавиша — к концу", self.scroll);
            painter.text(
                egui::pos2(grid.right(), grid.top()),
                egui::Align2::RIGHT_TOP,
                t,
                small,
                theme::accent(),
            );
        }
        res
    }

    /// Вставить текст (правый щелчок без выделения).
    pub fn paste(&mut self, text: &str) {
        let bracketed = self.parser.lock().unwrap().screen().bracketed_paste();
        let mut out = Vec::new();
        // Правый щелчок не должен отправлять скопированную команду по завершающему Enter.
        append_paste(&mut out, text.trim_end_matches(['\r', '\n']), bracketed);
        self.write(&out);
    }
}

fn append_paste(out: &mut Vec<u8>, text: &str, bracketed: bool) {
    if text.is_empty() {
        return;
    }
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
    }
    out.extend_from_slice(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes());
    if bracketed {
        out.extend_from_slice(b"\x1b[201~");
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[derive(Default)]
pub struct TermResponse {
    pub close: bool,
    pub focus: bool,
    pub blur: bool,
    pub paste: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Attrs {
    fg: vt100::Color,
    bg: vt100::Color,
    bold: bool,
    underline: bool,
    inverse: bool,
}

impl Attrs {
    fn of(c: &vt100::Cell) -> Self {
        Self {
            fg: c.fgcolor(),
            bg: c.bgcolor(),
            bold: c.bold(),
            underline: c.underline(),
            inverse: c.inverse(),
        }
    }
}

/// Палитра Campbell (как в Windows Terminal) + стандартные 256 цветов xterm.
fn color(c: vt100::Color, default: Color32) -> Color32 {
    const BASE: [(u8, u8, u8); 16] = [
        (0x0C, 0x0C, 0x0C),
        (0xC5, 0x0F, 0x1F),
        (0x13, 0xA1, 0x0E),
        (0xC1, 0x9C, 0x00),
        (0x00, 0x37, 0xDA),
        (0x88, 0x17, 0x98),
        (0x3A, 0x96, 0xDD),
        (0xCC, 0xCC, 0xCC),
        (0x76, 0x76, 0x76),
        (0xE7, 0x48, 0x56),
        (0x16, 0xC6, 0x0C),
        (0xF9, 0xF1, 0xA5),
        (0x3B, 0x78, 0xFF),
        (0xB4, 0x00, 0x9E),
        (0x61, 0xD6, 0xD6),
        (0xF2, 0xF2, 0xF2),
    ];
    match c {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(i) if i < 16 => {
            let (r, g, b) = BASE[i as usize];
            Color32::from_rgb(r, g, b)
        }
        vt100::Color::Idx(i) if i < 232 => {
            let i = i - 16;
            let v = |x: u8| if x == 0 { 0 } else { 55 + x * 40 };
            Color32::from_rgb(v(i / 36), v((i / 6) % 6), v(i % 6))
        }
        vt100::Color::Idx(i) => {
            let g = 8 + (i - 232) * 10;
            Color32::from_rgb(g, g, g)
        }
    }
}

/// Байты, которые терминал шлёт программе на нажатие клавиши (как xterm /
/// Windows Terminal). Печатные символы приходят отдельно, событием Text.
pub fn key_bytes(key: Key, m: Modifiers, app_cursor: bool) -> Vec<u8> {
    let ctrl = m.ctrl || m.command;
    let modcode = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * ctrl as u8;
    let csi_letter = |ch: char| -> Vec<u8> {
        if modcode > 1 {
            format!("\x1b[1;{modcode}{ch}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{ch}").into_bytes()
        } else {
            format!("\x1b[{ch}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modcode > 1 {
            format!("\x1b[{n};{modcode}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let ss3 = |ch: char| -> Vec<u8> {
        if modcode > 1 {
            format!("\x1b[1;{modcode}{ch}").into_bytes()
        } else {
            format!("\x1bO{ch}").into_bytes()
        }
    };
    match key {
        Key::Enter => b"\r".to_vec(),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Backspace if ctrl => vec![0x08],
        Key::Backspace => vec![0x7f],
        Key::Escape => vec![0x1b],
        Key::ArrowUp => csi_letter('A'),
        Key::ArrowDown => csi_letter('B'),
        Key::ArrowRight => csi_letter('C'),
        Key::ArrowLeft => csi_letter('D'),
        Key::Home => csi_letter('H'),
        Key::End => csi_letter('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => ss3('P'),
        Key::F2 => ss3('Q'),
        Key::F3 => ss3('R'),
        Key::F4 => ss3('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        Key::Space if ctrl => vec![0],
        _ if ctrl && !m.alt => {
            // Ctrl+буква → управляющий символ (Ctrl+C = 0x03 и т. д.).
            let name = key.name();
            let b = name.as_bytes();
            if b.len() == 1 && b[0].is_ascii_alphabetic() {
                vec![b[0].to_ascii_uppercase() & 0x1f]
            } else {
                match key {
                    Key::OpenBracket => vec![0x1b],
                    Key::Backslash => vec![0x1c],
                    Key::CloseBracket => vec![0x1d],
                    _ => Vec::new(),
                }
            }
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_keeps_unicode_and_frames_multiline_text_once() {
        let mut bytes = Vec::new();
        append_paste(&mut bytes, "Привет 👋\r\nмир\n", true);
        assert_eq!(bytes, "\x1b[200~Привет 👋\rмир\r\x1b[201~".as_bytes());
        bytes.clear();
        append_paste(&mut bytes, "", true);
        append_paste(&mut bytes, "Ёж\nтест", false);
        assert_eq!(bytes, "Ёж\rтест".as_bytes());
    }

    #[test]
    fn keys_map_like_xterm() {
        let none = Modifiers::NONE;
        assert_eq!(key_bytes(Key::Enter, none, false), b"\r");
        assert_eq!(key_bytes(Key::Backspace, none, false), b"\x7f");
        assert_eq!(key_bytes(Key::ArrowUp, none, false), b"\x1b[A");
        assert_eq!(key_bytes(Key::ArrowUp, none, true), b"\x1bOA");
        assert_eq!(key_bytes(Key::ArrowLeft, Modifiers::CTRL, false), b"\x1b[1;5D");
        assert_eq!(key_bytes(Key::C, Modifiers::CTRL, false), vec![3]);
        assert_eq!(key_bytes(Key::Delete, none, false), b"\x1b[3~");
        assert_eq!(key_bytes(Key::F5, none, false), b"\x1b[15~");
        assert_eq!(key_bytes(Key::Tab, Modifiers::SHIFT, false), b"\x1b[Z");
        assert!(key_bytes(Key::A, none, false).is_empty());
    }

    // Один экземпляр парсера на сеанс, каждый срез соответствует одному read().
    fn exchange(chunks: &[&[u8]]) -> (Vec<Vec<u8>>, String) {
        let mut parser = vt100::Parser::default();
        let mut scanner = ReplyScanner::default();
        let answers = chunks.iter().map(|chunk| scanner.process(&mut parser, chunk)).collect();
        (answers, parser.screen().contents())
    }

    const CPR: &[u8] = b"\x1b[1;1R";
    const DA1: &[u8] = b"\x1b[?1;2c";
    const QUERIES: [(&[u8], &[u8]); 3] = [(b"\x1b[6n", CPR), (b"\x1b[c", DA1), (b"\x1b[0c", DA1)];

    #[test]
    fn replies_at_all_eight_split_points() {
        let mut failures = Vec::new();
        for (query, expected) in QUERIES {
            for split in 1..query.len() {
                let (first, last) = query.split_at(split);
                if exchange(&[first, last]).0 != [b"".as_slice(), expected] {
                    failures.push((query, split));
                }
            }
        }
        assert!(failures.is_empty(), "потерянные запросы и границы: {failures:?}");
    }

    #[test]
    fn replies_byte_by_byte() {
        let chunks = b"\x1b[c\x1b[6n\x1b[0c".chunks(1).collect::<Vec<_>>();
        let empty = b"".as_slice();
        assert_eq!(
            exchange(&chunks).0,
            [empty, empty, DA1, empty, empty, empty, CPR, empty, empty, empty, DA1]
        );
    }

    #[test]
    fn replies_keep_order_within_one_read() {
        assert_eq!(
            exchange(&[b"\x1b[c\x1b[6n\x1b[0c\x1b[6n"]).0[0],
            [DA1, CPR, DA1, CPR].concat()
        );
    }

    #[test]
    fn replies_do_not_replay_after_empty_or_unrelated_reads() {
        for (query, expected) in QUERIES {
            assert_eq!(exchange(&[query, b"", b"n0c", b"hello"]).0, [expected, b"", b"", b""]);
        }
    }

    #[test]
    fn replies_survive_empty_reads() {
        assert_eq!(
            exchange(&[b"\x1b[6", b"", b"n", b"n"]).0,
            [b"".as_slice(), b"", CPR, b""]
        );
    }

    #[test]
    fn replies_ignore_other_commands() {
        assert!(exchange(&[b"\x1b[5n\x1b[?6n\x1b[>c\x1b[00c\x1b[6;1n\x1b[2J\x1b[1;1H"]).0[0].is_empty());
    }

    #[test]
    fn replies_recover_from_interrupted_prefixes() {
        let (answers, text) = exchange(&[b"\x1b[6\x18n\x1b[0\x1b", b"[c\x1b\x1b[6n"]);
        // После CAN буква n — обычный текст и сдвигает курсор.
        assert_eq!(text, "n");
        assert_eq!(answers, [Vec::new(), b"\x1b[?1;2c\x1b[1;2R".to_vec()]);
    }

    #[test]
    fn replies_do_not_coalesce_repeated_queries() {
        for (query, expected) in QUERIES {
            assert_eq!(exchange(&[&query.repeat(3)]).0[0], expected.repeat(3));
        }
    }

    #[test]
    fn replies_use_position_before_trailing_text() {
        let (answers, text) = exchange(&[b"abc\x1b[6nxyz"]);
        assert_eq!(answers[0], b"\x1b[1;4R");
        assert_eq!(text, "abcxyz");
    }

    #[test]
    fn replies_use_each_cursor_position() {
        let (answers, _) = exchange(&[b"\x1b[5;10H\x1b[6n\x1b[c\r\nabc\x1b[6n\x1b[H"]);
        assert_eq!(answers[0], b"\x1b[5;10R\x1b[?1;2c\x1b[6;4R");
    }

    #[test]
    fn replies_preserve_text_and_order_across_every_read_boundary() {
        let input = "Я\x1b[cа\x1b[6n\x1b[0cб\x1b[6n!".as_bytes();
        for split in 0..=input.len() {
            let (first, last) = input.split_at(split);
            let (answers, text) = exchange(&[first, last]);
            assert_eq!(
                answers.concat(),
                b"\x1b[?1;2c\x1b[1;3R\x1b[?1;2c\x1b[1;4R",
                "split {split}"
            );
            assert_eq!(text, "Яаб!", "split {split}");
        }
    }

    #[test]
    fn replies_ignore_queries_inside_control_strings() {
        for payload in [
            b"\x1b]0;title\x1b[6n\x1b[c\x07".as_slice(),
            b"\x1b]2;title\x1b[0c\x1b\\",
            b"\x1bPqdata\x1b[c\x07\x1b[6n\x1b\\",
        ] {
            assert_eq!(exchange(&[payload, b"\x1b[c"]).0, [b"".as_slice(), DA1]);
            let mut chunks = payload.chunks(1).collect::<Vec<_>>();
            chunks.push(b"\x1b[c");
            // Разрываем и сам запрос внутри строки, и завершающий ST.
            for split in 1..payload.len() {
                let (a, b) = payload.split_at(split);
                assert_eq!(exchange(&[a, b, b"\x1b[c"]).0, [b"".as_slice(), b"", DA1]);
            }
            assert_eq!(exchange(&chunks).0.concat(), DA1);
        }
    }

    /// Настоящая оболочка в псевдоконсоли: команда выполняется в нужной папке.
    #[test]
    fn shell_runs_command_in_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("strela-marker.txt"), "x").unwrap();
        let mut t = Terminal::spawn(dir.path(), || {}).expect("spawn shell");
        let cmd: &[u8] = if cfg!(windows) { b"dir\r" } else { b"ls\r" };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
        let mut sent = false;
        loop {
            let text = t.contents();
            if !sent && !text.trim().is_empty() {
                t.write(cmd);
                sent = true;
            }
            if sent && text.contains("strela-marker.txt") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "нет вывода оболочки {:?}:\n{text}",
                t.shell
            );
            assert!(!t.has_exited(), "оболочка завершилась:\n{text}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        t.write(b"exit\r");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !t.has_exited() {
            assert!(std::time::Instant::now() < deadline, "exit не закрыл оболочку");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
