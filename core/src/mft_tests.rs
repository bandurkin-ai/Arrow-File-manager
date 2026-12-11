use super::*;

const SECTOR: usize = 512;
const REC: usize = 1024;

fn pad8(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(8) {
        v.push(0);
    }
}

fn resident(kind: u32, value: &[u8], name: &str) -> Vec<u8> {
    let name16: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let voff = 24 + name16.len();
    let voff = voff.div_ceil(8) * 8;
    let mut a = vec![0u8; voff];
    a[0..4].copy_from_slice(&kind.to_le_bytes());
    a[9] = name.encode_utf16().count() as u8;
    a[10..12].copy_from_slice(&24u16.to_le_bytes());
    a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
    a[20..22].copy_from_slice(&(voff as u16).to_le_bytes());
    a[24..24 + name16.len()].copy_from_slice(&name16);
    a.extend_from_slice(value);
    pad8(&mut a);
    let len = a.len() as u32;
    a[4..8].copy_from_slice(&len.to_le_bytes());
    a
}

fn nonresident_data(start_vcn: u64, real: u64, runs: &[u8]) -> Vec<u8> {
    let mut a = vec![0u8; 64];
    a[0..4].copy_from_slice(&AT_DATA.to_le_bytes());
    a[8] = 1;
    a[16..24].copy_from_slice(&start_vcn.to_le_bytes());
    a[32..34].copy_from_slice(&64u16.to_le_bytes());
    a[48..56].copy_from_slice(&real.to_le_bytes());
    a.extend_from_slice(runs);
    a.push(0);
    pad8(&mut a);
    let len = a.len() as u32;
    a[4..8].copy_from_slice(&len.to_le_bytes());
    a
}

fn file_name(parent: u64, name: &str, ns: u8) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut v = vec![0u8; 66];
    // Старшие 16 бит ссылки — номер последовательности: должен отбрасываться.
    v[0..8].copy_from_slice(&(parent | (7u64 << 48)).to_le_bytes());
    v[64] = units.len() as u8;
    v[65] = ns;
    for u in units {
        v.extend_from_slice(&u.to_le_bytes());
    }
    resident(AT_FILE_NAME, &v, "")
}

fn std_info(unix: i64) -> Vec<u8> {
    let ft = ((unix + 11_644_473_600) as u64) * 10_000_000;
    let mut v = vec![0u8; 48];
    v[8..16].copy_from_slice(&ft.to_le_bytes());
    resident(AT_STANDARD_INFORMATION, &v, "")
}

fn record(base: u64, flags: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; REC];
    b[0..4].copy_from_slice(b"FILE");
    b[4..6].copy_from_slice(&48u16.to_le_bytes());
    b[6..8].copy_from_slice(&3u16.to_le_bytes());
    b[20..22].copy_from_slice(&56u16.to_le_bytes());
    b[22..24].copy_from_slice(&flags.to_le_bytes());
    b[32..40].copy_from_slice(&base.to_le_bytes());
    let mut at = 56;
    for a in attrs {
        b[at..at + a.len()].copy_from_slice(a);
        at += a.len();
    }
    b[at..at + 4].copy_from_slice(&AT_END.to_le_bytes());
    let used = (at + 8) as u32;
    b[24..28].copy_from_slice(&used.to_le_bytes());
    b[28..32].copy_from_slice(&(REC as u32).to_le_bytes());
    // Защита секторов: последние 2 байта каждого сектора уходят в массив, на их место — номер.
    let usn = [0x34, 0x12];
    b[48..50].copy_from_slice(&usn);
    for i in 1..3 {
        let end = i * SECTOR - 2;
        let (x, y) = (b[end], b[end + 1]);
        b[48 + 2 * i] = x;
        b[48 + 2 * i + 1] = y;
        b[end..end + 2].copy_from_slice(&usn);
    }
    b
}

fn file(parent: u64, name: &str, size: u64) -> Vec<u8> {
    record(
        0,
        1,
        &[
            std_info(1_700_000_000),
            file_name(parent, name, 1),
            resident(AT_DATA, &vec![b'x'; size as usize], ""),
        ],
    )
}

fn dir(parent: u64, name: &str) -> Vec<u8> {
    record(0, 3, &[std_info(1_700_000_000), file_name(parent, name, 3)])
}

