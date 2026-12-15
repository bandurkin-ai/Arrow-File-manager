use super::*;
use rars::{ArchiveMember, ArchiveReadOptions, ExtractionDecision};
use std::io::{Seek, SeekFrom};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn rar_error(error: rars::Error) -> io::Error {
    use io::ErrorKind as Io;
    use rars::ErrorKind as Rar;

    match error.kind() {
        Rar::PasswordRequired => return io::Error::new(Io::PermissionDenied, "Требуется пароль архива RAR"),
        Rar::BadPassword => return io::Error::new(Io::PermissionDenied, "Неверный пароль архива RAR"),
        _ => {}
    }
    let kind = match error.root_cause() {
        rars::Error::Io(error) => error.kind,
        rars::Error::MissingVolume => Io::NotFound,
        _ => match error.kind() {
            Rar::UnsupportedFormat | Rar::UnsupportedFeature => Io::Unsupported,
            Rar::Cancelled => Io::Interrupted,
            _ => Io::InvalidData,
        },
    };
    io::Error::new(kind, error)
}

fn options(password: Option<&str>) -> ArchiveReadOptions<'_> {
    let mut options = ArchiveReadOptions::with_optional_password(password.map(str::as_bytes))
        .with_threads(1)
        .with_max_header_count(MAX_ITEMS as u64 + 16)
        .with_max_header_bytes(128 * 1024 * 1024)
        .with_max_reader_workspace_bytes(512 * 1024 * 1024);
    options.strict_member_sizes = true;
    options
}

struct Volumes {
    archives: Vec<rars::Archive>,
    members: Vec<ArchiveMember>,
    places: Vec<rars::VolumeMemberPlace>,
}

impl Volumes {
    fn read(
        path: &Path,
        options: ArchiveReadOptions<'_>,
        mut checkpoint: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Self> {
        use rars::volume_name::{self, VolumeNaming};

        checkpoint()?;
        let mut reader = rars::read_session::ReadSession::new(options);
        let mut first = reader.read_path(path).map_err(rar_error)?;
        let mut path = path.to_owned();
        if first.is_volume() {
            if let Some(name) = volume_name::parse(&path).filter(|name| name.index.is_some_and(|i| i > 0)) {
                let first_path = match name.naming {
                    VolumeNaming::Part => volume_name::part_style(&path, 0, name.width),
                    VolumeNaming::Old => {
                        let is_upper = path
                            .extension()
                            .and_then(|ext| ext.as_encoded_bytes().first())
                            .is_some_and(u8::is_ascii_uppercase);
                        Some(path.with_extension(if is_upper { "RAR" } else { "rar" }))
                    }
                };
                if let Some(first_path) = first_path {
                    first = reader.read_path(&first_path).map_err(rar_error)?;
                    path = first_path;
                }
            }
        }
        if first.is_first_volume() == Some(false) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Откройте первый том архива RAR",
            ));
        }
        let mut order = rars::volume_order::VolumeOrder::after(&first);
        let mut logical = rars::VolumeMembers::new();
        logical.push(&first).map_err(rar_error)?;
        let mut archives = vec![first];
        while let Some(last) = archives.last() {
            checkpoint()?;
            let next = last.has_next_volume();
            if next == Some(false) {
                break;
            }
            let Some(next_path) = archives[0].volume_path(&path, archives.len()) else {
                if next == Some(true) || logical.is_pending() {
                    return Err(rar_error(rars::Error::MissingVolume));
                }
                break;
            };
            match reader.read_path(&next_path) {
                Ok(volume) if volume.is_volume() => {
                    order.next(&volume).map_err(rar_error)?;
                    logical.push(&volume).map_err(rar_error)?;
                    if logical.members().len() > MAX_ITEMS {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Слишком много файлов в архиве RAR",
                        ));
                    }
                    archives.push(volume);
                }
                Err(error)
                    if next.is_none()
                        && !logical.is_pending()
                        && rar_error(error.clone()).kind() == io::ErrorKind::NotFound =>
                {
                    break;
                }
                Err(error) => return Err(rar_error(error)),
                Ok(_) => return Err(rar_error(rars::Error::VolumeOutOfOrder)),
            }
        }
        let places = logical.places().to_vec();
        let members = logical.finish().map_err(rar_error)?;
        Ok(Self {
            archives,
            members,
            places,
        })
    }
}

