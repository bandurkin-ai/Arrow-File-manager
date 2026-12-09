//! Текстовые файлы для встроенного редактора: кодировки, окончания строк,
//! безопасное сохранение, поиск и замена. Не зависит от GUI.
//!
//! Внутри текст всегда с `\n`; окончания строк и кодировка применяются при сохранении.
//! Все позиции — байтовые смещения в UTF-8 на границах символов.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use regex::{Regex, RegexBuilder};

/// Больше этого размера файл в редактор не открываем.
pub const MAX_SIZE: u64 = 32 << 20;
/// Сколько начальных байтов проверяем на двоичность.
const SNIFF: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Windows1251,
    Windows1252,
    Koi8R,
    Cp866,
}

impl Encoding {
    pub const ALL: [Encoding; 8] = [
        Encoding::Utf8,
        Encoding::Utf8Bom,
        Encoding::Utf16Le,
        Encoding::Utf16Be,
        Encoding::Windows1251,
        Encoding::Windows1252,
        Encoding::Koi8R,
        Encoding::Cp866,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 с BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Windows1251 => "Windows-1251",
            Encoding::Windows1252 => "Windows-1252",
            Encoding::Koi8R => "KOI8-R",
            Encoding::Cp866 => "CP866",
        }
    }

    /// Однобайтовая кодировка из encoding_rs (для остальных — `None`).
    fn single_byte(self) -> Option<&'static encoding_rs::Encoding> {
        match self {
            Encoding::Windows1251 => Some(encoding_rs::WINDOWS_1251),
            Encoding::Windows1252 => Some(encoding_rs::WINDOWS_1252),
            Encoding::Koi8R => Some(encoding_rs::KOI8_R),
            Encoding::Cp866 => Some(encoding_rs::IBM866),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eol {
    Lf,
    CrLf,
    Cr,
}

impl Eol {
    pub const ALL: [Eol; 3] = [Eol::CrLf, Eol::Lf, Eol::Cr];

    pub fn title(self) -> &'static str {
        match self {
            Eol::Lf => "LF",
            Eol::CrLf => "CRLF",
            Eol::Cr => "CR",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Eol::Lf => "\n",
            Eol::CrLf => "\r\n",
            Eol::Cr => "\r",
        }
    }

    /// Окончание по умолчанию на этой системе.
    pub fn native() -> Eol {
        if cfg!(windows) {
            Eol::CrLf
        } else {
            Eol::Lf
        }
    }
}

/// Загруженный файл.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextFile {
    /// Текст с `\n` в качестве переводов строк.
    pub text: String,
    pub encoding: Encoding,
    pub eol: Eol,
    /// В файле были разные окончания строк (при сохранении станут одинаковыми).
    pub mixed_eol: bool,
    /// В декодированном тексте есть символы-замены: байты не подошли к кодировке.
    pub lossy: bool,
}

/// Двоичный ли это файл: много нулевых байтов в начале (UTF-16 с BOM — текст).
pub fn looks_binary(head: &[u8]) -> bool {
    let head = &head[..head.len().min(SNIFF)];
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    let zeros = head.iter().filter(|&&b| b == 0).count();
    zeros > 0 && zeros * 100 >= head.len()
}

/// Декодирует байты в указанной кодировке (BOM, если он есть, отбрасывается).
/// Второй результат — были ли замены неподходящих байтов.
pub fn decode_as(bytes: &[u8], enc: Encoding) -> (String, bool) {
    match enc {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            match String::from_utf8_lossy(b) {
                std::borrow::Cow::Borrowed(s) => (s.to_string(), false),
                std::borrow::Cow::Owned(s) => (s, true),
            }
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let be = enc == Encoding::Utf16Be;
            let b = match (enc, bytes) {
                (Encoding::Utf16Le, [0xFF, 0xFE, rest @ ..]) | (Encoding::Utf16Be, [0xFE, 0xFF, rest @ ..]) => rest,
                _ => bytes,
            };
            let units: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| {
                    if be {
                        u16::from_be_bytes([c[0], c[1]])
                    } else {
                        u16::from_le_bytes([c[0], c[1]])
                    }
                })
                .collect();
            let odd = b.len() % 2 == 1;
            let s = String::from_utf16_lossy(&units);
            let lossy = odd || s.contains('\u{FFFD}');
            (s, lossy)
        }
        _ => {
            let e = enc.single_byte().expect("однобайтовая кодировка");
            let (s, had_errors) = e.decode_without_bom_handling(bytes);
            (s.into_owned(), had_errors)
        }
    }
}

