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
    assert_eq!(p.state, JobState::Done, "{:?}", p.errors);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.done_items, p.total_items);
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
fn retry_failed_copy_retries_only_failed_source_target_pairs_once() {
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(src.join("ok.txt"), b"already copied").unwrap();
    let missing = src.join("late.txt");

    let mut m = JobManager::new(|| {});
    let spec = JobSpec::new(
        JobKind::Copy,
        vec![missing.clone(), src.join("ok.txt")],
        Some(dst.clone()),
        CopyOptions {
            conflict: Conflict::Rename,
            ..Default::default()
        },
    );
    let first = m.start_spec(spec);
    wait(&m);
    assert_eq!(m.job(first).unwrap().progress().errors.len(), 1);
    assert_eq!(m.job(first).unwrap().failed_copy_count(), 1);
    assert_eq!(fs::read(dst.join("ok.txt")).unwrap(), b"already copied");

    // A conflict at the retained intended target still follows the configured rename policy.
    fs::write(&missing, b"arrived later").unwrap();
    fs::write(dst.join("late.txt"), b"keep this existing file").unwrap();
    let retry = m.retry_failed_copy(first).expect("failed copy should be retryable");
    assert_eq!(m.job(first).unwrap().failed_copy_count(), 0);
    assert!(m.retry_failed_copy(first).is_none(), "one job must not enqueue twice");
    wait(&m);

    assert_eq!(m.job(retry).unwrap().progress().state, JobState::Done);
    assert_eq!(fs::read(dst.join("late.txt")).unwrap(), b"keep this existing file");
    assert_eq!(fs::read(dst.join("late (2).txt")).unwrap(), b"arrived later");
    assert!(!dst.join("ok (2).txt").exists(), "successful files are not retried");
    let undo = m.take_undo();
    assert!(undo
        .iter()
        .any(|(_, op)| matches!(op, UndoOp::Copy(paths) if paths.contains(&dst.join("late (2).txt")))));
}

#[test]
fn retry_excludes_missing_source_when_success_already_used_its_target() {
    let t = tempfile::tempdir().unwrap();
    let (a, b, dst) = (t.path().join("a"), t.path().join("b"), t.path().join("dst"));
    for dir in [&a, &b, &dst] {
        fs::create_dir_all(dir).unwrap();
    }
    let missing = a.join("same.txt");
    fs::write(b.join("same.txt"), b"successful").unwrap();
    let mut m = JobManager::new(|| {});
    let first = m.start(
        JobKind::Copy,
        vec![missing.clone(), b.join("same.txt")],
        Some(dst.clone()),
        Conflict::Overwrite,
    );
    wait(&m);
    assert_eq!(fs::read(dst.join("same.txt")).unwrap(), b"successful");
    assert_eq!(m.job(first).unwrap().failed_copy_count(), 0);
    fs::write(&missing, b"late source").unwrap();
    assert!(m.retry_failed_copy(first).is_none());
    assert_eq!(fs::read(dst.join("same.txt")).unwrap(), b"successful");
}

#[test]
fn nested_failed_file_retry_recreates_parent_without_repeating_successes() {
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir_all(src.join("tree/sub")).unwrap();
    fs::create_dir_all(dst.join("tree")).unwrap();
    fs::write(src.join("tree/ok.txt"), b"already copied").unwrap();
    let missing = src.join("tree/sub/late.txt");
    let intended = dst.join("tree/sub/late.txt");
    let mut spec = JobSpec::new(
        JobKind::Copy,
        vec![missing.clone(), src.join("tree/ok.txt")],
        Some(dst.clone()),
        opts(Conflict::Rename),
    );
    spec.pairs = Some(vec![
        (missing.clone(), intended.clone()),
        (src.join("tree/ok.txt"), dst.join("tree/ok.txt")),
    ]);
    let mut m = JobManager::new(|| {});
    let first = m.start_spec(spec);
    wait(&m);
    assert_eq!(m.job(first).unwrap().failed_copy_count(), 1);
    assert_eq!(fs::read(dst.join("tree/ok.txt")).unwrap(), b"already copied");
    assert!(!intended.parent().unwrap().exists());

    fs::write(&missing, b"late nested file").unwrap();
    let retry = m.retry_failed_copy(first).unwrap();
    wait(&m);
    assert_eq!(m.job(retry).unwrap().progress().state, JobState::Done);
    assert_eq!(fs::read(&intended).unwrap(), b"late nested file");
    assert!(!dst.join("tree/ok (2).txt").exists());
}

