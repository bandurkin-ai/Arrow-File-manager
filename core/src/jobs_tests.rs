use super::*;
use std::fs::File;

fn wait(m: &JobManager) {
    for _ in 0..3000 {
        if !m.has_active() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("job timeout");
}

fn tree(root: &Path) {
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/x.txt"), b"hello").unwrap();
    fs::write(root.join("a/b/y.bin"), vec![7u8; 3_000_000]).unwrap();
}

#[test]
fn copy_move_delete() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dst = t.path().join("dst");
    fs::create_dir_all(&dst).unwrap();
    tree(&src);
    let mut m = JobManager::new(|| {});

    m.start(JobKind::Copy, vec![src.join("a")], Some(dst.clone()), Conflict::Rename);
    wait(&m);
    let p = m.jobs()[0].progress();
    assert_eq!(p.state, JobState::Done, "{:?}", p.errors);
    assert_eq!(fs::read(dst.join("a/b/y.bin")).unwrap().len(), 3_000_000);
    assert_eq!(p.done_bytes, 3_000_005);

    // Повторное копирование с переименованием → «a (2)».
    m.start(JobKind::Copy, vec![src.join("a")], Some(dst.clone()), Conflict::Rename);
    wait(&m);
    assert!(dst.join("a (2)/x.txt").exists());

    // Копия в ту же папку → «x (2).txt».
    m.start(
        JobKind::Copy,
        vec![src.join("a/x.txt")],
        Some(src.join("a")),
        Conflict::Overwrite,
    );
    wait(&m);
    assert!(src.join("a/x (2).txt").exists());

    // Внутрь самой себя — ошибка, а не бесконечная рекурсия.
    m.start(
        JobKind::Copy,
        vec![src.join("a")],
        Some(src.join("a/b")),
        Conflict::Rename,
    );
    wait(&m);
    assert!(!m.jobs().last().unwrap().progress().errors.is_empty());

    // Перемещение.
    let moved = t.path().join("moved");
    fs::create_dir_all(&moved).unwrap();
    m.start(
        JobKind::Move,
        vec![dst.join("a")],
        Some(moved.clone()),
        Conflict::Rename,
    );
    wait(&m);
    assert!(moved.join("a/b/y.bin").exists());
    assert!(!dst.join("a").exists());

    // Удаление навсегда.
    m.start(JobKind::Delete, vec![moved.join("a")], None, Conflict::Rename);
    wait(&m);
    assert!(!moved.join("a").exists());
    assert!(m.finished_generation() >= 6);
}

