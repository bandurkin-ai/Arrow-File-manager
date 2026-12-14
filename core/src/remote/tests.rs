//! Проверки FTP, FTPS и SFTP на настоящих серверах в процессе теста.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use super::session::{Pool, Session};
use super::testserver::*;
use super::transfer::*;
use super::{join, Profile};
use crate::jobs::{Conflict, JobManager, JobState, Progress};
use crate::CopyOptions;

fn data(len: usize, seed: u8) -> Vec<u8> {
    let mut x = seed as u32 + 12345;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x >> 24) as u8
        })
        .collect()
}

fn wait(m: &JobManager) {
    for _ in 0..6000 {
        if !m.has_active() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("задание не закончилось");
}

fn last(m: &JobManager) -> Progress {
    m.jobs().last().unwrap().progress()
}

fn opts(c: Conflict) -> CopyOptions {
    CopyOptions {
        conflict: c,
        ..CopyOptions::default()
    }
}

fn pool(srv: &TestServer) -> Pool {
    Pool::new(srv.profile(), PASS.into())
}

fn local_tree(root: &Path) {
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::create_dir_all(root.join("a/empty")).unwrap();
    fs::write(root.join("a/x.txt"), b"hello").unwrap();
    fs::write(root.join("a/b/y.bin"), data(3_000_000, 1)).unwrap();
    fs::write(root.join("a/Имя файла.txt"), "привет").unwrap();
}

fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn walk(p: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(p).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.contains(".strela-") {
                out.push(e.path());
            }
            if e.path().is_dir() {
                walk(&e.path(), out);
            }
        }
    }
    walk(dir, &mut out);
    out
}

fn item(sess: &mut Session, path: &str) -> RemoteItem {
    let parent = super::parent(path);
    let name = super::file_name(path).to_string();
    let e = sess
        .list(&parent)
        .unwrap()
        .into_iter()
        .find(|e| e.name == name)
        .expect("нет на сервере");
    RemoteItem {
        path: path.into(),
        is_dir: e.is_dir,
        size: e.size,
        modified: e.modified,
    }
}

