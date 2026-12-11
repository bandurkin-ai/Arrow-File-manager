//! Быстрый обход NTFS: чтение таблицы MFT тома напрямую (как WizTree).
//!
//! Нужны права администратора (открыть `\\.\C:`). Без них, не на NTFS или при любой
//! ошибке `scan` возвращает `None`, и анализ идёт обычным обходом каталогов.
//! Разбор записей не зависит от ОС и проверяется тестами на синтетических записях.

#![cfg_attr(not(windows), allow(dead_code))]

use super::*;

/// Номер записи корневой папки тома.
const ROOT_RECORD: u64 = 5;
const REF_MASK: u64 = 0xFFFF_FFFF_FFFF;

const AT_STANDARD_INFORMATION: u32 = 0x10;
const AT_FILE_NAME: u32 = 0x30;
const AT_DATA: u32 = 0x80;
const AT_REPARSE_POINT: u32 = 0xC0;
const AT_END: u32 = 0xFFFF_FFFF;

/// Пространство имён «только DOS (8.3)»: такое имя — лишь второе имя файла.
const NS_DOS: u8 = 2;

#[derive(Debug, Default)]
pub(super) struct FileName {
    pub parent: u64,
    pub name: String,
    pub ns: u8,
}

/// Что нужно из одной записи MFT.
#[derive(Debug, Default)]
pub(super) struct Record {
    /// Номер базовой записи, если это запись-продолжение; иначе 0.
    pub base: u64,
    pub dir: bool,
    pub names: Vec<FileName>,
    /// Размер основного (безымянного) потока данных.
    pub size: Option<u64>,
    pub mtime: i64,
    /// Ссылка или точка соединения (reparse-тег «суррогат имени»).
    pub link: bool,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// FILETIME (сотни наносекунд с 1601 года) → секунды Unix.
fn filetime(ft: u64) -> i64 {
    (ft / 10_000_000) as i64 - 11_644_473_600
}

/// Восстановить последние байты секторов (защита от недописанных записей).
fn fixup(buf: &mut [u8], sector: usize) -> bool {
    let (Some(off), Some(count)) = (u16_at(buf, 4), u16_at(buf, 6)) else {
        return false;
    };
    let (off, count) = (off as usize, count as usize);
    if count < 2 || off + 2 * count > buf.len() || (count - 1) * sector > buf.len() {
        return false;
    }
    let usn = [buf[off], buf[off + 1]];
    for i in 1..count {
        let end = i * sector - 2;
        if buf[end..end + 2] != usn {
            return false;
        }
        buf[end] = buf[off + 2 * i];
        buf[end + 1] = buf[off + 2 * i + 1];
    }
    true
}

/// Разобрать запись. `None` — не запись файла, повреждена или не используется.
pub(super) fn parse(buf: &mut [u8], sector: usize) -> Option<Record> {
    if buf.get(0..4)? != b"FILE" || !fixup(buf, sector) {
        return None;
    }
    let flags = u16_at(buf, 22)?;
    if flags & 1 == 0 {
        return None;
    }
    let mut rec = Record {
        base: u64_at(buf, 32)? & REF_MASK,
        dir: flags & 2 != 0,
        ..Default::default()
    };
    let used = (u32_at(buf, 24)? as usize).min(buf.len());
    let mut at = u16_at(buf, 20)? as usize;
    while at + 16 <= used {
        let kind = u32_at(buf, at)?;
        if kind == AT_END {
            break;
        }
        let len = u32_at(buf, at + 4)? as usize;
        if len < 16 || at + len > used {
            break;
        }
        let a = &buf[at..at + len];
        let nonresident = a[8] != 0;
        let name_len = a[9];
        let value = || -> Option<&[u8]> {
            let vlen = u32_at(a, 16)? as usize;
            let voff = u16_at(a, 20)? as usize;
            a.get(voff..voff + vlen)
        };
        match kind {
            AT_STANDARD_INFORMATION if !nonresident => {
                if let Some(v) = value() {
                    rec.mtime = u64_at(v, 8).map(filetime).unwrap_or(0);
                }
            }
            AT_FILE_NAME if !nonresident => {
                if let Some(v) = value() {
                    let parent = u64_at(v, 0)? & REF_MASK;
                    let n = *v.get(64)? as usize;
                    let ns = *v.get(65)?;
                    let units: Vec<u16> = v
                        .get(66..66 + 2 * n)?
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    rec.names.push(FileName {
                        parent,
                        name: String::from_utf16_lossy(&units),
                        ns,
                    });
                }
            }
            AT_DATA if name_len == 0 => {
                if nonresident {
                    // Размер есть только в первом куске атрибута (с нулевого кластера).
                    if u64_at(a, 16)? == 0 {
                        rec.size = Some(u64_at(a, 48)?);
                    }
                } else {
                    rec.size = Some(u32_at(a, 16)? as u64);
                }
            }
            AT_REPARSE_POINT if !nonresident => {
                if let Some(tag) = value().and_then(|v| u32_at(v, 0)) {
                    rec.link = tag & 0x2000_0000 != 0;
                }
            }
            _ => {}
        }
        at += len;
    }
    Some(rec)
}

/// Кусок данных: (первый кластер, сколько кластеров); `None` — «дыра» (разреженный кусок).
pub(super) fn data_runs(a: &[u8]) -> Option<Vec<(Option<u64>, u64)>> {
    let mut at = u16_at(a, 32)? as usize;
    let mut lcn: i64 = 0;
    let mut out = Vec::new();
    loop {
        let head = *a.get(at)?;
        if head == 0 {
            break;
        }
        let (ln, on) = ((head & 0x0F) as usize, (head >> 4) as usize);
        if ln == 0 || ln > 8 || on > 8 {
            return None;
        }
        let mut len = 0u64;
        for (i, b) in a.get(at + 1..at + 1 + ln)?.iter().enumerate() {
            len |= (*b as u64) << (8 * i);
        }
        if on == 0 {
            out.push((None, len));
        } else {
            let mut off = 0i64;
            for (i, b) in a.get(at + 1 + ln..at + 1 + ln + on)?.iter().enumerate() {
                off |= (*b as i64) << (8 * i);
            }
            // Знаковое смещение от предыдущего куска.
            let shift = 64 - 8 * on as u32;
            off = (off << shift) >> shift;
            lcn += off;
            out.push((Some(lcn as u64), len));
        }
        at += 1 + ln + on;
    }
    Some(out)
}

/// Куски безымянного `$DATA` записи (нужно для самой `$MFT`).
pub(super) fn record_data_runs(buf: &mut [u8], sector: usize) -> Option<Vec<(Option<u64>, u64)>> {
    if buf.get(0..4)? != b"FILE" || !fixup(buf, sector) {
        return None;
    }
    let used = (u32_at(buf, 24)? as usize).min(buf.len());
    let mut at = u16_at(buf, 20)? as usize;
    while at + 16 <= used {
        let kind = u32_at(buf, at)?;
        let len = u32_at(buf, at + 4)? as usize;
        if kind == AT_END || len < 16 || at + len > used {
            return None;
        }
        let a = &buf[at..at + len];
        if kind == AT_DATA && a[9] == 0 && a[8] != 0 {
            return data_runs(a);
        }
        at += len;
    }
    None
}

/// Сводка по всем записям тома, по номеру записи.
#[derive(Default)]
pub(super) struct Volume {
    parent: Vec<u64>,
    name_off: Vec<u32>,
    name_len: Vec<u32>,
    /// Пространство имён выбранного имени (u8::MAX — имени нет).
    ns: Vec<u8>,
    size: Vec<u64>,
    mtime: Vec<i64>,
    flags: Vec<u8>,
    names: String,
}

impl Volume {
    pub fn with_capacity(n: usize) -> Self {
        let mut v = Volume::default();
        v.grow(n);
        v
    }

