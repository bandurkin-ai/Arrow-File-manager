use super::*;
use std::process::{Child, ChildStdout, Command, Stdio};

const MAX_LIST_BYTES: u64 = 32 * 1024 * 1024;

fn executable() -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("STRELA_TEST_7Z") {
        return Ok(PathBuf::from(path));
    }
    #[cfg(windows)]
    let candidates = [r"C:\Program Files\7-Zip\7z.exe", r"C:\Program Files (x86)\7-Zip\7z.exe"];
    #[cfg(not(windows))]
    let candidates = ["/usr/bin/7zz", "/usr/bin/7z", "/bin/7zz", "/bin/7z"];
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Для этого формата установите 7-Zip в стандартную папку",
            )
        })
}

fn command(path: &Path, format: Format, operation: &str) -> io::Result<Command> {
    let archive_type = match format {
        Format::Iso => "-tiso",
        Format::Cab => "-tcab",
        Format::Wim | Format::Esd => "-twim",
        Format::Arj => "-tarj",
        Format::Lzh => "-tlzh",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Формат архива не поддерживается",
            ))
        }
    };
    let absolute = std::path::absolute(path)?;
    let executable = executable()?;
    let mut cmd = Command::new(&executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    cmd.args([operation, archive_type, "-sccUTF-8", "-bsp0", "-spd"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .current_dir(executable.parent().expect("absolute executable"));
    // Add the absolute archive path after all switches (including extraction selectors).
    cmd.env_clear();
    cmd.arg(if operation == "l" { "-slt" } else { "-so" });
    if operation == "l" {
        cmd.arg("--").arg(absolute);
    }
    Ok(cmd)
}

struct Output {
    child: Child,
    stdout: ChildStdout,
    finished: bool,
}

impl Output {
    fn spawn(mut cmd: Command) -> io::Result<Self> {
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        Ok(Self {
            child,
            stdout,
            finished: false,
        })
    }

    fn finish(&mut self) -> io::Result<()> {
        let status = self.child.wait()?;
        self.finished = true;
        if status.success() {
            Ok(())
        } else if status.code() == Some(78) {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Для ACE установите пакет acefile для системного Python 3",
            ))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Декодер завершился с кодом {status}"),
            ))
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Record {
    item: Item,
    raw: String,
}

fn parse_listing(listing: &str) -> io::Result<Vec<Record>> {
    let mut lines = listing.lines();
    if !lines.any(|line| line == "----------") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Нет оглавления 7-Zip"));
    }
    let mut records = Vec::new();
    let mut fields = BTreeMap::new();
    for line in lines.chain(std::iter::once("")) {
        if let Some((name, value)) = line.split_once(" = ") {
            if fields.insert(name, value).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Неоднозначное оглавление 7-Zip",
                ));
            }
        } else if line.is_empty() {
            if let Some(raw) = fields.get("Path").copied() {
                let is_dir =
                    fields.get("Folder") == Some(&"+") || fields.get("Attributes").is_some_and(|a| a.starts_with('D'));
                let is_link = ["Symbolic Link", "Hard Link", "Link", "Alternate Stream"]
                    .iter()
                    .any(|key| fields.get(key).is_some_and(|value| !matches!(*value, "" | "-")));
                // A normalized path is for display only. Pass the original selector to 7-Zip.
                let path = (!is_link).then(|| safe_path(raw)).flatten();
                let size = fields.get("Size").and_then(|s| s.parse().ok()).or(is_dir.then_some(0));
                if let (Some(path), Some(size)) = (path, size) {
                    records.push(Record {
                        item: Item {
                            path,
                            is_dir,
                            size,
                            modified: None,
                            encrypted: fields.get("Encrypted") == Some(&"+"),
                            index: Some(records.len()),
                        },
                        raw: raw.to_owned(),
                    });
                }
            }
            fields.clear();
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Некорректное оглавление 7-Zip",
            ));
        }
    }
    Ok(records)
}

fn safe_path(raw: &str) -> Option<String> {
    if raw.starts_with(['/', '\\']) || raw.contains(':') || raw.chars().any(char::is_control) {
        return None;
    }
    clean(raw)
}

// Read archive members using acefile's incremental decoder. Never call an extraction
// method in the helper, since destination handling belongs to the archive job.
const ACE_SCRIPT: &str = r#"
import json
import sys
if sys.platform != "win32":
    import resource
    soft, hard = resource.getrlimit(resource.RLIMIT_AS)
    limit = 512 * 1024 * 1024
    resource.setrlimit(resource.RLIMIT_AS, (limit if soft < 0 else min(limit, soft), hard))
try:
    import acefile
except ImportError:
    sys.exit(78)
with acefile.open(sys.argv[1]) as archive:
    if len(sys.argv) == 2:
        for index, member in enumerate(archive):
            raw = member.raw_filename.decode("utf-8", errors="replace")
            print(json.dumps([index, raw, member.is_dir(), member.size, member.is_enc()]))
    else:
        index = int(sys.argv[2])
        for block in archive.readblocks(index):
            sys.stdout.buffer.write(block)
"#;

fn ace_command(path: &Path) -> io::Result<Command> {
    #[cfg(windows)]
    let candidates = [
        r"C:\Program Files\Python314\python.exe",
        r"C:\Program Files\Python313\python.exe",
        r"C:\Program Files\Python312\python.exe",
        r"C:\Program Files\Python311\python.exe",
        r"C:\Program Files\Python310\python.exe",
    ];
    #[cfg(not(windows))]
    let candidates = ["/usr/bin/python3", "/usr/local/bin/python3"];
    let interpreter = candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Для ACE нужен системный Python 3 с пакетом acefile",
            )
        })?;
    let mut cmd = Command::new(&interpreter);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.env_clear()
        .current_dir(interpreter.parent().expect("absolute interpreter"))
        .args(["-I", "-B", "-c", ACE_SCRIPT])
        .arg(std::path::absolute(path)?)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    Ok(cmd)
}