/// Определяет кодировку: BOM, затем корректный UTF-8, иначе Windows-1251.
pub fn detect(bytes: &[u8]) -> Encoding {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Encoding::Utf8Bom
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        Encoding::Utf16Le
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        Encoding::Utf16Be
    } else if std::str::from_utf8(bytes).is_ok() {
        Encoding::Utf8
    } else {
        Encoding::Windows1251
    }
}

/// Окончания строк: преобладающее и признак «были разные». Текст без переводов — родное.
pub fn detect_eol(text: &str) -> (Eol, bool) {
    let (mut crlf, mut lf, mut cr) = (0usize, 0usize, 0usize);
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' if b.get(i + 1) == Some(&b'\n') => {
                crlf += 1;
                i += 1;
            }
            b'\r' => cr += 1,
            b'\n' => lf += 1,
            _ => {}
        }
        i += 1;
    }
    let kinds = [crlf, lf, cr].iter().filter(|&&n| n > 0).count();
    if kinds == 0 {
        return (Eol::native(), false);
    }
    let eol = if crlf >= lf && crlf >= cr {
        Eol::CrLf
    } else if lf >= cr {
        Eol::Lf
    } else {
        Eol::Cr
    };
    (eol, kinds > 1)
}

/// Приводит все переводы строк к `\n`.
pub fn normalize_eol(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Разбор байтов файла с автоопределением кодировки.
pub fn parse(bytes: &[u8]) -> Result<TextFile, String> {
    if looks_binary(bytes) {
        return Err("Похоже на двоичный файл — в текстовом редакторе он не открывается".into());
    }
    Ok(parse_as(bytes, detect(bytes)))
}

/// Разбор байтов в заданной кодировке («открыть заново в…»).
pub fn parse_as(bytes: &[u8], enc: Encoding) -> TextFile {
    let (raw, lossy) = decode_as(bytes, enc);
    let (eol, mixed_eol) = detect_eol(&raw);
    TextFile {
        text: normalize_eol(&raw),
        encoding: enc,
        eol,
        mixed_eol,
        lossy,
    }
}

fn read_checked(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Не удалось открыть файл: {e}"))?;
    if meta.is_dir() {
        return Err("Это папка, а не файл".into());
    }
    if meta.len() > MAX_SIZE {
        return Err(format!(
            "Файл слишком большой для редактора ({} МБ, предел {} МБ)",
            meta.len() >> 20,
            MAX_SIZE >> 20
        ));
    }
    std::fs::read(path).map_err(|e| format!("Не удалось прочитать файл: {e}"))
}

pub fn load(path: &Path) -> Result<TextFile, String> {
    parse(&read_checked(path)?)
}

pub fn load_as(path: &Path, enc: Encoding) -> Result<TextFile, String> {
    let bytes = read_checked(path)?;
    if looks_binary(&bytes) && !matches!(enc, Encoding::Utf16Le | Encoding::Utf16Be) {
        return Err("Похоже на двоичный файл — в текстовом редакторе он не открывается".into());
    }
    Ok(parse_as(&bytes, enc))
}

/// Кодирует текст (с `\n`) в байты файла. Символ, которого нет в кодировке, — ошибка.
pub fn encode(text: &str, enc: Encoding, eol: Eol) -> Result<Vec<u8>, String> {
    let converted;
    let text = if eol == Eol::Lf {
        text
    } else {
        converted = text.replace('\n', eol.as_str());
        &converted
    };
    match enc {
        Encoding::Utf8 => Ok(text.as_bytes().to_vec()),
        Encoding::Utf8Bom => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(text.as_bytes());
            Ok(v)
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let be = enc == Encoding::Utf16Be;
            let mut v = if be { vec![0xFE, 0xFF] } else { vec![0xFF, 0xFE] };
            for u in text.encode_utf16() {
                v.extend_from_slice(&if be { u.to_be_bytes() } else { u.to_le_bytes() });
            }
            Ok(v)
        }
        _ => {
            let e = enc.single_byte().expect("однобайтовая кодировка");
            let (bytes, _, unmappable) = e.encode(text);
            if unmappable {
                let mut buf = [0u8; 4];
                let bad = text
                    .chars()
                    .find(|c| e.encode(c.encode_utf8(&mut buf)).2)
                    .unwrap_or('?');
                let line = text
                    .split('\n')
                    .position(|l| l.contains(bad))
                    .map(|n| n + 1)
                    .unwrap_or(1);
                return Err(format!(
                    "Символ «{bad}» (строка {line}) нельзя записать в кодировке {}. Выберите UTF-8 или удалите символ",
                    enc.title()
                ));
            }
            Ok(bytes.into_owned())
        }
    }
}

