use super::*;
use std::sync::atomic::AtomicBool;

fn write(p: &Path, n: usize) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, vec![b'x'; n]).unwrap();
}

fn sample() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    write(&r.join("big.iso"), 5000);
    write(&r.join("a/one.txt"), 100);
    write(&r.join("a/two.txt"), 300);
    write(&r.join("a/deep/x/y/z.bin"), 2000);
    write(&r.join("b/small.txt"), 10);
    fs::create_dir_all(r.join("empty")).unwrap();
    t
}

#[test]
fn sizes_counts_and_order() {
    let t = sample();
    for threads in [1, 4, 16] {
        let tree = scan(t.path(), threads, &AtomicBool::new(false)).unwrap();
        let root = Tree::ROOT;
        assert_eq!(tree.size(root), 5000 + 100 + 300 + 2000 + 10);
        assert_eq!(tree.files(root), 5);
        // a, a/deep, a/deep/x, a/deep/x/y, b, empty
        assert_eq!(tree.dirs(root), 6);
        assert_eq!(tree.stats.files, 5);
        let names: Vec<&str> = tree.children(root).map(|c| tree.name(c)).collect();
        assert_eq!(names, ["big.iso", "a", "b", "empty"], "крупные сверху");
        let a = tree.find(&t.path().join("a")).unwrap();
        assert_eq!(tree.size(a), 2400);
        assert!(tree.is_dir(a));
        let z = tree.find(&t.path().join("a/deep/x/y/z.bin")).unwrap();
        assert_eq!(tree.path(z), t.path().join("a/deep/x/y/z.bin"));
        assert_eq!(tree.depth(z), 5);
        assert_eq!(tree.ext(z), "bin");
        assert!(tree.mtime(z).is_some());
    }
}

#[test]
fn largest_files_top_n() {
    let t = sample();
    let tree = scan(t.path(), 4, &AtomicBool::new(false)).unwrap();
    let top: Vec<&str> = tree.largest_files(3).into_iter().map(|i| tree.name(i)).collect();
    assert_eq!(top, ["big.iso", "z.bin", "two.txt"]);
    assert_eq!(tree.largest_files(100).len(), 5);
}

#[test]
fn remove_updates_parents_and_order() {
    let t = sample();
    let mut tree = scan(t.path(), 4, &AtomicBool::new(false)).unwrap();
    let deep = tree.find(&t.path().join("a/deep")).unwrap();
    tree.remove(deep);
    let a = tree.find(&t.path().join("a")).unwrap();
    assert_eq!(tree.size(a), 400);
    assert_eq!(tree.files(a), 2);
    assert_eq!(tree.dirs(a), 0);
    assert_eq!(tree.size(Tree::ROOT), 5410);
    assert!(tree.find(&t.path().join("a/deep")).is_none());
    // z.bin внутри удалённой папки больше не в списке крупных.
    let top: Vec<&str> = tree.largest_files(10).into_iter().map(|i| tree.name(i)).collect();
    assert!(!top.contains(&"z.bin"));
    let big = tree.find(&t.path().join("big.iso")).unwrap();
    tree.remove(big);
    let names: Vec<&str> = tree.children(Tree::ROOT).map(|c| tree.name(c)).collect();
    assert_eq!(names, ["a", "b", "empty"]);
    assert_eq!(tree.stats.bytes, 410);
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    let t = sample();
    std::os::unix::fs::symlink(t.path().join("a"), t.path().join("link")).unwrap();
    let tree = scan(t.path(), 4, &AtomicBool::new(false)).unwrap();
    assert_eq!(tree.size(Tree::ROOT), 7410, "ссылка не удваивает место");
    let l = tree.find(&t.path().join("link")).unwrap();
    assert!(tree.is_link(l) && !tree.has_children(l));
}

#[cfg(unix)]
#[test]
fn unreadable_folder_is_marked() {
    use std::os::unix::fs::PermissionsExt;
    let t = sample();
    let b = t.path().join("b");
    fs::set_permissions(&b, fs::Permissions::from_mode(0o000)).unwrap();
    let tree = scan(t.path(), 4, &AtomicBool::new(false)).unwrap();
    fs::set_permissions(&b, fs::Permissions::from_mode(0o755)).unwrap();
    let id = tree.find(&b).unwrap();
    // Под root права не мешают — тогда папка просто прочитана.
    if tree.is_denied(id) {
        assert_eq!(tree.stats.denied, 1);
        assert_eq!(tree.size(id), 0);
    }
}

#[test]
fn cancel_returns_none() {
    let t = sample();
    assert!(scan(t.path(), 4, &AtomicBool::new(true)).is_none());
}

#[test]
fn background_scan_finishes() {
    let t = sample();
    let s = Scan::start(t.path().to_path_buf(), || {});
    let t0 = Instant::now();
    while !s.is_done() {
        assert!(t0.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(5));
    }
    let tree = s.take().unwrap();
    assert_eq!(tree.size(Tree::ROOT), 7410);
    assert!(s.take().is_none());
}

#[test]
fn protected_paths() {
    assert!(is_protected(Path::new("/")));
    assert!(is_protected(&Path::new("C:").join("pagefile.sys")));
    assert!(is_protected(Path::new("/x/hiberfil.sys")));
    assert!(!is_protected(Path::new("/home/user/big.iso")));
}

/// Много файлов: скорость обхода (запуск вручную: `cargo test -p strela-core --release -- --ignored bench_diskmap --nocapture`).
#[test]
#[ignore]
fn bench_diskmap() {
    let t = tempfile::tempdir().unwrap();
    for d in 0..200 {
        let dir = t.path().join(format!("d{d}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..500 {
            fs::write(dir.join(format!("f{f}.txt")), b"x").unwrap();
        }
    }
    for threads in [1, 4, 8] {
        let t0 = Instant::now();
        let tree = scan(t.path(), threads, &AtomicBool::new(false)).unwrap();
        assert_eq!(tree.stats.files, 100_000);
        println!("{threads} потоков: {} файлов за {:?}", tree.stats.files, t0.elapsed());
    }
}
