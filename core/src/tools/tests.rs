use super::files::*;
use super::win::{
    chkdsk_args, cipher_args, compact_args, defrag_args, fast_delete_args, mklink_junction_args, norm_volume,
    remove_tree_force, reset_acl_args, shadow_create_script, shadow_delete_script, sparse_args, takeown_args,
    vss_delete_args,
};
use super::*;
use std::fs;
use std::path::Path;

fn no() -> bool {
    false
}

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

#[test]
fn hash_known_vectors() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("a.txt");
    fs::write(&f, "abc").unwrap();
    let h = |a| hash_file(&f, a, &no).unwrap();
    assert_eq!(h(HashAlgo::Md5), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(h(HashAlgo::Sha1), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(
        h(HashAlgo::Sha256),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(h(HashAlgo::Sha512).starts_with("ddaf35a193617aba"));
}

#[test]
fn hash_cancel() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("a.txt");
    fs::write(&f, "abc").unwrap();
    let e = hash_file(&f, HashAlgo::Md5, &|| true).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn compare_files_and_dirs() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    write(&r.join("a/x.txt"), "1");
    write(&r.join("a/y.txt"), "same");
    write(&r.join("a/only_a.txt"), "q");
    write(&r.join("b/x.txt"), "2");
    write(&r.join("b/y.txt"), "same");
    write(&r.join("b/only_b.txt"), "q");
    let df = compare_paths(&r.join("a"), &r.join("b"), &no).unwrap();
    assert_eq!(df.only_a, vec!["only_a.txt"]);
    assert_eq!(df.only_b, vec!["only_b.txt"]);
    assert_eq!(df.different, vec!["x.txt"]);
    assert_eq!(df.same, 1);
    let one = compare_paths(&r.join("a/y.txt"), &r.join("b/y.txt"), &no).unwrap();
    assert_eq!(one.same, 1);
    assert!(compare_paths(&r.join("a"), &r.join("a/x.txt"), &no).is_err());
}

#[test]
fn select_by_mask_size_recurse() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    write(&r.join("a.tmp"), "12345");
    write(&r.join("b.log"), "1");
    write(&r.join("sub/c.TMP"), "12");
    let f = Filter {
        mask: "*.tmp;*.log".into(),
        recurse: true,
        ..Default::default()
    };
    assert_eq!(select(r, &f).len(), 3);
    let f = Filter {
        mask: "*.tmp".into(),
        recurse: false,
        ..Default::default()
    };
    assert_eq!(select(r, &f).len(), 1);
    let f = Filter {
        mask: "*.tmp".into(),
        min_size: Some(3),
        recurse: true,
        ..Default::default()
    };
    assert_eq!(select(r, &f).len(), 1);
    let f = Filter {
        mask: "b.log".into(),
        recurse: true,
        ..Default::default()
    };
    assert_eq!(select(r, &f).len(), 1);
    let f = Filter {
        older_days: Some(1),
        recurse: true,
        ..Default::default()
    };
    assert!(select(r, &f).is_empty());
    let f = Filter {
        newer_days: Some(1),
        recurse: true,
        ..Default::default()
    };
    assert_eq!(select(r, &f).len(), 3);
}

#[test]
fn delete_by_filter_refuses_without_conditions() {
    let d = tempfile::tempdir().unwrap();
    write(&d.path().join("a.txt"), "x");
    let s = Sink::new();
    let act = Action::DeleteByFilter {
        root: d.path().into(),
        filter: Filter {
            recurse: true,
            ..Default::default()
        },
    };
    assert!(run(&act, &s).is_err());
    assert!(d.path().join("a.txt").exists());
    let act = Action::DeleteByFilter {
        root: d.path().into(),
        filter: Filter {
            mask: "*.txt".into(),
            recurse: true,
            ..Default::default()
        },
    };
    run(&act, &s).unwrap();
    assert!(!d.path().join("a.txt").exists());
}

#[test]
fn create_file_sizes() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("big.bin");
    run(
        &Action::CreateFile {
            path: p.clone(),
            size: 12345,
            sparse: false,
        },
        &Sink::new(),
    )
    .unwrap();
    assert_eq!(fs::metadata(&p).unwrap().len(), 12345);
    // существующий файл не затирается
    assert!(run(
        &Action::CreateFile {
            path: p,
            size: 1,
            sparse: false
        },
        &Sink::new()
    )
    .is_err());
}