static TMP_N: AtomicU64 = AtomicU64::new(0);

fn tmp_path(target: &Path) -> PathBuf {
    let n = TMP_N.fetch_add(1, Ordering::Relaxed);
    let name = format!(".strela-{}-{n}.tmp", std::process::id());
    target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .join(name)
}

/// Безопасная запись: временный файл рядом, `sync_all`, замена. При любой ошибке
/// исходный файл остаётся нетронутым, временный удаляется.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    // Ссылку заменяем по месту назначения, а не саму ссылку.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let existing = std::fs::metadata(&target).ok();
    if let Some(m) = &existing {
        if m.is_dir() {
            return Err("Это папка, а не файл".into());
        }
        if m.permissions().readonly() {
            return Err("Файл только для чтения: снимите атрибут или сохраните под другим именем".into());
        }
    }
    let tmp = tmp_path(&target);
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Some(m) = &existing {
            let _ = std::fs::set_permissions(&tmp, m.permissions());
        }
        std::fs::rename(&tmp, &target)
    })();
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("Не удалось сохранить файл: {e}"))
        }
    }
}

/// Кодирует и безопасно сохраняет. Если кодирование не удалось, на диск ничего не пишется.
pub fn save(path: &Path, text: &str, enc: Encoding, eol: Eol) -> Result<(), String> {
    let bytes = encode(text, enc, eol)?;
    write_atomic(path, &bytes)
}

// ---------- поиск и замена ----------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchOpts {
    pub query: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

