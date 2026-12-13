use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Элемент каталога.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub hidden: bool,
    /// Расширение в нижнем регистре, без точки.
    pub ext: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Ext,
    Size,
    Modified,
}

impl SortKey {
    pub fn cycle(self) -> Self {
        match self {
            SortKey::Name => SortKey::Ext,
            SortKey::Ext => SortKey::Size,
            SortKey::Size => SortKey::Modified,
            SortKey::Modified => SortKey::Name,
        }
    }
}

#[cfg(windows)]
fn is_hidden(md: &fs::Metadata, _name: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    md.file_attributes() & (HIDDEN | SYSTEM) != 0
}

#[cfg(not(windows))]
fn is_hidden(_md: &fs::Metadata, name: &str) -> bool {
    name.starts_with('.')
}

/// Скрыт ли элемент каталога (для обходов, которым не нужны остальные свойства).
pub fn entry_hidden(item: &fs::DirEntry, name: &str) -> bool {
    if cfg!(windows) {
        item.metadata().is_ok_and(|md| is_hidden(&md, name))
    } else {
        name.starts_with('.')
    }
}

/// Читает каталог. Ошибки отдельных элементов пропускаются.
pub fn list_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::with_capacity(256);
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        if !show_hidden && crate::util::is_service_name(&name) {
            continue;
        }
        let path = item.path();
        // Метаданные элемента каталога на Windows приходят вместе с именем — без обращения к
        // каждому файлу. Отдельный запрос нужен только ссылкам: для них берём свойства цели.
        let Ok(own) = item.metadata() else { continue };
        let md = if own.file_type().is_symlink() {
            fs::metadata(&path).unwrap_or_else(|_| own.clone())
        } else {
            own.clone()
        };
        // Ссылка скрыта, если скрыта она сама или её цель. Старые системные junction вроде
        // «Мои документы\Моя музыка» — скрытые и системные, а их цель (Музыка) — нет.
        let hidden = is_hidden(&own, &name) || is_hidden(&md, &name);
        if hidden && !show_hidden {
            continue;
        }
        let is_dir = md.is_dir();
        let ext = if is_dir {
            String::new()
        } else {
            Path::new(&name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        out.push(Entry {
            name,
            path,
            is_dir,
            size: if is_dir { 0 } else { md.len() },
            modified: md.modified().ok(),
            hidden,
            ext,
        });
    }
    Ok(out)
}

/// Папка, на которую указывает ссылка (symlink или junction), — если `path` такая ссылка.
///
/// Нужна для системных junction вроде «Documents\My Music»: читать их список Windows запрещает
/// (Deny List Folder для Everyone), а цель (`%USERPROFILE%\Music`) открывается свободно.
pub fn link_target_dir(path: &Path) -> Option<PathBuf> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
        return None;
    }
    let t = fs::read_link(path).ok()?;
    let t = if t.is_relative() { path.parent()?.join(t) } else { t };
    let t = strip_verbatim(t);
    fs::metadata(&t).ok()?.is_dir().then_some(t)
}

/// `\\?\C:\…` → `C:\…`, `\\?\UNC\srv\…` → `\\srv\…`: в панели путь показывается как обычно.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

/// Нижний регистр одного знака. Кириллица — без обращения к таблицам Юникода: русские имена
/// сравниваются миллионы раз.
fn lower(c: char) -> char {
    match c {
        '\u{0430}'..='\u{045F}' => c,
        '\u{0410}'..='\u{042F}' => char::from_u32(c as u32 + 0x20).unwrap_or(c),
        '\u{0400}'..='\u{040F}' => char::from_u32(c as u32 + 0x50).unwrap_or(c),
        _ if c.is_ascii() => c.to_ascii_lowercase(),
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Естественное сравнение строк без учёта регистра: «file2» < «file10».
/// Без выделений памяти: на папке в сто тысяч файлов сравнений миллионы.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    loop {
        match (ab.get(i), bb.get(j)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&x), Some(&y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ei = ab[i..]
                    .iter()
                    .position(|c| !c.is_ascii_digit())
                    .map_or(ab.len(), |k| i + k);
                let ej = bb[j..]
                    .iter()
                    .position(|c| !c.is_ascii_digit())
                    .map_or(bb.len(), |k| j + k);
                let (na, nb) = (&ab[i..ei], &bb[j..ej]);
                let na = &na[na.iter().position(|&c| c != b'0').unwrap_or(na.len())..];
                let nb = &nb[nb.iter().position(|&c| c != b'0').unwrap_or(nb.len())..];
                let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                if ord != Ordering::Equal {
                    return ord;
                }
                i = ei;
                j = ej;
            }
            (Some(&x), Some(&y)) if x.is_ascii() && y.is_ascii() => {
                let (lx, ly) = (x.to_ascii_lowercase(), y.to_ascii_lowercase());
                if lx != ly {
                    return lx.cmp(&ly);
                }
                i += 1;
                j += 1;
            }
            _ => {
                // Хотя бы один знак не ASCII: сравниваем по символам Юникода.
                let ca = a[i..].chars().next().unwrap_or('\0');
                let cb = b[j..].chars().next().unwrap_or('\0');
                let (la, lb) = (lower(ca), lower(cb));
                if la != lb {
                    return la.cmp(&lb);
                }
                i += ca.len_utf8();
                j += cb.len_utf8();
            }
        }
    }
}

