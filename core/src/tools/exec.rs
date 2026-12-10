//! Запуск системных программ (fsutil, compact, cipher, icacls…) с выводом в [`Sink`].

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use super::Sink;

/// Вывод консольных программ Windows — в OEM-кодировке (cp866 в русской системе).
pub fn oem_to_string(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
        if bytes.is_empty() {
            return String::new();
        }
        unsafe {
            let n = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
            if n <= 0 {
                return String::from_utf8_lossy(bytes).into_owned();
            }
            let mut buf = vec![0u16; n as usize];
            MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, buf.as_mut_ptr(), n);
            String::from_utf16_lossy(&buf)
        }
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Запускает `program args…`, строки вывода идут в `sink`. Возвращает код завершения.
/// Окно консоли не показывается; ввод закрыт (программа не может ждать ответа «Да/Нет»).
pub fn exec(sink: &Sink, program: &str, args: &[String]) -> io::Result<i32> {
    sink.line(format!("> {program} {}", args.join(" ")));
    sink.set_stage(format!("{program} {}", args.join(" ")));
    sink.set_fraction(None);
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("Не удалось запустить «{program}»: {e}")))?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let mut readers = Vec::new();
    for pipe in [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut pipe = pipe;
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        }));
    }
    drop(tx);
    let mut pending: Vec<u8> = Vec::new();
    let note = |text: &str| {
        if let Some(f) = super::parse_percent(text) {
            sink.set_fraction(Some(f));
        }
    };
    let flush = |pending: &mut Vec<u8>, all: bool| {
        // Строки режем по \n и \r (cipher /w пишет прогресс через \r).
        while let Some(i) = pending.iter().position(|&b| b == b'\n' || b == b'\r') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            let text = oem_to_string(&line[..line.len() - 1]);
            if !text.trim().is_empty() {
                note(&text);
                sink.line(text.trim_end().to_string());
            }
        }
        if all && !pending.is_empty() {
            let text = oem_to_string(pending);
            if !text.trim().is_empty() {
                note(&text);
                sink.line(text.trim_end().to_string());
            }
            pending.clear();
        }
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                pending.extend_from_slice(&chunk);
                flush(&mut pending, false);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if sink.cancelled() {
            let _ = child.kill();
            sink.line("Отменено");
            break;
        }
    }
    flush(&mut pending, true);
    let status = child.wait()?;
    for r in readers {
        let _ = r.join();
    }
    Ok(status.code().unwrap_or(-1))
}