/// Основной сценарий: загрузка дерева, список, скачивание, конфликты, удаление.
fn scenario(srv: &TestServer) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    local_tree(&src);
    let served = srv.served();
    let mut m = JobManager::new(|| {});
    let p = pool(srv);

    // Подключение и домашняя папка.
    let mut s = Session::new(srv.profile(), PASS.into());
    let home = s.open().unwrap();
    assert!(home.starts_with('/'), "{home}");

    // Загрузка дерева.
    start_upload(
        &mut m,
        p.clone(),
        vec![src.join("a")],
        "/".into(),
        opts(Conflict::Rename),
        false,
    );
    wait(&m);
    let pr = last(&m);
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert!(pr.errors.is_empty(), "{:?}", pr.errors);
    assert_eq!(fs::read(served.join("a/b/y.bin")).unwrap(), data(3_000_000, 1));
    assert_eq!(fs::read_to_string(served.join("a/Имя файла.txt")).unwrap(), "привет");
    assert!(served.join("a/empty").is_dir());
    assert!(leftovers(&served).is_empty(), "{:?}", leftovers(&served));

    // Список папки.
    let list = s.list("/a").unwrap();
    let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
    assert!(
        names.contains(&"x.txt") && names.contains(&"b") && names.contains(&"Имя файла.txt"),
        "{names:?}"
    );
    assert!(list.iter().find(|e| e.name == "b").unwrap().is_dir);
    assert_eq!(list.iter().find(|e| e.name == "x.txt").unwrap().size, 5);

    // Скачивание всего дерева.
    let dl = t.path().join("dl");
    fs::create_dir(&dl).unwrap();
    let it = item(&mut s, "/a");
    start_download(
        &mut m,
        p.clone(),
        vec![it.clone()],
        dl.clone(),
        opts(Conflict::Rename),
        false,
    );
    wait(&m);
    let pr = last(&m);
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert_eq!(fs::read(dl.join("a/b/y.bin")).unwrap(), data(3_000_000, 1));
    assert!(dl.join("a/empty").is_dir());
    assert!(leftovers(&dl).is_empty());

    // Повтор: «Пропустить» ничего не меняет, «Переименовать» кладёт копию рядом.
    fs::write(dl.join("a/x.txt"), b"local edit").unwrap();
    start_download(
        &mut m,
        p.clone(),
        vec![it.clone()],
        dl.clone(),
        opts(Conflict::Skip),
        false,
    );
    wait(&m);
    assert_eq!(fs::read(dl.join("a/x.txt")).unwrap(), b"local edit");
    start_download(
        &mut m,
        p.clone(),
        vec![it.clone()],
        dl.clone(),
        opts(Conflict::Overwrite),
        false,
    );
    wait(&m);
    assert_eq!(fs::read(dl.join("a/x.txt")).unwrap(), b"hello");

    // Загрузка поверх: «Переименовать» не трогает старый файл.
    fs::write(src.join("a/x.txt"), b"new content").unwrap();
    start_upload(
        &mut m,
        p.clone(),
        vec![src.join("a/x.txt")],
        "/a".into(),
        opts(Conflict::Rename),
        false,
    );
    wait(&m);
    assert_eq!(fs::read(served.join("a/x.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(served.join("a/x (2).txt")).unwrap(), b"new content");
    start_upload(
        &mut m,
        p.clone(),
        vec![src.join("a/x.txt")],
        "/a".into(),
        opts(Conflict::Overwrite),
        false,
    );
    wait(&m);
    assert_eq!(fs::read(served.join("a/x.txt")).unwrap(), b"new content");
    assert!(leftovers(&served).is_empty(), "{:?}", leftovers(&served));

    // Каталоги, имена, размер, удаление отдельных файлов.
    s.run(|fs| fs.mkdir("/made")).unwrap();
    assert!(served.join("made").is_dir());
    s.run(|fs| fs.rename("/made", "/renamed")).unwrap();
    assert!(served.join("renamed").is_dir() && !served.join("made").exists());
    assert_eq!(s.run(|fs| Ok(fs.size("/a/x.txt"))).unwrap(), Some(11));
    s.run(|fs| fs.remove_dir("/renamed")).unwrap();
    let e = s.run(|fs| fs.remove_file("/нет-такого")).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");

    // Удаление дерева на сервере.
    start_delete(&mut m, p.clone(), vec![item(&mut s, "/a")]);
    wait(&m);
    let pr = last(&m);
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert!(
        !served.join("a").exists(),
        "осталось: {:?}",
        fs::read_dir(&served).unwrap().count()
    );
}

/// «Переместить»: источник исчезает только после успешной передачи.
fn scenario_move(srv: &TestServer) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    local_tree(&src);
    let mut m = JobManager::new(|| {});
    let p = pool(srv);
    start_upload(
        &mut m,
        p.clone(),
        vec![src.join("a")],
        "/".into(),
        opts(Conflict::Rename),
        true,
    );
    wait(&m);
    assert_eq!(last(&m).state, JobState::Done, "{:?}", last(&m).errors);
    assert!(!src.join("a").exists(), "источник должен исчезнуть");
    assert_eq!(fs::read(srv.served().join("a/b/y.bin")).unwrap(), data(3_000_000, 1));

    let mut s = Session::new(srv.profile(), PASS.into());
    let it = item(&mut s, "/a");
    let dl = t.path().join("dl");
    fs::create_dir(&dl).unwrap();
    start_download(&mut m, p, vec![it], dl.clone(), opts(Conflict::Rename), true);
    wait(&m);
    assert_eq!(last(&m).state, JobState::Done, "{:?}", last(&m).errors);
    assert!(!srv.served().join("a").exists(), "на сервере должно ничего не остаться");
    assert_eq!(fs::read(dl.join("a/b/y.bin")).unwrap(), data(3_000_000, 1));
}

/// Нельзя перенести, если часть файлов не передалась: источник остаётся.
fn scenario_move_keeps_source_on_error(srv: &TestServer) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    local_tree(&src);
    // На месте будущей папки лежит файл: загрузка внутрь невозможна.
    fs::write(srv.served().join("a"), b"i am a file").unwrap();
    let mut m = JobManager::new(|| {});
    start_upload(
        &mut m,
        pool(srv),
        vec![src.join("a")],
        "/".into(),
        opts(Conflict::Skip),
        true,
    );
    wait(&m);
    assert!(src.join("a/b/y.bin").exists(), "источник нельзя удалять при ошибках");
    assert!(!last(&m).errors.is_empty());
}

