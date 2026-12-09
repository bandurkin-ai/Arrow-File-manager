//! Массовое переименование: маска с полями, счётчик, поиск и замена (в т. ч. регулярки),
//! дата изменения и дата съёмки из EXIF, предпросмотр и проверка до выполнения.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::sys::move_noreplace;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Case {
    #[default]
    Keep,
    Lower,
    Upper,
    /// Каждое Слово С Большой.
    Title,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenameRule {
    /// Маска имени: `[N]` имя, `[E]` расширение, `[C]` счётчик и др. (см. `TOKENS`).
    pub mask: String,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub ignore_case: bool,
    pub case: Case,
    pub start: i64,
    pub step: i64,
    /// Ширина счётчика с ведущими нулями.
    pub width: usize,
}

impl Default for RenameRule {
    fn default() -> Self {
        Self {
            mask: "[N].[E]".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            ignore_case: true,
            case: Case::Keep,
            start: 1,
            step: 1,
            width: 3,
        }
    }
}

/// Поля маски — для подсказки в интерфейсе.
pub const TOKENS: &[(&str, &str)] = &[
    ("[N]", "имя без расширения"),
    ("[N2-5]", "символы имени со 2 по 5"),
    ("[E]", "расширение"),
    ("[C]", "счётчик"),
    ("[P]", "имя папки"),
    ("[DATE]", "дата изменения 2026-12-09"),
    ("[TIME]", "время изменения 07-16-01"),
    ("[Y] [M] [D]", "год, месяц, день изменения"),
    ("[h] [m] [s]", "часы, минуты, секунды"),
    ("[EXIF]", "дата съёмки из EXIF 2026-12-09 07-16-01"),
    ("[EXIFDATE]", "дата съёмки из EXIF 2026-12-09"),
];

/// Файл для переименования: свойства читаются один раз.
pub struct Item {
    pub path: PathBuf,
    pub is_dir: bool,
    modified: Option<SystemTime>,
    exif: OnceLock<Option<[u32; 6]>>,
}

impl Item {
    pub fn new(path: PathBuf) -> Self {
        let md = std::fs::metadata(&path).ok();
        Self {
            is_dir: md.as_ref().is_some_and(|m| m.is_dir()),
            modified: md.and_then(|m| m.modified().ok()),
            path,
            exif: OnceLock::new(),
        }
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// (имя, расширение без точки). У папок расширения нет.
    fn split(&self) -> (String, String) {
        let name = self.name();
        if self.is_dir {
            return (name, String::new());
        }
        match name.rfind('.') {
            Some(i) if i > 0 => (name[..i].to_string(), name[i + 1..].to_string()),
            _ => (name, String::new()),
        }
    }

    fn mtime(&self) -> Option<[u32; 6]> {
        let t = self.modified?;
        let secs = t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64 + crate::util::local_offset();
        let (y, mo, d) = crate::util::civil_from_days(secs.div_euclid(86_400));
        let s = secs.rem_euclid(86_400);
        Some([
            y as u32,
            mo,
            d,
            (s / 3600) as u32,
            (s % 3600 / 60) as u32,
            (s % 60) as u32,
        ])
    }

    /// Дата съёмки из EXIF (DateTimeOriginal), если есть.
    pub fn exif_time(&self) -> Option<[u32; 6]> {
        *self.exif.get_or_init(|| {
            if self.is_dir {
                return None;
            }
            let file = std::fs::File::open(&self.path).ok()?;
            let mut r = std::io::BufReader::new(file);
            let ex = exif::Reader::new().read_from_container(&mut r).ok()?;
            let f = ex
                .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
                .or_else(|| ex.get_field(exif::Tag::DateTime, exif::In::PRIMARY))?;
            let exif::Value::Ascii(ref v) = f.value else {
                return None;
            };
            let dt = exif::DateTime::from_ascii(v.first()?).ok()?;
            Some([
                dt.year as u32,
                dt.month as u32,
                dt.day as u32,
                dt.hour as u32,
                dt.minute as u32,
                dt.second as u32,
            ])
        })
    }
}

/// Строка предпросмотра.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    pub from: PathBuf,
    pub new_name: String,
    pub error: Option<String>,
}

