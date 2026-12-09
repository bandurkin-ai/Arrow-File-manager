//! Отчёт о сбое и автоматический перезапуск. При аварии в главном потоке пишем отчёт в папку
//! данных и запускаем «Стрелу» снова: вкладки и настройки сохраняются каждые несколько секунд,
//! так что работа продолжится с того же места. Чтобы не крутиться по кругу, перезапуск не чаще
//! раза в минуту.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

const REPORT: &str = "last-crash.txt";
const STAMP: &str = "restart.stamp";

/// Ставит обработчик аварий. `dir` — папка данных (`%APPDATA%\Strela`).
pub fn install(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let main = thread.name() == Some("main");
        let text = format!(
            "Стрела {} — сбой\n{}\nпоток: {}\n\n{}\n",
            env!("CARGO_PKG_VERSION"),
            info,
            thread.name().unwrap_or("?"),
            std::backtrace::Backtrace::force_capture()
        );
        let _ = std::fs::create_dir_all(&dir);
        // Сбой фонового потока тоже записываем, но окно живёт дальше и перезапуск не нужен.
        let _ = std::fs::write(dir.join(REPORT), text);
        // В релизе паника любого потока обрывает программу (panic = "abort"): перезапускаем и тогда.
        if (main || cfg!(panic = "abort")) && may_restart(&dir) {
            let _ = std::fs::write(dir.join(STAMP), b"");
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .args(std::env::args_os().skip(1))
                    .spawn();
            }
        }
        previous(info);
    }));
}

/// Не перезапускаемся, если уже перезапускались меньше минуты назад.
fn may_restart(dir: &std::path::Path) -> bool {
    std::fs::metadata(dir.join(STAMP))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_none_or(|age| age > Duration::from_secs(60))
}

/// Если прошлый запуск закончился сбоем — перекладывает отчёт в архив и возвращает его путь.
pub fn take_report(dir: &std::path::Path) -> Option<PathBuf> {
    let from = dir.join(REPORT);
    if !from.is_file() {
        return None;
    }
    let stamp = strela_core::journal::now_stamp().replace([':', ' '], "-");
    let to = dir.join(format!("crash-{stamp}.txt"));
    std::fs::rename(&from, &to).ok()?;
    // Храним последние десять отчётов.
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".txt"))
        })
        .collect();
    all.sort();
    while all.len() > 10 {
        let _ = std::fs::remove_file(all.remove(0));
    }
    Some(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_is_archived_once_and_restart_is_rate_limited() {
        let t = tempfile::tempdir().unwrap();
        assert!(take_report(t.path()).is_none());
        std::fs::write(t.path().join(REPORT), "boom").unwrap();
        let archived = take_report(t.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&archived).unwrap(), "boom");
        assert!(take_report(t.path()).is_none(), "второй раз отчёта нет");
        assert!(may_restart(t.path()));
        std::fs::write(t.path().join(STAMP), b"").unwrap();
        assert!(!may_restart(t.path()), "только что перезапускались");
    }

    #[test]
    fn keeps_ten_reports() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..14 {
            std::fs::write(t.path().join(format!("crash-2026-12-09-{i:02}.txt")), "x").unwrap();
        }
        std::fs::write(t.path().join(REPORT), "new").unwrap();
        take_report(t.path()).unwrap();
        let n = std::fs::read_dir(t.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("crash-"))
            .count();
        assert_eq!(n, 10);
    }
}
