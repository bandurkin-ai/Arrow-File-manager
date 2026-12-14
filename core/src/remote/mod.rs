//! Удалённые файлы по FTP, FTPS и SFTP.
//!
//! Все операции блокирующие: их вызывают из фоновых потоков, окно не ждёт сеть. Соединение живёт
//! в [`Session`]: она сама переподключается при обрыве и повторяет операцию, а загрузка
//! докачивается с того места, где оборвалась.

pub mod cred;
mod ftp;
mod session;
mod sftp;
pub mod transfer;

#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "testserver"))]
pub mod testserver;

use std::io::{self, Read, Write};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

pub use session::{Pool, Session};
pub use transfer::RemoteItem;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    Ftp,
    /// FTP поверх TLS (явный режим: AUTH TLS).
    #[default]
    Ftps,
    Sftp,
}

impl Protocol {
    pub const ALL: [Protocol; 3] = [Protocol::Ftp, Protocol::Ftps, Protocol::Sftp];

    pub fn title(self) -> &'static str {
        match self {
            Protocol::Ftp => "FTP",
            Protocol::Ftps => "FTPS (FTP через TLS)",
            Protocol::Sftp => "SFTP (SSH)",
        }
    }

    pub fn scheme(self) -> &'static str {
        match self {
            Protocol::Ftp => "ftp",
            Protocol::Ftps => "ftps",
            Protocol::Sftp => "sftp",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Ftp | Protocol::Ftps => 21,
            Protocol::Sftp => 22,
        }
    }
}

/// Настройки подключения. Пароль здесь не хранится: он лежит в хранилище учётных данных Windows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: u64,
    pub name: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Пассивный режим передачи данных (почти всегда нужен за NAT и файрволом).
    pub passive: bool,
    /// Папка, с которой начинать; пусто — домашняя папка пользователя на сервере.
    pub start_dir: String,
    /// Принимать любой сертификат сервера (FTPS). Небезопасно: только для своих серверов.
    pub trust_any_cert: bool,
    /// Отпечаток ключа сервера SFTP (`SHA256:…`). Пусто — требуется подтверждение перед первым входом.
    pub host_key: String,
    /// Сколько секунд ждать ответа сервера.
    pub timeout_secs: u32,
    /// Сколько параллельных соединений использовать для передачи.
    pub connections: usize,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            protocol: Protocol::Ftps,
            host: String::new(),
            port: 21,
            user: "anonymous".into(),
            passive: true,
            start_dir: String::new(),
            trust_any_cert: false,
            host_key: String::new(),
            timeout_secs: 20,
            connections: 4,
        }
    }
}

impl Profile {
    /// Проверка полей до подключения: понятное сообщение вместо ошибки сети.
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("Укажите адрес сервера".into());
        }
        if self.host.contains(char::is_whitespace) || self.host.contains('/') {
            return Err("Адрес сервера не должен содержать пробелов и «/»".into());
        }
        if self.port == 0 {
            return Err("Порт должен быть от 1 до 65535".into());
        }
        if self.user.trim().is_empty() {
            return Err("Укажите имя пользователя".into());
        }
        Ok(())
    }

    /// Как показывать подключение: имя, а если его нет — `sftp://user@host`.
    pub fn title(&self) -> String {
        if self.name.trim().is_empty() {
            format!("{}://{}@{}", self.protocol.scheme(), self.user, self.host)
        } else {
            self.name.trim().to_string()
        }
    }

    /// Задержка ответа сервера как `Duration` (не меньше 3 секунд).
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.timeout_secs.clamp(3, 600) as u64)
    }
}