    fn grow(&mut self, n: usize) {
        if n > self.parent.len() {
            self.parent.resize(n, u64::MAX);
            self.name_off.resize(n, 0);
            self.name_len.resize(n, 0);
            self.ns.resize(n, u8::MAX);
            self.size.resize(n, 0);
            self.mtime.resize(n, 0);
            self.flags.resize(n, 0);
        }
    }

    /// Учесть запись номер `no`. Возвращает true, если это базовая запись файла.
    pub fn add(&mut self, no: u64, rec: Record) -> bool {
        let target = if rec.base != 0 { rec.base } else { no } as usize;
        self.grow(target + 1);
        if rec.base == 0 {
            self.flags[target] |= 0x80 | if rec.dir { DIR } else { 0 } | if rec.link { LINK } else { 0 };
            self.mtime[target] = rec.mtime;
        } else if rec.link {
            self.flags[target] |= LINK;
        }
        if let Some(s) = rec.size {
            self.size[target] = s;
        }
        for n in rec.names {
            // Короткое имя 8.3 — только если другого нет; жёсткие ссылки — по первому имени.
            let have = self.ns[target];
            let better = have == u8::MAX || (have == NS_DOS && n.ns != NS_DOS);
            if better {
                self.parent[target] = n.parent;
                self.name_off[target] = self.names.len() as u32;
                self.name_len[target] = n.name.len() as u32;
                self.ns[target] = n.ns;
                self.names.push_str(&n.name);
            }
        }
        rec.base == 0
    }