#[test]
fn retry_does_not_traverse_a_failed_file_that_became_a_directory() {
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    let changed = src.join("changed");
    let mut m = JobManager::new(|| {});
    let first = m.start(
        JobKind::Copy,
        vec![changed.clone()],
        Some(dst.clone()),
        Conflict::Rename,
    );
    wait(&m);
    assert_eq!(m.job(first).unwrap().failed_copy_count(), 1);
    fs::create_dir_all(changed.join("nested")).unwrap();
    fs::write(changed.join("nested/file.txt"), b"do not recurse").unwrap();
    let retry = m.retry_failed_copy(first).unwrap();
    wait(&m);
    assert_eq!(m.job(retry).unwrap().progress().errors.len(), 1);
    assert!(!dst.join("changed").exists());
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
    store
        .save(Pending {
            key: 7,
            title: "x".into(),
            spec,
        })
        .unwrap();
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

// ---------- «злые» сценарии ----------

/// Права доступа не действуют на root (так бывает в контейнерах): такие проверки пропускаем.
#[cfg(unix)]
fn permissions_enforced(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let probe = dir.join("probe-dir");
    fs::create_dir_all(&probe).unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o555)).unwrap();
    let denied = fs::write(probe.join("x"), b"x").is_err();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
    denied
}

#[test]
fn very_long_paths_copy_move_and_delete() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a");
    let mut deep = a.clone();
    for i in 0..12 {
        deep = deep.join(format!("папка-с-длинным-именем-{i:02}-{}", "я".repeat(20)));
    }
    assert!(deep.to_string_lossy().chars().count() > 300);
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("файл.txt"), b"deep").unwrap();
    let b = t.path().join("b");
    fs::create_dir_all(&b).unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.clone()],
        Some(b.clone()),
        opts(Conflict::Rename),
    ));
    wait(&m);
    assert!(
        m.jobs()[0].progress().errors.is_empty(),
        "{:?}",
        m.jobs()[0].progress().errors
    );
    let copied = b.join(deep.strip_prefix(t.path()).unwrap());
    assert_eq!(fs::read(copied.join("файл.txt")).unwrap(), b"deep");
    // Перемещение и удаление длинного дерева.
    let c = t.path().join("c");
    fs::create_dir_all(&c).unwrap();
    m.start_spec(JobSpec::new(
        JobKind::Move,
        vec![b.join("a")],
        Some(c.clone()),
        opts(Conflict::Rename),
    ));
    wait(&m);
    assert!(!b.join("a").exists());
    m.start_spec(JobSpec::new(
        JobKind::Delete,
        vec![c.join("a")],
        None,
        opts(Conflict::Rename),
    ));
    wait(&m);
    assert!(!c.join("a").exists());
    assert!(a.exists(), "исходное дерево цело");
}

#[test]
fn odd_file_names_survive_a_copy() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let names = [
        "пробелы   и точки.",
        "100% [готово] {x} #1 & 2.txt",
        "日本語のファイル.txt",
        "emoji 😀.bin",
        "  лидирующий пробел",
    ];
    for (i, n) in names.iter().enumerate() {
        if fs::write(a.join(n), vec![i as u8; 100 + i]).is_err() {
            return; // файловая система не умеет такие имена
        }
    }
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Copy,
        names.iter().map(|n| a.join(n)).collect(),
        Some(b.clone()),
        opts(Conflict::Rename),
    ));
    wait(&m);
    assert!(
        m.jobs()[0].progress().errors.is_empty(),
        "{:?}",
        m.jobs()[0].progress().errors
    );
    for (i, n) in names.iter().enumerate() {
        assert_eq!(fs::read(b.join(n)).unwrap(), vec![i as u8; 100 + i], "{n}");
    }
}