impl Planned {
    pub fn changed(&self) -> bool {
        self.from
            .file_name()
            .map(|n| n.to_string_lossy() != self.new_name.as_str())
            != Some(false)
    }
}

fn key(s: &str) -> String {
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

fn path_key(p: &Path) -> String {
    key(&p.to_string_lossy())
}

/// Применяет маску к одному файлу.
fn apply_mask(rule: &RenameRule, it: &Item, index: usize) -> String {
    let (stem, ext) = it.split();
    let counter = rule.start + rule.step * index as i64;
    let counter = if counter < 0 {
        format!("-{:0w$}", -counter, w = rule.width)
    } else {
        format!("{counter:0w$}", w = rule.width)
    };
    let parent = it
        .path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let t = it.mtime().unwrap_or([0; 6]);
    let exif = || it.exif_time().unwrap_or(t);
    let mut out = String::new();
    let mask = rule.mask.as_str();
    let mut rest = mask;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let tok = &after[..close];
        let val = match tok {
            "N" => Some(stem.clone()),
            "E" => Some(ext.clone()),
            "C" => Some(counter.clone()),
            "P" => Some(parent.clone()),
            "DATE" => Some(format!("{:04}-{:02}-{:02}", t[0], t[1], t[2])),
            "TIME" => Some(format!("{:02}-{:02}-{:02}", t[3], t[4], t[5])),
            "Y" => Some(format!("{:04}", t[0])),
            "M" => Some(format!("{:02}", t[1])),
            "D" => Some(format!("{:02}", t[2])),
            "h" => Some(format!("{:02}", t[3])),
            "m" => Some(format!("{:02}", t[4])),
            "s" => Some(format!("{:02}", t[5])),
            "EXIF" => {
                let e = exif();
                Some(format!(
                    "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
                    e[0], e[1], e[2], e[3], e[4], e[5]
                ))
            }
            "EXIFDATE" => {
                let e = exif();
                Some(format!("{:04}-{:02}-{:02}", e[0], e[1], e[2]))
            }
            _ => name_range(tok, &stem),
        };
        match val {
            Some(v) => out.push_str(&v),
            None => {
                out.push('[');
                out.push_str(tok);
                out.push(']');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    // «[N].[E]» у файла без расширения не должен оставлять точку в конце.
    out.trim_end_matches(['.', ' ']).to_string()
}

/// `N2-5` — символы имени со 2 по 5 (с 1), `N3` — один символ, `N2-` — со 2 до конца.
fn name_range(tok: &str, stem: &str) -> Option<String> {
    let spec = tok.strip_prefix('N')?;
    let chars: Vec<char> = stem.chars().collect();
    let (a, b) = match spec.split_once('-') {
        Some((a, "")) => (a.parse::<usize>().ok()?, chars.len()),
        Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
        None => {
            let a = spec.parse::<usize>().ok()?;
            (a, a)
        }
    };
    if a == 0 || b < a {
        return None;
    }
    Some(chars.iter().skip(a - 1).take(b + 1 - a).collect())
}

fn change_case(s: &str, case: Case) -> String {
    match case {
        Case::Keep => s.to_string(),
        Case::Lower => s.to_lowercase(),
        Case::Upper => s.to_uppercase(),
        Case::Title => {
            let mut out = String::with_capacity(s.len());
            let mut start = true;
            for c in s.chars() {
                if start {
                    out.extend(c.to_uppercase());
                } else {
                    out.extend(c.to_lowercase());
                }
                start = !c.is_alphanumeric();
            }
            out
        }
    }
}

const BAD: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

/// Предпросмотр: новое имя и ошибка для каждого файла. Порядок — как у `items`.
pub fn plan(items: &[Item], rule: &RenameRule) -> Result<Vec<Planned>, String> {
    let re = if rule.find.is_empty() {
        None
    } else {
        let pat = if rule.regex {
            rule.find.clone()
        } else {
            regex::escape(&rule.find)
        };
        Some(
            regex::RegexBuilder::new(&pat)
                .case_insensitive(rule.ignore_case)
                .build()
                .map_err(|e| format!("ошибка в регулярном выражении: {e}"))?,
        )
    };
    let mut out: Vec<Planned> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let mut name = apply_mask(rule, it, i);
            if let Some(re) = &re {
                // В простом режиме «$» в замене — обычный символ.
                name = if rule.regex {
                    re.replace_all(&name, rule.replace.as_str()).into_owned()
                } else {
                    re.replace_all(&name, regex::NoExpand(&rule.replace)).into_owned()
                };
            }
            let name = change_case(&name, rule.case).trim().trim_end_matches('.').to_string();
            let error = if name.is_empty() {
                Some("пустое имя".to_string())
            } else if name.contains(BAD) || name.chars().any(|c| (c as u32) < 32) {
                Some("недопустимый символ (\\ / : * ? \" < > |)".to_string())
            } else if name.chars().count() > 255 {
                Some("имя длиннее 255 символов".to_string())
            } else {
                None
            };
            Planned {
                from: it.path.clone(),
                new_name: name,
                error,
            }
        })
        .collect();
    // Повторы новых имён внутри одной папки.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for p in &out {
        let dir = p.from.parent().map(path_key).unwrap_or_default();
        *seen.entry(format!("{dir}/{}", key(&p.new_name))).or_default() += 1;
    }
    let sources: HashSet<String> = out.iter().map(|p| path_key(&p.from)).collect();
    for p in &mut out {
        if p.error.is_some() || !p.changed() {
            continue;
        }
        let dir = p.from.parent().unwrap_or(Path::new(""));
        if seen[&format!("{}/{}", path_key(dir), key(&p.new_name))] > 1 {
            p.error = Some("имя повторяется".into());
            continue;
        }
        let target = dir.join(&p.new_name);
        // Занято чужим файлом (не одним из переименовываемых)?
        let same_file = path_key(&target) == path_key(&p.from);
        if !same_file && target.symlink_metadata().is_ok() && !sources.contains(&path_key(&target)) {
            p.error = Some("такой файл уже есть".into());
        }
    }
    Ok(out)
}

