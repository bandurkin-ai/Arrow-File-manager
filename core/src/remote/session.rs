//! Сессия: соединение с переподключением и пул соединений для параллельной передачи.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{connect, is_transient, Profile, RemoteEntry, RemoteFs};

/// Сколько раз повторяем операцию после обрыва и сколько ждём между попытками.
const RETRIES: usize = 3;
const BACKOFF: [u64; RETRIES] = [1, 2, 4];

/// Одно соединение, которое само переподключается, если сеть оборвалась.
pub struct Session {
    pub profile: Profile,
    password: String,
    fs: Option<Box<dyn RemoteFs>>,
    /// Последний замеченный отпечаток ключа сервера.
    pub host_key: Option<String>,
    /// Пауза между попытками (в тестах короче).
    backoff: [u64; RETRIES],
}

impl Session {
    pub fn new(profile: Profile, password: String) -> Self {
        Self {
            profile,
            password,
            fs: None,
            host_key: None,
            backoff: BACKOFF,
        }
    }

    #[cfg(test)]
    pub fn fast_retries(mut self) -> Self {
        self.backoff = [0, 0, 0];
        self
    }

    fn ensure(&mut self) -> io::Result<&mut Box<dyn RemoteFs>> {
        if self.fs.is_none() {
            let c = connect(&self.profile, &self.password)?;
            self.host_key = c.fs.host_key();
            self.fs = Some(c.fs);
        }
        Ok(self.fs.as_mut().expect("connected"))
    }

    /// Подключиться сейчас (проверка настроек); возвращает домашнюю папку.
    pub fn open(&mut self) -> io::Result<String> {
        self.run(|fs| fs.home())
    }

    /// Выполняет операцию; при обрыве переподключается и повторяет.
    pub fn run<T>(&mut self, mut f: impl FnMut(&mut dyn RemoteFs) -> io::Result<T>) -> io::Result<T> {
        let mut attempt = 0;
        loop {
            let r = self.ensure().and_then(|fs| f(fs.as_mut()));
            match r {
                Err(e) if is_transient(&e) && attempt < RETRIES => {
                    self.fs = None;
                    std::thread::sleep(Duration::from_secs(self.backoff[attempt]));
                    attempt += 1;
                }
                Err(e) => {
                    // После любой ошибки передачи состояние соединения неизвестно.
                    if !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) {
                        self.fs = None;
                    }
                    return Err(e);
                }
                Ok(v) => return Ok(v),
            }
        }
    }

    pub fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        self.run(|fs| fs.list(dir))
    }

    pub fn disconnect(&mut self) {
        self.fs = None;
    }

    pub fn is_connected(&self) -> bool {
        self.fs.is_some()
    }
}

/// Несколько сессий одного сервера: параллельные передачи берут по свободной.
#[derive(Clone)]
pub struct Pool {
    inner: Arc<Mutex<Vec<Session>>>,
    profile: Profile,
    password: Arc<String>,
}

impl Pool {
    pub fn new(profile: Profile, password: String) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Vec::new())),
            profile,
            password: Arc::new(password),
        }
    }

    /// Берёт свободную сессию или заводит новую.
    pub fn take(&self) -> Session {
        self.inner
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Session::new(self.profile.clone(), (*self.password).clone()))
    }

    /// Возвращает сессию в пул (не более числа соединений из настроек).
    pub fn give(&self, s: Session) {
        let mut g = self.inner.lock().unwrap();
        if s.is_connected() && g.len() < self.profile.connections.clamp(1, 16) {
            g.push(s);
        }
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }
}