/// Сортирует: каталоги всегда сверху.
pub fn sort_entries(entries: &mut [Entry], key: SortKey, descending: bool) {
    entries.sort_by(|a, b| compare_entries(a, b, key, descending));
}

/// Общий порядок для списка и фоновой сортировки индексов панели.
pub fn compare_entries(a: &Entry, b: &Entry, key: SortKey, descending: bool) -> Ordering {
    let dirs = b.is_dir.cmp(&a.is_dir);
    if dirs != Ordering::Equal {
        return dirs;
    }
    let ord = match key {
        SortKey::Name => natural_cmp(&a.name, &b.name),
        SortKey::Ext => a.ext.cmp(&b.ext).then_with(|| natural_cmp(&a.name, &b.name)),
        SortKey::Size => a.size.cmp(&b.size).then_with(|| natural_cmp(&a.name, &b.name)),
        SortKey::Modified => a.modified.cmp(&b.modified).then_with(|| natural_cmp(&a.name, &b.name)),
    };
    if descending {
        ord.reverse()
    } else {
        ord
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefix() {
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\C:\Users\m\Music")),
            PathBuf::from(r"C:\Users\m\Music")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\srv\share")),
            PathBuf::from(r"\\srv\share")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\Volume{x}\")),
            PathBuf::from(r"\\?\Volume{x}\")
        );
        assert_eq!(strip_verbatim(PathBuf::from("/home/a")), PathBuf::from("/home/a"));
    }

    #[cfg(unix)]
    #[test]
    fn link_target() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("Music")).unwrap();
        std::os::unix::fs::symlink("Music", t.path().join("My Music")).unwrap();
        assert_eq!(
            link_target_dir(&t.path().join("My Music")),
            Some(t.path().join("Music"))
        );
        assert_eq!(link_target_dir(&t.path().join("Music")), None);
        assert_eq!(link_target_dir(&t.path().join("nope")), None);
    }

    #[test]
    fn natural() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("Abc", "abd"), Ordering::Less);
        assert_eq!(natural_cmp("Фото 9", "фото 10"), Ordering::Less);
        assert_eq!(natural_cmp("a007", "a7"), Ordering::Equal);
        assert_eq!(natural_cmp("a007b", "a7c"), Ordering::Less);
        assert_eq!(natural_cmp("x", "x1"), Ordering::Less);
        assert_eq!(natural_cmp("", ""), Ordering::Equal);
        assert_eq!(natural_cmp("é1", "É01"), Ordering::Equal);
        assert_eq!(natural_cmp("Ёж", "ёж"), Ordering::Equal);
        assert_eq!(natural_cmp("ЯБЛОКО", "яблоко"), Ordering::Equal);
        assert_eq!(natural_cmp("a1", "аб"), Ordering::Less);
    }

    #[test]
    fn natural_order_is_a_total_order_on_random_names() {
        // Сортировка паникует, если сравнение противоречит само себе.
        let mut x = 0xDEAD_BEEFu64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet: Vec<char> = "aAbB0123456789 .-_яЯéÉ".chars().collect();
        let mut names: Vec<String> = (0..2000)
            .map(|_| {
                (0..(next() % 9))
                    .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                    .collect()
            })
            .collect();
        names.sort_by(|a, b| natural_cmp(a, b));
        for w in names.windows(2) {
            assert_ne!(natural_cmp(&w[0], &w[1]), Ordering::Greater, "{:?} {:?}", w[0], w[1]);
        }
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    /// `cargo test --release -p strela-core -- --ignored --nocapture bench_listing`
    #[test]
    #[ignore]
    fn bench_listing() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..100_000 {
            std::fs::write(t.path().join(format!("файл {i:06} отчёт.txt")), b"").unwrap();
        }
        let s = Instant::now();
        let mut v = list_dir(t.path(), false).unwrap();
        let listed = s.elapsed();
        eprintln!("list_dir 100k: {listed:?}");
        // Запас в разы: на медленном раннере CI цель — поймать провал в десятки раз, а не дрожание.
        assert!(listed < std::time::Duration::from_secs(5), "чтение каталога {listed:?}");
        for key in [SortKey::Name, SortKey::Ext, SortKey::Size, SortKey::Modified] {
            let s = Instant::now();
            sort_entries(&mut v, key, false);
            eprintln!("sort {key:?}: {:?}", s.elapsed());
            assert!(
                s.elapsed() < std::time::Duration::from_secs(2),
                "сортировка {key:?} {:?}",
                s.elapsed()
            );
        }
    }
}
