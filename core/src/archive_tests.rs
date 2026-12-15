use super::*;
use crate::jobs::Ctx;

fn tree(root: &Path) {
    fs::create_dir_all(root.join("src/вложенная")).unwrap();
    fs::create_dir_all(root.join("пустая")).unwrap();
    fs::write(root.join("src/a.txt"), b"hello").unwrap();
    fs::write(root.join("src/вложенная/b.bin"), vec![7u8; 300_000]).unwrap();
    fs::write(root.join("src/empty.txt"), b"").unwrap();
    fs::write(root.join("корень.txt"), "привет".as_bytes()).unwrap();
}

fn sources(root: &Path) -> Vec<PathBuf> {
    vec![root.join("src"), root.join("пустая"), root.join("корень.txt")]
}

fn roundtrip(ext: &str, level: Level) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("in");
    tree(&src);
    let arc_path = t.path().join(format!("архив.{ext}"));
    let ctx = Ctx::detached();
    pack(&ctx, &sources(&src), &arc_path, level).unwrap();
    assert!(ctx.progress.lock().unwrap().errors.is_empty());
    let leftovers: Vec<_> = fs::read_dir(t.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".strela-"))
        .collect();
    assert!(leftovers.is_empty());

    let a = Archive::open(&arc_path).unwrap();
    let mut root: Vec<String> = a.list("").unwrap().into_iter().map(|e| e.name).collect();
    root.sort();
    assert_eq!(root, ["src", "корень.txt", "пустая"]);
    let src_list = a.list("src").unwrap();
    let a_txt = src_list.iter().find(|e| e.name == "a.txt").unwrap();
    assert_eq!(a_txt.size, 5);
    assert!(a_txt.modified.is_some());
    assert!(src_list.iter().any(|e| e.name == "вложенная" && e.is_dir));
    assert!(a.list("нет").is_err());

    // Распаковка папки целиком и одного файла из подпапки.
    let out = t.path().join("out");
    let ctx = Ctx::detached();
    extract(&ctx, &a, "", &["src".into(), "пустая".into()], &out).unwrap();
    assert!(
        ctx.progress.lock().unwrap().errors.is_empty(),
        "{:?}",
        ctx.progress.lock().unwrap().errors
    );
    assert_eq!(fs::read(out.join("src/a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(out.join("src/вложенная/b.bin")).unwrap(), vec![7u8; 300_000]);
    assert_eq!(fs::read(out.join("src/empty.txt")).unwrap(), b"");
    assert!(out.join("пустая").is_dir());

    let out2 = t.path().join("out2");
    extract(
        &Ctx::detached(),
        &a,
        "src/вложенная",
        &["src/вложенная/b.bin".into()],
        &out2,
    )
    .unwrap();
    assert_eq!(fs::read(out2.join("b.bin")).unwrap().len(), 300_000);

    // Повтор: по умолчанию файлы не затираются, а кладутся рядом.
    extract(
        &Ctx::detached(),
        &a,
        "src/вложенная",
        &["src/вложенная/b.bin".into()],
        &out2,
    )
    .unwrap();
    assert!(out2.join("b (2).bin").exists());

    let tmp = extract_to_temp(&a, "корень.txt").unwrap();
    assert_eq!(fs::read_to_string(tmp).unwrap(), "привет");
}

#[test]
fn zip_roundtrip() {
    roundtrip("zip", Level::Normal);
    roundtrip("zip", Level::Store);
}

#[test]
fn sevenz_roundtrip() {
    roundtrip("7z", Level::Fast);
    roundtrip("7z", Level::Store);
}

#[test]
fn stale_after_change() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("f.txt"), b"x").unwrap();
    let p = t.path().join("a.zip");
    pack(&Ctx::detached(), &[t.path().join("f.txt")], &p, Level::Fast).unwrap();
    let a = Archive::open(&p).unwrap();
    assert!(!a.is_stale());
    fs::write(t.path().join("g.txt"), b"yy").unwrap();
    fs::remove_file(&p).unwrap();
    pack(
        &Ctx::detached(),
        &[t.path().join("f.txt"), t.path().join("g.txt")],
        &p,
        Level::Fast,
    )
    .unwrap();
    assert!(a.is_stale());
}

#[test]
fn pack_refuses_to_overwrite() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("f.txt"), b"x").unwrap();
    let p = t.path().join("a.7z");
    fs::write(&p, b"old").unwrap();
    assert!(pack(&Ctx::detached(), &[t.path().join("f.txt")], &p, Level::Fast).is_err());
    assert_eq!(fs::read(&p).unwrap(), b"old");
}

#[test]
fn hostile_names_are_dropped_and_cp866_decoded() {
    assert_eq!(clean("../evil.txt"), None);
    assert_eq!(clean("a/../../b"), None);
    assert_eq!(clean("C:/Windows/x"), None);
    assert_eq!(clean("/abs/x"), None);
    assert_eq!(clean("a\\b\\c.txt").as_deref(), Some("a/b/c.txt"));
    // «Отчёт» в cp866.
    let raw = [0x8E, 0xE2, 0xE7, 0xF1, 0xE2];
    assert_eq!(zip_name(&raw), "Отчёт");
    assert_eq!(win_safe("a:b?.txt. "), "a_b_.txt");
}