#[test]
fn parses_file_record() {
    let mut b = record(
        0,
        1,
        &[
            std_info(1_700_000_123),
            file_name(5, "ДОКУМЕ~1.TXT", NS_DOS),
            file_name(5, "Документ.txt", 1),
            resident(AT_DATA, b"hello", ""),
            resident(AT_DATA, b"zone-identifier-data", "Zone.Identifier"),
        ],
    );
    let r = parse(&mut b, SECTOR).unwrap();
    assert!(!r.dir && !r.link);
    assert_eq!(r.base, 0);
    assert_eq!(r.size, Some(5), "именованный поток не считается основным");
    assert_eq!(r.mtime, 1_700_000_123);
    assert_eq!(r.names.len(), 2);
    assert_eq!(r.names[1].name, "Документ.txt");
    assert_eq!(r.names[1].parent, 5);
}

#[test]
fn rejects_broken_and_unused_records() {
    let mut b = file(5, "a", 3);
    b[SECTOR - 2] ^= 0xFF;
    assert!(parse(&mut b, SECTOR).is_none(), "сектор не дописан");
    let mut b = record(0, 0, &[file_name(5, "deleted", 1)]);
    assert!(parse(&mut b, SECTOR).is_none(), "запись свободна");
    let mut b = vec![0u8; REC];
    assert!(parse(&mut b, SECTOR).is_none());
}

#[test]
fn nonresident_size_only_from_first_extent() {
    let runs = [0x11, 0x10, 0x20]; // 16 кластеров с кластера 32
    let mut b = record(
        0,
        1,
        &[file_name(5, "big.iso", 1), nonresident_data(0, 9_000_000_000, &runs)],
    );
    assert_eq!(parse(&mut b, SECTOR).unwrap().size, Some(9_000_000_000));
    let mut b = record(77, 1, &[nonresident_data(16, 123, &runs)]);
    let r = parse(&mut b, SECTOR).unwrap();
    assert_eq!(r.base, 77);
    assert_eq!(r.size, None);
}

#[test]
fn decodes_data_runs() {
    // +100 кластеров с 0x1000; затем 8 кластеров на 0x100 назад; затем дыра в 4 кластера.
    let runs = [0x21, 100, 0x00, 0x10, 0x21, 8, 0x00, 0xFF, 0x01, 4];
    let a = nonresident_data(0, 0, &runs);
    let r = data_runs(&a).unwrap();
    assert_eq!(r, vec![(Some(0x1000), 100), (Some(0x1000 - 0x100), 8), (None, 4)]);
    let mut b = record(0, 1, &[file_name(5, "$MFT", 3), a]);
    assert_eq!(record_data_runs(&mut b, SECTOR).unwrap().len(), 3);
}

#[test]
fn reparse_surrogate_is_link() {
    let tag = 0xA000_0003u32.to_le_bytes(); // точка соединения
    let mut b = record(
        0,
        3,
        &[file_name(5, "Мои документы", 1), resident(AT_REPARSE_POINT, &tag, "")],
    );
    assert!(parse(&mut b, SECTOR).unwrap().link);
    let cloud = 0x9000_001Au32.to_le_bytes(); // файл OneDrive — не ссылка
    let mut b = record(
        0,
        1,
        &[file_name(5, "photo.jpg", 1), resident(AT_REPARSE_POINT, &cloud, "")],
    );
    assert!(!parse(&mut b, SECTOR).unwrap().link);
}

fn sample_volume() -> Volume {
    let mut v = Volume::with_capacity(64);
    let mut put = |no: u64, mut rec: Vec<u8>| {
        let r = parse(&mut rec, SECTOR).expect("запись");
        v.add(no, r);
    };
    put(5, dir(5, "."));
    put(0, file(5, "$MFT", 64));
    put(30, dir(5, "Users"));
    put(31, dir(30, "Mike"));
    put(32, file(31, "a.bin", 300));
    put(33, file(5, "root.txt", 50));
    // Жёсткая ссылка: два имени в разных папках — место считается один раз.
    put(
        34,
        record(
            0,
            1,
            &[
                file_name(31, "link1.dat", 1),
                file_name(5, "link2.dat", 1),
                resident(AT_DATA, &[0u8; 20], ""),
            ],
        ),
    );
    // Запись-продолжение: имя и размер лежат не в базовой записи.
    put(35, record(0, 1, &[std_info(1_700_000_000)]));
    put(
        40,
        record(
            35,
            1,
            &[file_name(31, "ext.vhdx", 1), nonresident_data(0, 1000, &[0x11, 1, 1])],
        ),
    );
    // Точка соединения: внутрь не заходим.
    put(
        36,
        record(
            0,
            3,
            &[
                file_name(31, "Junction", 1),
                resident(AT_REPARSE_POINT, &0xA000_0003u32.to_le_bytes(), ""),
            ],
        ),
    );
    put(
        37,
        record(
            0,
            1,
            &[
                file_name(36, "inside-junction.bin", 1),
                nonresident_data(0, 999, &[0x11, 1, 2]),
            ],
        ),
    );
    v
}

