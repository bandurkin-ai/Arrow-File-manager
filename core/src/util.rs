use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// «1,4 МБ», «820 Б».
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    if bytes < 1024 {
        return format!("{bytes} Б");
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let s = if v >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    format!("{} {}", s.replace('.', ","), UNITS[i])
}

/// Время изменения в формате «08.12.2026 14:05» (локальное время).
pub fn format_time(t: Option<SystemTime>) -> String {
    let Some(t) = t else { return String::new() };
    let Ok(d) = t.duration_since(SystemTime::UNIX_EPOCH) else {
        return String::new();
    };
    let secs = d.as_secs() as i64 + local_offset_secs();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, dd) = civil_from_days(days);
    format!("{dd:02}.{m:02}.{y} {:02}:{:02}", rem / 3600, (rem % 3600) / 60)
}

// Алгоритм Говарда Хиннанта: дни с 1970-01-01 → (год, месяц, день).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(windows)]
fn local_offset_secs() -> i64 {
    use std::sync::OnceLock;
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        unsafe {
            let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
            let r = GetTimeZoneInformation(&mut tz);
            // 2 = TIME_ZONE_ID_DAYLIGHT
            let bias = tz.Bias + if r == 2 { tz.DaylightBias } else { tz.StandardBias };
            -(bias as i64) * 60
        }
    })
}

#[cfg(not(windows))]
fn local_offset_secs() -> i64 {
    0
}

/// Смещение местного времени от UTC, секунды.
pub(crate) fn local_offset() -> i64 {
    local_offset_secs()
}

/// Служебные файлы «Стрелы» (временные копии, папки на фоновом удалении) — в списках не показываются.
pub fn is_service_name(name: &str) -> bool {
    name.starts_with(".strela-")
}

/// Свободное имя в каталоге: «файл.txt» → «файл (2).txt».
pub fn unique_name(dir: &Path, name: &str) -> PathBuf {
    unique_name_with(dir, name, |p| p.exists())
}

/// То же, но занятость имени определяет `taken` (например, с учётом уже запланированных копий).
pub fn unique_name_with(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let candidate = dir.join(name);
    if !taken(&candidate) {
        return candidate;
    }
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem(), p.extension()) {
        (Some(s), Some(e)) if !name.starts_with('.') => {
            (s.to_string_lossy().into_owned(), format!(".{}", e.to_string_lossy()))
        }
        _ => (name.to_string(), String::new()),
    };
    for n in 2.. {
        let c = dir.join(format!("{stem} ({n}){ext}"));
        if !taken(&c) {
            return c;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 Б");
        assert_eq!(format_size(1536), "1,5 КБ");
        assert_eq!(format_size(500 * 1024 * 1024), "500 МБ");
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_795), (2026, 12, 8));
    }
}
