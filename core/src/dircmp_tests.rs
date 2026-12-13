use super::*;
use crate::jobs::{Conflict, CopyOptions, JobKind, JobManager, JobSpec};
use std::fs::File;
use std::time::{Duration, SystemTime};

fn no() -> bool {
    false
}

fn write(p: &Path, s: &str, age_secs: u64) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
    let t = SystemTime::now() - Duration::from_secs(age_secs);
    File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
}

fn run(l: &Path, r: &Path, o: &CmpOptions) -> Vec<Item> {
    compare(l, r, o, &no, &Counter::default()).unwrap()
}

fn state_of(v: &[Item], rel: &str) -> Option<State> {
    v.iter().find(|i| i.rel == rel).map(|i| i.state)
}

/// Слева и справа: общие, новее, только тут, папки, вложенные.
fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let (l, r) = (d.path().join("L"), d.path().join("R"));
    write(&l.join("same.txt"), "abc", 1000);
    write(&r.join("same.txt"), "abc", 1000);
    write(&l.join("new_left.txt"), "new!", 10);
    write(&r.join("new_left.txt"), "old", 1000);
    write(&l.join("new_right.txt"), "old", 1000);
    write(&r.join("new_right.txt"), "newer", 10);
    write(&l.join("only_l.txt"), "l", 100);
    write(&r.join("only_r.txt"), "r", 100);
    write(&l.join("sub/deep.txt"), "deep L", 10);
    write(&r.join("sub/deep.txt"), "deep", 1000);
    write(&l.join("only_dir/a.jpg"), "aaaa", 100);
    write(&l.join("only_dir/b.txt"), "bb", 100);
    write(&r.join("r_dir/c.txt"), "c", 100);
    (d, l, r)
}

#[test]
fn states_by_time_and_size() {
    let (_d, l, r) = setup();
    let v = run(&l, &r, &CmpOptions::default());
    assert_eq!(state_of(&v, "same.txt"), Some(State::Same));
    assert_eq!(state_of(&v, "new_left.txt"), Some(State::LeftNewer));
    assert_eq!(state_of(&v, "new_right.txt"), Some(State::RightNewer));
    assert_eq!(state_of(&v, "only_l.txt"), Some(State::OnlyLeft));
    assert_eq!(state_of(&v, "only_r.txt"), Some(State::OnlyRight));
    assert_eq!(state_of(&v, "sub/deep.txt"), Some(State::LeftNewer));
    assert_eq!(state_of(&v, "only_dir"), Some(State::OnlyLeft));
    assert_eq!(
        state_of(&v, "only_dir/a.jpg"),
        None,
        "папка с одной стороны — одной строкой"
    );
    assert_eq!(state_of(&v, "sub"), None, "общие папки не показываются");
    let od = v.iter().find(|i| i.rel == "only_dir").unwrap();
    assert!(od.is_dir());
    assert_eq!((od.left.unwrap().size, od.left.unwrap().files), (6, 2));
}

#[test]
fn without_subdirs_nested_is_ignored() {
    let (_d, l, r) = setup();
    let o = CmpOptions {
        subdirs: false,
        ..Default::default()
    };
    let v = run(&l, &r, &o);
    assert_eq!(state_of(&v, "sub/deep.txt"), None);
    assert_eq!(state_of(&v, "only_dir"), Some(State::OnlyLeft));
}

#[test]
fn content_overrides_time() {
    let d = tempfile::tempdir().unwrap();
    let (l, r) = (d.path().join("L"), d.path().join("R"));
    write(&l.join("a.txt"), "same", 10);
    write(&r.join("a.txt"), "same", 5000);
    write(&l.join("b.txt"), "xxxx", 1000);
    write(&r.join("b.txt"), "yyyy", 1000);
    let by_time = run(&l, &r, &CmpOptions::default());
    assert_eq!(state_of(&by_time, "a.txt"), Some(State::LeftNewer));
    assert_eq!(state_of(&by_time, "b.txt"), Some(State::Same), "тот же размер и время");
    let o = CmpOptions {
        by_content: true,
        ..Default::default()
    };
    let v = run(&l, &r, &o);
    assert_eq!(state_of(&v, "a.txt"), Some(State::Same));
    assert_eq!(state_of(&v, "b.txt"), Some(State::Differ));
    let o = CmpOptions {
        ignore_time: true,
        ..Default::default()
    };
    assert_eq!(state_of(&run(&l, &r, &o), "a.txt"), Some(State::Same));
}