#[test]
fn skip_existing() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a");
    let b = t.path().join("b");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("f.txt"), b"new").unwrap();
    fs::write(b.join("f.txt"), b"old").unwrap();
    let mut m = JobManager::new(|| {});
    m.start(JobKind::Copy, vec![a.join("f.txt")], Some(b.clone()), Conflict::Skip);
    wait(&m);
    assert_eq!(fs::read(b.join("f.txt")).unwrap(), b"old");
    m.start(
        JobKind::Copy,
        vec![a.join("f.txt")],
        Some(b.clone()),
        Conflict::Overwrite,
    );
    wait(&m);
    assert_eq!(fs::read(b.join("f.txt")).unwrap(), b"new");
}
#[test]
fn copies_many_small_and_one_big_file_identically() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dst = t.path().join("dst");
    fs::create_dir_all(src.join("data/deep/er")).unwrap();
    fs::create_dir_all(&dst).unwrap();
    let mut total = 0u64;
    for i in 0..300u32 {
        let body: Vec<u8> = (0..(i * 37 % 5000)).map(|k| (k ^ i) as u8).collect();
        total += body.len() as u64;
        let dir = if i % 3 == 0 { "data/deep/er" } else { "data" };
        fs::write(src.join(dir).join(format!("f{i}.bin")), body).unwrap();
    }
    let big: Vec<u8> = (0..40_000_000u32)
        .map(|k| (k.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    total += big.len() as u64;
    fs::write(src.join("data/big.bin"), &big).unwrap();

    let mut m = JobManager::new(|| {});
    m.start(
        JobKind::Copy,
        vec![src.join("data")],
        Some(dst.clone()),
        Conflict::Rename,
    );
    wait(&m);
    let p = m.jobs()[0].progress();
    assert_eq!(p.state, JobState::Done, "{:?}", p.errors);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!((p.done_bytes, p.total_bytes), (total, total));
    assert_eq!((p.done_items, p.total_items), (301, 301));
    assert!(fs::read(dst.join("data/big.bin")).unwrap() == big);
    for i in 0..300u32 {
        let dir = if i % 3 == 0 { "data/deep/er" } else { "data" };
        let rel = Path::new(dir).join(format!("f{i}.bin"));
        assert!(
            fs::read(src.join(&rel)).unwrap() == fs::read(dst.join(&rel)).unwrap(),
            "{rel:?}"
        );
    }
}

/// Замер: `STRELA_BENCH=<папка-источник> cargo test --release -p strela-core bench -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_copy() {
    let src = PathBuf::from(std::env::var("STRELA_BENCH").unwrap());
    let t = tempfile::tempdir_in(src.parent().unwrap()).unwrap();
    let mut m = JobManager::new(|| {});
    let start = Instant::now();
    m.start(JobKind::Copy, vec![src], Some(t.path().to_path_buf()), Conflict::Rename);
    while m.has_active() {
        thread::sleep(Duration::from_millis(5));
    }
    let p = m.jobs()[0].progress();
    let secs = start.elapsed().as_secs_f64();
    println!("BENCH {} files, {} MB in {secs:.2} s", p.done_items, p.done_bytes >> 20);
}

#[test]
fn copy_keeps_modification_time() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("old.txt"), b"x").unwrap();
    let stamp = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    File::options()
        .write(true)
        .open(a.join("old.txt"))
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut m = JobManager::new(|| {});
    m.start(
        JobKind::Copy,
        vec![a.join("old.txt")],
        Some(b.clone()),
        Conflict::Rename,
    );
    wait(&m);
    assert_eq!(fs::metadata(b.join("old.txt")).unwrap().modified().unwrap(), stamp);
}

#[test]
fn missing_source_is_reported_but_others_are_copied() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("ok.txt"), b"ok").unwrap();
    let mut m = JobManager::new(|| {});
    m.start(
        JobKind::Copy,
        vec![a.join("gone.txt"), a.join("ok.txt")],
        Some(b.clone()),
        Conflict::Rename,
    );
    wait(&m);
    let p = m.jobs()[0].progress();
    assert_eq!(p.state, JobState::Done);
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
    assert_eq!(fs::read(b.join("ok.txt")).unwrap(), b"ok");
}

#[test]
fn cancelled_copy_leaves_no_partial_file() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("s.bin");
    let dst = t.path().join("d.bin");
    fs::write(&src, vec![1u8; 100_000]).unwrap();
    let ctx = Ctx::for_test(true);
    let err = copy_file(&ctx, &src, &dst, 100_000, false).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(!dst.exists());
}
#[test]
fn two_sources_never_share_one_destination_name() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(b.join("a.txt"), b"old").unwrap();
    fs::write(a.join("a.txt"), b"AAA").unwrap();
    fs::write(a.join("a (2).txt"), b"BBB").unwrap();
    let mut m = JobManager::new(|| {});
    let sources = vec![a.join("a.txt"), a.join("a (2).txt")];
    m.start(JobKind::Copy, sources, Some(b.clone()), Conflict::Rename);
    wait(&m);
    let mut bodies: Vec<Vec<u8>> = fs::read_dir(&b)
        .unwrap()
        .map(|e| fs::read(e.unwrap().path()).unwrap())
        .collect();
    bodies.sort();
    assert_eq!(bodies, [b"AAA".to_vec(), b"BBB".to_vec(), b"old".to_vec()]);
}

