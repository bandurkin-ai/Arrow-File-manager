//! FTP и FTPS (явный режим) на suppaftp.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use suppaftp::list::ListParser;
use suppaftp::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use suppaftp::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use suppaftp::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream};

use super::{other, Profile, Protocol, RemoteEntry, RemoteFs};

const CHUNK: usize = 256 * 1024;

pub struct FtpFs {
    ftp: RustlsFtpStream,
    /// Сервер понимает MLSD (машинно-читаемый список): точнее, чем LIST.
    mlsd: bool,
}

fn map_err(e: FtpError) -> io::Error {
    use io::ErrorKind::*;
    match e {
        FtpError::ConnectionError(e) => e,
        FtpError::SecureError(m) => io::Error::new(ConnectionAborted, format!("Ошибка TLS: {m}")),
        FtpError::UnexpectedResponse(r) => {
            let text = String::from_utf8_lossy(&r.body).trim().to_string();
            let code = r.status.code();
            let kind = match code {
                // Положительный ответ не на тот вопрос — обрезанный обрывом ответ.
                530 | 331 | 332 => PermissionDenied,
                c if c < 400 => ConnectionAborted,
                // Обрыв канала данных или временная недоступность: стоит повторить.
                421 | 425 | 426 | 450 => ConnectionAborted,
                550 if text.to_lowercase().contains("permission") || text.to_lowercase().contains("denied") => {
                    PermissionDenied
                }
                550 | 551 => NotFound,
                553 => PermissionDenied,
                _ => Other,
            };
            io::Error::new(kind, format!("Сервер ответил {code}: {text}"))
        }
        FtpError::BadResponse => io::Error::new(InvalidData, "Сервер прислал непонятный ответ"),
        FtpError::InvalidAddress(e) => io::Error::new(InvalidInput, format!("Неверный адрес: {e}")),
        FtpError::DataConnectionAlreadyOpen => other("Передача данных уже идёт"),
    }
}

/// Принимает любой сертификат — только по явному выбору пользователя.
#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_config(trust_any: bool) -> io::Result<Arc<ClientConfig>> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| other(format!("TLS: {e}")))?;
    let cfg = if trust_any {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
            .with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // Сертификаты, установленные в системе (корпоративные удостоверяющие центры).
        let native = rustls_native_certs::load_native_certs();
        for c in native.certs {
            let _ = roots.add(c);
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    Ok(Arc::new(cfg))
}

fn tcp(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let mut last = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| other(format!("Не удалось найти сервер {host}"))))
}

impl FtpFs {
    pub fn connect(p: &Profile, password: &str) -> io::Result<Self> {
        let timeout = p.timeout();
        let stream = tcp(&p.host, p.port, timeout)?;
        let mut ftp = RustlsFtpStream::connect_with_stream(stream).map_err(map_err)?;
        // Соединения передачи данных тоже с тайм-аутами: зависший сервер не вешает поток вечно.
        ftp = ftp.passive_stream_builder(move |addr| {
            let s = TcpStream::connect_timeout(&addr, timeout).map_err(FtpError::ConnectionError)?;
            s.set_read_timeout(Some(timeout)).map_err(FtpError::ConnectionError)?;
            s.set_write_timeout(Some(timeout)).map_err(FtpError::ConnectionError)?;
            let _ = s.set_nodelay(true);
            Ok(s)
        });
        if p.protocol == Protocol::Ftps {
            let connector = RustlsConnector::from(tls_config(p.trust_any_cert)?);
            ftp = ftp.into_secure(connector, &p.host).map_err(map_err)?;
        }
        ftp.set_mode(if p.passive { Mode::Passive } else { Mode::Active });
        ftp.login(p.user.as_str(), password).map_err(map_err)?;
        ftp.transfer_type(FileType::Binary).map_err(map_err)?;
        let mlsd = ftp
            .feat()
            .map(|f| f.contains_key("MLST") || f.contains_key("MLSD"))
            .unwrap_or(false);
        Ok(Self { ftp, mlsd })
    }
}

