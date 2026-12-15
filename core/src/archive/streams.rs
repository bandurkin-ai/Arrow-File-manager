use super::*;

const LIMIT: u64 = super::MAX_BYTES;
struct Bounded<R> {
    inner: R,
    remaining: u64,
}
impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut byte = [0];
            return if self.inner.read(&mut byte)? == 0 {
                Ok(0)
            } else {
                Err(invalid("Распакованный поток превышает допустимый размер"))
            };
        }
        let len = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..len])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}
fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn is_tar(f: Format) -> bool {
    matches!(
        f,
        Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz | Format::TarZst
    )
}
fn reader(path: &Path, f: Format) -> io::Result<Box<dyn Read>> {
    let r = io::BufReader::new(File::open(path)?);
    Ok(match f {
        Format::Tar => Box::new(r),
        Format::TarGz | Format::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Format::TarBz2 | Format::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Format::TarXz | Format::Xz => Box::new(xz2::read::XzDecoder::new_stream(
            r,
            xz2::stream::Stream::new_stream_decoder(256 << 20, xz2::stream::CONCATENATED)?,
        )),
        Format::TarZst | Format::Zst => {
            let mut d = zstd::stream::read::Decoder::new(r)?;
            d.window_log_max(28)?;
            Box::new(d)
        }
        Format::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(r)),
        _ => return Err(invalid("Неподдерживаемый формат потока")),
    })
}
fn entry_item<R: Read>(e: &tar::Entry<'_, R>, index: usize) -> io::Result<Option<Item>> {
    let kind = e.header().entry_type();
    if !kind.is_file() && !kind.is_dir() {
        return Ok(None);
    }
    let p = e.path()?;
    let Some(path) = clean(&p.to_string_lossy()) else {
        return Ok(None);
    };
    let size = if kind.is_dir() { 0 } else { e.header().size()? };
    if size > LIMIT {
        return Err(invalid("Запись архива превышает допустимый размер"));
    }
    Ok(Some(Item {
        path,
        is_dir: kind.is_dir(),
        size,
        modified: e
            .header()
            .mtime()
            .ok()
            .and_then(|s| SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(s))),
        encrypted: false,
        index: Some(index),
    }))
}
pub(super) fn list(path: &Path, format: Format) -> io::Result<Vec<Item>> {
    let r = reader(path, format)?;
    if is_tar(format) {
        let mut a = tar::Archive::new(Bounded {
            inner: r,
            remaining: LIMIT,
        });
        let mut out = Vec::new();
        let mut total = 0u64;
        for (i, e) in a.entries()?.enumerate() {
            if i >= super::MAX_ITEMS {
                return Err(invalid("Слишком много записей в архиве"));
            }
            if let Some(it) = entry_item(&e?, i)? {
                total = total
                    .checked_add(it.size)
                    .ok_or_else(|| invalid("Переполнение размера архива"))?;
                if total > LIMIT {
                    return Err(invalid("Архив превышает допустимый размер"));
                }
                out.push(it);
            }
        }
        io::copy(&mut a.into_inner(), &mut io::sink())?;
        Ok(out)
    } else {
        let size = io::copy(&mut r.take(LIMIT + 1), &mut io::sink())?;
        if size > LIMIT {
            return Err(invalid("Распакованный поток превышает допустимый размер"));
        }
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = clean(&name).unwrap_or_else(|| "data".into());
        Ok(vec![Item {
            path: name,
            is_dir: false,
            size,
            modified: fs::metadata(path)?.modified().ok(),
            encrypted: false,
            index: Some(0),
        }])
    }
}
pub(super) fn extract(
    ctx: &Ctx,
    arc: &Archive,
    files: &[&(&Item, String)],
    put: &mut dyn FnMut(&Item, &str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let r = reader(&arc.path, arc.format)?;
    if is_tar(arc.format) {
        let mut a = tar::Archive::new(Bounded {
            inner: r,
            remaining: LIMIT,
        });
        let wanted: std::collections::HashMap<usize, (&Item, &str)> = files
            .iter()
            .filter_map(|(it, rel)| Some((it.index?, (*it, rel.as_str()))))
            .collect();
        for (i, entry) in a.entries()?.enumerate() {
            if i >= super::MAX_ITEMS {
                return Err(invalid("Слишком много записей в архиве"));
            }
            ctx.checkpoint()?;
            let mut entry = entry?;
            if let Some((it, rel)) = wanted.get(&i) {
                let actual = entry_item(&entry, i)?.ok_or_else(|| invalid("Запись архива изменилась"))?;
                if actual.path != it.path || actual.size != it.size || actual.is_dir {
                    return Err(invalid("Запись архива изменилась"));
                }
                put(it, rel, &mut entry)?;
            }
        }
        io::copy(&mut a.into_inner(), &mut io::sink())?;
    } else if let Some((it, rel)) = files.first() {
        ctx.checkpoint()?;
        put(it, rel, &mut r.take(LIMIT + 1))?;
    }
    Ok(())
}
fn content(ctx: &Ctx, items: &[Source], out: &mut dyn Write, tar: bool) -> io::Result<()> {
    if tar {
        let mut a = tar::Builder::new(out);
        for it in items {
            ctx.checkpoint()?;
            if is_link_or_reparse(&fs::symlink_metadata(&it.local)?) {
                return Err(invalid("Исходный файл заменён ссылкой"));
            }
            if it.is_dir {
                a.append_dir(&it.name, &it.local)?;
            } else {
                let mut h = tar::Header::new_gnu();
                h.set_size(it.size);
                h.set_mode(0o644);
                h.set_mtime(
                    it.modified
                        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs()),
                );
                h.set_cksum();
                a.append_data(&mut h, &it.name, &mut Feed::new(ctx, it))?;
            }
        }
        a.finish()?;
    } else {
        if items.len() != 1 || items[0].is_dir {
            return Err(invalid("Для сжатого потока требуется ровно один файл"));
        }
        let it = &items[0];
        io::copy(&mut Feed::new(ctx, it), out)?;
    }
    Ok(())
}
pub(super) fn pack(ctx: &Ctx, items: &[Source], mut out: File, format: Format, level: Level) -> io::Result<()> {
    let n = match level {
        Level::Store => 0,
        Level::Fast => 1,
        Level::Normal => 6,
        Level::Max => 9,
    };
    let t = is_tar(format);
    match format {
        Format::Tar => content(ctx, items, &mut out, true)?,
        Format::TarGz | Format::Gz => {
            let mut w = flate2::write::GzEncoder::new(&mut out, flate2::Compression::new(n));
            content(ctx, items, &mut w, t)?;
            w.finish()?;
        }
        Format::TarBz2 | Format::Bz2 => {
            let mut w = bzip2::write::BzEncoder::new(&mut out, bzip2::Compression::new(n.max(1)));
            content(ctx, items, &mut w, t)?;
            w.finish()?;
        }
        Format::TarXz | Format::Xz => {
            let mut w = xz2::write::XzEncoder::new(&mut out, n);
            content(ctx, items, &mut w, t)?;
            w.finish()?;
        }
        Format::TarZst | Format::Zst => {
            let mut w = zstd::stream::write::Encoder::new(&mut out, n as i32)?;
            content(ctx, items, &mut w, t)?;
            w.finish()?;
        }
        Format::Lz4 => {
            let mut w = lz4_flex::frame::FrameEncoder::new(&mut out);
            content(ctx, items, &mut w, false)?;
            w.finish().map_err(io::Error::other)?;
        }
        _ => return Err(invalid("Неподдерживаемый формат потока")),
    }
    out.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_streams_and_tar() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let source = dir.join("hello.txt");
        fs::write(&source, b"hello compressed world").unwrap();
        let items = vec![Source {
            local: source,
            name: "hello.txt".into(),
            is_dir: false,
            size: 22,
            modified: None,
        }];
        for f in [
            Format::Tar,
            Format::TarGz,
            Format::TarBz2,
            Format::TarXz,
            Format::TarZst,
            Format::Gz,
            Format::Bz2,
            Format::Xz,
            Format::Zst,
            Format::Lz4,
        ] {
            let path = dir.join(format!("hello.txt.{}", f.ext()));
            pack(&Ctx::detached(), &items, File::create(&path).unwrap(), f, Level::Fast).unwrap();
            let entries = list(&path, f).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].size, 22);
            let arc = Archive::open(&path).unwrap();
            super::super::verify(&Ctx::detached(), &arc).unwrap();
            let plan = (&entries[0], "hello.txt".into());
            let mut bytes = Vec::new();
            extract(&Ctx::detached(), &arc, &[&plan], &mut |_, _, r| {
                r.read_to_end(&mut bytes)?;
                Ok(())
            })
            .unwrap();
            assert_eq!(bytes, b"hello compressed world");
        }
    }
}
