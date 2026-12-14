//! Серверы для тестов: настоящие FTP, FTPS и SFTP на локальном порту, файлы лежат во временной папке.
//! Плюс «рвущий» прокси, который обрывает соединение посреди передачи.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::{Profile, Protocol};

pub const USER: &str = "mike";
pub const PASS: &str = "secret";

/// Общий вид запущенного сервера.
pub struct TestServer {
    pub port: u16,
    pub root: tempfile::TempDir,
    pub protocol: Protocol,
    _rt: tokio::runtime::Runtime,
}

impl TestServer {
    pub fn profile(&self) -> Profile {
        self.profile_on(self.port)
    }

    pub fn profile_on(&self, port: u16) -> Profile {
        let mut profile = Profile {
            id: 1,
            name: "test".into(),
            protocol: self.protocol,
            host: "127.0.0.1".into(),
            port,
            user: USER.into(),
            trust_any_cert: true,
            timeout_secs: 5,
            connections: 3,
            ..Profile::default()
        };
        if self.protocol == Protocol::Sftp {
            profile.host_key = super::probe_host_key(&profile).expect("test host key");
        }
        profile
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn wait_port(port: u16) {
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("сервер не запустился на порту {port}");
}

// ---------- FTP / FTPS ----------

#[derive(Debug)]
struct Auth;

#[async_trait::async_trait]
impl unftp_core::auth::Authenticator for Auth {
    async fn authenticate(
        &self,
        username: &str,
        creds: &unftp_core::auth::Credentials,
    ) -> Result<unftp_core::auth::Principal, unftp_core::auth::AuthenticationError> {
        if username == USER && creds.password.as_deref() == Some(PASS) {
            Ok(unftp_core::auth::Principal {
                username: username.into(),
            })
        } else {
            Err(unftp_core::auth::AuthenticationError::BadPassword)
        }
    }
}

/// Самоподписанный сертификат во временные файлы.
fn make_cert(dir: &Path) -> (PathBuf, PathBuf) {
    let ck = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string(), "localhost".to_string()]).unwrap();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    std::fs::write(&cert, ck.cert.pem()).unwrap();
    std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
    (cert, key)
}

pub fn ftp_server(tls: bool) -> TestServer {
    let rt = runtime();
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let certs = tempfile::tempdir().unwrap();
    let (cert, key) = make_cert(certs.path());
    let port = free_port();
    let h = home.clone();
    let mut b = libunftp::ServerBuilder::with_authenticator(
        Box::new(move || unftp_sbe_fs::Filesystem::new(h.clone()).unwrap()),
        Arc::new(Auth),
    )
    .greeting("test")
    .passive_ports(40000..=44000);
    if tls {
        b = b.ftps(cert, key);
    }
    let server = b.build().unwrap();
    rt.spawn(async move {
        let _keep = certs;
        let _ = server.listen(format!("127.0.0.1:{port}")).await;
    });
    wait_port(port);
    // Корнем для тестов служит `home`.
    let _ = &home;
    TestServer {
        port,
        root,
        protocol: if tls { Protocol::Ftps } else { Protocol::Ftp },
        _rt: rt,
    }
}

impl TestServer {
    /// Папка, которую сервер показывает как «/».
    pub fn served(&self) -> PathBuf {
        match self.protocol {
            Protocol::Sftp => self.root.path().to_path_buf(),
            _ => self.root.path().join("home"),
        }
    }
}

// ---------- SFTP ----------

use russh::server::{Auth as SshAuth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status, StatusCode, Version,
};

#[derive(Clone)]
struct SshServer {
    root: PathBuf,
}

impl russh::server::Server for SshServer {
    type Handler = SshSession;
    fn new_client(&mut self, _: Option<SocketAddr>) -> SshSession {
        SshSession {
            root: self.root.clone(),
            channels: HashMap::new(),
        }
    }
}