fn compile(opts: &SearchOpts) -> Result<Regex, String> {
    let pat = if opts.regex {
        opts.query.clone()
    } else {
        regex::escape(&opts.query)
    };
    RegexBuilder::new(&pat)
        .case_insensitive(!opts.case_sensitive)
        .multi_line(true)
        .build()
        .map_err(|e| {
            let s = e.to_string();
            // Последняя строка сообщения regex — суть ошибки.
            format!(
                "Ошибка в регулярном выражении: {}",
                s.lines().last().unwrap_or(&s).trim()
            )
        })
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_ok(text: &str, r: &Range<usize>) -> bool {
    let before = text[..r.start].chars().next_back().is_none_or(|c| !is_word(c));
    let after = text[r.end..].chars().next().is_none_or(|c| !is_word(c));
    before && after
}

/// Все совпадения (пустые пропускаются). Пустой запрос — ничего.
pub fn find_all(text: &str, opts: &SearchOpts) -> Result<Vec<Range<usize>>, String> {
    if opts.query.is_empty() {
        return Ok(Vec::new());
    }
    let re = compile(opts)?;
    Ok(re
        .find_iter(text)
        .map(|m| m.range())
        .filter(|r| !r.is_empty() && (!opts.whole_word || word_ok(text, r)))
        .collect())
}

/// Следующее совпадение, начинающееся не раньше `from`; дальше конца — с начала.
pub fn find_next(text: &str, opts: &SearchOpts, from: usize) -> Result<Option<Range<usize>>, String> {
    let all = find_all(text, opts)?;
    Ok(next_in(&all, from))
}

/// Предыдущее совпадение, начинающееся раньше `from`; раньше начала — с конца.
pub fn find_prev(text: &str, opts: &SearchOpts, from: usize) -> Result<Option<Range<usize>>, String> {
    let all = find_all(text, opts)?;
    Ok(prev_in(&all, from))
}

pub fn next_in(all: &[Range<usize>], from: usize) -> Option<Range<usize>> {
    all.iter().find(|r| r.start >= from).or(all.first()).cloned()
}

pub fn prev_in(all: &[Range<usize>], from: usize) -> Option<Range<usize>> {
    all.iter().rev().find(|r| r.start < from).or(all.last()).cloned()
}

fn replacement(re: &Regex, text: &str, r: &Range<usize>, opts: &SearchOpts) -> String {
    if !opts.regex {
        return opts.replace.clone();
    }
    let mut out = String::new();
    match re
        .captures_at(text, r.start)
        .filter(|c| c.get(0).map(|m| m.range()) == Some(r.clone()))
    {
        Some(caps) => caps.expand(&opts.replace, &mut out),
        None => out.push_str(&opts.replace),
    }
    out
}

/// Заменяет все совпадения. В режиме регэкспа в замене работают `$1`, `${имя}`.
pub fn replace_all(text: &str, opts: &SearchOpts) -> Result<(String, usize), String> {
    let all = find_all(text, opts)?;
    if all.is_empty() {
        return Ok((text.to_string(), 0));
    }
    let re = compile(opts)?;
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for r in &all {
        out.push_str(&text[last..r.start]);
        out.push_str(&replacement(&re, text, r, opts));
        last = r.end;
    }
    out.push_str(&text[last..]);
    Ok((out, all.len()))
}

/// Заменяет одно совпадение `range`; возвращает новый текст и смещение конца замены.
pub fn replace_one(text: &str, opts: &SearchOpts, range: Range<usize>) -> Result<(String, usize), String> {
    let re = compile(opts)?;
    let rep = replacement(&re, text, &range, opts);
    let mut out = String::with_capacity(text.len() + rep.len());
    out.push_str(&text[..range.start]);
    out.push_str(&rep);
    let end = out.len();
    out.push_str(&text[range.end..]);
    Ok((out, end))
}

// ---------- строки ----------

/// Байтовое смещение начала строки `line` (с 1). Дальше последней — начало последней.
pub fn line_start(text: &str, line: usize) -> usize {
    let mut start = 0;
    for _ in 1..line.max(1) {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => break,
        }
    }
    start
}

