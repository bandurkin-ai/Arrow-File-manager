use super::*;
use std::io::{Seek, SeekFrom};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Rar,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Gz,
    Bz2,
    Xz,
    Zst,
    Lz4,
    Iso,
    Cab,
    Wim,
    Esd,
    Arj,
    Lzh,
    Ace,
}
use Format::*;
impl Format {
    pub const WRITABLE: [Self; 13] = [
        Zip, SevenZ, Rar, Tar, TarGz, TarBz2, TarXz, TarZst, Gz, Bz2, Xz, Zst, Lz4,
    ];
    pub fn single(self) -> bool {
        matches!(self, Gz | Bz2 | Xz | Zst | Lz4)
    }
    pub fn ext(self) -> &'static str {
        match self {
            Zip => "zip",
            SevenZ => "7z",
            Rar => "rar",
            Tar => "tar",
            TarGz => "tar.gz",
            TarBz2 => "tar.bz2",
            TarXz => "tar.xz",
            TarZst => "tar.zst",
            Gz => "gz",
            Bz2 => "bz2",
            Xz => "xz",
            Zst => "zst",
            Lz4 => "lz4",
            Iso => "iso",
            Cab => "cab",
            Wim => "wim",
            Esd => "esd",
            Arj => "arj",
            Lzh => "lzh",
            Ace => "ace",
        }
    }
}
pub fn format_of(path: &Path) -> Option<Format> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    let ext = name.rsplit_once('.')?.1;
    Some(match ext {
        "jar" | "apk" | "epub" => Zip,
        "tgz" => TarGz,
        "tbz" | "tbz2" => TarBz2,
        "txz" => TarXz,
        "tzst" => TarZst,
        "lha" => Lzh,
        _ => [TarGz, TarBz2, TarXz, TarZst, Iso, Cab, Wim, Esd, Arj, Lzh, Ace]
            .into_iter()
            .chain(Format::WRITABLE)
            .find(|f| name.strip_suffix(f.ext()).is_some_and(|s| s.ends_with('.')))?,
    })
}
/// Ограниченное чтение сигнатуры. Документы открываются штатным приложением.
pub fn detect(path: &Path) -> Option<Format> {
    if matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "docx" | "xlsx" | "pptx" | "docm" | "xlsm" | "pptm" | "odt" | "ods" | "odp" | "vsdx" | "xps"
    ) {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut buf = [0; 512];
    let n = file.read(&mut buf).ok()?;
    let b = &buf[..n];
    let hint = format_of(path);
    for (sig, f) in [
        (b"PK\x03\x04".as_slice(), Zip),
        (b"PK\x05\x06", Zip),
        (b"Rar!\x1a\x07", Rar),
        (b"7z\xbc\xaf\x27\x1c", SevenZ),
        (b"\x1f\x8b", Gz),
        (b"BZh", Bz2),
        (b"\xfd7zXZ\0", Xz),
        (b"\x28\xb5\x2f\xfd", Zst),
        (b"\x04\x22\x4d\x18", Lz4),
        (b"MSCF", Cab),
        (b"MSWIM\0", Wim),
        (b"\x60\xea", Arj),
    ] {
        if b.starts_with(sig) {
            return Some(match (f, hint) {
                (Gz, Some(TarGz)) => TarGz,
                (Bz2, Some(TarBz2)) => TarBz2,
                (Xz, Some(TarXz)) => TarXz,
                (Zst, Some(TarZst)) => TarZst,
                (Wim, Some(Esd)) => Esd,
                _ => f,
            });
        }
    }
    if b.get(257..262) == Some(b"ustar") {
        return Some(Tar);
    }
    if b.get(7..14) == Some(b"**ACE**") {
        return Some(Ace);
    }
    if b.get(2..5) == Some(b"-lh") && b.get(6) == Some(&b'-') {
        return Some(Lzh);
    }
    if n == 512 && file.metadata().ok()?.len() >= 32774 {
        file.seek(SeekFrom::Start(32769)).ok()?;
        file.read_exact(&mut buf[..5]).ok()?;
        if &buf[..5] == b"CD001" {
            return Some(Iso);
        }
    }
    None
}
