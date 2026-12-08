//! Состояние файловой панели без привязки к GUI: содержимое, курсор,
//! отметки, фильтр, сортировка, история. Чтение каталога делает вызывающий
//! (обычно в фоновом потоке) через `begin_load` / `finish_load`.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::drives;
use crate::listing::{list_dir, sort_entries, Entry, SortKey};

pub struct LoadRequest {
    pub token: u64,
    pub path: PathBuf,
    pub show_hidden: bool,
}

pub struct LoadResult {
    pub token: u64,
    pub path: PathBuf,
    pub entries: io::Result<Vec<Entry>>,
    pub space: (Option<u64>, Option<u64>),
}

impl LoadRequest {
    /// Выполнить чтение (в любом потоке).
    pub fn run(self) -> LoadResult {
        let entries = list_dir(&self.path, self.show_hidden);
        let space = drives::space(&self.path);
        LoadResult {
            token: self.token,
            path: self.path,
            entries,
            space,
        }
    }
}

pub struct PanelModel {
    pub path: PathBuf,
    entries: Vec<Entry>,
    view: Vec<usize>,
    pub cursor: usize,
    pub marked: HashSet<PathBuf>,
    pub sort: SortKey,
    pub desc: bool,
    pub filter: String,
    pub error: Option<String>,
    pub space: (Option<u64>, Option<u64>),
    pub show_hidden: bool,
    pub loading: bool,
    history: Vec<PathBuf>,
    hist_pos: usize,
    token: u64,
    pending_select: Option<String>,
    typeahead: String,
    typeahead_at: f64,
}

fn parent_entry(parent: &Path) -> Entry {
    Entry {
        name: "..".into(),
        path: parent.to_path_buf(),
        is_dir: true,
        size: 0,
        modified: None,
        hidden: false,
        ext: String::new(),
    }
}

impl PanelModel {
    pub fn new(path: PathBuf, show_hidden: bool) -> Self {
        Self {
            path: path.clone(),
            entries: Vec::new(),
            view: Vec::new(),
            cursor: 0,
            marked: HashSet::new(),
            sort: SortKey::Name,
            desc: false,
            filter: String::new(),
            error: None,
            space: (None, None),
            show_hidden,
            loading: false,
            history: vec![path],
            hist_pos: 0,
            token: 0,
            pending_select: None,
            typeahead: String::new(),
            typeahead_at: -10.0,
        }
    }

    // ---------- загрузка ----------

    /// Перечитать текущую папку (курсор останется на том же имени).
    pub fn begin_load(&mut self) -> LoadRequest {
        if self.pending_select.is_none() {
            self.pending_select = self.cursor_entry().map(|e| e.name.clone());
        }
        self.request()
    }

    fn request(&mut self) -> LoadRequest {
        self.token += 1;
        self.loading = true;
        LoadRequest {
            token: self.token,
            path: self.path.clone(),
            show_hidden: self.show_hidden,
        }
    }

    /// Применить результат. false — результат устарел.
    pub fn finish_load(&mut self, r: LoadResult) -> bool {
        if r.token != self.token || r.path != self.path {
            return false;
        }
        self.loading = false;
        self.space = r.space;
        match r.entries {
            Ok(mut list) => {
                self.error = None;
                sort_entries(&mut list, self.sort, self.desc);
                if let Some(parent) = self.path.parent() {
                    list.insert(0, parent_entry(parent));
                }
                self.entries = list;
                let alive: HashSet<&PathBuf> = self.entries.iter().map(|e| &e.path).collect();
                self.marked.retain(|p| alive.contains(p));
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.entries = self.path.parent().map(|p| vec![parent_entry(p)]).unwrap_or_default();
                self.marked.clear();
            }
        }
        self.rebuild_view();
        let sel = self.pending_select.take();
        self.cursor = sel
            .and_then(|n| self.position_of(&n))
            .unwrap_or(0)
            .min(self.view.len().saturating_sub(1));
        true
    }