struct SshSession {
    root: PathBuf,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Handler for SshSession {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<SshAuth, Self::Error> {
        if user == USER && password == PASS {
            Ok(SshAuth::Accept)
        } else {
            Ok(SshAuth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            if let Some(channel) = self.channels.remove(&channel_id) {
                session.channel_success(channel_id)?;
                russh_sftp::server::run(channel.into_stream(), Sftp::new(self.root.clone())).await;
            }
        } else {
            session.channel_failure(channel_id)?;
        }
        Ok(())
    }
}

enum Open {
    File(std::fs::File),
    Dir { path: PathBuf, done: bool },
}

struct Sftp {
    root: PathBuf,
    next: u64,
    open: HashMap<String, Open>,
}

impl Sftp {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            next: 1,
            open: HashMap::new(),
        }
    }

    fn map(&self, p: &SftpString) -> Result<PathBuf, StatusCode> {
        let s = p.to_string();
        let mut out = self.root.clone();
        for part in s.split('/') {
            match part {
                "" | "." => {}
                ".." => return Err(StatusCode::PermissionDenied),
                x => out.push(x),
            }
        }
        Ok(out)
    }

    fn handle(&mut self, o: Open) -> String {
        let h = format!("h{}", self.next);
        self.next += 1;
        self.open.insert(h.clone(), o);
        h
    }
}