/// Выполнить переименование по плану. Строки с ошибками запрещают запуск.
/// Возвращает пары для отмены: (новое, старое).
pub fn apply(planned: &[Planned]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    if let Some(p) = planned.iter().find(|p| p.error.is_some()) {
        return Err(format!(
            "{}: {}",
            p.from.file_name().unwrap_or_default().to_string_lossy(),
            p.error.as_deref().unwrap_or("")
        ));
    }
    let pairs: Vec<(PathBuf, PathBuf)> = planned
        .iter()
        .filter(|p| p.changed())
        .map(|p| (p.from.clone(), p.from.with_file_name(&p.new_name)))
        .collect();
    rename_pairs(&pairs)
}

/// Переименовывает пары (было → стало) без потерь: существующие файлы не заменяются,
/// перестановки имён (a↔b) и смена регистра идут через временные имена,
/// при любой ошибке уже сделанное откатывается. Возвращает пары для отмены.
pub fn rename_pairs(pairs: &[(PathBuf, PathBuf)]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let pairs: Vec<&(PathBuf, PathBuf)> = pairs.iter().filter(|(a, b)| a != b).collect();
    if pairs.is_empty() {
        return Ok(Vec::new());
    }
    let froms: HashSet<String> = pairs.iter().map(|(a, _)| path_key(a)).collect();
    let overlap = pairs.iter().any(|(_, b)| froms.contains(&path_key(b)));
    let err = |a: &Path, b: &Path, e: std::io::Error| {
        format!(
            "«{}» → «{}»: {e}",
            a.file_name().unwrap_or_default().to_string_lossy(),
            b.file_name().unwrap_or_default().to_string_lossy()
        )
    };
    if !overlap {
        let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (a, b) in &pairs {
            if let Err(e) = move_noreplace(a, b) {
                let mut stuck = Vec::new();
                for (x, y) in done.iter().rev() {
                    if move_noreplace(x, y).is_err() {
                        stuck.push(x.display().to_string());
                    }
                }
                let mut msg = err(a, b, e);
                if !stuck.is_empty() {
                    msg.push_str(&format!(". Не удалось вернуть прежние имена: {}", stuck.join(", ")));
                }
                return Err(msg);
            }
            done.push((b.clone(), a.clone()));
        }
        return Ok(done);
    }
    // Две фазы: всё на временные имена, затем на новые.
    let pid = std::process::id();
    let temps: Vec<PathBuf> = pairs
        .iter()
        .enumerate()
        .map(|(i, (a, _))| a.with_file_name(format!(".strela-ren-{pid}-{i}")))
        .collect();
    let mut phase1 = 0;
    let mut failure = None;
    for (i, (a, _)) in pairs.iter().enumerate() {
        if let Err(e) = move_noreplace(a, &temps[i]) {
            failure = Some(err(a, &temps[i], e));
            break;
        }
        phase1 += 1;
    }
    let mut phase2 = 0;
    if failure.is_none() {
        for (i, (_, b)) in pairs.iter().enumerate() {
            if let Err(e) = move_noreplace(&temps[i], b) {
                failure = Some(err(&pairs[i].0, b, e));
                break;
            }
            phase2 += 1;
        }
    }
    if let Some(f) = failure {
        // Откат: новые имена → временные → исходные.
        let mut stuck = Vec::new();
        for i in (0..phase2).rev() {
            if move_noreplace(&pairs[i].1, &temps[i]).is_err() {
                stuck.push(pairs[i].1.clone());
            }
        }
        for i in (0..phase1).rev() {
            if temps[i].symlink_metadata().is_ok() && move_noreplace(&temps[i], &pairs[i].0).is_err() {
                stuck.push(temps[i].clone());
            }
        }
        if !stuck.is_empty() {
            let list: Vec<String> = stuck.iter().map(|p| p.display().to_string()).collect();
            return Err(format!("{f}. Не удалось вернуть прежние имена: {}", list.join(", ")));
        }
        return Err(f);
    }
    Ok(pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn items(dir: &Path, names: &[&str]) -> Vec<Item> {
        names
            .iter()
            .map(|n| {
                let p = dir.join(n);
                fs::write(&p, n.as_bytes()).unwrap();
                Item::new(p)
            })
            .collect()
    }

    fn names(p: &[Planned]) -> Vec<String> {
        p.iter().map(|x| x.new_name.clone()).collect()
    }

    #[test]
    fn mask_counter_and_case() {
        let t = tempfile::tempdir().unwrap();
        let it = items(t.path(), &["IMG_1.JPG", "IMG_2.JPG", "readme"]);
        let rule = RenameRule {
            mask: "Отпуск [C] [N2-4].[E]".into(),
            case: Case::Lower,
            width: 2,
            start: 9,
            ..Default::default()
        };
        let p = plan(&it, &rule).unwrap();
        assert_eq!(names(&p), ["отпуск 09 mg_.jpg", "отпуск 10 mg_.jpg", "отпуск 11 ead"]);
        assert!(p.iter().all(|x| x.error.is_none()));
    }

    #[test]
    fn find_replace_plain_and_regex() {
        let t = tempfile::tempdir().unwrap();
        let it = items(t.path(), &["photo (1).jpg", "a$b.txt"]);
        let plain = RenameRule {
            find: "$".into(),
            replace: "$1".into(),
            ..Default::default()
        };
        assert_eq!(names(&plan(&it, &plain).unwrap())[1], "a$1b.txt");
        let re = RenameRule {
            find: r"^(\w+) \((\d+)\)".into(),
            replace: "${2}_$1".into(),
            regex: true,
            ..Default::default()
        };
        assert_eq!(names(&plan(&it, &re).unwrap())[0], "1_photo.jpg");
        let bad = RenameRule {
            find: "(".into(),
            regex: true,
            ..Default::default()
        };
        assert!(plan(&it, &bad).is_err());
    }

    #[test]
    fn conflicts_are_reported_before_anything_happens() {
        let t = tempfile::tempdir().unwrap();
        let it = items(t.path(), &["a.txt", "b.txt"]);
        fs::write(t.path().join("x.txt"), b"other").unwrap();
        let same = RenameRule {
            mask: "x.[E]".into(),
            ..Default::default()
        };
        let p = plan(&it, &same).unwrap();
        assert!(p.iter().all(|x| x.error.as_deref() == Some("имя повторяется")));
        assert!(apply(&p).is_err());
        let one = plan(&it[..1], &same).unwrap();
        assert_eq!(one[0].error.as_deref(), Some("такой файл уже есть"));
        let bad = RenameRule {
            mask: "a:b".into(),
            ..Default::default()
        };
        assert!(plan(&it, &bad).unwrap()[0].error.is_some());
        // Ничего не тронуто.
        assert_eq!(fs::read(t.path().join("x.txt")).unwrap(), b"other");
        assert!(t.path().join("a.txt").exists());
    }

    #[test]
    fn swap_names_and_undo() {
        let t = tempfile::tempdir().unwrap();
        let it = items(t.path(), &["1.txt", "2.txt"]);
        // [C] с 2 и шагом −1: 1.txt → 2.txt, 2.txt → 1.txt — перестановка.
        let rule = RenameRule {
            mask: "[C].[E]".into(),
            start: 2,
            step: -1,
            width: 1,
            ..Default::default()
        };
        let p = plan(&it, &rule).unwrap();
        assert!(p.iter().all(|x| x.error.is_none()), "{p:?}");
        let undo = apply(&p).unwrap();
        assert_eq!(fs::read(t.path().join("2.txt")).unwrap(), b"1.txt");
        assert_eq!(fs::read(t.path().join("1.txt")).unwrap(), b"2.txt");
        rename_pairs(&undo).unwrap();
        assert_eq!(fs::read(t.path().join("1.txt")).unwrap(), b"1.txt");
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2, "без временных файлов");
    }

    #[test]
    fn failed_rename_rolls_back() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        let b = t.path().join("b");
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        // Второй источник не существует — первое переименование откатывается.
        let pairs = vec![
            (a.clone(), t.path().join("c")),
            (t.path().join("nope"), t.path().join("d")),
        ];
        assert!(rename_pairs(&pairs).is_err());
        assert_eq!(fs::read(&a).unwrap(), b"A");
        assert!(!t.path().join("c").exists());
        // Замены существующего не бывает.
        assert!(rename_pairs(&[(a.clone(), b.clone())]).is_err());
        assert_eq!(fs::read(&b).unwrap(), b"B");
    }

    #[test]
    fn dates_and_folder_tokens() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("Поездка");
        fs::create_dir(&dir).unwrap();
        let it = items(&dir, &["x.jpg"]);
        let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_765_000_000);
        fs::File::options()
            .write(true)
            .open(&it[0].path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        let it = vec![Item::new(it[0].path.clone())];
        let rule = RenameRule {
            mask: "[P] [Y]_[EXIFDATE]".into(),
            ..Default::default()
        };
        let n = &plan(&it, &rule).unwrap()[0].new_name;
        // EXIF нет — берётся дата изменения.
        assert!(n.starts_with("Поездка 2025_2025-12-0"), "{n}");
    }
}