#[test]
fn destination_that_is_a_file_is_an_error_and_nothing_is_lost() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a");
    fs::create_dir_all(&a).unwrap();
    fs::write(a.join("f.txt"), b"data").unwrap();
    let not_dir = t.path().join("файл-вместо-папки");
    fs::write(&not_dir, b"keep").unwrap();
    for kind in [JobKind::Copy, JobKind::Move] {
        let mut m = JobManager::new(|| {});
        m.start_spec(JobSpec::new(
            kind,
            vec![a.join("f.txt")],
            Some(not_dir.clone()),
            opts(Conflict::Overwrite),
        ));
        wait(&m);
        assert_eq!(fs::read(a.join("f.txt")).unwrap(), b"data", "{kind:?}: источник цел");
        assert_eq!(fs::read(&not_dir).unwrap(), b"keep", "{kind:?}: чужой файл цел");
    }
}

#[cfg(unix)]
#[test]
fn same_volume_move_renames_unreadable_file_without_reading_its_contents() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    if !permissions_enforced(t.path()) {
        return;
    }
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    for d in [&a, &b] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(a.join("secret.txt"), b"secret").unwrap();
    fs::set_permissions(a.join("secret.txt"), fs::Permissions::from_mode(0o000)).unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Move,
        vec![a.join("secret.txt")],
        Some(b.clone()),
        opts(Conflict::Rename),
    ));
    wait(&m);
    // В пределах одного тома перенос — rename: права на чтение содержимого не нужны.
    assert!(!a.join("secret.txt").exists());
    assert!(
        m.jobs()[0].progress().errors.is_empty(),
        "{:?}",
        m.jobs()[0].progress().errors
    );
    assert_eq!(
        fs::metadata(b.join("secret.txt")).unwrap().permissions().mode() & 0o777,
        0
    );
    fs::set_permissions(b.join("secret.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(fs::read(b.join("secret.txt")).unwrap(), b"secret");
}

#[cfg(unix)]
#[test]
fn copying_unreadable_file_reports_error_and_keeps_everything() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    if !permissions_enforced(t.path()) {
        return;
    }
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    for d in [&a, &b] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(a.join("secret.txt"), b"secret").unwrap();
    fs::set_permissions(a.join("secret.txt"), fs::Permissions::from_mode(0o000)).unwrap();
    fs::write(a.join("good.txt"), b"good").unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Copy,
        vec![a.join("secret.txt"), a.join("good.txt")],
        Some(b.clone()),
        opts(Conflict::Rename),
    ));
    wait(&m);
    assert_eq!(fs::read(b.join("good.txt")).unwrap(), b"good");
    assert!(a.join("secret.txt").exists());
    assert!(!b.join("secret.txt").exists());
    assert!(!m.jobs()[0].progress().errors.is_empty());
    fs::set_permissions(a.join("secret.txt"), fs::Permissions::from_mode(0o644)).unwrap();
}

#[cfg(unix)]
#[test]
fn moving_to_read_only_destination_reports_error_and_keeps_source() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    if !permissions_enforced(t.path()) {
        return;
    }
    let a = t.path().join("a");
    let ro = t.path().join("ro");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    fs::write(a.join("more.txt"), b"more").unwrap();
    let mut m = JobManager::new(|| {});
    m.start_spec(JobSpec::new(
        JobKind::Move,
        vec![a.join("more.txt")],
        Some(ro.clone()),
        opts(Conflict::Rename),
    ));
    wait(&m);
    assert_eq!(fs::read(a.join("more.txt")).unwrap(), b"more");
    assert!(!m.jobs().last().unwrap().progress().errors.is_empty());
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn source_vanishing_during_a_big_job_does_not_stop_the_rest() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    fs::create_dir_all(a.join("d")).unwrap();
    fs::create_dir_all(&b).unwrap();
    for i in 0..30 {
        fs::write(a.join(format!("d/{i}.bin")), vec![i as u8; 50_000]).unwrap();
    }
    let mut m = JobManager::new(|| {});
    let mut o = opts(Conflict::Rename);
    o.speed_limit = 2_000_000; // чтобы успеть вмешаться
    m.start_spec(JobSpec::new(JobKind::Copy, vec![a.join("d")], Some(b.clone()), o));
    std::thread::sleep(Duration::from_millis(150));
    for i in (0..30).step_by(3) {
        let _ = fs::remove_file(a.join(format!("d/{i}.bin")));
    }
    wait(&m);
    let p = m.jobs()[0].progress();
    assert_eq!(p.state, JobState::Done, "{:?}", p.errors);
    let copied = fs::read_dir(b.join("d")).unwrap().count();
    assert!(copied >= 20, "скопировано {copied}");
}