#[test]
fn zip_with_traversal_entry_never_writes_outside() {
    use zip::write::SimpleFileOptions;
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("evil.zip");
    let mut w = zip::ZipWriter::new(File::create(&p).unwrap());
    w.start_file("../outside.txt", SimpleFileOptions::default()).unwrap();
    w.write_all(b"x").unwrap();
    w.start_file("ok/inside.txt", SimpleFileOptions::default()).unwrap();
    w.write_all(b"y").unwrap();
    w.finish().unwrap();
    let a = Archive::open(&p).unwrap();
    assert_eq!(a.items().len(), 2); // ok и ok/inside.txt
    let out = t.path().join("out");
    extract(&Ctx::detached(), &a, "", &["ok".into()], &out).unwrap();
    assert!(out.join("ok/inside.txt").exists());
    assert!(!t.path().join("outside.txt").exists());
}

#[test]
fn days_roundtrip() {
    for d in [-1000i64, 0, 3652, 20_795] {
        let (y, m, dd) = crate::util::civil_from_days(d);
        assert_eq!(days_from_civil(y, m, dd), d);
    }
}

#[test]
fn unpack_dir_avoids_double_nesting() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("in");
    tree(&src);
    let one = t.path().join("one.zip");
    pack(&Ctx::detached(), &[src.join("src")], &one, Level::Fast).unwrap();
    assert_eq!(unpack_dir(&Archive::open(&one).unwrap(), t.path()), t.path());
    let many = t.path().join("many.7z");
    pack(&Ctx::detached(), &sources(&src), &many, Level::Fast).unwrap();
    assert_eq!(
        unpack_dir(&Archive::open(&many).unwrap(), t.path()),
        t.path().join("many")
    );
}

#[cfg(unix)]
#[test]
fn extraction_refuses_linked_directories() {
    use std::os::unix::fs::symlink;
    use zip::write::SimpleFileOptions;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let archive_path = root.join("test.zip");
    let mut writer = zip::ZipWriter::new(File::create(&archive_path).unwrap());
    writer
        .start_file("linked/folder/file.txt", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.finish().unwrap();

    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    let output = root.join("output");
    fs::create_dir(&output).unwrap();
    symlink(&outside, output.join("linked")).unwrap();

    let archive = Archive::open(&archive_path).unwrap();
    let ctx = Ctx::detached();
    let written = extract(&ctx, &archive, "", &["linked".into()], &output).unwrap();
    assert!(written.is_empty());
    assert!(!ctx.progress.lock().unwrap().errors.is_empty());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert!(extract(
        &Ctx::detached(),
        &archive,
        "",
        &["linked".into()],
        &output.join("linked")
    )
    .is_err());
}

#[test]
fn extraction_rejects_an_oversized_stream_and_removes_staging() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().canonicalize().unwrap();
    let item = Item {
        path: "file.txt".into(),
        is_dir: false,
        size: 2,
        modified: None,
        encrypted: false,
        index: None,
    };
    let mut source = &b"abcdef"[..];
    let error = write_one(
        &Ctx::detached(),
        &output,
        &item.path,
        &item,
        &mut source,
        Conflict::Rename,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(source, b"def");
    assert_eq!(fs::read_dir(output).unwrap().count(), 0);
}

#[test]
fn archive_password_and_verification() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("locked.zip");
    let mut zip = zip::ZipWriter::new(File::create(&p).unwrap());
    zip.start_file(
        "test.txt",
        zip::write::SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "good-password"),
    )
    .unwrap();
    zip.write_all(b"hello world").unwrap();
    drop(zip.finish().unwrap());
    assert_eq!(Archive::open(&p).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    let wrong = Archive::open_with_password(&p, Some("other")).unwrap();
    assert!(verify(&Ctx::detached(), &wrong).is_err());
    let a = Archive::open_with_password(&p, Some("good-password")).unwrap();
    assert!(!format!("{a:?}").contains("good-password"));
    verify(&Ctx::detached(), &a).unwrap();
    let (_scratch, file) = extract_to_scratch(&a, "test.txt").unwrap();
    assert_eq!(fs::read(file).unwrap(), b"hello world");
}

#[cfg(unix)]
#[test]
fn packing_rejects_directory_links() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("folder");
    fs::create_dir(&d).unwrap();
    std::os::unix::fs::symlink(t.path(), d.join("loop")).unwrap();
    let target = t.path().join("loop.tar");
    assert!(pack_blocking(&[d], &target, Level::Fast).is_err());
    assert!(!target.exists());
}

#[test]
fn tar_fails_if_source_changes_after_scan() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("input");
    let ctx = Ctx::detached();
    let target = t.path().join("archive.tar");
    fs::write(&p, b"abc").unwrap();
    let items = scan_sources(&ctx, std::slice::from_ref(&p), &target).unwrap();
    for data in [b"larger".as_slice(), b"a"] {
        fs::write(&p, data).unwrap();
        assert!(streams::pack(&ctx, &items, File::create(&target).unwrap(), Format::Tar, Level::Normal).is_err());
    }
}
#[test]
fn format_aliases_and_document_exclusions() {
    for f in Format::WRITABLE {
        assert_eq!(
            format_of(Path::new(&format!("NAME.{}", f.ext().to_uppercase()))),
            Some(f)
        );
    }
    for ext in ["jar", "apk", "epub"] {
        assert_eq!(format_of(Path::new(&format!("package.{ext}"))), Some(Format::Zip));
    }
    let t = tempfile::tempdir().unwrap();
    let doc = t.path().join("document.docx");
    fs::write(&doc, b"PK\x03\x04").unwrap();
    assert_eq!(detect(&doc), None);
    assert_eq!(format_of(&doc), None);
}