#[test]
fn cancelled_overwrite_keeps_the_old_file() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("s.bin");
    let dst = t.path().join("d.bin");
    fs::write(&src, vec![1u8; 12_000_000]).unwrap();
    fs::write(&dst, b"precious").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let mut ctx = Ctx::for_test(false);
    ctx.cancel = cancel;
    // Первое же сообщение о прогрессе отменяет задачу — посреди файла.
    ctx.notify = Arc::new(move || flag.store(true, Ordering::Relaxed));
    ctx.last_notify = Mutex::new(Instant::now() - Duration::from_secs(1));
    let err = copy_file(&ctx, &src, &dst, 12_000_000, true).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(&dst).unwrap(), b"precious");
    assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2, "временный файл убран");
}

fn opts(conflict: Conflict) -> CopyOptions {
    CopyOptions {
        conflict,
        ..Default::default()
    }
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn verify_counts_both_reads_and_keeps_data() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let body: Vec<u8> = (0..5_000_000u32).map(|k| (k * 7) as u8).collect();
    fs::write(a.join("f.bin"), &body).unwrap();
    let mut m = JobManager::new(|| {});
    let mut o = opts(Conflict::Rename);
    o.verify = true;
    m.start_spec(JobSpec::new(JobKind::Copy, vec![a.join("f.bin")], Some(b.clone()), o));
    wait(&m);
    let p = m.jobs()[0].progress();
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!((p.done_bytes, p.total_bytes), (10_000_000, 10_000_000));
    assert!(fs::read(b.join("f.bin")).unwrap() == body);
    assert_eq!(files_in(&b), ["f.bin"], "временных файлов не осталось");
}

#[test]
fn overwrite_older_keeps_newer_files() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let new = old + Duration::from_secs(86_400);
    let put = |p: PathBuf, body: &[u8], t| {
        fs::write(&p, body).unwrap();
        File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
    };
    put(a.join("x.txt"), b"src-new", new);
    put(b.join("x.txt"), b"dst-old", old);
    put(a.join("y.txt"), b"src-old", old);
    put(b.join("y.txt"), b"dst-new", new);
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.join("x.txt"), a.join("y.txt")],
        Some(b.clone()),
        opts(Conflict::OverwriteOlder),
    ));
    wait(&m);
    assert_eq!(fs::read(b.join("x.txt")).unwrap(), b"src-new");
    assert_eq!(fs::read(b.join("y.txt")).unwrap(), b"dst-new");
    assert_eq!(m.jobs()[0].progress().skipped, 1);
}

#[test]
fn ask_conflict_for_all() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    for n in ["1.txt", "2.txt", "3.txt"] {
        fs::write(a.join(n), b"new").unwrap();
        fs::write(b.join(n), b"old").unwrap();
    }
    let mut m = JobManager::new(|| {});
    let sources = ["1.txt", "2.txt", "3.txt"].map(|n| a.join(n)).to_vec();
    m.start_spec(JobSpec::new(
        JobKind::Copy,
        sources,
        Some(b.clone()),
        opts(Conflict::Ask),
    ));
    let mut asked = 0;
    for _ in 0..500 {
        if let Some((id, q)) = m.pending_question() {
            asked += 1;
            assert!(q.dst.starts_with(&b));
            // Первый — заменить, дальше — пропускать всё.
            let a = if asked == 1 {
                Answer {
                    question: q.id,
                    action: Conflict::Overwrite,
                    all: false,
                }
            } else {
                Answer {
                    question: q.id,
                    action: Conflict::Skip,
                    all: true,
                }
            };
            m.job(id).unwrap().answer(a);
        }
        if !m.has_active() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait(&m);
    assert_eq!(asked, 2);
    assert_eq!(fs::read(b.join("1.txt")).unwrap(), b"new");
    assert_eq!(fs::read(b.join("2.txt")).unwrap(), b"old");
    assert_eq!(fs::read(b.join("3.txt")).unwrap(), b"old");
}