    fn name(&self, i: usize) -> &str {
        let o = self.name_off[i] as usize;
        &self.names[o..o + self.name_len[i] as usize]
    }

    fn valid(&self, i: usize) -> bool {
        self.flags[i] & 0x80 != 0 && self.ns[i] != u8::MAX
    }

    /// Собрать дерево папки `root` (путь внутри тома: компоненты после `C:\`).
    pub fn build(&self, root: &Path, rel: &[String], mut stats: ScanStats) -> Option<Tree> {
        let n = self.parent.len();
        // Дети каждой записи подряд: подсчёт и раскладка по родителям.
        let mut start = vec![0u32; n + 1];
        for i in 0..n {
            let p = self.parent[i];
            if self.valid(i) && i as u64 != ROOT_RECORD && (p as usize) < n && self.flags[p as usize] & DIR != 0 {
                start[p as usize + 1] += 1;
            }
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut kids = vec![0u32; start[n] as usize];
        for i in 0..n {
            let p = self.parent[i];
            if self.valid(i) && i as u64 != ROOT_RECORD && (p as usize) < n && self.flags[p as usize] & DIR != 0 {
                kids[fill[p as usize] as usize] = i as u32;
                fill[p as usize] += 1;
            }
        }
        let children = |r: usize| &kids[start[r] as usize..start[r + 1] as usize];

        // Найти запись папки, с которой начинаем.
        let mut top = ROOT_RECORD as usize;
        if top >= n || self.flags[top] & DIR == 0 {
            return None;
        }
        for comp in rel {
            let want = comp.to_lowercase();
            top = *children(top).iter().find(|&&c| {
                let name = self.name(c as usize);
                name.eq_ignore_ascii_case(comp) || name.to_lowercase() == want
            })? as usize;
            if self.flags[top] & DIR == 0 || self.flags[top] & LINK != 0 {
                return None;
            }
        }

        // Обход в ширину: дети каждого узла идут подряд и после родителя.
        let root_name = root.to_string_lossy().into_owned();
        let mut names = String::with_capacity(self.names.len() / 2 + root_name.len());
        names.push_str(&root_name);
        let mut nodes = vec![Node {
            parent: NONE,
            name_off: 0,
            name_len: root_name.len() as u32,
            first: 0,
            count: 0,
            size: 0,
            files: 0,
            dirs: 0,
            mtime: self.mtime[top],
            flags: DIR,
        }];
        let mut queue = std::collections::VecDeque::from([(0u32, top)]);
        while let Some((id, rec)) = queue.pop_front() {
            let first = nodes.len() as u32;
            let list = if nodes[id as usize].flags & LINK != 0 {
                &[][..]
            } else {
                children(rec)
            };
            for &c in list {
                let c = c as usize;
                let f = self.flags[c] & (DIR | LINK);
                let nid = nodes.len() as u32;
                let name_off = names.len() as u32;
                names.push_str(self.name(c));
                let is_file = f & (DIR | LINK) == 0;
                nodes.push(Node {
                    parent: id,
                    name_off,
                    name_len: self.name_len[c],
                    first: 0,
                    count: 0,
                    size: if is_file { self.size[c] } else { 0 },
                    files: is_file as u32,
                    dirs: 0,
                    mtime: self.mtime[c],
                    flags: f,
                });
                if f & DIR != 0 && f & LINK == 0 {
                    queue.push_back((nid, c));
                }
            }
            let node = &mut nodes[id as usize];
            node.first = first;
            node.count = list.len() as u32;
        }
        stats.mft = true;
        Some(finish(nodes, names, root.to_path_buf(), stats))
    }
}

/// Буква тома и путь внутри него: `C:\Users\Mike` → ("C", ["Users", "Mike"]).
pub(super) fn split_volume(root: &Path) -> Option<(char, Vec<String>)> {
    use std::path::{Component, Prefix};
    let mut letter = None;
    let mut rel = Vec::new();
    for c in root.components() {
        match c {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => letter = Some((d as char).to_ascii_uppercase()),
                _ => return None,
            },
            Component::RootDir => {}
            Component::Normal(n) => rel.push(n.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    Some((letter?, rel))
}

#[cfg(not(windows))]
pub(super) fn scan(_root: &Path, _cancel: &AtomicBool, _c: &Counters) -> Option<Tree> {
    None
}

/// Прочитать MFT тома, на котором лежит `root`.
#[cfg(windows)]
pub(super) fn scan(root: &Path, cancel: &AtomicBool, c: &Counters) -> Option<Tree> {
    scan_volume(root, cancel, c, false)
}

#[cfg(windows)]
pub(super) fn scan_volume(root: &Path, cancel: &AtomicBool, c: &Counters, flush: bool) -> Option<Tree> {
    use std::os::windows::fs::{FileExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, GetVolumeInformationW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let started = Instant::now();
    let (letter, rel) = split_volume(root)?;
    // Только NTFS.
    let vroot: Vec<u16> = format!("{letter}:\\").encode_utf16().chain(Some(0)).collect();
    let mut fs_name = [0u16; 32];
    let ok = unsafe {
        GetVolumeInformationW(
            vroot.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    let fs = String::from_utf16_lossy(&fs_name[..fs_name.iter().position(|&x| x == 0).unwrap_or(0)]);
    if ok == 0 || fs != "NTFS" {
        return None;
    }
    // Открыть том можно только администратору — иначе тихо уходим на обычный обход.
    let vol = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(format!(r"\\.\{letter}:"))
        .ok()?;
    let h = vol.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    if flush {
        unsafe { FlushFileBuffers(h) };
    }
    let mut vd: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
    let mut got = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            FSCTL_GET_NTFS_VOLUME_DATA,
            std::ptr::null(),
            0,
            &mut vd as *mut _ as *mut _,
            std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return None;
    }
    let cluster = vd.BytesPerCluster as u64;
    let rec_size = vd.BytesPerFileRecordSegment as usize;
    let sector = vd.BytesPerSector as usize;
    if cluster == 0 || rec_size == 0 || sector == 0 || !rec_size.is_multiple_of(sector) {
        return None;
    }
    let read_at = |off: u64, buf: &mut [u8]| -> Option<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = vol.seek_read(&mut buf[done..], off + done as u64).ok()?;
            if n == 0 {
                return None;
            }
            done += n;
        }
        Some(())
    };
    // Запись 0 — сама $MFT: из неё узнаём, где лежат куски таблицы.
    let first_len = (cluster as usize).max(rec_size);
    let mut first = vec![0u8; first_len.div_ceil(sector) * sector];
    read_at(vd.MftStartLcn as u64 * cluster, &mut first)?;
    let runs = record_data_runs(&mut first[..rec_size], sector)?;
    let total_records = (vd.MftValidDataLength as u64 / rec_size as u64) as usize;
    let mut volume = Volume::with_capacity(total_records);
    if let Ok(mut cur) = c.current.lock() {
        *cur = format!("Читаю MFT тома {letter}:");
    }

    // Читаем кусками по 4 МБ (кратно кластеру) и разбираем записи по порядку.
    let chunk = ((4 << 20) / cluster).max(1);
    let mut no: u64 = 0;
    let mut buf = Vec::new();
    'runs: for (lcn, len) in runs {
        let mut done = 0u64;
        while done < len {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let take = chunk.min(len - done);
            let bytes = (take * cluster) as usize;
            buf.resize(bytes, 0);
            match lcn {
                Some(l) => read_at((l + done) * cluster, &mut buf)?,
                None => buf.fill(0),
            }
            for rec in buf.chunks_exact_mut(rec_size) {
                if no as usize >= total_records {
                    break 'runs;
                }
                if let Some(r) = parse(rec, sector) {
                    let file = !r.dir;
                    let size = r.size.unwrap_or(0);
                    if volume.add(no, r) && file {
                        c.files.fetch_add(1, Ordering::Relaxed);
                        c.bytes.fetch_add(size, Ordering::Relaxed);
                    }
                }
                no += 1;
            }
            done += take;
        }
    }
    let stats = ScanStats {
        threads: 1,
        ..Default::default()
    };
    let mut tree = volume.build(root, &rel, stats)?;
    tree.stats.elapsed = started.elapsed();
    Some(tree)
}

#[cfg(test)]
#[path = "mft_tests.rs"]
mod tests;