fn to_entry(f: &suppaftp::list::File) -> RemoteEntry {
    let name = f.name().to_string();
    RemoteEntry {
        name,
        is_dir: f.is_directory(),
        is_symlink: f.is_symlink(),
        size: f.size() as u64,
        modified: Some(f.modified()).filter(|t| *t > SystemTime::UNIX_EPOCH),
    }
}

fn parse_listing(lines: Vec<String>, mlsd: bool) -> io::Result<Vec<RemoteEntry>> {
    let mut out = Vec::new();
    for line in lines {
        if mlsd {
            let (facts, name) = line
                .split_once(' ')
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Неверный формат MLSD"))?;
            if name.is_empty()
                || (!facts.is_empty()
                    && (!facts.ends_with(';')
                        || facts.trim_end_matches(';').split(';').any(|fact| !fact.contains('='))))
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Неверный формат MLSD"));
            }
            if facts
                .split(';')
                .any(|fact| fact.eq_ignore_ascii_case("type=cdir") || fact.eq_ignore_ascii_case("type=pdir"))
            {
                continue;
            }
        }
        let parsed = if mlsd {
            ListParser::parse_mlsd(&line)
        } else {
            ListParser::parse_posix(&line).or_else(|_| ListParser::parse_dos(&line))
        }
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Не удалось разобрать список файлов сервера"))?;
        if !mlsd && parsed.is_directory() && matches!(parsed.name(), "." | "..") {
            continue;
        }
        out.push(to_entry(&parsed));
    }
    Ok(out)
}

impl RemoteFs for FtpFs {
    fn home(&mut self) -> io::Result<String> {
        self.ftp.pwd().map_err(map_err)
    }

    fn list(&mut self, dir: &str) -> io::Result<Vec<RemoteEntry>> {
        if self.mlsd {
            parse_listing(self.ftp.mlsd(Some(dir)).map_err(map_err)?, true)
        } else {
            parse_listing(self.ftp.list(Some(dir)).map_err(map_err)?, false)
        }
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        self.ftp.mkdir(path).map_err(map_err)
    }

    fn remove_file(&mut self, path: &str) -> io::Result<()> {
        self.ftp.rm(path).map_err(map_err)
    }

    fn remove_dir(&mut self, path: &str) -> io::Result<()> {
        self.ftp.rmdir(path).map_err(map_err)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        self.ftp.rename(from, to).map_err(map_err)
    }

    fn size(&mut self, path: &str) -> Option<u64> {
        self.ftp.size(path).ok().map(|s| s as u64)
    }

    fn download(
        &mut self,
        path: &str,
        out: &mut dyn Write,
        offset: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        if offset > 0 {
            self.ftp.resume_transfer(offset as usize).map_err(map_err)?;
        }
        let mut stream = self.ftp.retr_as_stream(path).map_err(map_err)?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            if !progress(n as u64) {
                // Прерванную передачу сервер завершит сам; соединение дальше использовать нельзя.
                drop(stream);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
            }
        }
        stream.finish().map_err(map_err)
    }

    fn upload(
        &mut self,
        path: &str,
        input: &mut dyn Read,
        offset: u64,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        // Докачка загрузки — командой APPE: она дописывает в конец уже лежащего на сервере файла.
        let mut stream = if offset > 0 {
            self.ftp.append_with_stream(path).map_err(map_err)?
        } else {
            self.ftp.put_with_stream(path).map_err(map_err)?
        };
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n])?;
            if !progress(n as u64) {
                drop(stream);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
            }
        }
        stream.finish().map_err(map_err)
    }

    fn keepalive(&mut self) -> io::Result<()> {
        self.ftp.noop().map_err(map_err)
    }
}

#[cfg(test)]
mod listing_tests {
    use super::*;
    #[test]
    fn malformed_listings_fail_instead_of_hiding_entries() {
        assert!(parse_listing(vec!["garbage".into()], false).is_err());
        assert!(parse_listing(vec!["garbage".into()], true).is_err());
        assert!(parse_listing(vec!["type=cdir; .".into(), "type=pdir; ..".into()], true)
            .unwrap()
            .is_empty());
    }
}