/// Элемент удалённого каталога.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    /// Ссылка на файл или папку: в неё не заходим и сквозь неё не удаляем.
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Одно соединение с сервером. Пути — строки с `/`.
pub trait RemoteFs: Send {
    /// Текущая (домашняя) папка на сервере.
    fn home(&mut self) -> io::Result<String>;
    fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>>;
    fn mkdir(&mut self, path: &str) -> io::Result<()>;
    fn remove_file(&mut self, path: &str) -> io::Result<()>;
    fn remove_dir(&mut self, path: &str) -> io::Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()>;
    /// Размер файла; `None`, если сервер не умеет или файла нет.
    fn size(&mut self, path: &str) -> Option<u64>;
    /// Скачивает с позиции `offset`. `progress` получает число байт, переданных в этом вызове;
    /// если вернёт false, передача прерывается ошибкой `Interrupted`.
    fn download(
        &mut self,
        path: &str,
        out: &mut dyn Write,
        offset: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()>;
    /// Закачивает с позиции `offset` (дописывает в конец частично загруженного файла).
    fn upload(
        &mut self,
        path: &str,
        input: &mut dyn Read,
        offset: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()>;
    /// Лёгкий запрос, чтобы сервер не закрыл простаивающее соединение.
    fn keepalive(&mut self) -> io::Result<()>;
    /// Отпечаток ключа сервера, если протокол его даёт (SFTP).
    fn host_key(&self) -> Option<String> {
        None
    }
}

/// Что вернуло подключение.
pub struct Connected {
    pub fs: Box<dyn RemoteFs>,
    pub home: String,
}

/// Подключается и входит на сервер.
pub fn connect(p: &Profile, password: &str) -> io::Result<Connected> {
    p.validate()
        .map_err(|m| io::Error::new(io::ErrorKind::InvalidInput, m))?;
    let mut fs: Box<dyn RemoteFs> = match p.protocol {
        Protocol::Ftp | Protocol::Ftps => Box::new(ftp::FtpFs::connect(p, password)?),
        Protocol::Sftp => Box::new(sftp::SftpFs::connect(p, password)?),
    };
    let home = fs.home().unwrap_or_else(|_| "/".into());
    Ok(Connected { fs, home })
}

// ---------- пути на сервере ----------

/// A single filename safe to materialize on Windows as well as Unix.
pub(super) fn safe_name(n: &str) -> bool {
    if n.is_empty()
        || n.encode_utf16().count() > 255
        || n == "."
        || n == ".."
        || n.ends_with(['.', ' '])
        || n.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return false;
    }
    let stem = n.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
        })
}

/// Obtain an SFTP host fingerprint without sending credentials.
pub fn probe_host_key(p: &Profile) -> io::Result<String> {
    p.validate()
        .map_err(|m| io::Error::new(io::ErrorKind::InvalidInput, m))?;
    sftp::probe_host_key(p)
}

/// Склеивает папку и имя: `join("/a", "b")` → `/a/b`.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Папка выше. Корень остаётся корнем.
pub fn parent(path: &str) -> String {
    let t = path.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => t[..i].to_string(),
    }
}

/// Последняя часть пути.
pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// Ошибка, после которой стоит переподключиться и повторить.
pub fn is_transient(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        e.kind(),
        BrokenPipe | ConnectionReset | ConnectionAborted | NotConnected | TimedOut | UnexpectedEof | WouldBlock
    )
}

pub(crate) fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn names_must_be_safe_windows_components() {
        for n in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "C:foo",
            "x:stream",
            "nul.txt",
            "COM1",
            "lpt².log",
            "x.",
            "x ",
            "a\n",
            "a?b",
            "CONIN$",
            "con .txt",
        ] {
            assert!(!safe_name(n), "{n:?}");
        }
        for n in ["file.txt", "normal directory", "комната", "COM10.txt"] {
            assert!(safe_name(n));
        }
    }

    #[test]
    fn remote_paths() {
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(join("/", "b"), "/b");
        assert_eq!(join("", "b"), "b");
        assert_eq!(parent("/a/b/c"), "/a/b");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(parent("a"), "/");
        assert_eq!(file_name("/a/b.txt"), "b.txt");
        assert_eq!(file_name("/a/b/"), "b");
    }

    #[test]
    fn profile_validation_explains_the_problem() {
        let mut p = Profile::default();
        assert!(p.validate().unwrap_err().contains("адрес"));
        p.host = "exa mple.com".into();
        assert!(p.validate().is_err());
        p.host = "example.com".into();
        assert!(p.validate().is_ok());
        p.port = 0;
        assert!(p.validate().unwrap_err().contains("Порт"));
        p.port = 21;
        p.user = " ".into();
        assert!(p.validate().unwrap_err().contains("пользовател"));
        assert_eq!(
            Profile {
                host: "h".into(),
                user: "u".into(),
                ..Default::default()
            }
            .title(),
            "ftps://u@h"
        );
    }

    #[test]
    fn old_settings_without_new_fields_load() {
        let p: Profile = serde_json::from_str(r#"{"id":3,"host":"x"}"#).unwrap();
        assert_eq!((p.id, p.host.as_str(), p.passive, p.connections), (3, "x", true, 4));
    }
}