fn ace_records(path: &Path) -> io::Result<Vec<Record>> {
    let mut process = Output::spawn(ace_command(path)?)?;
    let mut listing = String::new();
    (&mut process.stdout)
        .take(MAX_LIST_BYTES + 1)
        .read_to_string(&mut listing)?;
    if listing.len() as u64 > MAX_LIST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Слишком большое оглавление ACE",
        ));
    }
    process.finish()?;
    let mut records = Vec::new();
    for line in listing.lines() {
        let (index, raw, is_dir, size, encrypted): (usize, String, bool, u64, bool) =
            serde_json::from_str(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if let Some(path) = safe_path(&raw) {
            records.push(Record {
                item: Item {
                    path,
                    is_dir,
                    size,
                    modified: None,
                    encrypted,
                    index: Some(records.len()),
                },
                raw: index.to_string(),
            });
        }
    }
    Ok(records)
}

fn records(path: &Path, format: Format) -> io::Result<Vec<Record>> {
    if format == Format::Ace {
        return ace_records(path);
    }
    let mut process = Output::spawn(command(path, format, "l")?)?;
    let mut listing = String::new();
    (&mut process.stdout)
        .take(MAX_LIST_BYTES + 1)
        .read_to_string(&mut listing)?;
    if listing.len() as u64 > MAX_LIST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Слишком большое оглавление 7-Zip",
        ));
    }
    process.finish()?;
    parse_listing(&listing)
}

pub(super) fn list(path: &Path, format: Format) -> io::Result<Vec<Item>> {
    Ok(records(path, format)?.into_iter().map(|record| record.item).collect())
}

struct EntryStream {
    output: Output,
    remaining: u64,
}

impl Read for EntryStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.output.finished {
            return Ok(0);
        }
        if self.remaining == 0 {
            if self.output.stdout.read(&mut [0])? != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Лишние данные при распаковке",
                ));
            }
            self.output.finish()?;
            return Ok(0);
        }
        let limit = (buf.len() as u64).min(self.remaining) as usize;
        let count = self.output.stdout.read(&mut buf[..limit])?;
        if count == 0 {
            self.output.finish()?;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Неполные данные при распаковке",
            ));
        }
        self.remaining -= count as u64;
        Ok(count)
    }
}

pub(super) fn extract(
    ctx: &Ctx,
    arc: &Archive,
    files: &[&(&Item, String)],
    put: &mut dyn FnMut(&Item, &str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let records = records(&arc.path, arc.format)?;
    let mut names = BTreeMap::new();
    for record in &records {
        *names.entry(record.item.path.as_str()).or_insert(0usize) += 1;
    }
    let absolute = std::path::absolute(&arc.path)?;
    for (item, rel) in files.iter().copied() {
        ctx.checkpoint()?;
        let Some(record) = item.index.and_then(|index| records.get(index)) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Оглавление изменилось"));
        };
        if record.item.path != item.path
            || record.item.size != item.size
            || record.item.is_dir
            || names.get(item.path.as_str()) != Some(&1)
        {
            return Err(io::Error::other(format!("{}: неоднозначная запись архива", item.path)));
        }

        let mut cmd;
        if arc.format == Format::Ace {
            cmd = ace_command(&arc.path)?;
            cmd.arg(&record.raw);
        } else {
            cmd = command(&arc.path, arc.format, "x")?;
            cmd.args(["-bso0", "-bse2", "-ssc", "-r-", "-y"])
                .arg(format!("-i!{}", record.raw))
                .arg("--")
                .arg(&absolute);
        }
        let mut stream = EntryStream {
            output: Output::spawn(cmd)?,
            remaining: item.size,
        };
        put(item, rel, &mut stream)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_keeps_original_selector_and_rejects_unsafe_entries() {
        let records = parse_listing(
            "Path = archive.cab\n----------\nPath = folder\\hello = world.txt\nSize = 3\n\n\
             Path = ../outside\nSize = 4\n\nPath = /absolute\nSize = 4\n\n\
             Path = link\nSize = 1\nSymbolic Link = target\n\nPath = dir\nFolder = +\n",
        )
        .unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].item.path, "folder/hello = world.txt");
        assert_eq!(records[0].raw, "folder\\hello = world.txt");
        assert_eq!(records[0].item.size, 3);
        assert!(records[1].item.is_dir);
    }
}

#[cfg(test)]
#[test]
#[ignore = "Требуется 7-Zip с поддержкой WIM"]
fn wim_roundtrip_with_7zip() {
    let t = tempfile::tempdir().unwrap();
    let source = t.path().join("example.txt");
    let target = t.path().join("archive.wim");
    fs::write(&source, b"test").unwrap();
    assert!(Command::new(executable().unwrap())
        .current_dir(t.path())
        .args(["a", "-twim", "archive.wim", "example.txt"])
        .output()
        .unwrap()
        .status
        .success());
    let a = Archive::open(&target).unwrap();
    assert_eq!(a.format, Format::Wim);
    let item = a.items().iter().find(|i| i.name() == "example.txt").unwrap();
    let (_temp, path) = extract_to_scratch(&a, &item.path).unwrap();
    assert_eq!(fs::read(path).unwrap(), b"test");
}