#[test]
fn time_tolerance_two_seconds() {
    let d = tempfile::tempdir().unwrap();
    let (l, r) = (d.path().join("L"), d.path().join("R"));
    write(&l.join("a.txt"), "x", 1000);
    write(&r.join("a.txt"), "x", 1001);
    assert_eq!(
        state_of(&run(&l, &r, &CmpOptions::default()), "a.txt"),
        Some(State::Same)
    );
}

#[test]
fn mask_filters_files_and_empty_dirs() {
    let (_d, l, r) = setup();
    let o = CmpOptions {
        mask: "*.jpg".into(),
        ..Default::default()
    };
    let v = run(&l, &r, &o);
    assert_eq!(state_of(&v, "only_dir"), Some(State::OnlyLeft), "внутри есть .jpg");
    assert_eq!(state_of(&v, "r_dir"), None, "внутри нет .jpg");
    assert_eq!(state_of(&v, "only_l.txt"), None);
    let o = CmpOptions {
        mask: "only_l.txt".into(),
        ..Default::default()
    };
    let v = run(&l, &r, &o);
    assert_eq!(state_of(&v, "only_l.txt"), Some(State::OnlyLeft));
    assert_eq!(state_of(&v, "only_r.txt"), None, "без звёздочки — точное имя");
}

#[test]
fn file_vs_folder_is_not_synced() {
    let d = tempfile::tempdir().unwrap();
    let (l, r) = (d.path().join("L"), d.path().join("R"));
    write(&l.join("x"), "file", 10);
    write(&r.join("x/inner.txt"), "dir", 10);
    let v = run(&l, &r, &CmpOptions::default());
    assert_eq!(state_of(&v, "x"), Some(State::KindMismatch));
    let it = v.iter().find(|i| i.rel == "x").unwrap();
    assert_eq!(it.choices(), vec![SyncAction::Skip]);
    for m in Mode::ALL {
        assert_eq!(default_action(State::KindMismatch, m), SyncAction::Skip);
    }
}

#[test]
fn same_folder_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let e = compare(d.path(), d.path(), &CmpOptions::default(), &no, &Counter::default()).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    let e = compare(
        d.path(),
        &d.path().join("нет"),
        &CmpOptions::default(),
        &no,
        &Counter::default(),
    )
    .unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::NotFound);
}