    fn position_of(&self, name: &str) -> Option<usize> {
        self.view
            .iter()
            .position(|&i| self.entries[i].name == name)
            .or_else(|| {
                self.view
                    .iter()
                    .position(|&i| self.entries[i].name.eq_ignore_ascii_case(name))
            })
    }

    fn rebuild_view(&mut self) {
        let f = self.filter.to_lowercase();
        self.view = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| f.is_empty() || e.name == ".." || e.name.to_lowercase().contains(&f))
            .map(|(i, _)| i)
            .collect();
        self.cursor = self.cursor.min(self.view.len().saturating_sub(1));
    }

    // ---------- доступ ----------

    pub fn len(&self) -> usize {
        self.view.len()
    }

    pub fn is_empty(&self) -> bool {
        self.view.is_empty()
    }

    pub fn row(&self, i: usize) -> &Entry {
        &self.entries[self.view[i]]
    }

    pub fn rows(&self) -> impl Iterator<Item = &Entry> {
        self.view.iter().map(|&i| &self.entries[i])
    }

    pub fn is_marked(&self, i: usize) -> bool {
        self.marked.contains(&self.row(i).path)
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.view.get(self.cursor).map(|&i| &self.entries[i])
    }

    /// Отмеченные, иначе файл под курсором.
    pub fn targets(&self) -> Vec<PathBuf> {
        if !self.marked.is_empty() {
            let v: Vec<PathBuf> = self
                .entries
                .iter()
                .filter(|e| self.marked.contains(&e.path))
                .map(|e| e.path.clone())
                .collect();
            return if v.is_empty() { self.marked.iter().cloned().collect() } else { v };
        }
        self.cursor_entry()
            .filter(|e| e.name != "..")
            .map(|e| vec![e.path.clone()])
            .unwrap_or_default()
    }

    /// (папок, файлов, отмечено, размер отмеченного)
    pub fn stats(&self) -> (usize, usize, usize, u64) {
        let dirs = self.entries.iter().filter(|e| e.is_dir && e.name != "..").count();
        let files = self.entries.iter().filter(|e| !e.is_dir).count();
        let size = self
            .entries
            .iter()
            .filter(|e| self.marked.contains(&e.path))
            .map(|e| e.size)
            .sum();
        (dirs, files, self.marked.len(), size)
    }

    // ---------- изменения ----------

    pub fn set_filter(&mut self, f: String) {
        self.filter = f;
        self.rebuild_view();
    }

    pub fn resort(&mut self, key: SortKey) {
        if self.sort == key {
            self.desc = !self.desc;
        } else {
            self.sort = key;
            self.desc = false;
        }
        let name = self.cursor_entry().map(|e| e.name.clone());
        let parent = if self.entries.first().is_some_and(|e| e.name == "..") {
            Some(self.entries.remove(0))
        } else {
            None
        };
        sort_entries(&mut self.entries, self.sort, self.desc);
        if let Some(p) = parent {
            self.entries.insert(0, p);
        }
        self.rebuild_view();
        if let Some(n) = name {
            if let Some(p) = self.position_of(&n) {
                self.cursor = p;
            }
        }
    }

    /// Поставить курсор на имя (сейчас или после ближайшей загрузки).
    pub fn select_name(&mut self, name: &str) {
        self.pending_select = Some(name.to_string());
        if let Some(p) = self.position_of(name) {
            self.cursor = p;
        }
    }

    /// Сменить папку. Возвращает запрос на чтение.
    pub fn navigate(&mut self, path: PathBuf, select: Option<String>) -> LoadRequest {
        self.go(path, select, true)
    }

    fn go(&mut self, path: PathBuf, select: Option<String>, record: bool) -> LoadRequest {
        if record {
            self.history.truncate(self.hist_pos + 1);
            if self.history.last() != Some(&path) {
                self.history.push(path.clone());
            }
            self.hist_pos = self.history.len() - 1;
        }
        if path != self.path {
            self.marked.clear();
            self.filter.clear();
            self.cursor = 0;
        }
        self.path = path;
        self.error = None;
        self.pending_select = select;
        self.request()
    }

    pub fn back(&mut self) -> Option<LoadRequest> {
        (self.hist_pos > 0).then(|| {
            self.hist_pos -= 1;
            let p = self.history[self.hist_pos].clone();
            self.go(p, None, false)
        })
    }

    pub fn forward(&mut self) -> Option<LoadRequest> {
        (self.hist_pos + 1 < self.history.len()).then(|| {
            self.hist_pos += 1;
            let p = self.history[self.hist_pos].clone();
            self.go(p, None, false)
        })
    }

    pub fn up(&mut self) -> Option<LoadRequest> {
        let parent = self.path.parent()?.to_path_buf();
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned());
        Some(self.navigate(parent, name))
    }

    /// Отметить/снять отметку. Возвращает индекс изменённой строки.
    pub fn toggle_mark(&mut self, i: usize) -> Option<usize> {
        let e = self.view.get(i).map(|&k| &self.entries[k])?;
        if e.name == ".." {
            return None;
        }
        let p = e.path.clone();
        if !self.marked.remove(&p) {
            self.marked.insert(p);
        }
        Some(i)
    }

    pub fn set_mark(&mut self, i: usize, on: bool) {
        if let Some(e) = self.view.get(i).map(|&k| &self.entries[k]) {
            if e.name != ".." {
                if on {
                    self.marked.insert(e.path.clone());
                } else {
                    self.marked.remove(&e.path);
                }
            }
        }
    }

    pub fn select_all(&mut self) {
        for i in 0..self.view.len() {
            self.set_mark(i, true);
        }
    }

    pub fn invert_selection(&mut self) {
        for i in 0..self.view.len() {
            self.toggle_mark(i);
        }
    }

    /// Сдвиг курсора; с `mark` — отмечает пройденные строки (как Shift+стрелки).
    pub fn move_cursor(&mut self, delta: isize, mark: bool) {
        if self.view.is_empty() {
            return;
        }
        let max = self.view.len() as isize - 1;
        let new = (self.cursor as isize + delta).clamp(0, max) as usize;
        if mark {
            let (a, b) = if new >= self.cursor { (self.cursor, new) } else { (new + 1, self.cursor + 1) };
            for idx in a..b.min(self.view.len()) {
                self.toggle_mark(idx);
            }
        }
        self.cursor = new;
    }

    /// Быстрый переход по первым буквам. `now` — время в секундах.
    pub fn typeahead(&mut self, text: &str, now: f64) {
        if now - self.typeahead_at > 1.0 {
            self.typeahead.clear();
        }
        self.typeahead_at = now;
        self.typeahead.push_str(&text.to_lowercase());
        let q = self.typeahead.as_str();
        let pos = self
            .view
            .iter()
            .position(|&i| self.entries[i].name.to_lowercase().starts_with(q))
            .or_else(|| self.view.iter().position(|&i| self.entries[i].name.to_lowercase().contains(q)));
        if let Some(p) = pos {
            self.cursor = p;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn navigation_and_marks() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sub")).unwrap();
        fs::write(t.path().join("b.txt"), b"1").unwrap();
        fs::write(t.path().join("a.txt"), b"22").unwrap();
        let mut p = PanelModel::new(t.path().to_path_buf(), false);
        let r = p.begin_load().run();
        assert!(p.finish_load(r));
        let names: Vec<_> = p.rows().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["..", "sub", "a.txt", "b.txt"]);

        p.move_cursor(2, true);
        assert_eq!(p.cursor, 2);
        assert_eq!(p.marked.len(), 1); // «..» не отмечается, «sub» отмечен
        p.typeahead("b", 100.0);
        assert_eq!(p.cursor_entry().unwrap().name, "b.txt");

        p.set_filter("a.".into());
        assert_eq!(p.len(), 2);
        p.set_filter(String::new());

        let r = p.navigate(t.path().join("sub"), None).run();
        assert!(p.finish_load(r));
        let r = p.up().unwrap().run();
        assert!(p.finish_load(r));
        assert_eq!(p.cursor_entry().unwrap().name, "sub");
        p.resort(SortKey::Size);
        p.resort(SortKey::Size);
        assert!(p.desc);
        assert_eq!(p.cursor_entry().unwrap().name, "sub");
    }
}