#[test]
fn remove_tree_force_readonly_and_count() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("t");
    write(&root.join("a/b/c.txt"), "x");
    write(&root.join("a/ro.txt"), "x");
    let mut perm = fs::metadata(root.join("a/ro.txt")).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(root.join("a/ro.txt"), perm).unwrap();
    let n = remove_tree_force(&root, &no, 0).unwrap();
    assert_eq!(n, 5);
    assert!(!root.exists());
}

#[cfg(unix)]
#[test]
fn remove_tree_does_not_follow_symlinks() {
    let d = tempfile::tempdir().unwrap();
    let keep = d.path().join("keep");
    write(&keep.join("f.txt"), "x");
    let victim = d.path().join("victim");
    fs::create_dir(&victim).unwrap();
    std::os::unix::fs::symlink(&keep, victim.join("lnk")).unwrap();
    remove_tree_force(&victim, &no, 0).unwrap();
    assert!(!victim.exists());
    assert!(keep.join("f.txt").exists());
}

#[cfg(unix)]
#[test]
fn link_actions_on_unix() {
    let d = tempfile::tempdir().unwrap();
    let t = d.path().join("t.txt");
    fs::write(&t, "x").unwrap();
    let s = Sink::new();
    run(
        &Action::Link {
            kind: LinkKind::Hard,
            link: d.path().join("h"),
            target: t.clone(),
        },
        &s,
    )
    .unwrap();
    run(
        &Action::Link {
            kind: LinkKind::Symlink,
            link: d.path().join("s"),
            target: t.clone(),
        },
        &s,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(d.path().join("h")).unwrap(), "x");
    assert!(fs::symlink_metadata(d.path().join("s"))
        .unwrap()
        .file_type()
        .is_symlink());
    // существующую ссылку не затираем
    assert!(run(
        &Action::Link {
            kind: LinkKind::Hard,
            link: d.path().join("h"),
            target: t
        },
        &s
    )
    .is_err());
}

#[test]
fn arg_builders() {
    assert_eq!(norm_volume("c"), "C:");
    assert_eq!(norm_volume(" d:\\ "), "D:");
    assert_eq!(chkdsk_args("c:", false), vec!["C:"]);
    assert_eq!(chkdsk_args("c:", true), vec!["C:", "/F"]);
    assert_eq!(defrag_args("E", true)[1], "/A");
    assert_eq!(defrag_args("E", false)[1], "/O");
    let v = vss_delete_args("c", true);
    assert!(v.contains(&"/For=C:".to_string()) && v.contains(&"/Oldest".to_string()));
    assert!(vss_delete_args("c", false).contains(&"/All".to_string()));
    let f = fast_delete_args(Path::new("E"), Path::new("T"));
    assert_eq!(&f[..3], &["E", "T", "/MIR"]);
    assert_eq!(sparse_args(Path::new("f"), true), vec!["sparse", "setflag", "f", "1"]);
    let [own, grant] = takeown_args(Path::new("p"));
    assert!(own.contains(&"/setowner".to_string()));
    assert!(grant.contains(&"/grant".to_string()));
    assert!(reset_acl_args(Path::new("p")).contains(&"/reset".to_string()));
    assert_eq!(mklink_junction_args(Path::new("l"), Path::new("t"))[2], "/J");
    assert!(shadow_create_script("c").contains("'C:\\'"));
    assert!(!shadow_delete_script("a'b").contains("a'b"));
    let c = compact_args(Path::new("d"), true, Some(Compress::Lzx));
    assert!(c.iter().any(|a| a.contains("lzx")), "{c:?}");
    assert!(compact_args(Path::new("d"), false, None).contains(&"/U".to_string()));
    assert!(cipher_args(Path::new("d"), true, true)
        .iter()
        .any(|a| a.starts_with("/E")));
    assert!(cipher_args(Path::new("d"), true, false)
        .iter()
        .any(|a| a.starts_with("/D")));
    for c in Compress::ALL {
        assert!(!c.title().is_empty());
        let _ = c.arg();
    }
}