#[test]
fn cancel_while_asking_changes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("f"), b"new").unwrap();
    fs::write(b.join("f"), b"old").unwrap();
    let mut m = JobManager::new(|| {});
    let id = m.start_spec(JobSpec::new(
        JobKind::Move,
        vec![a.join("f")],
        Some(b.clone()),
        opts(Conflict::Ask),
    ));
    for _ in 0..500 {
        if m.pending_question().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    m.cancel(id);
    wait(&m);
    assert_eq!(fs::read(a.join("f")).unwrap(), b"new");
    assert_eq!(fs::read(b.join("f")).unwrap(), b"old");
}

#[test]
fn speed_limit_pause_and_queue() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("big.bin"), vec![3u8; 4_000_000]).unwrap();
    fs::write(a.join("small.txt"), b"s").unwrap();
    let mut m = JobManager::new(|| {});
    let mut o = opts(Conflict::Rename);
    o.speed_limit = 4_000_000; // 4 МБ/с → около секунды
    let start = Instant::now();
    let first = m.start_spec(JobSpec::new(JobKind::Copy, vec![a.join("big.bin")], Some(b.clone()), o));
    let second = m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.join("small.txt")],
        Some(b.clone()),
        opts(Conflict::Rename),
    ));
    thread::sleep(Duration::from_millis(150));
    // Второе ждёт в очереди, пока идёт первое.
    assert_eq!(m.job(second).unwrap().progress().state, JobState::Queued);
    assert_eq!(m.job(second).unwrap().queue_position(), Some(1));
    // Пауза: байты не растут.
    m.set_paused(first, true);
    thread::sleep(Duration::from_millis(200));
    let x = m.job(first).unwrap().progress().done_bytes;
    thread::sleep(Duration::from_millis(400));
    assert_eq!(m.job(first).unwrap().progress().done_bytes, x);
    assert!(m.job(first).unwrap().progress().paused);
    m.set_paused(first, false);
    wait(&m);
    assert!(start.elapsed() >= Duration::from_millis(900), "{:?}", start.elapsed());
    assert_eq!(fs::read(b.join("big.bin")).unwrap().len(), 4_000_000);
    assert!(b.join("small.txt").exists());
}

#[test]
fn immediate_job_skips_the_queue() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("big.bin"), vec![3u8; 2_000_000]).unwrap();
    fs::write(a.join("now.txt"), b"s").unwrap();
    let mut m = JobManager::new(|| {});
    let mut slow = opts(Conflict::Rename);
    slow.speed_limit = 1_000_000;
    let first = m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.join("big.bin")],
        Some(b.clone()),
        slow,
    ));
    let mut now = opts(Conflict::Rename);
    now.immediate = true;
    let second = m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.join("now.txt")],
        Some(b.clone()),
        now,
    ));
    for _ in 0..200 {
        if m.job(second).unwrap().is_finished() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(m.job(second).unwrap().is_finished());
    assert!(!m.job(first).unwrap().is_finished());
    m.cancel(first);
    wait(&m);
    assert!(!b.join("big.bin").exists(), "отменённая копия не оставляет файла");
    assert_eq!(files_in(&b), ["now.txt"]);
}