/// (строка, столбец) в символах, оба с 1, для байтового смещения.
pub fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let mut off = offset.min(text.len());
    while !text.is_char_boundary(off) {
        off -= 1;
    }
    let head = &text[..off];
    let line = head.matches('\n').count() + 1;
    let col = head.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(q: &str) -> SearchOpts {
        SearchOpts {
            query: q.into(),
            ..Default::default()
        }
    }

    #[test]
    fn detects_bom_encodings() {
        assert_eq!(detect(b"\xEF\xBB\xBFabc"), Encoding::Utf8Bom);
        assert_eq!(detect(b"\xFF\xFEa\0"), Encoding::Utf16Le);
        assert_eq!(detect(b"\xFE\xFF\0a"), Encoding::Utf16Be);
        let f = parse(b"\xEF\xBB\xBFabc").unwrap();
        assert_eq!(f.text, "abc", "BOM не попадает в текст");
        let f = parse(b"\xFF\xFEa\0\x34\x04").unwrap();
        assert_eq!(f.text, "aд");
        assert_eq!(f.encoding, Encoding::Utf16Le);
    }

    #[test]
    fn cp1251_and_invalid_utf8() {
        let cp = [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2];
        let f = parse(&cp).unwrap();
        assert_eq!((f.text.as_str(), f.encoding), ("Привет", Encoding::Windows1251));
        assert_eq!(parse("Привет".as_bytes()).unwrap().encoding, Encoding::Utf8);
    }

    #[test]
    fn roundtrip_all_encodings() {
        let text = "Привет, мир!\nвторая строка\n";
        for enc in Encoding::ALL {
            if matches!(enc, Encoding::Windows1252) {
                continue;
            }
            for eol in Eol::ALL {
                let bytes = encode(text, enc, eol).unwrap();
                let f = parse_as(&bytes, enc);
                assert_eq!(f.text, text, "{enc:?} {eol:?}");
                assert_eq!(f.eol, eol);
                assert!(!f.lossy);
            }
        }
        // Windows-1252: кириллицы нет, латиница с диакритикой есть.
        let t = "café — naïve\n";
        let f = parse_as(
            &encode(t, Encoding::Windows1252, Eol::Lf).unwrap(),
            Encoding::Windows1252,
        );
        assert_eq!(f.text, t);
    }

    #[test]
    fn bom_is_written_where_needed() {
        assert_eq!(
            &encode("a", Encoding::Utf8Bom, Eol::Lf).unwrap()[..3],
            &[0xEF, 0xBB, 0xBF]
        );
        assert_eq!(encode("a", Encoding::Utf8, Eol::Lf).unwrap(), b"a");
        assert_eq!(encode("a", Encoding::Utf16Le, Eol::Lf).unwrap(), [0xFF, 0xFE, b'a', 0]);
        assert_eq!(encode("a", Encoding::Utf16Be, Eol::Lf).unwrap(), [0xFE, 0xFF, 0, b'a']);
    }

    #[test]
    fn unmappable_char_is_an_error_not_a_substitution() {
        let e = encode("ok\nпривет\nсмайл 😀", Encoding::Windows1252, Eol::Lf).unwrap_err();
        assert!(e.contains("Windows-1252") && e.contains("строка 2"), "{e}");
        assert!(encode("日本", Encoding::Koi8R, Eol::Lf).is_err());
        assert!(encode("日本", Encoding::Utf16Le, Eol::Lf).is_ok());
    }

    #[test]
    fn eol_detection_and_conversion() {
        assert_eq!(detect_eol("a\r\nb\r\n"), (Eol::CrLf, false));
        assert_eq!(detect_eol("a\nb\n"), (Eol::Lf, false));
        assert_eq!(detect_eol("a\rb\r"), (Eol::Cr, false));
        assert_eq!(detect_eol("a\r\nb\nc\r\n"), (Eol::CrLf, true));
        assert_eq!(detect_eol("без переводов"), (Eol::native(), false));
        let f = parse(b"a\r\nb\nc\rd").unwrap();
        assert_eq!(f.text, "a\nb\nc\nd");
        assert!(f.mixed_eol);
        assert_eq!(encode("a\nb", Encoding::Utf8, Eol::CrLf).unwrap(), b"a\r\nb");
        assert_eq!(encode("a\nb", Encoding::Utf8, Eol::Cr).unwrap(), b"a\rb");
    }

    #[test]
    fn binary_is_refused() {
        let mut b = vec![b'M', b'Z'];
        b.extend(std::iter::repeat_n(0u8, 200));
        assert!(parse(&b).unwrap_err().contains("двоичный"));
        assert!(!looks_binary(b"plain\0text but one zero in a long enough text of normal size.........................................................................................................."));
        assert!(!looks_binary(b""));
    }

    #[test]
    fn big_file_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("big.txt");
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(MAX_SIZE + 1).unwrap();
        let e = load(&p).unwrap_err();
        assert!(e.contains("слишком большой"), "{e}");
    }

    #[test]
    fn save_and_load_roundtrip_on_disk() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.txt");
        save(&p, "Привет\nмир\n", Encoding::Windows1251, Eol::CrLf).unwrap();
        assert_eq!(std::fs::read(&p).unwrap()[..6], [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]);
        let f = load(&p).unwrap();
        assert_eq!(
            (f.text.as_str(), f.encoding, f.eol),
            ("Привет\nмир\n", Encoding::Windows1251, Eol::CrLf)
        );
        let g = load_as(&p, Encoding::Koi8R).unwrap();
        assert_ne!(g.text, f.text, "перекодирование «открыть заново» меняет текст");
        let leftovers: Vec<_> = std::fs::read_dir(t.path()).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1, "временных файлов не осталось");
    }

    #[test]
    fn failed_save_leaves_original_intact() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.txt");
        std::fs::write(&p, "старое").unwrap();
        // Нельзя закодировать — на диск не пишем.
        assert!(save(&p, "😀", Encoding::Windows1251, Eol::Lf).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "старое");
        // Только для чтения.
        let mut perm = std::fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&p, perm.clone()).unwrap();
        let e = save(&p, "новое", Encoding::Utf8, Eol::Lf).unwrap_err();
        assert!(e.contains("только для чтения"), "{e}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "старое");
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&p, perm).unwrap();
        // Цель — папка.
        let d = t.path().join("dir");
        std::fs::create_dir(&d).unwrap();
        assert!(save(&d, "x", Encoding::Utf8, Eol::Lf).is_err());
        assert!(std::fs::read_dir(t.path())
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
    }

    #[test]
    fn search_case_word_regex() {
        let text = "Кот кот котёнок КОТ";
        assert_eq!(find_all(text, &opts("кот")).unwrap().len(), 4);
        let mut o = opts("кот");
        o.case_sensitive = true;
        assert_eq!(find_all(text, &o).unwrap().len(), 2);
        o.case_sensitive = false;
        o.whole_word = true;
        let r = find_all(text, &o).unwrap();
        assert_eq!(r.len(), 3, "«котёнок» не считается");
        assert_eq!(&text[r[1].clone()], "кот");
        let mut o = opts(r"к.т\b");
        o.regex = true;
        assert_eq!(find_all(text, &o).unwrap().len(), 3);
        o.query = "(".into();
        assert!(find_all(text, &o).unwrap_err().contains("регулярном"));
        assert!(find_all(text, &opts("")).unwrap().is_empty());
        // Спецсимволы в обычном режиме — как есть.
        assert_eq!(find_all("a.b a+b", &opts(".")).unwrap().len(), 1);
    }

    #[test]
    fn find_next_prev_wrap_around() {
        let text = "aa bb aa bb aa";
        let o = opts("aa");
        assert_eq!(find_next(text, &o, 0).unwrap(), Some(0..2));
        assert_eq!(find_next(text, &o, 1).unwrap(), Some(6..8));
        assert_eq!(find_next(text, &o, 13).unwrap(), Some(0..2), "обход по кругу");
        assert_eq!(find_prev(text, &o, 6).unwrap(), Some(0..2));
        assert_eq!(find_prev(text, &o, 0).unwrap(), Some(12..14));
        assert_eq!(find_next(text, &opts("zz"), 0).unwrap(), None);
    }

    #[test]
    fn replace_with_groups_and_single() {
        let mut o = opts(r"(\w+)@(\w+)");
        o.regex = true;
        o.replace = "$2:$1".into();
        let (s, n) = replace_all("ivan@mail, olga@post", &o).unwrap();
        assert_eq!((s.as_str(), n), ("mail:ivan, post:olga", 2));
        // В обычном режиме $1 — просто текст.
        let mut p = opts("a");
        p.replace = "$1".into();
        assert_eq!(replace_all("banana", &p).unwrap(), ("b$1n$1n$1".to_string(), 3));
        let mut q = opts("кот");
        q.replace = "пёс".into();
        let (s, end) = replace_one("кот и кот", &q, 10..16).unwrap();
        assert_eq!((s.as_str(), end), ("кот и пёс", 16));
        assert_eq!(replace_all("нет", &q).unwrap(), ("нет".to_string(), 0));
    }

    #[test]
    fn go_to_line() {
        let text = "один\nдва\n\nчетыре";
        assert_eq!(line_start(text, 1), 0);
        assert_eq!(line_start(text, 2), "один\n".len());
        assert_eq!(line_start(text, 4), "один\nдва\n\n".len());
        assert_eq!(line_start(text, 99), "один\nдва\n\n".len(), "дальше конца — последняя");
        assert_eq!(line_start(text, 0), 0);
        assert_eq!(line_col(text, 0), (1, 1));
        assert_eq!(line_col(text, "один\nдв".len()), (2, 3));
        assert_eq!(line_col(text, text.len()), (4, 7));
        // Смещение посреди символа сдвигается к границе.
        assert_eq!(line_col(text, 1), (1, 1));
    }
}