/// Отмена не оставляет временных файлов.
fn scenario_cancel(srv: &TestServer) {
    let t = tempfile::tempdir().unwrap();
    fs::write(srv.served().join("big.bin"), data(30_000_000, 5)).unwrap();
    let mut s = Session::new(srv.profile(), PASS.into());
    let it = item(&mut s, "/big.bin");
    let dl = t.path().join("dl");
    fs::create_dir(&dl).unwrap();
    let mut m = JobManager::new(|| {});
    let mut o = opts(Conflict::Rename);
    o.speed_limit = 2_000_000;
    let id = start_download(&mut m, pool(srv), vec![it], dl.clone(), o, false);
    thread::sleep(Duration::from_millis(700));
    m.cancel(id);
    wait(&m);
    assert_eq!(last(&m).state, JobState::Cancelled);
    assert!(leftovers(&dl).is_empty(), "{:?}", leftovers(&dl));
    assert!(!dl.join("big.bin").exists());
}

fn wrong_password(srv: &TestServer) {
    let mut s = Session::new(srv.profile(), "не тот".into()).fast_retries();
    let e = s.open().unwrap_err();
    assert!(!super::is_transient(&e), "{e}");
    let mut s = Session::new(
        Profile {
            user: "other".into(),
            ..srv.profile()
        },
        PASS.into(),
    )
    .fast_retries();
    assert!(s.open().is_err());
}

fn nothing_listens() -> Profile {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Profile {
        host: "127.0.0.1".into(),
        port,
        user: "u".into(),
        timeout_secs: 3,
        ..Profile::default()
    }
}

/// «Переместить» с пропуском конфликтов не стирает то, что не передано.
fn scenario_move_skip_keeps_unsent(srv: &TestServer) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir_all(src.join("Docs")).unwrap();
    fs::write(src.join("Docs/a.txt"), b"local a").unwrap();
    fs::write(src.join("Docs/b.txt"), b"local b").unwrap();
    fs::create_dir_all(srv.served().join("Docs")).unwrap();
    fs::write(srv.served().join("Docs/a.txt"), b"server a").unwrap();
    let mut m = JobManager::new(|| {});
    start_upload(
        &mut m,
        pool(srv),
        vec![src.join("Docs")],
        "/".into(),
        opts(Conflict::Skip),
        true,
    );
    wait(&m);
    assert_eq!(
        fs::read(src.join("Docs/a.txt")).unwrap(),
        b"local a",
        "пропущенный файл должен остаться"
    );
    assert!(!src.join("Docs/b.txt").exists(), "загруженный файл переносится");
    assert_eq!(fs::read(srv.served().join("Docs/a.txt")).unwrap(), b"server a");
    assert_eq!(fs::read(srv.served().join("Docs/b.txt")).unwrap(), b"local b");

    // Зеркально: с сервера на диск.
    let dl = t.path().join("dl");
    fs::create_dir_all(dl.join("Docs")).unwrap();
    fs::write(dl.join("Docs/a.txt"), b"keep me").unwrap();
    let mut s = Session::new(srv.profile(), PASS.into());
    let it = item(&mut s, "/Docs");
    start_download(&mut m, pool(srv), vec![it], dl.clone(), opts(Conflict::Skip), true);
    wait(&m);
    assert_eq!(fs::read(dl.join("Docs/a.txt")).unwrap(), b"keep me");
    assert_eq!(fs::read(dl.join("Docs/b.txt")).unwrap(), b"local b");
    assert_eq!(
        fs::read(srv.served().join("Docs/a.txt")).unwrap(),
        b"server a",
        "не скачанное остаётся на сервере"
    );
    assert!(!srv.served().join("Docs/b.txt").exists());
}

/// Переименование на занятое имя отказывает, файл не затирается.
fn scenario_rename_onto_existing(srv: &TestServer) {
    fs::write(srv.served().join("a.txt"), b"A").unwrap();
    fs::write(srv.served().join("b.txt"), b"B").unwrap();
    let mut m = JobManager::new(|| {});
    start_rename(&mut m, pool(srv), "/a.txt".into(), "/b.txt".into());
    wait(&m);
    assert!(!last(&m).errors.is_empty());
    assert_eq!(fs::read(srv.served().join("b.txt")).unwrap(), b"B");
    assert_eq!(fs::read(srv.served().join("a.txt")).unwrap(), b"A");
}

#[test]
fn ftp_data_safety() {
    let srv = ftp_server(false);
    scenario_move_skip_keeps_unsent(&srv);
    scenario_rename_onto_existing(&srv);
}

