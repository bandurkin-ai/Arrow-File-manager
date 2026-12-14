//! SFTP поверх SSH (russh + russh-sftp). Библиотека асинхронная, поэтому внутри живёт общий
//! рабочий поток-исполнитель, а снаружи — обычные блокирующие вызовы с тайм-аутами.

use std::future::Future;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::runtime::Runtime;

use super::{Profile, RemoteEntry, RemoteFs};

const CHUNK: usize = 128 * 1024;

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("strela-sftp")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

/// Ждёт будущее не дольше `limit`; тайм-аут — обрыв соединения.
fn block<T>(limit: Duration, f: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    runtime().block_on(async {
        match tokio::time::timeout(limit, f).await {
            Ok(r) => r,
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "Сервер не отвечает")),
        }
    })
}

/// Ошибки файловых операций русского клиента приходят как `Other`: после них соединение
/// считаем оборванным (повтор безопасен: передача продолжается с позиции).
fn net_err(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::Other | io::ErrorKind::InvalidData => {
            io::Error::new(io::ErrorKind::ConnectionAborted, e.to_string())
        }
        _ => e,
    }
}

fn sftp_err(e: russh_sftp::client::error::Error) -> io::Error {
    use russh_sftp::client::error::Error as E;
    use russh_sftp::protocol::StatusCode as S;
    match e {
        E::Status(s) => {
            let kind = match s.status_code {
                S::NoSuchFile => io::ErrorKind::NotFound,
                S::PermissionDenied => io::ErrorKind::PermissionDenied,
                S::ConnectionLost | S::NoConnection => io::ErrorKind::ConnectionAborted,
                S::Eof => io::ErrorKind::UnexpectedEof,
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, format!("Сервер: {}", s.error_message))
        }
        E::IO(m) => io::Error::new(io::ErrorKind::ConnectionAborted, m),
        E::UnexpectedBehavior(m) => io::Error::new(io::ErrorKind::ConnectionAborted, m),
        E::UnexpectedPacket => io::Error::new(io::ErrorKind::ConnectionAborted, "Неожиданный ответ сервера"),
        E::Timeout => io::Error::new(io::ErrorKind::TimedOut, "Сервер не отвечает"),
        // Всё, кроме ответа сервера со статусом, — сбой самого соединения.
        other_err => io::Error::new(io::ErrorKind::ConnectionAborted, other_err.to_string()),
    }
}

fn ssh_err(e: russh::Error) -> io::Error {
    match e {
        russh::Error::IO(e) => e,
        russh::Error::ConnectionTimeout | russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout => {
            io::Error::new(io::ErrorKind::TimedOut, "Сервер не отвечает")
        }
        russh::Error::Disconnect | russh::Error::HUP => {
            io::Error::new(io::ErrorKind::ConnectionAborted, "Соединение закрыто сервером")
        }
        e => io::Error::other(e.to_string()),
    }
}

/// Проверяет закреплённый ключ. Пустой expected разрешён только при запросе отпечатка без входа.
struct Checker {
    expected: String,
    seen: Arc<Mutex<String>>,
}

impl client::Handler for Checker {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256).to_string(),
        };
        *self.seen.lock().unwrap() = fp.clone();
        Ok(self.expected.is_empty() || self.expected == fp)
    }
}

/// The handshake discloses the server key, but never sends a password.
pub(super) fn probe_host_key(p: &Profile) -> io::Result<String> {
    let seen = Arc::new(Mutex::new(String::new()));
    let checker = Checker {
        expected: p.host_key.trim().to_string(),
        seen: seen.clone(),
    };
    block(p.timeout() * 2, async {
        let cfg = client::Config::default();
        let ssh = client::connect(Arc::new(cfg), (p.host.as_str(), p.port), checker)
            .await
            .map_err(ssh_err)?;
        drop(ssh);
        Ok(())
    })?;
    let key = seen.lock().unwrap().clone();
    if key.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Сервер не прислал ключ"));
    }
    Ok(key)
}

pub struct SftpFs {
    /// Соединение SSH держим, пока жив SFTP-канал.
    _ssh: Handle<Checker>,
    sftp: SftpSession,
    host_key: String,
    timeout: Duration,
}