#[test]
fn move_merges_into_existing_folder_and_undo_returns_it() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(a.join("docs/new")).unwrap();
    fs::create_dir_all(b.join("docs")).unwrap();
    fs::write(a.join("docs/new/1.txt"), b"1").unwrap();
    fs::write(a.join("docs/same.txt"), b"src").unwrap();
    fs::write(b.join("docs/same.txt"), b"dst").unwrap();
    fs::write(b.join("docs/other.txt"), b"other").unwrap();
    fs::write(a.join("solo.txt"), b"solo").unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Move,
        vec![a.join("docs"), a.join("solo.txt")],
        Some(b.clone()),
        opts(Conflict::Overwrite),
    ));
    wait(&m);
    let p = m.jobs()[0].progress();
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(fs::read(b.join("docs/same.txt")).unwrap(), b"src");
    assert_eq!(fs::read(b.join("docs/other.txt")).unwrap(), b"other");
    assert_eq!(fs::read(b.join("docs/new/1.txt")).unwrap(), b"1");
    assert!(!a.join("docs").exists() && !a.join("solo.txt").exists());
    let undo = m.take_undo();
    assert_eq!(undo.len(), 1);
    let UndoOp::Move(pairs) = &undo[0].1 else { panic!() };
    // Папка объединена с существующей — целиком её не вернуть; файл — да.
    assert!(pairs.contains(&(b.join("solo.txt"), a.join("solo.txt"))));
    // Отмена не уносит то, что лежало в папке назначения до перемещения.
    assert!(
        !pairs
            .iter()
            .any(|(d, _)| d == &b.join("docs") || d == &b.join("docs/same.txt") || d == &b.join("docs/other.txt")),
        "{pairs:?}"
    );
    let mut back = JobSpec::new(JobKind::Move, vec![], Some(a.clone()), opts(Conflict::Rename));
    back.pairs = Some(pairs.clone());
    m.start_spec(back);
    wait(&m);
    assert_eq!(fs::read(a.join("solo.txt")).unwrap(), b"solo");
}

#[test]
fn copy_undo_lists_only_new_items() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("x"), b"1").unwrap();
    fs::write(a.join("y"), b"2").unwrap();
    fs::write(b.join("y"), b"old").unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.join("x"), a.join("y")],
        Some(b.clone()),
        opts(Conflict::Overwrite),
    ));
    wait(&m);
    let undo = m.take_undo();
    assert_eq!(undo[0].1, UndoOp::Copy(vec![b.join("x")]));
    assert!(m.take_undo().is_empty(), "отдаётся один раз");
}

#[test]
fn resume_after_crash_finishes_without_duplicates() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(a.join("set")).unwrap();
    fs::create_dir_all(b.join("set (2)")).unwrap();
    for i in 0..10 {
        fs::write(a.join(format!("set/{i}.bin")), vec![i as u8; 10_000 + i]).unwrap();
    }
    // До «сбоя» успели 0…4, и остался временный файл недокопированного 5-го.
    for i in 0..5 {
        let src = a.join(format!("set/{i}.bin"));
        let dst = b.join(format!("set (2)/{i}.bin"));
        fs::copy(&src, &dst).unwrap();
        let mt = fs::metadata(&src).unwrap().modified().unwrap();
        File::options()
            .write(true)
            .open(&dst)
            .unwrap()
            .set_modified(mt)
            .unwrap();
    }
    fs::write(b.join("set (2)/.strela-1-1.tmp"), b"partial").unwrap();
    let store = Store::new(t.path().join("data"));
    let mut spec = JobSpec::new(
        JobKind::Move,
        vec![a.join("set")],
        Some(b.clone()),
        opts(Conflict::Rename),
    );
    spec.pairs = Some(vec![(a.join("set"), b.join("set (2)"))]);
    store.save(Pending {
        key: 7,
        title: "x".into(),
        spec,
    });
    drop(store); // окно «упало»: слот свободен
    let mut m = JobManager::new(|| {}).with_store(Store::new(t.path().join("data")));
    let pending = m.pending();
    assert_eq!(pending.len(), 1);
    m.resume_pending(pending);
    wait(&m);
    let p = m.jobs()[0].progress();
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    for i in 0..10 {
        assert_eq!(
            fs::read(b.join(format!("set (2)/{i}.bin"))).unwrap(),
            vec![i as u8; 10_000 + i]
        );
    }
    assert!(!b.join("set (3)").exists() && !b.join("set").exists(), "без дублей");
    assert!(!a.join("set").exists(), "источник перенесён");
    assert!(m.pending().is_empty());
    let log = m.store().unwrap().log_tail(5).join("\n");
    assert!(log.contains("Перемещение"), "{log}");
}