#[test]
fn sftp_data_safety() {
    let srv = sftp_server();
    scenario_move_skip_keeps_unsent(&srv);
    scenario_rename_onto_existing(&srv);
}

#[test]
fn two_local_files_never_share_one_remote_name() {
    let srv = sftp_server();
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("a.txt"), b"first").unwrap();
    fs::write(t.path().join("a (2).txt"), b"second").unwrap();
    fs::write(srv.served().join("a.txt"), b"on server").unwrap();
    let mut m = JobManager::new(|| {});
    start_upload(
        &mut m,
        pool(&srv),
        vec![t.path().join("a.txt"), t.path().join("a (2).txt")],
        "/".into(),
        opts(Conflict::Rename),
        false,
    );
    wait(&m);
    assert!(last(&m).errors.is_empty(), "{:?}", last(&m).errors);
    let mut all: Vec<Vec<u8>> = fs::read_dir(srv.served())
        .unwrap()
        .flatten()
        .map(|e| fs::read(e.path()).unwrap())
        .collect();
    all.sort();
    assert_eq!(all, vec![b"first".to_vec(), b"on server".to_vec(), b"second".to_vec()]);
}

#[test]
fn ftp_scenarios() {
    let srv = ftp_server(false);
    scenario(&srv);
    scenario_move(&srv);
    scenario_cancel(&srv);
    wrong_password(&srv);
}

#[test]
fn ftp_move_keeps_source_on_error() {
    let srv = ftp_server(false);
    scenario_move_keeps_source_on_error(&srv);
}

#[test]
fn ftps_scenarios() {
    let srv = ftp_server(true);
    scenario(&srv);
    wrong_password(&srv);
    // Без «доверять любому сертификату» самоподписанный сертификат отвергается.
    let mut s = Session::new(
        Profile {
            trust_any_cert: false,
            ..srv.profile()
        },
        PASS.into(),
    )
    .fast_retries();
    let e = s.open().unwrap_err();
    assert!(!e.to_string().is_empty());
}

#[test]
fn sftp_scenarios() {
    let srv = sftp_server();
    scenario(&srv);
    scenario_move(&srv);
    scenario_cancel(&srv);
    wrong_password(&srv);
}

#[test]
fn sftp_move_keeps_source_on_error() {
    let srv = sftp_server();
    scenario_move_keeps_source_on_error(&srv);
}

#[test]
fn sftp_host_key_is_remembered_and_checked() {
    let srv = sftp_server();
    let mut unpinned = srv.profile();
    unpinned.host_key.clear();
    let mut s = Session::new(unpinned, PASS.into());
    assert_eq!(s.open().unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
    let key = super::probe_host_key(&srv.profile()).unwrap();
    assert!(key.starts_with("SHA256:"), "{key}");
    // С правильным отпечатком — пускает, с чужим — нет.
    let mut ok = Session::new(
        Profile {
            host_key: key.clone(),
            ..srv.profile()
        },
        PASS.into(),
    );
    ok.open().unwrap();
    let mut bad = Session::new(
        Profile {
            host_key: "SHA256:AAAA".into(),
            ..srv.profile()
        },
        PASS.into(),
    )
    .fast_retries();
    let e = bad.open().unwrap_err();
    assert!(e.to_string().contains("ключ"), "{e}");
}

#[test]
fn dead_server_gives_error_not_hang() {
    for proto in [super::Protocol::Ftp, super::Protocol::Ftps, super::Protocol::Sftp] {
        let started = std::time::Instant::now();
        let mut s = Session::new(
            Profile {
                protocol: proto,
                ..nothing_listens()
            },
            "x".into(),
        )
        .fast_retries();
        assert!(s.open().is_err());
        assert!(started.elapsed() < Duration::from_secs(20), "{proto:?}");
    }
}

#[test]
fn bad_profile_is_rejected_before_network() {
    let p = Profile {
        host: " ".into(),
        ..Profile::default()
    };
    assert!(p.validate().is_err());
    let p = Profile {
        host: "a b".into(),
        ..Profile::default()
    };
    assert!(p.validate().is_err());
}

// ---------- обрывы ----------

#[test]
fn sftp_download_survives_a_cut_and_resumes() {
    let srv = sftp_server();
    let content = data(12_000_000, 9);
    fs::write(srv.served().join("big.bin"), &content).unwrap();
    let proxy = Flaky::new(srv.port);
    let profile = srv.profile_on(proxy.port);
    let p = Pool::new(profile.clone(), PASS.into());
    let mut s = Session::new(profile, PASS.into()).fast_retries();
    let it = item(&mut s, "/big.bin");
    let t = tempfile::tempdir().unwrap();
    let mut m = JobManager::new(|| {});
    proxy.cut_after(4_000_000);
    start_download(
        &mut m,
        p,
        vec![it],
        t.path().to_path_buf(),
        opts(Conflict::Rename),
        false,
    );
    wait(&m);
    let pr = last(&m);
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert!(pr.errors.is_empty(), "{:?}", pr.errors);
    assert_eq!(
        proxy.cuts.load(Ordering::SeqCst),
        1,
        "обрыва не было — тест ничего не проверяет"
    );
    assert_eq!(fs::read(t.path().join("big.bin")).unwrap(), content);
    assert!(leftovers(t.path()).is_empty());
}

#[test]
fn sftp_upload_survives_a_cut() {
    let srv = sftp_server();
    let content = data(6_000_000, 4);
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("up.bin"), &content).unwrap();
    let proxy = Flaky::new(srv.port);
    let profile = srv.profile_on(proxy.port);
    let p = Pool::new(profile, PASS.into());
    let mut m = JobManager::new(|| {});
    proxy.cut_after(9_000);
    start_upload(
        &mut m,
        p,
        vec![t.path().join("up.bin")],
        "/".into(),
        opts(Conflict::Rename),
        false,
    );
    wait(&m);
    let pr = last(&m);
    assert_eq!(pr.state, JobState::Done, "{:?}", pr.errors);
    assert!(pr.errors.is_empty(), "{:?}", pr.errors);
    assert_eq!(proxy.cuts.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(srv.served().join("up.bin")).unwrap(), content);
    assert!(leftovers(&srv.served()).is_empty(), "{:?}", leftovers(&srv.served()));
}