fn is_link(member: &ArchiveMember) -> bool {
    let meta = &member.meta;
    meta.is_redirection || (meta.attr_source() == rars::AttrSource::Unix && meta.file_attr & 0o170000 == 0o120000)
}

fn member_path(member: &ArchiveMember, encoding: Option<rars::filename::LegacyNameEncoding>) -> Option<String> {
    if is_link(member) {
        return None;
    }
    let raw_name = member.decoded_name(encoding).ok()?;
    let name = if member.name_is_unicode() {
        String::from_utf8_lossy(&raw_name).into_owned()
    } else {
        zip_name(&raw_name)
    };
    rars::entry_relative_path(name.as_bytes()).ok()?;
    clean(&name)
}

impl Volumes {
    fn items(&self) -> impl Iterator<Item = Item> + '_ {
        let encoding = rars::detect_volume_legacy_name_encoding(&self.archives);
        self.members.iter().enumerate().filter_map(move |(index, member)| {
            let meta = &member.meta;
            Some(Item {
                path: member_path(member, encoding)?,
                is_dir: meta.is_directory,
                size: if meta.is_directory { 0 } else { meta.unpacked_size },
                modified: member
                    .times()
                    .ok()
                    .and_then(|times| times.modified)
                    .and_then(|time| SystemTime::try_from(time).ok()),
                encrypted: meta.is_encrypted,
                index: Some(index),
            })
        })
    }
}

pub(super) fn list(path: &Path, password: Option<&str>) -> io::Result<Vec<Item>> {
    let volumes = Volumes::read(path, options(password), || Ok(()))?;
    Ok(volumes.items().collect())
}

// The library has to own a writer during decoding. Carry the queue's two signals
// so even a long or discarded solid member honours pause and cancellation.
struct Output {
    file: Option<File>,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    remaining: u64,
}

impl Output {
    fn check(&self) -> io::Result<()> {
        while self.paused.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("Распаковка отменена"));
        }
        Ok(())
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.check()?;
        if buf.len() as u64 > self.remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Размер файла RAR превышает объявленный",
            ));
        }
        if let Some(file) = &mut self.file {
            file.write_all(buf)?;
        }
        self.remaining -= buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check()?;
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}