#[test]
fn danger_admin_describe_cover_all() {
    let p = vec![PathBuf::from("x")];
    let acts = vec![
        Action::ForceDelete {
            paths: p.clone(),
            take_ownership: true,
        },
        Action::FastDelete { path: "x".into() },
        Action::DeleteOnReboot { paths: p.clone() },
        Action::CloseHoldersAndDelete { paths: p.clone() },
        Action::WipeFree { dir: "x".into() },
        Action::DeleteShadows {
            volume: "C".into(),
            oldest_only: false,
        },
        Action::DeleteByFilter {
            root: "x".into(),
            filter: Filter::default(),
        },
        Action::DeleteStream {
            path: "x".into(),
            name: "s".into(),
        },
        Action::Chkdsk {
            volume: "C".into(),
            fix: true,
        },
        Action::Cipher {
            paths: p.clone(),
            encrypt: true,
        },
        Action::TakeOwnership { paths: p.clone() },
    ];
    for a in &acts {
        assert!(matches!(a.danger(), Danger::Confirm(r) if !r.is_empty()), "{a:?}");
        assert!(!a.describe().is_empty());
    }
    let safe = vec![
        Action::Hashes {
            paths: p.clone(),
            algos: vec![HashAlgo::Md5],
        },
        Action::Compare {
            a: "a".into(),
            b: "b".into(),
        },
        Action::Select {
            root: "x".into(),
            filter: Filter::default(),
        },
        Action::Streams { paths: p.clone() },
        Action::Holders { paths: p.clone() },
        Action::ListShadows,
        Action::Defrag {
            volume: "C".into(),
            analyze_only: true,
        },
        Action::Chkdsk {
            volume: "C".into(),
            fix: false,
        },
        Action::HardlinkList { path: "x".into() },
        Action::Short8dot3 { disable: None },
    ];
    for a in &safe {
        assert_eq!(a.danger(), Danger::Safe, "{a:?}");
        assert!(!a.describe().is_empty());
    }
    assert!(Action::TakeOwnership { paths: p.clone() }.needs_admin());
    assert!(!Action::Hashes {
        paths: p,
        algos: vec![]
    }
    .needs_admin());
}

#[cfg(not(windows))]
#[test]
fn windows_only_actions_report_unsupported() {
    let s = Sink::new();
    let e = run(&Action::ListShadows, &s).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::Unsupported);
}

#[test]
fn start_runs_in_background_and_finishes() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("a.txt");
    fs::write(&f, "abc").unwrap();
    let s = start(Action::Hashes {
        paths: vec![f],
        algos: vec![HashAlgo::Md5],
    });
    for _ in 0..200 {
        if s.is_done() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(s.is_done());
    assert!(s.text().contains("900150983cd24fb0d6963f7d28e17f72"), "{}", s.text());
}

#[test]
fn restrictive_filter_ignores_fake_conditions() {
    let f = |mask: &str| Filter {
        mask: mask.into(),
        recurse: true,
        ..Default::default()
    };
    for m in ["", " ", ";", ", ;", "*", "*.*", " * ; *.* "] {
        assert!(!f(m).is_restrictive(), "{m:?}");
    }
    assert!(f("*.tmp").is_restrictive());
    assert!(!Filter {
        older_days: Some(0),
        ..Default::default()
    }
    .is_restrictive());
    assert!(!Filter {
        min_size: Some(0),
        ..Default::default()
    }
    .is_restrictive());
    assert!(Filter {
        older_days: Some(30),
        ..Default::default()
    }
    .is_restrictive());
}

#[test]
fn cmd_metacharacters_are_rejected() {
    for p in ["a&calc", "a|b", "100%", "x^y", "a(b)", "q\"q"] {
        assert!(super::win::cmd_unsafe(Path::new(p)), "{p}");
    }
    assert!(!super::win::cmd_unsafe(Path::new("C:\\Папка 1\\ссылка")));
}

#[test]
fn parses_percent_from_tool_output() {
    use super::parse_percent;
    assert_eq!(parse_percent("45% complete"), Some(0.45));
    assert_eq!(parse_percent("Completed 12 percent"), Some(0.12));
    assert_eq!(parse_percent("Завершено 7,5 %"), Some(0.075));
    assert_eq!(parse_percent("Stage 2 of 5: 100%"), Some(1.0));
    assert_eq!(parse_percent("no numbers here"), None);
    assert_eq!(parse_percent("done 250%"), None);
}

#[test]
fn hashes_report_progress() {
    let t = tempfile::tempdir().unwrap();
    let f = t.path().join("a.bin");
    std::fs::write(&f, vec![1u8; 3 << 20]).unwrap();
    let sink = super::Sink::new();
    super::run(
        &super::Action::Hashes {
            paths: vec![f],
            algos: vec![super::HashAlgo::Sha256],
        },
        &sink,
    )
    .unwrap();
    assert_eq!(sink.progress().fraction, Some(1.0));
    assert!(sink.progress().stage.contains("a.bin"));
}