fn code(e: std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn hname(h: &SftpHandle) -> String {
    String::from_utf8_lossy(h.as_bytes()).into_owned()
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _v: u32, _e: HashMap<String, String>) -> Result<Version, StatusCode> {
        Ok(Version::new())
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        _a: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let path = self.map(&filename)?;
        let opts: std::fs::OpenOptions = pflags.into();
        let f = opts.open(path).map_err(code)?;
        let h = self.handle(Open::File(f));
        Ok(Handle { id, handle: h.into() })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, StatusCode> {
        self.open.remove(&hname(&handle));
        Ok(ok(id))
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, StatusCode> {
        let Some(Open::File(f)) = self.open.get_mut(&hname(&handle)) else {
            return Err(StatusCode::Failure);
        };
        f.seek(SeekFrom::Start(offset)).map_err(code)?;
        let mut buf = vec![0u8; len as usize];
        let n = f.read(&mut buf).map_err(code)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, StatusCode> {
        let Some(Open::File(f)) = self.open.get_mut(&hname(&handle)) else {
            return Err(StatusCode::Failure);
        };
        f.seek(SeekFrom::Start(offset)).map_err(code)?;
        f.write_all(&data).map_err(code)?;
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        let m = std::fs::symlink_metadata(self.map(&path)?).map_err(code)?;
        Ok(Attrs { id, attrs: (&m).into() })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        let m = std::fs::metadata(self.map(&path)?).map_err(code)?;
        Ok(Attrs { id, attrs: (&m).into() })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, StatusCode> {
        match self.open.get(&hname(&handle)) {
            Some(Open::File(f)) => Ok(Attrs {
                id,
                attrs: (&f.metadata().map_err(code)?).into(),
            }),
            _ => Err(StatusCode::Failure),
        }
    }

    async fn setstat(&mut self, id: u32, _p: SftpString, _a: FileAttributes) -> Result<Status, StatusCode> {
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, _h: SftpHandle, _a: FileAttributes) -> Result<Status, StatusCode> {
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, StatusCode> {
        let p = self.map(&path)?;
        if !p.is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        let h = self.handle(Open::Dir { path: p, done: false });
        Ok(Handle { id, handle: h.into() })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusCode> {
        let Some(Open::Dir { path, done }) = self.open.get_mut(&hname(&handle)) else {
            return Err(StatusCode::Failure);
        };
        if *done {
            return Err(StatusCode::Eof);
        }
        *done = true;
        let mut files = Vec::new();
        for e in std::fs::read_dir(path).map_err(code)? {
            let e = e.map_err(code)?;
            let m = match std::fs::symlink_metadata(e.path()) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(code(e)),
            };
            files.push(File::new(e.file_name().to_string_lossy().into_owned(), (&m).into()));
        }
        Ok(Name { id, files })
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, StatusCode> {
        std::fs::remove_file(self.map(&filename)?).map_err(code)?;
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _a: FileAttributes) -> Result<Status, StatusCode> {
        std::fs::create_dir(self.map(&path)?).map_err(code)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, StatusCode> {
        std::fs::remove_dir(self.map(&path)?).map_err(code)?;
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let s = path;
        let mut parts: Vec<&str> = Vec::new();
        for p in s.split('/') {
            match p {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                x => parts.push(x),
            }
        }
        Ok(Name {
            id,
            files: vec![File::dummy(format!("/{}", parts.join("/")))],
        })
    }

    async fn rename(&mut self, id: u32, old: SftpString, new: SftpString) -> Result<Status, StatusCode> {
        let to = self.map(&new)?;
        if to.exists() {
            return Err(StatusCode::Failure);
        }
        std::fs::rename(self.map(&old)?, to).map_err(code)?;
        Ok(ok(id))
    }
}

/// Запускает SFTP-сервер; ключ хоста новый при каждом запуске, если `key_seed` пустой.
pub fn sftp_server() -> TestServer {
    let rt = runtime();
    let root = tempfile::tempdir().unwrap();
    let port = free_port();
    let config = russh::server::Config {
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        keys: vec![russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap()],
        ..Default::default()
    };
    let mut server = SshServer {
        root: root.path().to_path_buf(),
    };
    rt.spawn(async move {
        let _ = server.run_on_address(Arc::new(config), ("127.0.0.1", port)).await;
    });
    wait_port(port);
    TestServer {
        port,
        root,
        protocol: Protocol::Sftp,
        _rt: rt,
    }
}

// ---------- рвущий прокси ----------

/// Прокси между клиентом и сервером. `cut_after(n)` — после n байт от сервера клиенту
/// закрыть соединение (один раз), как будто оборвался Wi-Fi.
pub struct Flaky {
    pub port: u16,
    budget: Arc<AtomicU64>,
    pub cuts: Arc<AtomicU64>,
}

const NO_CUT: u64 = u64::MAX;

impl Flaky {
    pub fn new(target: u16) -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let budget = Arc::new(AtomicU64::new(NO_CUT));
        let cuts = Arc::new(AtomicU64::new(0));
        let (b, c) = (budget.clone(), cuts.clone());
        std::thread::spawn(move || {
            for client in l.incoming() {
                let Ok(client) = client else { break };
                let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else {
                    continue;
                };
                let (b, c) = (b.clone(), c.clone());
                pipe(client, server, b, c);
            }
        });
        Flaky { port, budget, cuts }
    }

    pub fn cut_after(&self, bytes: u64) {
        self.budget.store(bytes, Ordering::SeqCst);
    }
}

fn pipe(client: TcpStream, server: TcpStream, budget: Arc<AtomicU64>, cuts: Arc<AtomicU64>) {
    let (mut c_r, mut s_w) = (client.try_clone().unwrap(), server.try_clone().unwrap());
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        while let Ok(n) = c_r.read(&mut buf) {
            if n == 0 || s_w.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = s_w.shutdown(std::net::Shutdown::Both);
    });
    let (mut s_r, mut c_w) = (server, client);
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        while let Ok(n) = s_r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let left = budget.load(Ordering::SeqCst);
            if left != NO_CUT {
                if (n as u64) >= left {
                    let _ = c_w.write_all(&buf[..left as usize]);
                    budget.store(NO_CUT, Ordering::SeqCst);
                    cuts.fetch_add(1, Ordering::SeqCst);
                    break;
                }
                budget.store(left - n as u64, Ordering::SeqCst);
            }
            if c_w.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = c_w.shutdown(std::net::Shutdown::Both);
        let _ = s_r.shutdown(std::net::Shutdown::Both);
    });
}
