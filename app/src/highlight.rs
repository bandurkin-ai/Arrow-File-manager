//! Лёгкий построчный подсвечиватель синтаксиса для редактора: без внешних зависимостей.
//! Язык определяется по расширению; между строками переносится только состояние
//! блочных комментариев, многострочных строк, ограждений Markdown и незакрытых тегов.

use std::ops::Range;

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    Comment,
    Str,
    Number,
    Keyword,
    Type,
    Tag,
    Key,
}

impl TokenKind {
    pub fn color(self) -> Color32 {
        match self {
            TokenKind::Plain => theme::text(),
            TokenKind::Comment => theme::syntax_comment(),
            TokenKind::Str => theme::syntax_string(),
            TokenKind::Number => theme::syntax_number(),
            TokenKind::Keyword => theme::syntax_keyword(),
            TokenKind::Type => theme::syntax_type(),
            TokenKind::Tag => theme::syntax_tag(),
            TokenKind::Key => theme::syntax_key(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Plain,
    Rust,
    Python,
    Js,
    Json,
    Markup,
    Css,
    Ini,
    Toml,
    Yaml,
    Markdown,
    CLike,
    Shell,
    Bat,
    Ps1,
    Sql,
    Lua,
    Php,
}

impl Lang {
    pub fn from_ext(ext: &str) -> Lang {
        match ext.to_lowercase().as_str() {
            "rs" => Lang::Rust,
            "py" | "pyw" => Lang::Python,
            "js" | "mjs" | "cjs" | "ts" | "jsx" | "tsx" => Lang::Js,
            "json" | "jsonc" => Lang::Json,
            "xml" | "html" | "htm" | "svg" | "xaml" | "xhtml" | "csproj" | "config" => Lang::Markup,
            "css" | "scss" | "less" => Lang::Css,
            "ini" | "cfg" | "conf" | "inf" => Lang::Ini,
            "toml" => Lang::Toml,
            "yaml" | "yml" => Lang::Yaml,
            "md" | "markdown" => Lang::Markdown,
            "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "cs" | "java" | "go" => Lang::CLike,
            "sh" | "bash" | "zsh" => Lang::Shell,
            "bat" | "cmd" => Lang::Bat,
            "ps1" | "psm1" => Lang::Ps1,
            "sql" => Lang::Sql,
            "lua" => Lang::Lua,
            "php" => Lang::Php,
            _ => Lang::Plain,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Lang::Plain => "Текст",
            Lang::Rust => "Rust",
            Lang::Python => "Python",
            Lang::Js => "JavaScript/TypeScript",
            Lang::Json => "JSON",
            Lang::Markup => "XML/HTML",
            Lang::Css => "CSS",
            Lang::Ini => "INI",
            Lang::Toml => "TOML",
            Lang::Yaml => "YAML",
            Lang::Markdown => "Markdown",
            Lang::CLike => "C/C++/C#/Java/Go",
            Lang::Shell => "Shell",
            Lang::Bat => "Batch",
            Lang::Ps1 => "PowerShell",
            Lang::Sql => "SQL",
            Lang::Lua => "Lua",
            Lang::Php => "PHP",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyMode {
    None,
    /// `ключ: значение` в начале строки.
    Colon,
    /// `ключ = значение` в начале строки.
    Equals,
    /// Строка в кавычках, за которой идёт `:`.
    JsonString,
    /// Свойства CSS: `имя: значение`.
    CssProp,
}

struct Spec {
    line: &'static [&'static str],
    /// (начало, конец, вид) — блоки, которые могут занимать несколько строк.
    blocks: &'static [(&'static str, &'static str, TokenKind)],
    quotes: &'static [char],
    keywords: &'static [&'static str],
    ci: bool,
    /// Идентификаторы с заглавной буквы — имена типов.
    types: bool,
    /// `$имя` — переменная (показываем как тип).
    dollar: bool,
    /// Строка, начинающаяся с `#`, — директива препроцессора.
    preproc: bool,
    keys: KeyMode,
}

const NONE: Spec = Spec {
    line: &[],
    blocks: &[],
    quotes: &[],
    keywords: &[],
    ci: false,
    types: false,
    dollar: false,
    preproc: false,
    keys: KeyMode::None,
};

const BLOCK_C: (&str, &str, TokenKind) = ("/*", "*/", TokenKind::Comment);

fn spec(lang: Lang) -> Spec {
    match lang {
        Lang::Plain | Lang::Markdown | Lang::Markup => NONE,
        Lang::Rust => Spec {
            line: &["//"],
            blocks: &[BLOCK_C],
            quotes: &['"', '\''],
            keywords: &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
                "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
                "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
                "where", "while",
            ],
            types: true,
            ..NONE
        },
        Lang::Python => Spec {
            line: &["#"],
            blocks: &[("\"\"\"", "\"\"\"", TokenKind::Str), ("'''", "'''", TokenKind::Str)],
            quotes: &['"', '\''],
            keywords: &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else",
                "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "None",
                "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while", "with", "yield",
            ],
            types: true,
            ..NONE
        },
        Lang::Js => Spec {
            line: &["//"],
            blocks: &[BLOCK_C],
            quotes: &['"', '\'', '`'],
            keywords: &[
                "async",
                "await",
                "break",
                "case",
                "catch",
                "class",
                "const",
                "continue",
                "default",
                "delete",
                "do",
                "else",
                "enum",
                "export",
                "extends",
                "false",
                "finally",
                "for",
                "from",
                "function",
                "if",
                "implements",
                "import",
                "in",
                "instanceof",
                "interface",
                "let",
                "new",
                "null",
                "of",
                "private",
                "protected",
                "public",
                "readonly",
                "return",
                "static",
                "super",
                "switch",
                "this",
                "throw",
                "true",
                "try",
                "type",
                "typeof",
                "undefined",
                "var",
                "void",
                "while",
                "yield",
            ],
            types: true,
            ..NONE
        },
        Lang::Json => Spec {
            keywords: &["true", "false", "null"],
            quotes: &['"'],
            keys: KeyMode::JsonString,
            ..NONE
        },
        Lang::Css => Spec {
            blocks: &[BLOCK_C],
            quotes: &['"', '\''],
            keys: KeyMode::CssProp,
            ..NONE
        },
        Lang::Ini => Spec {
            line: &[";", "#"],
            quotes: &['"'],
            keywords: &["true", "false", "yes", "no", "on", "off"],
            ci: true,
            keys: KeyMode::Equals,
            ..NONE
        },
        Lang::Toml => Spec {
            line: &["#"],
            quotes: &['"', '\''],
            keywords: &["true", "false"],
            keys: KeyMode::Equals,
            ..NONE
        },
        Lang::Yaml => Spec {
            line: &["#"],
            quotes: &['"', '\''],
            keywords: &["true", "false", "null", "yes", "no"],
            ci: true,
            keys: KeyMode::Colon,
            ..NONE
        },
        Lang::CLike => Spec {
            line: &["//"],
            blocks: &[BLOCK_C],
            quotes: &['"', '\'', '`'],
            keywords: &[
                "abstract",
                "auto",
                "bool",
                "break",
                "case",
                "catch",
                "char",
                "chan",
                "class",
                "const",
                "continue",
                "default",
                "defer",
                "delete",
                "do",
                "double",
                "else",
                "enum",
                "extends",
                "extern",
                "false",
                "final",
                "finally",
                "float",
                "for",
                "func",
                "go",
                "goto",
                "if",
                "implements",
                "import",
                "inline",
                "int",
                "interface",
                "long",
                "map",
                "namespace",
                "new",
                "nil",
                "null",
                "nullptr",
                "override",
                "package",
                "private",
                "protected",
                "public",
                "range",
                "return",
                "short",
                "signed",
                "sizeof",
                "static",
                "string",
                "struct",
                "switch",
                "template",
                "this",
                "throw",
                "throws",
                "true",
                "try",
                "typedef",
                "typename",
                "union",
                "unsigned",
                "using",
                "var",
                "virtual",
                "void",
                "volatile",
                "while",
            ],
            types: true,
            preproc: true,
            ..NONE
        },
        Lang::Shell => Spec {
            line: &["#"],
            quotes: &['"', '\''],
            keywords: &[
                "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "in",
                "function", "return", "exit", "export", "local", "readonly", "echo", "cd", "set", "unset", "source",
            ],
            dollar: true,
            ..NONE
        },
        Lang::Bat => Spec {
            line: &["::"],
            quotes: &['"'],
            keywords: &[
                "echo",
                "set",
                "if",
                "else",
                "for",
                "in",
                "do",
                "goto",
                "call",
                "exit",
                "not",
                "exist",
                "defined",
                "errorlevel",
                "setlocal",
                "endlocal",
                "pause",
                "cd",
                "copy",
                "move",
                "del",
                "mkdir",
                "rmdir",
                "start",
                "shift",
                "title",
                "cls",
                "off",
                "on",
                "equ",
                "neq",
                "lss",
                "gtr",
                "leq",
                "geq",
            ],
            ci: true,
            ..NONE
        },
        Lang::Ps1 => Spec {
            line: &["#"],
            blocks: &[("<#", "#>", TokenKind::Comment)],
            quotes: &['"', '\''],
            keywords: &[
                "begin", "break", "catch", "class", "continue", "do", "else", "elseif", "end", "exit", "filter",
                "finally", "for", "foreach", "function", "if", "in", "param", "process", "return", "switch", "throw",
                "trap", "try", "until", "using", "while",
            ],
            ci: true,
            dollar: true,
            ..NONE
        },
        Lang::Sql => Spec {
            line: &["--"],
            blocks: &[BLOCK_C],
            quotes: &['\'', '"'],
            keywords: &[
                "add", "all", "alter", "and", "as", "asc", "between", "by", "case", "column", "create", "database",
                "default", "delete", "desc", "distinct", "drop", "else", "end", "exists", "from", "full", "group",
                "having", "in", "index", "inner", "insert", "into", "is", "join", "key", "left", "like", "limit",
                "not", "null", "on", "or", "order", "outer", "primary", "right", "select", "set", "table", "then",
                "top", "union", "unique", "update", "values", "view", "when", "where", "with",
            ],
            ci: true,
            ..NONE
        },
        Lang::Lua => Spec {
            line: &["--"],
            blocks: &[("--[[", "]]", TokenKind::Comment), ("[[", "]]", TokenKind::Str)],
            quotes: &['"', '\''],
            keywords: &[
                "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local",
                "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
            ],
            ..NONE
        },
        Lang::Php => Spec {
            line: &["//", "#"],
            blocks: &[BLOCK_C],
            quotes: &['"', '\''],
            keywords: &[
                "abstract",
                "array",
                "as",
                "break",
                "case",
                "catch",
                "class",
                "const",
                "continue",
                "default",
                "do",
                "echo",
                "else",
                "elseif",
                "extends",
                "false",
                "final",
                "finally",
                "for",
                "foreach",
                "function",
                "if",
                "implements",
                "include",
                "interface",
                "namespace",
                "new",
                "null",
                "private",
                "protected",
                "public",
                "require",
                "return",
                "static",
                "switch",
                "this",
                "throw",
                "true",
                "try",
                "use",
                "var",
                "while",
            ],
            ci: true,
            types: true,
            dollar: true,
            ..NONE
        },
    }
}

/// Что переходит с одной строки на другую.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Номер открытого блока в `Spec::blocks` + 1 (0 — нет).
    block: u8,
    /// Markdown: внутри ограждения кода.
    fence: bool,
    /// Разметка: внутри незакрытого тега.
    in_tag: bool,
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

struct Out {
    toks: Vec<(Range<usize>, TokenKind)>,
}

impl Out {
    fn push(&mut self, start: usize, end: usize, kind: TokenKind) {
        if start >= end {
            return;
        }
        if let Some((r, k)) = self.toks.last_mut() {
            if *k == kind && r.end == start {
                r.end = end;
                return;
            }
        }
        self.toks.push((start..end, kind));
    }
}

fn next_char(s: &str, i: usize) -> Option<char> {
    s[i..].chars().next()
}

/// Конец строки в кавычках, которая началась в `i`; если не закрыта — конец строки.
fn string_end(line: &str, i: usize, q: char, escapes: bool) -> usize {
    let mut it = line[i + q.len_utf8()..].char_indices();
    let base = i + q.len_utf8();
    while let Some((k, c)) = it.next() {
        if escapes && c == '\\' {
            it.next();
        } else if c == q {
            return base + k + c.len_utf8();
        }
    }
    line.len()
}

fn first_non_space(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Разбирает одну строку (без перевода строки) с учётом состояния предыдущей.
pub fn tokenize_line(lang: Lang, line: &str, st: &mut State) -> Vec<(Range<usize>, TokenKind)> {
    let mut out = Out { toks: Vec::new() };
    match lang {
        Lang::Plain => out.push(0, line.len(), TokenKind::Plain),
        Lang::Markdown => markdown_line(line, st, &mut out),
        Lang::Markup => markup_line(line, st, &mut out),
        _ => generic_line(lang, line, st, &mut out),
    }
    out.toks
}

fn markdown_line(line: &str, st: &mut State, out: &mut Out) {
    let t = line.trim_start();
    if t.starts_with("```") || t.starts_with("~~~") {
        st.fence = !st.fence;
        out.push(0, line.len(), TokenKind::Str);
        return;
    }
    if st.fence {
        out.push(0, line.len(), TokenKind::Str);
        return;
    }
    let hashes = t.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with([' ', '\t']) {
        out.push(0, line.len(), TokenKind::Tag);
        return;
    }
    if t.starts_with('>') {
        out.push(0, line.len(), TokenKind::Comment);
        return;
    }
    // Список и `код` внутри строки.
    let mut i = 0;
    let lead = first_non_space(line);
    let marker = ["- ", "* ", "+ "].iter().any(|m| t.starts_with(m))
        || t.split_once(". ")
            .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if marker {
        let end = lead + line[lead..].find(' ').unwrap_or(0) + 1;
        out.push(0, lead, TokenKind::Plain);
        out.push(lead, end, TokenKind::Keyword);
        i = end;
    }
    while i < line.len() {
        let c = next_char(line, i).unwrap();
        if c == '`' {
            let end = line[i + 1..].find('`').map_or(line.len(), |k| i + 1 + k + 1);
            out.push(i, end, TokenKind::Str);
            i = end;
        } else {
            out.push(i, i + c.len_utf8(), TokenKind::Plain);
            i += c.len_utf8();
        }
    }
}

fn markup_line(line: &str, st: &mut State, out: &mut Out) {
    let mut i = 0;
    while i < line.len() {
        if st.block == 1 {
            // Внутри <!-- -->.
            match line[i..].find("-->") {
                Some(k) => {
                    out.push(i, i + k + 3, TokenKind::Comment);
                    i += k + 3;
                    st.block = 0;
                }
                None => {
                    out.push(i, line.len(), TokenKind::Comment);
                    return;
                }
            }
            continue;
        }
        let c = next_char(line, i).unwrap();
        if st.in_tag {
            match c {
                '>' => {
                    out.push(i, i + 1, TokenKind::Tag);
                    st.in_tag = false;
                    i += 1;
                }
                '"' | '\'' => {
                    let end = string_end(line, i, c, false);
                    out.push(i, end, TokenKind::Str);
                    i = end;
                }
                c if is_ident_start(c) => {
                    let end = i + line[i..]
                        .find(|c: char| !(is_ident(c) || c == '-' || c == ':'))
                        .unwrap_or(line.len() - i);
                    out.push(i, end, TokenKind::Key);
                    i = end;
                }
                '/' | '?' => {
                    out.push(i, i + 1, TokenKind::Tag);
                    i += 1;
                }
                _ => {
                    out.push(i, i + c.len_utf8(), TokenKind::Plain);
                    i += c.len_utf8();
                }
            }
            continue;
        }
        if line[i..].starts_with("<!--") {
            st.block = 1;
            out.push(i, i + 4, TokenKind::Comment);
            i += 4;
            continue;
        }
        let after = line[i + c.len_utf8()..].chars().next();
        if c == '<' && after.is_some_and(|a| is_ident_start(a) || matches!(a, '/' | '!' | '?')) {
            let name_start = i + 1 + usize::from(matches!(after, Some('/' | '!' | '?')));
            let end = name_start
                + line[name_start..]
                    .find(|c: char| !(is_ident(c) || c == '-' || c == ':' || c == '.'))
                    .unwrap_or(line.len() - name_start);
            out.push(i, end, TokenKind::Tag);
            st.in_tag = true;
            i = end;
            continue;
        }
        if c == '&' {
            if let Some(k) = line[i..].find(';').filter(|&k| k <= 8) {
                out.push(i, i + k + 1, TokenKind::Number);
                i += k + 1;
                continue;
            }
        }
        out.push(i, i + c.len_utf8(), TokenKind::Plain);
        i += c.len_utf8();
    }
}

fn is_keyword(sp: &Spec, word: &str) -> bool {
    if sp.ci {
        sp.keywords.iter().any(|k| k.eq_ignore_ascii_case(word))
    } else {
        sp.keywords.contains(&word)
    }
}

/// Ключ в начале строки для YAML/INI/TOML: длина ключа или `None`.
fn line_key_len(line: &str, mode: KeyMode) -> Option<(usize, usize)> {
    let lead = first_non_space(line);
    let mut s = lead;
    if mode == KeyMode::Colon {
        // Элемент списка: «- ключ: значение».
        while line[s..].starts_with("- ") {
            s += 2 + first_non_space(&line[s + 2..]);
        }
    }
    let rest = &line[s..];
    if rest.is_empty() || rest.starts_with(['#', ';', '[']) {
        return None;
    }
    match mode {
        KeyMode::Colon => {
            let k = rest.find(':')?;
            let after = &rest[k + 1..];
            if k == 0
                || !(after.is_empty() || after.starts_with([' ', '\t']))
                || rest[..k].contains(['"', '\'']) && !rest.starts_with(['"', '\''])
            {
                return None;
            }
            Some((s, s + k))
        }
        KeyMode::Equals => {
            let k = rest.find('=')?;
            if k == 0 {
                return None;
            }
            Some((s, s + rest[..k].trim_end().len()))
        }
        _ => None,
    }
}

fn generic_line(lang: Lang, line: &str, st: &mut State, out: &mut Out) {
    let sp = spec(lang);
    let n = line.len();
    let mut i = 0;
    // Секции INI/TOML и метки .bat.
    let lead = first_non_space(line);
    if matches!(lang, Lang::Ini | Lang::Toml) && line[lead..].starts_with('[') && st.block == 0 {
        out.push(0, n, TokenKind::Tag);
        return;
    }
    if lang == Lang::Bat && st.block == 0 {
        let t = &line[lead..];
        if t.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("rem"))
            && (t.len() == 3 || t.get(3..).is_some_and(|r| r.starts_with([' ', '\t'])))
        {
            out.push(0, n, TokenKind::Comment);
            return;
        }
        if t.starts_with(':') && !t.starts_with("::") {
            out.push(0, n, TokenKind::Tag);
            return;
        }
    }
    if sp.preproc && st.block == 0 && line[lead..].starts_with('#') {
        out.push(0, lead, TokenKind::Plain);
        let end = ["//", "/*"]
            .iter()
            .filter_map(|c| line[lead..].find(c).map(|k| lead + k))
            .min()
            .unwrap_or(n);
        out.push(lead, end, TokenKind::Keyword);
        i = end;
    }
    let key_range = matches!(sp.keys, KeyMode::Colon | KeyMode::Equals)
        .then(|| line_key_len(line, sp.keys))
        .flatten()
        .filter(|_| st.block == 0);
    let mut prev_ident = false;
    while i < n {
        // Открытый многострочный блок.
        if st.block > 0 {
            let (_, close, kind) = sp.blocks[st.block as usize - 1];
            match line[i..].find(close) {
                Some(k) => {
                    let end = i + k + close.len();
                    out.push(i, end, kind);
                    i = end;
                    st.block = 0;
                }
                None => {
                    out.push(i, n, kind);
                    return;
                }
            }
            prev_ident = false;
            continue;
        }
        let rest = &line[i..];
        let c = next_char(line, i).unwrap();
        if let Some((ks, ke)) = key_range {
            if i == ks {
                out.push(i, ke, TokenKind::Key);
                i = ke;
                continue;
            }
        }
        // Блоки (/* */, """ """, <# #>) важнее строчных комментариев: `--[[` перед `--`.
        if let Some(b) = sp.blocks.iter().position(|(open, ..)| rest.starts_with(open)) {
            st.block = b as u8 + 1;
            let open = sp.blocks[b].0;
            out.push(i, i + open.len(), sp.blocks[b].2);
            i += open.len();
            prev_ident = false;
            continue;
        }
        if sp.line.iter().any(|l| rest.starts_with(l)) {
            out.push(i, n, TokenKind::Comment);
            return;
        }
        if sp.keys == KeyMode::JsonString && c == '"' {
            let end = string_end(line, i, '"', true);
            let key = line[end..].trim_start().starts_with(':');
            out.push(i, end, if key { TokenKind::Key } else { TokenKind::Str });
            i = end;
            continue;
        }
        if sp.quotes.contains(&c) {
            // Rust: '\'' — символ, а `'a` — время жизни.
            if lang == Lang::Rust && c == '\'' {
                let mut it = rest[1..].chars();
                let (a, b) = (it.next(), it.next());
                let is_char = match (a, b) {
                    (Some('\\'), _) => true,
                    (Some(x), Some('\'')) => x != '\'',
                    _ => false,
                };
                if !is_char {
                    let end = i + 1 + rest[1..].find(|c: char| !is_ident(c)).unwrap_or(rest.len() - 1);
                    out.push(i, end, TokenKind::Type);
                    i = end;
                    continue;
                }
            }
            let escapes = !(lang == Lang::Bat || lang == Lang::Sql || (lang == Lang::Shell && c == '\''));
            let end = string_end(line, i, c, escapes);
            out.push(i, end, TokenKind::Str);
            i = end;
            prev_ident = false;
            continue;
        }
        if c == '%' && lang == Lang::Bat {
            if let Some(k) = rest[1..].find('%') {
                out.push(i, i + k + 2, TokenKind::Type);
                i += k + 2;
                continue;
            }
        }
        if c == '@' && lang == Lang::Css {
            let end = i
                + 1
                + rest[1..]
                    .find(|c: char| !(is_ident(c) || c == '-'))
                    .unwrap_or(rest.len() - 1);
            out.push(i, end, TokenKind::Keyword);
            i = end;
            continue;
        }
        if c == '#' && lang == Lang::Css {
            let end = i
                + 1
                + rest[1..]
                    .find(|c: char| !c.is_ascii_hexdigit())
                    .unwrap_or(rest.len() - 1);
            if matches!(end - i - 1, 3 | 4 | 6 | 8) {
                out.push(i, end, TokenKind::Number);
                i = end;
                continue;
            }
        }
        if c == '$' && sp.dollar {
            let body = &rest[1..];
            let len = if body.starts_with('{') {
                body.find('}').map_or(body.len(), |k| k + 1)
            } else {
                body.find(|c: char| !is_ident(c)).unwrap_or(body.len())
            };
            out.push(i, i + 1 + len, TokenKind::Type);
            i += 1 + len;
            continue;
        }
        if c.is_ascii_digit() && !prev_ident {
            let mut end = i;
            let mut it = line[i..].char_indices().peekable();
            while let Some((k, ch)) = it.next() {
                let ok = ch.is_ascii_alphanumeric()
                    || ch == '_'
                    || (ch == '.' && it.peek().is_some_and(|(_, d)| d.is_ascii_digit()));
                if !ok {
                    break;
                }
                end = i + k + ch.len_utf8();
            }
            out.push(i, end, TokenKind::Number);
            i = end;
            prev_ident = false;
            continue;
        }
        if is_ident_start(c) {
            let mut end = i + line[i..].find(|c: char| !is_ident(c)).unwrap_or(n - i);
            if lang == Lang::Css {
                // Свойство CSS: слово (с дефисами) и двоеточие с пробелом после него.
                let w = line[i..]
                    .find(|c: char| !(is_ident(c) || c == '-'))
                    .map_or(n, |k| i + k);
                let after = &line[w..];
                if after.trim_start().starts_with(':')
                    && !after.trim_start().starts_with("::")
                    && after.trim_start()[1..].starts_with([' ', '\t'])
                {
                    out.push(i, w, TokenKind::Key);
                    i = w;
                    continue;
                }
                end = w;
            }
            let word = &line[i..end];
            let kind = if is_keyword(&sp, word) {
                TokenKind::Keyword
            } else if sp.types && word.chars().next().is_some_and(char::is_uppercase) && word.chars().count() > 1 {
                TokenKind::Type
            } else {
                TokenKind::Plain
            };
            out.push(i, end, kind);
            i = end;
            prev_ident = true;
            continue;
        }
        out.push(i, i + c.len_utf8(), TokenKind::Plain);
        i += c.len_utf8();
        prev_ident = false;
    }
}

/// Токены всех строк текста.
#[cfg(test)]
pub fn tokenize(lang: Lang, text: &str) -> Vec<Vec<(Range<usize>, TokenKind)>> {
    let mut st = State::default();
    text.split('\n').map(|l| tokenize_line(lang, l, &mut st)).collect()
}

/// Подсветка найденных совпадений поверх синтаксической.
#[derive(Default)]
pub struct Overlay<'a> {
    /// Отсортированные непересекающиеся совпадения (байты в тексте).
    pub matches: &'a [Range<usize>],
    pub current: Option<Range<usize>>,
}

/// Собирает текст для `TextEdit`: цвета по токенам, фон у совпадений.
pub fn build_job(lang: Lang, text: &str, font: FontId, wrap_width: f32, overlay: &Overlay) -> LayoutJob {
    let mut job = LayoutJob {
        text: String::with_capacity(text.len()),
        ..Default::default()
    };
    job.wrap.max_width = wrap_width;
    let hit_bg = theme::mark().gamma_multiply(0.38);
    let cur_bg = theme::accent().gamma_multiply(0.6);
    let mut st = State::default();
    let mut mi = 0;
    let mut base = 0;
    // Совпадения могли быть найдены в прежнем тексте (набор букв в этом же кадре): лишние отбрасываем.
    let ms: Vec<std::ops::Range<usize>> = overlay
        .matches
        .iter()
        .filter(|m| m.end <= text.len() && text.is_char_boundary(m.start) && text.is_char_boundary(m.end))
        .cloned()
        .collect();
    let lines: Vec<&str> = text.split('\n').collect();
    for (n, line) in lines.iter().enumerate() {
        let mut toks = tokenize_line(lang, line, &mut st);
        if n + 1 < lines.len() {
            toks.push((line.len()..line.len() + 1, TokenKind::Plain));
        }
        for (r, kind) in toks {
            let (mut pos, end) = (base + r.start, base + r.end);
            while pos < end {
                while mi < ms.len() && ms[mi].end <= pos {
                    mi += 1;
                }
                let m = ms.get(mi);
                let (seg_end, hit) = match m {
                    Some(m) if m.start <= pos => (end.min(m.end), true),
                    Some(m) if m.start < end => (m.start, false),
                    _ => (end, false),
                };
                let background = match (hit, m) {
                    (true, Some(m)) if overlay.current.as_ref() == Some(m) => cur_bg,
                    (true, _) => hit_bg,
                    _ => Color32::TRANSPARENT,
                };
                // Перевод строки лежит в тексте: он не из `line`, поэтому берём срез общего текста.
                job.append(
                    &text[pos..seg_end],
                    0.0,
                    TextFormat {
                        font_id: font.clone(),
                        color: kind.color(),
                        background,
                        expand_bg: 0.0,
                        ..Default::default()
                    },
                );
                pos = seg_end;
            }
        }
        base += line.len() + 1;
    }
    if job.sections.is_empty() {
        job.append(
            "",
            0.0,
            TextFormat {
                font_id: font,
                color: theme::text(),
                ..Default::default()
            },
        );
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenKind::*;

    fn kinds(lang: Lang, line: &str) -> Vec<(&str, TokenKind)> {
        let mut st = State::default();
        tokenize_line(lang, line, &mut st)
            .into_iter()
            .map(|(r, k)| (&line[r], k))
            .collect()
    }

    #[test]
    fn language_by_extension() {
        assert_eq!(Lang::from_ext("RS"), Lang::Rust);
        assert_eq!(Lang::from_ext("tsx"), Lang::Js);
        assert_eq!(Lang::from_ext("htm"), Lang::Markup);
        assert_eq!(Lang::from_ext("csv"), Lang::Plain);
        assert_eq!(Lang::from_ext("txt"), Lang::Plain);
        assert_eq!(Lang::from_ext(""), Lang::Plain);
    }

    #[test]
    fn slashes_inside_a_string_are_not_a_comment() {
        let t = kinds(Lang::Rust, r#"let u = "http://x.y"; // конец"#);
        assert!(t.contains(&(r#""http://x.y""#, Str)), "{t:?}");
        assert_eq!(t.last().unwrap(), &("// конец", Comment));
        assert_eq!(t[0], ("let", Keyword));
    }

    #[test]
    fn block_comment_spans_lines() {
        let toks = tokenize(Lang::CLike, "int a; /* один\nдва\nтри */ int b;");
        assert_eq!(toks[1], vec![(0.."два".len(), Comment)]);
        assert_eq!(toks[2][0].1, Comment);
        let third = "три */ int b;";
        assert_eq!(&third[toks[2][0].0.clone()], "три */");
        assert!(toks[2].iter().any(|(r, k)| &third[r.clone()] == "int" && *k == Keyword));
        // Блок закрылся: следующая строка снова код.
        let toks = tokenize(Lang::CLike, "/* a\n*/\nint x;");
        assert_eq!(toks[2][0].1, Keyword);
    }

    #[test]
    fn json_keys_and_values() {
        let t = kinds(Lang::Json, r#"  "имя": "значение", "n": 12, "ok": true"#);
        assert!(t.contains(&(r#""имя""#, Key)), "{t:?}");
        assert!(t.contains(&(r#""значение""#, Str)));
        assert!(t.contains(&("12", Number)));
        assert!(t.contains(&("true", Keyword)));
        assert!(t.contains(&(r#""n""#, Key)));
    }

    #[test]
    fn multibyte_ranges_stay_on_char_boundaries() {
        for (lang, line) in [
            (Lang::Rust, "let s = \"Привет, мир\"; // Ёж 日本"),
            (Lang::Python, "x = 'жук' # комментарий"),
            (Lang::Markup, "<p class=\"щит\">Текст &amp; ещё</p>"),
            (Lang::Yaml, "ключ: значение # заметка"),
            (Lang::Markdown, "- пункт `код` и ещё"),
            (Lang::Json, "{\"ключ\": \"💥\"}"),
            (Lang::Css, "a { цвет: #fff; margin: 10px }"),
        ] {
            let mut st = State::default();
            let toks = tokenize_line(lang, line, &mut st);
            let mut end = 0;
            for (r, _) in &toks {
                assert_eq!(r.start, end, "{lang:?}: дыра или перекрытие в {toks:?}");
                assert!(line.is_char_boundary(r.start) && line.is_char_boundary(r.end));
                end = r.end;
            }
            assert_eq!(end, line.len(), "{lang:?}: токены покрывают строку");
        }
    }

    #[test]
    fn rust_lifetime_vs_char_literal() {
        let t = kinds(Lang::Rust, "fn f<'a>(c: char) { let x = 'z'; let n = '\\n'; }");
        assert!(t.contains(&("'a", Type)), "{t:?}");
        assert!(t.contains(&("'z'", Str)));
        assert!(t.contains(&("'\\n'", Str)));
    }

    #[test]
    fn numbers_and_identifiers_with_digits() {
        let t = kinds(Lang::Js, "let x1 = 0x1F + 3.14 + y2;");
        assert!(t.contains(&("0x1F", Number)));
        assert!(t.contains(&("3.14", Number)));
        assert!(!t.iter().any(|(s, k)| *s == "1" && *k == Number));
    }

    #[test]
    fn markup_tags_attributes_and_comments() {
        let toks = tokenize(Lang::Markup, "<div id=\"a\">текст</div>\n<!-- один\nдва --> <br/>");
        let l = "<div id=\"a\">текст</div>";
        let s: Vec<_> = toks[0].iter().map(|(r, k)| (&l[r.clone()], *k)).collect();
        assert_eq!(s[0], ("<div", Tag));
        assert!(s.contains(&("id", Key)));
        assert!(s.contains(&("\"a\"", Str)));
        assert!(s.contains(&("</div>", Tag)));
        assert_eq!(toks[1][0].1, Comment);
        assert_eq!(toks[2][0].1, Comment);
    }

    #[test]
    fn key_value_formats() {
        let t = kinds(Lang::Yaml, "  name: Strela # c");
        assert_eq!(t[0], ("  ", Plain));
        assert!(t.contains(&("name", Key)));
        assert_eq!(t.last().unwrap(), &("# c", Comment));
        let t = kinds(Lang::Toml, "version = \"0.1\"");
        assert_eq!(t[0], ("version", Key));
        assert!(t.contains(&("\"0.1\"", Str)));
        assert_eq!(kinds(Lang::Ini, "[main]"), vec![("[main]", Tag)]);
        let t = kinds(Lang::Ini, "; заметка");
        assert_eq!(t, vec![("; заметка", Comment)]);
    }

    #[test]
    fn markdown_headings_and_fences() {
        let toks = tokenize(Lang::Markdown, "# Заголовок\n```rust\nlet a;\n```\nтекст `код`");
        assert_eq!(toks[0][0].1, Tag);
        assert_eq!(toks[2][0].1, Str, "внутри ограждения");
        assert_eq!(toks[4].last().unwrap().1, Str);
        assert_eq!(toks[4][0].1, Plain);
    }

    #[test]
    fn bat_comments_labels_and_vars() {
        assert_eq!(kinds(Lang::Bat, "REM привет"), vec![("REM привет", Comment)]);
        assert_eq!(kinds(Lang::Bat, ":метка"), vec![(":метка", Tag)]);
        let t = kinds(Lang::Bat, "echo %PATH%");
        assert!(t.contains(&("echo", Keyword)) && t.contains(&("%PATH%", Type)), "{t:?}");
    }

    #[test]
    fn python_triple_quotes_span_lines() {
        let toks = tokenize(Lang::Python, "def f():\n    \"\"\"док\n    строка\"\"\"\n    return 1");
        assert_eq!(toks[1].last().unwrap().1, Str);
        assert_eq!(toks[2][0].1, Str);
        assert!(toks[3].iter().any(|(_, k)| *k == Number));
    }

    #[test]
    fn css_properties_and_colors() {
        let t = kinds(Lang::Css, "a:hover { color: #1a2b3c; margin: 10px; }");
        assert!(t.contains(&("color", Key)), "{t:?}");
        assert!(t.contains(&("#1a2b3c", Number)));
        assert!(t.contains(&("10px", Number)));
        assert!(!t.iter().any(|(s, k)| *s == "a" && *k == Key));
    }

    #[test]
    fn plain_text_is_single_token_and_empty_line_is_empty() {
        assert_eq!(kinds(Lang::Plain, "a, b"), vec![("a, b", Plain)]);
        assert!(kinds(Lang::Rust, "").is_empty());
    }

    #[test]
    fn job_covers_text_exactly_and_marks_matches() {
        let text = "fn a() {}\n// кот\nкот";
        let first = text.find("кот").unwrap();
        let m = vec![first..first + 6, text.rfind("кот").unwrap()..text.len()];
        let ov = Overlay {
            matches: &m,
            current: Some(m[1].clone()),
        };
        let job = build_job(Lang::Rust, text, FontId::monospace(13.0), f32::INFINITY, &ov);
        assert_eq!(job.text, text);
        let marked = job
            .sections
            .iter()
            .filter(|s| s.format.background != Color32::TRANSPARENT)
            .count();
        assert!(marked >= 2);
        assert!(job
            .sections
            .iter()
            .all(|s| text.is_char_boundary(usize::from(s.byte_range.start))));
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn stale_matches_do_not_panic() {
        // Совпадение посчитано по старому тексту и попадает внутрь «ё».
        let text = "aёёё кот";
        let m = vec![1..2, 3..9, 50..60];
        let ov = Overlay {
            matches: &m,
            current: None,
        };
        let job = build_job(Lang::Plain, text, egui::FontId::monospace(12.0), f32::INFINITY, &ov);
        assert_eq!(job.text, text);
    }

    #[test]
    fn bat_line_starting_with_cyrillic_does_not_panic() {
        for l in ["ёж", "r>ж", "reж", "rem", "rem x", "Rem\tx"] {
            let mut st = State::default();
            let _ = tokenize_line(Lang::Bat, l, &mut st);
        }
    }
}