#[test]
fn random_bytes_never_break_the_robocopy_decoder() {
    use crate::robocopy::Decoder;
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..300 {
        let len = (next() % 600) as usize;
        let bytes: Vec<u8> = (0..len).map(|_| (next() >> 24) as u8).collect();
        let mut d = Decoder::new();
        let mut ev = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let n = 1 + (next() % 9) as usize;
            let end = (i + n).min(bytes.len());
            d.feed(&bytes[i..end], &mut ev);
            i = end;
        }
        d.finish(&mut ev);
    }
}

#[test]
fn random_rename_rules_never_panic() {
    use crate::rename::{plan, Case, Item, RenameRule};
    let t = tempfile::tempdir().unwrap();
    for n in ["a.txt", "Фото 1.JPG", "x", ".hidden", "a.b.c"] {
        fs::write(t.path().join(n), b"1").unwrap();
    }
    let items: Vec<Item> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| Item::new(e.unwrap().path()))
        .collect();
    let alphabet: Vec<char> = "[]NCEDdnTt{}()\\$^.*+?|/:0123456789 абв-_#".chars().collect();
    let mut x = 0x1234_5678_9ABC_DEF1u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let s = |len: u64, next: &mut dyn FnMut() -> u64| -> String {
        (0..next() % len)
            .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
            .collect()
    };
    for _ in 0..400 {
        let rule = RenameRule {
            mask: s(12, &mut next),
            find: s(6, &mut next),
            replace: s(6, &mut next),
            regex: next() % 2 == 0,
            ignore_case: next() % 2 == 0,
            case: [Case::Keep, Case::Lower, Case::Upper][(next() % 3) as usize],
            start: (next() % 2000) as i64 - 1000,
            step: (next() % 20) as i64 - 10,
            width: (next() % 8) as usize,
        };
        // Допустим любой исход, кроме паники.
        let _ = plan(&items, &rule);
    }
}

#[test]
fn resume_copy_requires_content_and_reports_lost_source() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("source");
    let dst = t.path().join("destination");
    fs::write(&src, b"real").unwrap();
    fs::write(&dst, b"fake").unwrap();
    let mt = src.metadata().unwrap().modified().unwrap();
    File::options()
        .write(true)
        .open(&dst)
        .unwrap()
        .set_modified(mt)
        .unwrap();
    let mut spec = JobSpec::new(
        JobKind::Copy,
        vec![src.clone()],
        Some(t.path().into()),
        opts(Conflict::Overwrite),
    );
    spec.opts.verify = true;
    spec.pairs = Some(vec![
        (src, dst.clone()),
        (t.path().join("lost"), t.path().join("never-created")),
    ]);
    spec.resume = true;
    let mut m = JobManager::new(|| {});
    m.start_spec(spec);
    wait(&m);
    assert_eq!(fs::read(dst).unwrap(), b"real");
    assert_eq!(m.jobs()[0].progress().errors.len(), 1);
}

