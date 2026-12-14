//! Сессия: соединение с переподключением и пул соединений для параллельной передачи.

use std::io;
use std::sync::{Arc, Condvar, Mutex, Weak};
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
    capacity: Option<Arc<Capacity>>,
    permit: bool,
}

impl Session {
    pub fn new(profile: Profile, password: String) -> Self {
        Self {
            profile,
            password,
            fs: None,
            host_key: None,
            backoff: BACKOFF,
            capacity: None,
            permit: false,
        }
    }

    #[cfg(test)]
    pub(super) fn with_fs(fs: Box<dyn RemoteFs>) -> Self {
        let mut s = Self::new(Profile::default(), String::new()).fast_retries();
        s.fs = Some(fs);
        s
    }

    #[cfg(test)]
    pub fn fast_retries(mut self) -> Self {
        self.backoff = [0, 0, 0];
        self
    }

    fn ensure(&mut self) -> io::Result<&mut Box<dyn RemoteFs>> {
        if self.fs.is_none() {
            if !self.permit {
                if let Some(cap) = self.capacity.clone() {
                    let deadline = std::time::Instant::now() + self.profile.timeout();
                    loop {
                        // A caller may have taken a not-yet-connected session before another
                        // worker returned a live one. Reuse that connection, not a new slot.
                        let idle = cap.idle.upgrade().and_then(|idle| idle.lock().unwrap().pop());
                        if let Some(mut idle) = idle {
                            self.fs = idle.fs.take();
                            self.host_key = idle.host_key.take();
                            self.permit = std::mem::take(&mut idle.permit);
                            if self.fs.is_some() {
                                return Ok(self.fs.as_mut().unwrap());
                            }
                        }
                        let mut used = cap.used.lock().unwrap();
                        if *used < cap.limit {
                            *used += 1;
                            self.permit = true;
                            break;
                        }
                        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                        if remaining.is_zero() {
                            return Err(io::Error::other(
                                "Достигнут предел соединений; повторите операцию позже",
                            ));
                        }
                        let _ = cap
                            .ready
                            .wait_timeout(used, remaining.min(Duration::from_millis(100)))
                            .unwrap();
                    }
                }
            }
            let c = match connect(&self.profile, &self.password) {
                Ok(c) => c,
                Err(e) => {
                    self.disconnect();
                    return Err(e);
                }
            };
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
                    self.disconnect();
                    std::thread::sleep(Duration::from_secs(self.backoff[attempt]));
                    attempt += 1;
                }
                Err(e) => {
                    // После любой ошибки передачи состояние соединения неизвестно.
                    if !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) {
                        self.disconnect();
                    }
                    return Err(e);
                }
                Ok(v) => return Ok(v),
            }
        }
    }

    /// Execute once: a failed mutation or transfer must never be blindly replayed.
    pub fn run_once<T>(&mut self, mut f: impl FnMut(&mut dyn RemoteFs) -> io::Result<T>) -> io::Result<T> {
        let result = self.ensure().and_then(|fs| f(fs.as_mut()));
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    pub fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        let entries = self.run(|fs| fs.list(dir))?;
        if entries.iter().any(|e| !super::safe_name(&e.name)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Сервер вернул небезопасное имя файла",
            ));
        }
        Ok(entries)
    }

    pub fn disconnect(&mut self) {
        self.fs = None;
        if self.permit {
            if let Some(cap) = &self.capacity {
                *cap.used.lock().unwrap() -= 1;
                cap.ready.notify_one();
            }
            self.permit = false;
        }
    }

    pub fn is_connected(&self) -> bool {
        self.fs.is_some()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.disconnect();
    }
}

struct Capacity {
    used: Mutex<usize>,
    ready: Condvar,
    limit: usize,
    idle: Weak<Mutex<Vec<Session>>>,
}

/// Несколько сессий одного сервера: параллельные передачи берут по свободной.
#[derive(Clone)]
pub struct Pool {
    inner: Arc<Mutex<Vec<Session>>>,
    profile: Profile,
    password: Arc<String>,
    capacity: Arc<Capacity>,
}

impl Pool {
    pub fn new(profile: Profile, password: String) -> Self {
        let inner = Arc::new(Mutex::new(Vec::new()));
        let capacity = Arc::new(Capacity {
            used: Mutex::new(0),
            ready: Condvar::new(),
            limit: profile.connections.clamp(1, 16),
            idle: Arc::downgrade(&inner),
        });
        Self {
            inner,
            capacity,
            profile,
            password: Arc::new(password),
        }
    }

    /// Берёт свободную сессию или заводит новую.
    pub fn take(&self) -> Session {
        self.inner.lock().unwrap().pop().unwrap_or_else(|| {
            let mut s = Session::new(self.profile.clone(), (*self.password).clone());
            s.capacity = Some(self.capacity.clone());
            s
        })
    }

    /// Возвращает сессию в пул (не более числа соединений из настроек).
    pub fn give(&self, mut s: Session) {
        if s.capacity.as_ref().is_none_or(|cap| !Arc::ptr_eq(cap, &self.capacity)) {
            s.disconnect();
            s.capacity = Some(self.capacity.clone());
        }
        let mut g = self.inner.lock().unwrap();
        if s.is_connected() && g.len() < self.profile.connections.clamp(1, 16) {
            g.push(s);
            self.capacity.ready.notify_one();
        }
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    struct Fake;
    impl RemoteFs for Fake {
        fn home(&mut self) -> io::Result<String> {
            Ok("/".into())
        }
        fn list(&mut self, _: &str) -> io::Result<Vec<RemoteEntry>> {
            Ok(vec![RemoteEntry {
                name: "..\\escape".into(),
                is_dir: true,
                is_symlink: false,
                size: 0,
                modified: None,
            }])
        }
        fn mkdir(&mut self, _: &str) -> io::Result<()> {
            unreachable!()
        }
        fn remove_file(&mut self, _: &str) -> io::Result<()> {
            unreachable!()
        }
        fn remove_dir(&mut self, _: &str) -> io::Result<()> {
            unreachable!()
        }
        fn rename(&mut self, _: &str, _: &str) -> io::Result<()> {
            unreachable!()
        }
        fn size(&mut self, _: &str) -> Option<u64> {
            None
        }
        fn download(&mut self, _: &str, _: &mut dyn Write, _: u64, _: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
            unreachable!()
        }
        fn upload(&mut self, _: &str, _: &mut dyn Read, _: u64, _: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
            unreachable!()
        }
        fn keepalive(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn session_rejects_unsafe_entries_from_any_backend() {
        let mut s = Session::with_fs(Box::new(Fake));
        assert_eq!(s.list("/").unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    #[test]
    fn run_once_does_not_replay_a_mutation() {
        let mut s = Session::with_fs(Box::new(Fake));
        let mut calls = 0;
        let result: io::Result<()> = s.run_once(|_| {
            calls += 1;
            Err(io::ErrorKind::ConnectionReset.into())
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        assert!(!s.is_connected());
    }
}
