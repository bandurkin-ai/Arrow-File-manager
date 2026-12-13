//! Поиск файлов по имени во вложенных папках, в фоновом потоке.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;

/// Сколько результатов собирать, прежде чем остановиться.
pub const MAX_RESULTS: usize = 5000;

/// Шаблон имени без учёта регистра: подстрока, либо маска с `*` и `?`.
pub struct NameMatcher {
    pattern: Vec<char>,
    wildcard: bool,
}

impl NameMatcher {
    pub fn new(query: &str) -> Self {
        let q = query.trim().to_lowercase();
        Self {
            wildcard: q.contains(['*', '?']),
            pattern: q.chars().collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }

    pub fn matches(&self, name: &str) -> bool {
        let name: Vec<char> = name.to_lowercase().chars().collect();
        if self.wildcard {
            return glob(&self.pattern, &name);
        }
        let n = self.pattern.len();
        n == 0 || name.windows(n).any(|w| w == self.pattern.as_slice())
    }
}

/// Фильтр панели: подстрока или несколько масок через `;`, `,` или пробел
/// (`*.rs; *.toml`). Подстрока может содержать пробелы.
pub struct NameFilter(Vec<NameMatcher>);

impl NameFilter {
    pub fn new(query: &str) -> Self {
        let q = query.trim();
        if q.contains(['*', '?']) {
            let parts = q.split([';', ',', ' ']).filter(|p| !p.trim().is_empty());
            Self(parts.map(NameMatcher::new).collect())
        } else {
            Self(vec![NameMatcher::new(q)])
        }
    }

    pub fn matches(&self, name: &str) -> bool {
        self.0.iter().any(|m| m.matches(name))
    }
}

/// Сопоставление с маской целиком: `*` — любая последовательность, `?` — один символ.
fn glob(pat: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            // Откат: звёздочка съедает ещё один символ.
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

#[derive(Clone, Debug)]
pub struct Found {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Идущий поиск. Уничтожение останавливает его.
pub struct Search {
    rx: Receiver<Found>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    pub results: Vec<Found>,
}

impl Search {
    pub fn start(root: PathBuf, query: &str, show_hidden: bool, notify: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let matcher = NameMatcher::new(query);
        let (c, d) = (cancel.clone(), done.clone());
        thread::Builder::new()
            .name("search".into())
            .spawn(move || {
                let mut sent = 0;
                walk(&root, &matcher, show_hidden, &c, &mut |f| {
                    sent += 1;
                    let _ = tx.send(f);
                    notify();
                    sent < MAX_RESULTS
                });
                d.store(true, Ordering::Relaxed);
                notify();
            })
            .expect("spawn search thread");
        Self {
            rx,
            cancel,
            done,
            results: Vec::new(),
        }
    }

    /// Забирает новые находки; `true`, если поиск ещё идёт.
    pub fn poll(&mut self) -> bool {
        let running = !self.done.load(Ordering::Relaxed);
        self.results.extend(self.rx.try_iter());
        running
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Обход в ширину по уровням вложенности не нужен: идём в глубину, по ссылкам не ходим.
/// `found` возвращает `false`, чтобы остановить поиск.
fn walk(root: &Path, m: &NameMatcher, hidden: bool, cancel: &AtomicBool, found: &mut dyn FnMut(Found) -> bool) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(ft) = item.file_type() else { continue };
            if !hidden && crate::listing::entry_hidden(&item, &name) {
                continue;
            }
            let is_dir = ft.is_dir();
            if m.matches(&name)
                && !found(Found {
                    path: item.path(),
                    is_dir,
                })
            {
                return;
            }
            if is_dir && !ft.is_symlink() {
                stack.push(item.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn substring_ignores_case() {
        let m = NameMatcher::new("ОТЧ");
        assert!(m.matches("Годовой отчёт.docx"));
        assert!(!m.matches("budget.xlsx"));
    }

    #[test]
    fn panel_filter_masks() {
        let f = NameFilter::new("*.rs; *.TOML");
        assert!(f.matches("main.rs") && f.matches("Cargo.toml"));
        assert!(!f.matches("README.md"));
        assert!(NameFilter::new("имя файла").matches("Моё Имя Файла.txt"));
        assert!(NameFilter::new("").matches("x"));
    }

    #[test]
    fn wildcards_match_whole_name() {
        let m = NameMatcher::new("*.JPG");
        assert!(m.matches("photo.jpg"));
        assert!(!m.matches("photo.jpg.bak"));
        assert!(NameMatcher::new("ph?to*").matches("Photo_001.png"));
        assert!(NameMatcher::new("a*b*c").matches("aXXbYYbZc"));
        assert!(!NameMatcher::new("a*b*c").matches("aXXbYYbZ"));
    }

    #[test]
    fn finds_nested_files_and_folders() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("a/b/report_dir")).unwrap();
        fs::write(t.path().join("a/Report 1.txt"), b"").unwrap();
        fs::write(t.path().join("a/b/other.txt"), b"").unwrap();
        fs::write(t.path().join("a/b/report_dir/final REPORT.md"), b"").unwrap();
        let mut s = Search::start(t.path().to_path_buf(), "report", false, || {});
        for _ in 0..500 {
            if !s.poll() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        s.poll();
        let mut names: Vec<String> = s
            .results
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["Report 1.txt", "final REPORT.md", "report_dir"]);
        assert!(s.results.iter().any(|f| f.is_dir));
    }
}
