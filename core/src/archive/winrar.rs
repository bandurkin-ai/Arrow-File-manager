use super::*;
use std::process::{Command, Stdio};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn executable() -> io::Result<PathBuf> {
    if cfg!(windows) {
        for variable in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(variable) {
                let path = PathBuf::from(root).join("WinRAR").join("Rar.exe");
                if path.is_file() {
                    return Ok(path);
                }
            }
        }
    }
    let name = if cfg!(windows) { "Rar.exe" } else { "rar" };
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        if directory.is_absolute() {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Для создания RAR установите лицензированный WinRAR (Rar.exe)",
    ))
}

fn stage(ctx: &Ctx, source: &Path, destination: &Path, target: &Path) -> io::Result<()> {
    ctx.checkpoint()?;
    let md = fs::symlink_metadata(source)?;
    if md.file_type().is_symlink() || !(md.is_dir() || md.is_file()) {
        return Err(invalid(
            "Источники RAR должны быть обычными файлами или папками без ссылок",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if md.file_attributes() & 0x400 != 0 {
            return Err(invalid("Источники RAR не могут содержать точки повторной обработки"));
        }
    }
    if fs::canonicalize(source)? == target {
        return Err(invalid("Нельзя включить архив назначения в его источники"));
    }
    if md.is_dir() {
        fs::create_dir(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            validate_name(&entry.file_name())?;
            stage(ctx, &entry.path(), &destination.join(entry.file_name()), target)?;
        }
    } else {
        let mut input = File::open(source)?;
        let mut output = File::create(destination)?;
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            ctx.checkpoint()?;
            let count = input.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count])?;
        }
        if output.metadata()?.len() != md.len() || input.metadata()?.modified().ok() != md.modified().ok() {
            return Err(invalid("Исходный файл изменился во время упаковки"));
        }
        if let Ok(t) = md.modified() {
            output.set_modified(t)?;
        }
    }
    Ok(())
}

fn validate_name(name: &std::ffi::OsStr) -> io::Result<()> {
    let name = name
        .to_str()
        .ok_or_else(|| invalid("Имена источников RAR должны быть в Unicode"))?;
    if name.is_empty() || name == "." || name == ".." || name.contains(['*', '?', ':', '\\', '/', '\r', '\n']) {
        return Err(invalid("Небезопасное имя источника RAR"));
    }
    Ok(())
}

pub(super) fn pack(ctx: &Ctx, sources: &[PathBuf], target: &Path, level: Level, update: bool) -> io::Result<()> {
    if sources.is_empty() {
        return Err(invalid("Не выбраны источники RAR"));
    }
    let program = executable()?;
    let parent = fs::canonicalize(
        target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let target = parent.join(
        target
            .file_name()
            .ok_or_else(|| invalid("Некорректный путь архива RAR"))?,
    );
    let original = match fs::symlink_metadata(&target) {
        Ok(md) if md.is_file() && !md.file_type().is_symlink() => Some(stamp_of(&target)?),
        Ok(_) => return Err(invalid("Архив назначения RAR должен быть обычным файлом")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if update != original.is_some() {
        return Err(io::Error::new(
            if update {
                io::ErrorKind::NotFound
            } else {
                io::ErrorKind::AlreadyExists
            },
            "Состояние архива RAR не соответствует выбранной операции",
        ));
    }
    let work = private_temp().tempdir()?;
    let work_root = fs::canonicalize(work.path())?;
    for source in sources {
        let source_root = fs::canonicalize(source)?;
        if work_root.starts_with(&source_root) {
            return Err(invalid("Временная папка RAR находится внутри источника"));
        }
    }
    let mut names = HashSet::new();
    for source in sources {
        let name = source
            .file_name()
            .ok_or_else(|| invalid("Нельзя упаковать корень файловой системы"))?;
        validate_name(name)?;
        if !names.insert(name.to_string_lossy().to_lowercase()) {
            return Err(invalid("Совпадающие имена источников RAR"));
        }
        stage(ctx, source, &work.path().join(name), &target)?;
    }
    let temporary = private_temp().tempdir_in(&parent)?;
    let output = temporary.path().join("archive.rar");
    if original.is_some() {
        if detect(&target) != Some(Format::Rar) {
            return Err(invalid("Выбранный файл не является RAR"));
        }
        fs::copy(&target, &output)?;
    }
    let compression = match level {
        Level::Store => "-m0",
        Level::Fast => "-m1",
        Level::Normal => "-m3",
        Level::Max => "-m5",
    };
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command
        .current_dir(work.path())
        .args(["a", "-cfg-", "-y", "-p-", "-idq", compression])
        .arg(&output)
        .arg("--");
    for source in sources {
        command.arg(Path::new(".").join(source.file_name().unwrap()));
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Err(error) = ctx.checkpoint() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(format!("Ошибка создания RAR ({status})")));
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    ctx.checkpoint()?;
    fs::OpenOptions::new().write(true).open(&output)?.sync_all()?;
    if original.is_some() {
        if fs::symlink_metadata(&target)?.file_type().is_symlink() || Some(stamp_of(&target)?) != original {
            return Err(io::Error::other("Архив назначения RAR изменился во время упаковки"));
        }
        // TempPath owns the existing output without copying it again.
        tempfile::TempPath::try_from_path(output.clone())?
            .persist(&target)
            .map_err(|e| e.error)?;
    } else {
        // hard_link is an atomic no-clobber publication on the same filesystem.
        fs::hard_link(&output, &target)?;
    }
    Ok(())
}