impl SftpFs {
    pub fn connect(p: &Profile, password: &str) -> io::Result<Self> {
        if p.host_key.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Подтвердите ключ сервера перед отправкой пароля",
            ));
        }
        let timeout = p.timeout();
        let seen = Arc::new(Mutex::new(String::new()));
        let checker = Checker {
            expected: p.host_key.trim().to_string(),
            seen: seen.clone(),
        };
        let (host, port, user, pass) = (p.host.clone(), p.port, p.user.clone(), password.to_string());
        let r = block(timeout * 2, async move {
            let cfg = client::Config {
                keepalive_interval: Some(Duration::from_secs(30)),
                keepalive_max: 3,
                ..Default::default()
            };
            let mut ssh = client::connect(Arc::new(cfg), (host.as_str(), port), checker)
                .await
                .map_err(ssh_err)?;
            let auth = ssh.authenticate_password(user, pass).await.map_err(ssh_err)?;
            if !auth.success() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Сервер не принял имя пользователя или пароль",
                ));
            }
            let channel = ssh.channel_open_session().await.map_err(ssh_err)?;
            channel.request_subsystem(true, "sftp").await.map_err(ssh_err)?;
            let sftp = SftpSession::new(channel.into_stream()).await.map_err(sftp_err)?;
            Ok((ssh, sftp))
        });
        let seen_key = seen.lock().unwrap().clone();
        match r {
            Ok((ssh, sftp)) => Ok(Self {
                _ssh: ssh,
                sftp,
                host_key: seen_key,
                timeout,
            }),
            Err(e) => {
                // Ключ не совпал — это не «обрыв сети», а возможная подмена сервера.
                if !p.host_key.trim().is_empty() && !seen_key.is_empty() && seen_key != p.host_key.trim() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "Ключ сервера изменился! Было {}, пришёл {seen_key}. Подключение остановлено: это может быть подмена сервера. Если ключ сменили намеренно, сотрите отпечаток в настройках подключения.",
                            p.host_key.trim()
                        ),
                    ));
                }
                Err(e)
            }
        }
    }
}

impl RemoteFs for SftpFs {
    fn home(&mut self) -> io::Result<String> {
        let t = self.timeout;
        block(t, async {
            self.sftp
                .canonicalize(".")
                .await
                .map(|s| s.to_string())
                .map_err(sftp_err)
        })
    }

    fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        let t = self.timeout * 3;
        let sftp = &self.sftp;
        block(t, async move {
            let mut out = Vec::new();
            let rd = sftp.read_dir(dir).await.map_err(sftp_err)?;
            for e in rd {
                let name = e.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                if !super::safe_name(&name) {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "Небезопасное имя файла"));
                }
                let md = e.metadata();
                let mut is_dir = md.is_dir();
                let is_symlink = md.is_symlink();
                let mut size = md.len();
                let mut modified = md.modified().ok();
                if md.is_symlink() {
                    // Ссылку показываем как её цель.
                    let full = super::join(dir, &name);
                    if let Ok(target) = sftp.metadata(full).await {
                        is_dir = target.is_dir();
                        size = target.len();
                        modified = target.modified().ok().or(modified);
                    }
                }
                out.push(RemoteEntry {
                    name,
                    is_dir,
                    is_symlink,
                    size: if is_dir { 0 } else { size },
                    modified,
                });
            }
            Ok(out)
        })
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        let t = self.timeout;
        block(t, async { self.sftp.create_dir(path).await.map_err(sftp_err) })
    }

    fn remove_file(&mut self, path: &str) -> io::Result<()> {
        let t = self.timeout;
        block(t, async { self.sftp.remove_file(path).await.map_err(sftp_err) })
    }

    fn remove_dir(&mut self, path: &str) -> io::Result<()> {
        let t = self.timeout;
        block(t, async { self.sftp.remove_dir(path).await.map_err(sftp_err) })
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        let t = self.timeout;
        block(t, async { self.sftp.rename(from, to).await.map_err(sftp_err) })
    }

    fn size(&mut self, path: &str) -> Option<u64> {
        let t = self.timeout;
        block(t, async {
            self.sftp.metadata(path).await.map(|m| m.len()).map_err(sftp_err)
        })
        .ok()
    }

    fn download(
        &mut self,
        path: &str,
        out: &mut dyn Write,
        offset: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let t = self.timeout;
        let mut file = block(t, async { self.sftp.open(path).await.map_err(sftp_err) })?;
        if offset > 0 {
            block(t, async {
                file.seek(io::SeekFrom::Start(offset))
                    .await
                    .map(|_| ())
                    .map_err(net_err)
            })?;
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = block(t, async { file.read(&mut buf).await.map_err(net_err) })?;
            if n == 0 {
                return Ok(());
            }
            out.write_all(&buf[..n])?;
            if !progress(n as u64) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
            }
        }
    }

    fn upload(
        &mut self,
        path: &str,
        input: &mut dyn Read,
        offset: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let t = self.timeout;
        let flags = if offset > 0 {
            OpenFlags::WRITE | OpenFlags::CREATE
        } else {
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
        };
        let mut file = block(t, async {
            self.sftp.open_with_flags(path, flags).await.map_err(sftp_err)
        })?;
        if offset > 0 {
            block(t, async {
                file.seek(io::SeekFrom::Start(offset))
                    .await
                    .map(|_| ())
                    .map_err(net_err)
            })?;
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            block(t, async { file.write_all(&buf[..n]).await.map_err(net_err) })?;
            if !progress(n as u64) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
            }
        }
        block(t, async { file.shutdown().await.map_err(net_err) })
    }

    fn keepalive(&mut self) -> io::Result<()> {
        let t = self.timeout;
        block(t, async {
            self.sftp.canonicalize(".").await.map(|_| ()).map_err(sftp_err)
        })
    }

    fn host_key(&self) -> Option<String> {
        Some(self.host_key.clone()).filter(|k| !k.is_empty())
    }
}
