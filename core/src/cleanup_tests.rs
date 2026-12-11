use super::*;
use std::fs;
use std::path::Path;
use std::time::Duration;

fn put(p: &Path, n: usize) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, vec![b'x'; n]).unwrap();
}

fn age(p: &Path, days: u64) {
    let f = fs::File::options().write(true).open(p).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 3600))
        .unwrap();
}

fn sample() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    let local = r.join("Users/Mike/AppData/Local");
    put(&local.join("Temp/a.tmp"), 100);
    put(&local.join("Temp/sub/b.tmp"), 50);
    put(
        &local.join("Google/Chrome/User Data/Default/Cache/Cache_Data/f_000001"),
        200,
    );
    put(&local.join("Google/Chrome/User Data/Default/Bookmarks"), 9);
    put(&local.join("NVIDIA/DXCache/shader.bin"), 30);
    put(&local.join("CrashDumps/app.exe.123.dmp"), 40);
    put(&r.join("Users/Mike/Documents/report.dmp"), 7);
    put(&r.join("Users/Mike/Documents/cache/keep.txt"), 11);
    let dl = r.join("Users/Mike/Downloads");
    put(&dl.join("old.iso"), 500);
    age(&dl.join("old.iso"), 400);
    put(&dl.join("new.zip"), 10);
    put(&r.join("Users/Mike/proj/Cargo.toml"), 1);
    put(&r.join("Users/Mike/proj/target/debug/app"), 300);
    put(&r.join("Users/Mike/proj/web/node_modules/m/index.js"), 20);
    put(&r.join("Users/Mike/proj/web/node_modules/m/node_modules/n/x.js"), 5);
    put(&r.join("Users/Mike/other/target/not-rust.txt"), 3);
    put(&r.join("Windows/Temp/w.log"), 60);
    put(&r.join("Windows/SoftwareDistribution/Download/kb.cab"), 70);
    t
}

fn sizes(f: &[Found]) -> Vec<(Category, u64)> {
    f.iter().map(|x| (x.cat, x.bytes)).collect()
}

#[test]
fn finds_junk_by_category() {
    let t = sample();
    let tree = crate::diskmap::scan(t.path(), 2, &AtomicBool::new(false)).unwrap();
    let found = find_junk(&tree, SystemTime::now());
    assert_eq!(
        sizes(&found),
        vec![
            (Category::Temp, 100 + 50 + 60),
            (Category::BrowserCache, 200),
            (Category::GpuCache, 30),
            (Category::Dumps, 40 + 7),
            (Category::WindowsUpdate, 70),
            (Category::BuildDirs, 300 + 25),
            (Category::OldDownloads, 500),
        ]
    );
    // Сама папка Temp не удаляется — только её содержимое.
    let temp = found.iter().find(|f| f.cat == Category::Temp).unwrap();
    assert!(temp.items.iter().all(|&i| tree.name(i) != "Temp"));
    // Вложенный node_modules не считается второй раз.
    let build = found.iter().find(|f| f.cat == Category::BuildDirs).unwrap();
    assert_eq!(build.items.len(), 2);
}

#[test]
fn junk_from_user_folder_root() {
    let t = sample();
    let root = t.path().join("Users").join("Mike");
    let tree = crate::diskmap::scan(&root, 2, &AtomicBool::new(false)).unwrap();
    let found = find_junk(&tree, SystemTime::now());
    let cats: Vec<Category> = found.iter().map(|f| f.cat).collect();
    assert!(cats.contains(&Category::OldDownloads), "{cats:?}");
    assert!(cats.contains(&Category::Temp));
    let local = t.path().join("Users/Mike/AppData/Local");
    let tree = crate::diskmap::scan(&local, 2, &AtomicBool::new(false)).unwrap();
    let temp = find_junk(&tree, SystemTime::now());
    assert_eq!(temp[0].cat, Category::Temp);
    assert_eq!(temp[0].bytes, 150);
}

#[test]
fn finds_duplicates() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    let mb2 = 2 << 20;
    let data: Vec<u8> = (0..mb2).map(|i| (i % 251) as u8).collect();
    for (name, days) in [("a/copy1.bin", 10), ("b/copy2.bin", 300), ("c/copy3.bin", 50)] {
        put(&r.join(name), 0);
        fs::write(r.join(name), &data).unwrap();
        age(&r.join(name), days);
    }
    // Тот же размер, отличие в середине: хеш краёв совпадёт, полный — нет.
    let mut mid = data.clone();
    mid[mb2 / 2] ^= 1;
    fs::write(r.join("mid.bin"), &mid).unwrap();
    // Тот же размер, отличие в конце.
    let mut end = data.clone();
    end[mb2 - 1] ^= 1;
    fs::write(r.join("end.bin"), &end).unwrap();
    // Мелкие одинаковые файлы не ищем.
    put(&r.join("s1.txt"), 1000);
    put(&r.join("s2.txt"), 1000);
    let tree = crate::diskmap::scan(r, 2, &AtomicBool::new(false)).unwrap();
    let s = DupSearch::start(&tree, || {});
    let t0 = std::time::Instant::now();
    while !s.is_done() {
        assert!(t0.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(s.total, 5);
    let groups = s.take().unwrap();
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert_eq!(g.wasted(), 2 * mb2 as u64);
    let names: Vec<&str> = g.files.iter().map(|&i| tree.name(i)).collect();
    assert_eq!(
        names,
        ["copy2.bin", "copy3.bin", "copy1.bin"],
        "самая старая копия — первой"
    );
}

#[cfg(unix)]
#[test]
fn hard_links_are_not_duplicates() {
    let t = tempfile::tempdir().unwrap();
    put(&t.path().join("a.bin"), 2 << 20);
    fs::hard_link(t.path().join("a.bin"), t.path().join("b.bin")).unwrap();
    let tree = crate::diskmap::scan(t.path(), 2, &AtomicBool::new(false)).unwrap();
    let files: Vec<_> = tree
        .children(Tree::ROOT)
        .map(|id| (id, tree.size(id), tree.mtime(id), tree.path(id)))
        .collect();
    let groups = find_dups(files, &AtomicBool::new(false), &AtomicU64::new(0)).unwrap();
    assert!(groups.is_empty());
}