#[test]
fn builds_volume_tree() {
    let v = sample_volume();
    let t = v.build(Path::new("C:\\"), &[], ScanStats::default()).unwrap();
    assert!(t.stats.mft);
    assert_eq!(t.size(Tree::ROOT), 64 + 300 + 50 + 20 + 1000);
    let names: Vec<&str> = t.children(Tree::ROOT).map(|c| t.name(c)).collect();
    assert_eq!(names, ["Users", "$MFT", "root.txt"]);
    let users = t.children(Tree::ROOT).next().unwrap();
    let mike = t.children(users).next().unwrap();
    let in_mike: Vec<&str> = t.children(mike).map(|c| t.name(c)).collect();
    assert_eq!(in_mike, ["ext.vhdx", "a.bin", "link1.dat", "Junction"]);
    let junction = t.children(mike).last().unwrap();
    assert!(t.is_link(junction) && !t.has_children(junction));
    assert_eq!(t.files(Tree::ROOT), 5);
}

#[test]
fn builds_subfolder_case_insensitive() {
    let v = sample_volume();
    let rel = vec!["users".to_string(), "MIKE".to_string()];
    let t = v
        .build(Path::new("C:\\Users\\Mike"), &rel, ScanStats::default())
        .unwrap();
    assert_eq!(t.size(Tree::ROOT), 300 + 20 + 1000);
    assert_eq!(t.name(Tree::ROOT), "C:\\Users\\Mike");
    assert!(v
        .build(Path::new("C:\\nope"), &["nope".into()], ScanStats::default())
        .is_none());
    // В точку соединения не заходим даже как в корень.
    let rel = vec!["Users".into(), "Mike".into(), "Junction".into()];
    assert!(v.build(Path::new("x"), &rel, ScanStats::default()).is_none());
}

#[test]
fn splits_volume_path() {
    if cfg!(windows) {
        let (l, rel) = split_volume(Path::new(r"c:\Users\Mike")).unwrap();
        assert_eq!(l, 'C');
        assert_eq!(rel, ["Users", "Mike"]);
        assert!(split_volume(Path::new(r"\\server\share\x")).is_none());
        assert!(crate::diskmap::uses_mft(Path::new(r"C:\")));
        assert!(crate::diskmap::uses_mft(Path::new(r"C:\Users\Mike")));
        assert!(!crate::diskmap::uses_mft(Path::new(
            r"C:\Users\Mike\AppData\Local\Temp"
        )));
    } else {
        assert!(split_volume(Path::new("/home")).is_none());
    }
}

/// На Windows с правами администратора (CI): MFT и обычный обход дают одно и то же.
#[cfg(windows)]
#[test]
#[ignore]
fn mft_matches_walk() {
    let t = tempfile::tempdir().unwrap();
    for d in 0..20 {
        let dir = t.path().join(format!("папка {d}"));
        std::fs::create_dir_all(dir.join("вложенная")).unwrap();
        for f in 0..30 {
            std::fs::write(dir.join(format!("f{f}.bin")), vec![1u8; d * 100 + f]).unwrap();
        }
        std::fs::write(dir.join("вложенная").join("big.dat"), vec![2u8; 70_000]).unwrap();
    }
    let counters = Counters {
        files: AtomicU64::new(0),
        dirs: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        current: Mutex::new(String::new()),
    };
    let root = std::fs::canonicalize(t.path()).unwrap();
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    let t0 = Instant::now();
    let Some(m) = scan_volume(&root, &AtomicBool::new(false), &counters, true) else {
        println!("MFT недоступна (нет прав администратора?) — пропуск");
        return;
    };
    println!("MFT: весь том за {:?}", t0.elapsed());
    let w = crate::diskmap::scan(&root, 4, &AtomicBool::new(false)).unwrap();
    assert!(m.stats.mft);
    assert_eq!(m.stats.files, w.stats.files);
    assert_eq!(m.stats.dirs, w.stats.dirs);
    assert_eq!(m.size(Tree::ROOT), w.size(Tree::ROOT));
    let big = m.find(&root.join("папка 7").join("вложенная").join("big.dat")).unwrap();
    assert_eq!(m.size(big), 70_000);
}