#[test]
fn ftp_session_reconnects_after_control_connection_cut() {
    let srv = ftp_server(false);
    fs::write(srv.served().join("f.txt"), b"x").unwrap();
    let proxy = Flaky::new(srv.port);
    let mut s = Session::new(srv.profile_on(proxy.port), PASS.into()).fast_retries();
    assert_eq!(s.list("/").unwrap().len(), 1);
    proxy.cut_after(5);
    // Ответ обрывается; сессия сама подключается заново и повторяет запрос.
    assert_eq!(s.list("/").unwrap().len(), 1);
    assert_eq!(proxy.cuts.load(Ordering::SeqCst), 1);
}

#[test]
fn ftp_resume_download_and_upload_from_offset() {
    let srv = ftp_server(false);
    let content = data(2_000_000, 3);
    fs::write(srv.served().join("r.bin"), &content).unwrap();
    let mut s = Session::new(srv.profile(), PASS.into());
    let mut out: Vec<u8> = content[..700_000].to_vec();
    s.run(|fs| fs.download("/r.bin", &mut out, 700_000, &mut |_| true))
        .unwrap();
    assert_eq!(out, content);

    // Докачка загрузки: на сервере лежит начало файла.
    fs::write(srv.served().join("u.bin"), &content[..500_000]).unwrap();
    let mut rest = std::io::Cursor::new(content[500_000..].to_vec());
    s.run(|fs| {
        rest.set_position(0);
        fs.upload("/u.bin", &mut rest, 500_000, &mut |_| true)
    })
    .unwrap();
    assert_eq!(fs::read(srv.served().join("u.bin")).unwrap(), content);
}

#[test]
fn pool_hands_out_at_most_configured_connections() {
    let srv = sftp_server();
    let p = pool(&srv);
    let mut ss: Vec<Session> = (0..3).map(|_| p.take()).collect();
    for s in &mut ss {
        s.open().unwrap();
    }
    let mut excess = p.clone().take();
    excess.profile.timeout_secs = 3;
    let started = std::time::Instant::now();
    assert_eq!(excess.open().unwrap_err().kind(), std::io::ErrorKind::Other);
    assert!(started.elapsed() < Duration::from_secs(4));
    p.give(ss.pop().unwrap());
    excess.open().unwrap();
    p.give(excess);
    for s in ss {
        p.give(s);
    }
    let kept = (0..10).map(|_| p.take()).filter(|s| s.is_connected()).count();
    assert_eq!(kept, 3);
    let _ = join("/", "x");
}