pub(super) fn extract(
    ctx: &Ctx,
    arc: &Archive,
    files: &[&(&Item, String)],
    put: &mut dyn FnMut(&Item, &str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    extract_from(ctx, &arc.path, arc.password(), files, put)
}

fn extract_from(
    ctx: &Ctx,
    path: &Path,
    password: Option<&str>,
    files: &[&(&Item, String)],
    put: &mut dyn FnMut(&Item, &str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let mut selected: BTreeMap<_, _> = files
        .iter()
        .filter_map(|(item, rel)| Some((item.index?, (*item, rel.as_str()))))
        .collect();
    let Some((&last, _)) = selected.last_key_value() else {
        return Ok(());
    };
    let options = options(password);
    let volumes = Volumes::read(path, options, || ctx.checkpoint())?;
    let current: BTreeMap<_, _> = volumes.items().filter_map(|item| Some((item.index?, item))).collect();
    for (&index, (item, _)) in &selected {
        if !current
            .get(&index)
            .is_some_and(|now| now.path == item.path && now.size == item.size && !now.is_dir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Оглавление архива RAR изменилось",
            ));
        }
    }
    let wanted: Vec<_> = selected.keys().copied().collect();
    let selected_size = selected
        .values()
        .try_fold(0u64, |size, (item, _)| size.checked_add(item.size));
    if !selected_size.is_some_and(|size| size <= MAX_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Слишком большой размер файлов RAR",
        ));
    }
    let options = options
        .with_max_member_output_bytes(MAX_BYTES)
        .with_max_total_output_bytes(MAX_BYTES);
    let mut spool = tempfile::tempfile()?;
    let mut staged = Vec::new();
    let mut offset = 0_u64;
    let mut writer = |index: usize, meta: &rars::ArchiveMemberMeta| {
        let mut file = None;
        if let Some((item, rel)) = selected.remove(&index) {
            ctx.update(|p| p.current = item.name().to_string());
            file = Some(spool.try_clone()?);
            staged.push((offset, item, rel));
            offset = offset
                .checked_add(item.size)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Слишком большой размер файлов RAR"))?;
        }
        Ok::<Box<dyn Write>, rars::Error>(Box::new(Output {
            file,
            cancel: Arc::clone(&ctx.cancel),
            paused: Arc::clone(&ctx.paused),
            remaining: meta.unpacked_size,
        }))
    };

    if let [archive] = volumes.archives.as_slice() {
        let mut index = 0;
        let solid = archive.is_solid();
        let result = archive.extract_with_control(options, |member| {
            ctx.checkpoint()?;
            let i = index;
            index += 1;
            if i > last {
                return Ok(ExtractionDecision::Stop);
            }
            if !member.meta.has_payload() {
                return Ok(ExtractionDecision::Skip);
            }
            if solid || wanted.binary_search(&i).is_ok() {
                return writer(i, &member.meta).map(ExtractionDecision::Extract);
            }
            Ok(ExtractionDecision::Skip)
        });
        ctx.checkpoint()?;
        result.map_err(rar_error)?;
    } else if !volumes.archives.iter().any(rars::Archive::is_solid)
        && wanted.iter().all(|&index| {
            let place = &volumes.places[index];
            place.last_volume == Some(place.first_volume)
        })
    {
        // Independent, unsplit files can be read directly from their respective volumes.
        for index in wanted {
            ctx.checkpoint()?;
            let place = volumes.places[index];
            let member = &volumes.members[index];
            let mut source = volumes.archives[place.first_volume]
                .open_member(place.index_in_volume, options)
                .map_err(rar_error)?;
            let mut output = writer(index, &member.meta).map_err(rar_error)?;
            let copied = io::copy(&mut source, &mut output);
            ctx.checkpoint()?;
            let copied = copied.map_err(|error| {
                if let Some(error) = error.get_ref().and_then(|source| source.downcast_ref::<rars::Error>()) {
                    return rar_error(error.clone());
                }
                error
            })?;
            if copied != member.meta.unpacked_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Размер файла RAR отличается от объявленного",
                ));
            }
        }
    } else {
        let mut entries = volumes
            .members
            .iter()
            .enumerate()
            .filter(|(_, member)| !is_link(member));
        // The volume streaming API has no selector. Decode predecessors into a sink
        // and stop when the decoder requests the first entry after our selection.
        const DONE: &str = "RAR selection complete";
        let result = rars::extract_volumes_to_with_options(&volumes.archives, options, |meta| {
            ctx.checkpoint()?;
            let (index, member) = entries
                .next()
                .ok_or(rars::Error::InvalidHeader("unexpected RAR member"))?;
            if index > last {
                return Err(rars::Error::InvalidArgument(DONE));
            }
            if member.meta.name != meta.name || member.meta.is_directory != meta.is_directory {
                return Err(rars::Error::InvalidHeader("RAR member order changed"));
            }
            writer(index, &member.meta)
        });
        ctx.checkpoint()?;
        match result {
            Err(error) if matches!(error.root_cause(), rars::Error::InvalidArgument(DONE)) => {}
            result => result.map_err(rar_error)?,
        }
    }
    ctx.checkpoint()?;
    if !selected.is_empty() || spool.metadata()?.len() != offset {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Не удалось проверить выбранные файлы RAR",
        ));
    }
    // rars verifies checksums after writing. Publish only once decoding has succeeded.
    for (offset, item, rel) in staged {
        ctx.checkpoint()?;
        spool.seek(SeekFrom::Start(offset))?;
        put(item, rel, &mut (&mut spool).take(item.size))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rars::{ArchiveVersion, Builder};

    #[test]
    fn rar_reads_legacy_and_encrypted_archives() {
        for version in [ArchiveVersion::Rar29, ArchiveVersion::Rar50] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("archive.rar");
            let mut builder = Builder::new(version)
                .password(Some(b"test-password".to_vec()))
                .header_encryption(true);
            builder
                .add_bytes(b"first.txt".to_vec(), b"first".repeat(100), None, None)
                .unwrap();
            builder
                .add_bytes(b"second.txt".to_vec(), b"second".repeat(100), None, None)
                .unwrap();
            builder.write_to_path(&path, None).unwrap();
            assert_eq!(list(&path, None).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                list(&path, Some("incorrect")).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            let opened = Archive::open_with_password(&path, Some("test-password")).unwrap();
            assert_eq!(opened.format, Format::Rar);
            verify(&Ctx::detached(), &opened).unwrap();
            let (_dir, file) = extract_to_scratch(&opened, "second.txt").unwrap();
            assert_eq!(fs::read(file).unwrap(), b"second".repeat(100));
            let items = list(&path, Some("test-password")).unwrap();
            let selected = (&items[1], items[1].path.clone());
            let mut extracted = Vec::new();
            extract_from(
                &Ctx::detached(),
                &path,
                Some("test-password"),
                &[&selected],
                &mut |_, rel, reader| {
                    assert_eq!(rel, "second.txt");
                    reader.read_to_end(&mut extracted)?;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(extracted, b"second".repeat(100));
        }
    }

    #[test]
    fn rar_skips_unselected_data_and_checks_crc_before_publish() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive.rar");
        let damaged = b"corrupt only this payload";
        let mut builder = Builder::new(ArchiveVersion::Rar50).compression_level(Some(0));
        builder
            .add_bytes(b"bad.txt".to_vec(), damaged.to_vec(), None, None)
            .unwrap();
        builder
            .add_bytes(b"good.txt".to_vec(), b"good".to_vec(), None, None)
            .unwrap();
        builder.write_to_path(&path, None).unwrap();
        let mut archive = fs::read(&path).unwrap();
        let start = archive.windows(damaged.len()).position(|part| part == damaged).unwrap();
        archive[start] ^= 1;
        fs::write(&path, archive).unwrap();

        let items = list(&path, None).unwrap();
        let selection = |name: &str| {
            let item = items.iter().find(|item| item.path == name).unwrap();
            (item, item.path.clone())
        };
        let mut extracted = Vec::new();
        extract_from(
            &Ctx::detached(),
            &path,
            None,
            &[&selection("good.txt")],
            &mut |_, _, reader| {
                reader.read_to_end(&mut extracted)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(extracted, b"good");
        let error = extract_from(
            &Ctx::detached(),
            &path,
            None,
            &[&selection("bad.txt")],
            &mut |_, _, _| {
                panic!("повреждённый файл не должен быть записан");
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rar_reads_encrypted_split_members() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("archive.part01.rar");
        let mut builder = Builder::new(ArchiveVersion::Rar50)
            .compression_level(Some(0))
            .volume_size(Some(1024))
            .password(Some(b"test-password".to_vec()))
            .header_encryption(true);
        let contents = b"split payload".repeat(300);
        builder
            .add_bytes(b"split.bin".to_vec(), contents.clone(), None, None)
            .unwrap();
        builder
            .add_bytes(b"last.txt".to_vec(), b"last".to_vec(), None, None)
            .unwrap();
        let parts = builder.build_volumes(None).unwrap();
        assert!(parts.len() > 1);
        for (index, data) in parts.iter().enumerate() {
            let path = rars::volume_name::part_style(&first, index, 2).unwrap();
            fs::write(path, data).unwrap();
        }
        let second = rars::volume_name::part_style(&first, 1, 2).unwrap();
        let items = list(&second, Some("test-password")).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].size, contents.len() as u64);
        let selected = (&items[0], items[0].path.clone());
        let mut extracted = Vec::new();
        extract_from(
            &Ctx::detached(),
            &first,
            Some("test-password"),
            &[&selected],
            &mut |_, rel, reader| {
                assert_eq!(rel, "split.bin");
                reader.read_to_end(&mut extracted)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(extracted, contents);
        let selected = (&items[1], items[1].path.clone());
        extracted.clear();
        extract_from(
            &Ctx::detached(),
            &first,
            Some("test-password"),
            &[&selected],
            &mut |_, rel, reader| {
                assert_eq!(rel, "last.txt");
                reader.read_to_end(&mut extracted)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(extracted, b"last");
        fs::remove_file(second).unwrap();
        assert_eq!(
            list(&first, Some("test-password")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