#[test]
fn move_keeps_source_when_destination_appears() {
    // Цель занята чужим файлом при «сохранить оба» не затирается, а источник не удаляется.
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("s.bin");
    let dst = t.path().join("d.bin");
    fs::write(&src, b"mine").unwrap();
    fs::write(&dst, b"theirs").unwrap();
    let ctx = Ctx::for_test(false);
    let e = copy_file(&ctx, &src, &dst, 4, false).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&dst).unwrap(), b"theirs");
    assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2, "временный файл убран");
}

#[test]
fn copy_into_hdd_mode_uses_one_worker_and_matches() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    for i in 0..50 {
        fs::write(a.join(format!("{i}")), vec![i as u8; 1000]).unwrap();
    }
    let mut o = opts(Conflict::Rename);
    o.disk = Some(DiskKind::Hdd);
    assert_eq!(workers_for(&o, None, &b), 1);
    o.disk = Some(DiskKind::Nvme);
    assert_eq!(workers_for(&o, None, &b), 8);
    o.threads = 3;
    assert_eq!(workers_for(&o, None, &b), 3);
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(JobKind::Copy, vec![a.clone()], Some(b.clone()), o));
    wait(&m);
    assert_eq!(files_in(&b.join("a")).len(), 50);
}

#[cfg(unix)]
#[test]
fn move_onto_itself_through_a_link_keeps_the_file() {
    // Ревью: «Заменить» при перемещении в ту же папку по другому пути удаляло файл.
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a");
    fs::create_dir_all(&a).unwrap();
    fs::write(a.join("f.txt"), b"precious").unwrap();
    let link = t.path().join("link");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    for kind in [JobKind::Move, JobKind::Copy] {
        let mut m = JobManager::new(|| {});
        m.start_spec(JobSpec::new(
            kind,
            vec![a.join("f.txt")],
            Some(link.clone()),
            opts(Conflict::Overwrite),
        ));
        wait(&m);
        assert_eq!(fs::read(a.join("f.txt")).unwrap(), b"precious", "{kind:?}");
    }
    // И папка — в саму себя через ссылку.
    fs::create_dir_all(a.join("sub")).unwrap();
    fs::write(a.join("sub/g.txt"), b"g").unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Move,
        vec![a.join("sub")],
        Some(link.clone()),
        opts(Conflict::Overwrite),
    ));
    wait(&m);
    assert_eq!(fs::read(a.join("sub/g.txt")).unwrap(), b"g");
}

#[test]
fn resume_move_does_not_trust_size_and_date_alone() {
    // Ревью: при продолжении файл с тем же размером и датой считался готовым, и источник удалялся.
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(a.join("set")).unwrap();
    fs::create_dir_all(b.join("set")).unwrap();
    let src = a.join("set/f.bin");
    let dst = b.join("set/f.bin");
    fs::write(&src, b"AAAA-real").unwrap();
    fs::write(&dst, b"BBBB-fake").unwrap();
    let mt = fs::metadata(&src).unwrap().modified().unwrap();
    File::options()
        .write(true)
        .open(&dst)
        .unwrap()
        .set_modified(mt)
        .unwrap();
    let mut spec = JobSpec::new(
        JobKind::Move,
        vec![a.join("set")],
        Some(b.clone()),
        opts(Conflict::Rename),
    );
    spec.pairs = Some(vec![(a.join("set"), b.join("set"))]);
    spec.resume = true;
    let mut m = JobManager::new(|| {});
    m.start_spec(spec);
    wait(&m);
    // Содержимое разное: настоящий файл не потерян — либо перенесён, либо остался в источнике.
    let mut paths = vec![src.clone()];
    paths.extend(fs::read_dir(b.join("set")).unwrap().flatten().map(|e| e.path()));
    let found: Vec<Vec<u8>> = paths.iter().filter_map(|p| fs::read(p).ok()).collect();
    assert!(found.iter().any(|d| d == b"AAAA-real"), "настоящий файл потерян");
}