#[cfg(unix)]
#[test]
fn upload_move_preserves_symlink_sources_and_targets() {
    let srv = sftp_server();
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("real"), b"keep").unwrap();
    std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link")).unwrap();
    let mut m = JobManager::new(|| {});
    start_upload(
        &mut m,
        pool(&srv),
        vec![t.path().join("link")],
        "/".into(),
        opts(Conflict::Overwrite),
        true,
    );
    wait(&m);
    assert!(t.path().join("link").symlink_metadata().is_ok());
    assert!(!srv.served().join("link").exists());
    assert!(!last(&m).errors.is_empty());
}

#[cfg(unix)]
#[test]
fn download_refuses_symlink_directory_escape() {
    let srv = sftp_server();
    fs::create_dir(srv.served().join("tree")).unwrap();
    fs::write(srv.served().join("tree/file"), b"remote").unwrap();
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("dest")).unwrap();
    fs::create_dir(t.path().join("outside")).unwrap();
    std::os::unix::fs::symlink(t.path().join("outside"), t.path().join("dest/tree")).unwrap();
    let mut s = Session::new(srv.profile(), PASS.into());
    let it = item(&mut s, "/tree");
    let mut m = JobManager::new(|| {});
    start_download(
        &mut m,
        pool(&srv),
        vec![it],
        t.path().join("dest"),
        opts(Conflict::Overwrite),
        true,
    );
    wait(&m);
    assert!(!t.path().join("outside/file").exists());
    assert!(srv.served().join("tree/file").exists());
    assert!(!last(&m).errors.is_empty());
}

#[test]
fn download_rejects_stale_zero_length_metadata() {
    let srv = sftp_server();
    fs::write(srv.served().join("file"), b"changed").unwrap();
    let t = tempfile::tempdir().unwrap();
    let mut m = JobManager::new(|| {});
    start_download(
        &mut m,
        pool(&srv),
        vec![RemoteItem {
            path: "/file".into(),
            is_dir: false,
            size: 0,
            modified: None,
        }],
        t.path().to_path_buf(),
        opts(Conflict::Overwrite),
        true,
    );
    wait(&m);
    assert!(!t.path().join("file").exists());
    assert!(srv.served().join("file").exists());
    assert!(!last(&m).errors.is_empty());
}

#[test]
fn failed_empty_directory_moves_preserve_sources() {
    let srv = sftp_server();
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("empty")).unwrap();
    fs::write(srv.served().join("empty"), b"occupied").unwrap();
    let mut m = JobManager::new(|| {});
    start_upload(
        &mut m,
        pool(&srv),
        vec![t.path().join("empty")],
        "/".into(),
        opts(Conflict::Overwrite),
        true,
    );
    wait(&m);
    assert!(t.path().join("empty").is_dir());
    assert!(!last(&m).errors.is_empty());

    fs::create_dir(srv.served().join("remote-empty")).unwrap();
    fs::create_dir(t.path().join("dest")).unwrap();
    fs::write(t.path().join("dest/remote-empty"), b"occupied").unwrap();
    let mut s = Session::new(srv.profile(), PASS.into());
    let it = item(&mut s, "/remote-empty");
    start_download(
        &mut m,
        pool(&srv),
        vec![it],
        t.path().join("dest"),
        opts(Conflict::Overwrite),
        true,
    );
    wait(&m);
    assert!(srv.served().join("remote-empty").is_dir());
    assert!(!last(&m).errors.is_empty());
}

#[test]
fn upload_rejects_same_length_source_change_before_publication() {
    let srv = sftp_server();
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("changing.bin");
    fs::write(&path, vec![1u8; 3_000_000]).unwrap();
    let mut o = opts(Conflict::Overwrite);
    o.speed_limit = 1_000_000;
    let mut m = JobManager::new(|| {});
    start_upload(&mut m, pool(&srv), vec![path.clone()], "/".into(), o, true);
    for _ in 0..500 {
        if last(&m).done_bytes >= 100_000 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(m.has_active(), "must modify the source during transfer");
    fs::write(&path, vec![2u8; 3_000_000]).unwrap();
    wait(&m);
    assert!(!last(&m).errors.is_empty());
    assert_eq!(fs::read(path).unwrap(), vec![2u8; 3_000_000]);
    assert!(!srv.served().join("changing.bin").exists());
}