#[test]
fn move_verification_preserves_edited_or_replaced_files_and_honors_cancel() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dst = t.path().join("dst");
    for which in 0..5 {
        fs::write(&src, b"good").unwrap();
        fs::write(&dst, b"good").unwrap();
        let proof = Receipt {
            source: Some(FileVersion::read(&src).unwrap()),
            destination: Some(FileVersion::read(&dst).unwrap()),
        };
        match which {
            0 => fs::write(&src, b"edit").unwrap(),
            1 => fs::write(&dst, b"oops").unwrap(),
            2 => {
                fs::rename(&src, t.path().join("old")).unwrap();
                fs::write(&src, b"good").unwrap();
            }
            3 => {
                fs::rename(&dst, t.path().join("prior")).unwrap();
                fs::write(&dst, b"good").unwrap();
            }
            _ => {}
        }
        assert!(remove_verified(&Ctx::for_test(which == 4), &src, &dst, proof).is_err());
        assert!(src.exists());
    }
}

#[test]
fn undo_copy_checks_versions_in_worker_and_preserves_new_siblings() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(src.join("file"), b"data").unwrap();
    let mut m = JobManager::new(|| {});
    m.start(JobKind::Copy, vec![src], Some(dest.clone()), Conflict::Rename);
    wait(&m);
    let mut stack = UndoStack::default();
    m.drain_undo_into(&mut stack);
    let op = stack.pop().unwrap();
    let folder = dest.join("src");
    fs::write(folder.join("other"), b"keep").unwrap();
    fs::write(folder.join("file"), b"new version").unwrap();
    let id = m.undo_transfer(op, opts(Conflict::Rename)).unwrap();
    wait(&m);
    assert!(matches!(m.job(id).unwrap().progress().state, JobState::Failed(_)));
    assert_eq!(fs::read(folder.join("file")).unwrap(), b"new version");
    assert_eq!(fs::read(folder.join("other")).unwrap(), b"keep");
}

#[test]
fn undo_recreates_removed_parents_and_keeps_foreign_children() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let file = dest.join("moved");
    fs::write(&file, b"data").unwrap();
    let mut stack = UndoStack::default();
    stack.push_checked(
        "move".into(),
        UndoOp::Move(vec![(file.clone(), src.join("file"))]),
        Guards {
            files: vec![FileVersion::read(&file).unwrap()],
            removed_dirs: vec![src.join("empty"), src.clone()],
            created_dirs: vec![(dest.clone(), sys::file_id(&dest).unwrap().0)],
        },
    );
    fs::write(dest.join("other"), b"foreign").unwrap();
    let mut m = JobManager::new(|| {});
    m.undo_transfer(stack.pop().unwrap(), opts(Conflict::Rename)).unwrap();
    wait(&m);
    assert_eq!(fs::read(src.join("file")).unwrap(), b"data");
    assert!(src.join("empty").is_dir());
    assert_eq!(fs::read(dest.join("other")).unwrap(), b"foreign");
}

#[test]
fn legacy_permanent_delete_and_wipe_cannot_replay_paths() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("new");
    fs::write(&src, b"keep").unwrap();
    let mut m = JobManager::new(|| {});
    for kind in [JobKind::Delete, JobKind::Wipe] {
        let spec = JobSpec::new(kind, vec![src.clone()], None, CopyOptions::default());
        m.resume_pending(vec![Pending {
            key: 11,
            title: "old".into(),
            spec,
        }]);
        wait(&m);
        assert_eq!(fs::read(&src).unwrap(), b"keep");
        assert!(matches!(m.jobs().last().unwrap().progress().state, JobState::Failed(_)));
    }
}

#[cfg(windows)]
#[test]
fn move_refuses_to_discard_an_unmatched_ntfs_stream() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("source");
    let b = t.path().join("copy");
    fs::write(&a, b"same").unwrap();
    fs::write(&b, b"same").unwrap();
    fs::write(t.path().join("source:extra"), b"important").unwrap();
    assert!(!same_content(&Ctx::for_test(false), &a, &b).unwrap());
    assert!(sys::ensure_single_stream(&a).is_err());
    fs::write(t.path().join("copy:extra"), b"important").unwrap();
    assert!(same_content(&Ctx::for_test(false), &a, &b).unwrap());
}