#[test]
fn cancel_stops() {
    let (_d, l, r) = setup();
    let e = compare(&l, &r, &CmpOptions::default(), &|| true, &Counter::default()).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn default_actions_by_mode() {
    use State::*;
    use SyncAction::*;
    let t = |m| [OnlyLeft, OnlyRight, LeftNewer, RightNewer, Differ, Same].map(|s| default_action(s, m));
    assert_eq!(t(Mode::TwoWay), [ToRight, ToLeft, ToRight, ToLeft, Skip, Skip]);
    assert_eq!(t(Mode::ToRight), [ToRight, Skip, ToRight, Skip, Skip, Skip]);
    assert_eq!(t(Mode::ToLeft), [Skip, ToLeft, Skip, ToLeft, Skip, Skip]);
    assert_eq!(
        t(Mode::MirrorToRight),
        [ToRight, DeleteRight, ToRight, ToRight, ToRight, Skip]
    );
    assert_eq!(
        t(Mode::MirrorToLeft),
        [DeleteLeft, ToLeft, ToLeft, ToLeft, ToLeft, Skip]
    );
}

fn wait(m: &JobManager) {
    for _ in 0..3000 {
        if !m.has_active() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("job timeout");
}

/// Полный путь: сравнить → план → очередь копирования → снова сравнить: всё одинаково.
#[test]
fn two_way_sync_through_job_queue() {
    let (_d, l, r) = setup();
    let v = run(&l, &r, &CmpOptions::default());
    let acts: Vec<SyncAction> = v.iter().map(|i| default_action(i.state, Mode::TwoWay)).collect();
    let p = plan(&l, &r, &v, &acts);
    assert!(p.delete.is_empty());
    assert!(p.to_right.contains(&(l.join("only_dir"), r.join("only_dir"))));
    assert!(p.to_left.contains(&(r.join("new_right.txt"), l.join("new_right.txt"))));
    assert_eq!(p.bytes_right, 4 + 1 + 6 + 6, "new_left + only_l + deep + only_dir");

    let mut m = JobManager::new(|| {});
    for (pairs, dest) in [(p.to_right, &r), (p.to_left, &l)] {
        let opts = CopyOptions {
            conflict: Conflict::Overwrite,
            ..Default::default()
        };
        let mut spec = JobSpec::new(
            JobKind::Copy,
            pairs.iter().map(|x| x.0.clone()).collect(),
            Some(dest.clone()),
            opts,
        );
        spec.pairs = Some(pairs);
        m.start_spec(spec);
    }
    wait(&m);
    assert_eq!(fs::read_to_string(r.join("new_left.txt")).unwrap(), "new!");
    assert_eq!(fs::read_to_string(l.join("new_right.txt")).unwrap(), "newer");
    assert_eq!(fs::read_to_string(r.join("sub/deep.txt")).unwrap(), "deep L");
    assert_eq!(fs::read_to_string(r.join("only_dir/b.txt")).unwrap(), "bb");
    assert_eq!(fs::read_to_string(l.join("r_dir/c.txt")).unwrap(), "c");

    let after = run(&l, &r, &CmpOptions::default());
    let left: Vec<_> = after
        .iter()
        .filter(|i| i.state != State::Same)
        .map(|i| (&i.rel, i.state))
        .collect();
    assert!(left.is_empty(), "после синхронизации остались различия: {left:?}");
}

#[test]
fn mirror_plan_deletes_extra_and_skips_inside_covered_dirs() {
    let (_d, l, r) = setup();
    let v = run(&l, &r, &CmpOptions::default());
    let acts: Vec<SyncAction> = v.iter().map(|i| default_action(i.state, Mode::MirrorToRight)).collect();
    let p = plan(&l, &r, &v, &acts);
    assert!(p.to_left.is_empty());
    assert!(p.delete.contains(&r.join("only_r.txt")));
    assert!(p.delete.contains(&r.join("r_dir")));
    assert!(
        !p.delete.iter().any(|x| x.starts_with(&l)),
        "в зеркале вправо левая не трогается"
    );
    assert!(p.to_right.contains(&(l.join("new_right.txt"), r.join("new_right.txt"))));

    // Ручной выбор «не трогать» убирает строку из плана.
    let skip: Vec<SyncAction> = vec![SyncAction::Skip; v.len()];
    assert!(plan(&l, &r, &v, &skip).is_empty());
}

#[test]
fn background_comparison_reports_result() {
    let (_d, l, r) = setup();
    let c = Comparison::start(l, r, CmpOptions::default(), || {});
    for _ in 0..500 {
        match c.poll() {
            Outcome::Running => thread::sleep(Duration::from_millis(10)),
            Outcome::Done(v) => {
                assert!(!v.is_empty());
                return;
            }
            Outcome::Failed(e) => panic!("{e}"),
            Outcome::Cancelled => panic!("cancelled"),
        }
    }
    panic!("timeout");
}

#[test]
fn failed_listing_is_not_an_empty_folder() {
    let t = tempfile::tempdir().unwrap();
    let missing = t.path().join("missing");
    assert_eq!(read_side(&missing).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert!(read_side(t.path()).unwrap().is_empty());
}

#[test]
fn nested_roots_cannot_be_mirrored_in_either_direction() {
    let root = tempfile::tempdir().unwrap();
    let inner = root.path().join("a/backup");
    fs::create_dir_all(&inner).unwrap();
    for (left, right) in [(root.path(), inner.as_path()), (inner.as_path(), root.path())] {
        let error = compare(left, right, &CmpOptions::default(), &no, &Counter::default()).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}
