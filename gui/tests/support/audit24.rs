use super::*;
pub(super) const DATA: [(&str, &str, &str); 26] = [
    ("A-Title", "  Old  ", "  New  "),
    ("B-Title", "  Old  ", "  New  "),
    (
        "C-Breaks",
        "Alpha\0\r\nOld\n\0Last",
        "Alpha\0\r\nNew\n\0Last",
    ),
    (
        "D-Breaks",
        "Alpha\0\r\nOld\n\0Last",
        "Alpha\0\r\nNew\n\0Last",
    ),
    ("E-Add", "  Keep  \0Old", "  Keep  \0Old\0 New "),
    ("F-Add", "  Keep  \0Old", "  Keep  \0Old\0 New "),
    ("G-Plain", "Alpha\0Beta", "Alpha\0Beta\0New"),
    ("H-Plain", "Alpha\0Beta", "Alpha\0Beta\0New"),
    ("I-Spaces", "  Old  ", "  New  "),
    (
        "J-Breaks",
        "Alpha\0\r\nOld\n\0Last",
        "Alpha\0\r\nNew\n\0Last",
    ),
    ("K-First", "\u{a0}Keep\u{a0}\0Old", "\u{a0}Keep\u{a0}\0New"),
    ("L-Second", "\u{a0}Keep\u{a0}\0Old", "\u{a0}Keep\u{a0}\0New"),
    ("M-Delete", "One\0  Other  \0Two", "  Other  \0Two"),
    ("N-Delete", "One\0  Other  \0Two", "  Other  \0Two"),
    ("O-Empty", "Alpha\0\0Old", "Alpha\0\0New"),
    ("P-Empty", "Alpha\0\0Old", "Alpha\0\0New"),
    ("Q-Stable", "  Alpha  \0\0Old", "  Alpha  \0\0Old"),
    ("R-Stable", "  Alpha  \0\0Old", "  Alpha  \0\0Old"),
    ("S-Mixed", "Left", " Café "),
    ("T-Mixed", "Right", " Café "),
    ("U-Return", "Alpha\0Beta", "Alpha\0Beta"),
    ("V-Return", "Alpha\0Beta", "Alpha\0Beta"),
    ("W-Flag", "Alpha\0Beta", "Alpha\0Beta"),
    ("X-Flag", "Alpha\0Beta", "Alpha\0Beta"),
    ("Y-Form", "Cafe\u{301}\0Old", "Cafe\u{301}\0New"),
    ("Z-Form", "Cafe\u{301}\0Old", "Cafe\u{301}\0New"),
];

fn frames(i: usize, after: bool) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let (_, from, to) = DATA[i];
    let flag = if matches!(i, 22 | 23) { 0x40 } else { 0 };
    vec![
        ("TALB".into(), [0, 0], text_utf8("Keep")),
        (
            "TPE1".into(),
            [flag, 0],
            text_utf8(if after { to } else { from }),
        ),
    ]
}
pub(super) fn prepare(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    DATA.iter()
        .enumerate()
        .map(|(i, (n, ..))| {
            let parts = frames(i, false)
                .into_iter()
                .map(|(k, f, p)| make_v24_frame(&k, f, &p))
                .collect::<Vec<_>>();
            StructureCase::write(
                dir.join(format!("{n}.mp3")),
                [make_v24_tag(&parts), sample_mp3_audio()].concat(),
            )
        })
        .collect()
}
pub(super) fn check(cases: &[StructureCase]) -> usize {
    let mut count = 0;
    for (i, c) in cases.iter().enumerate() {
        let b = fs::read(&c.path).unwrap();
        let mut got = read_raw_v24_frames(&c.path);
        got.sort();
        let m = fs::metadata(&c.path).unwrap();
        let stable = b == c.original && m.ino() == c.inode && m.modified().unwrap() == c.mtime;
        let ok = got == frames(i, true)
            && b.ends_with(&sample_mp3_audio())
            && (stable || DATA[i].1 != DATA[i].2);
        eprintln!("[disk24] {} ok={ok} stable={stable} {got:?}", DATA[i].0);
        if !ok {
            count += 1;
        }
    }
    count
}

pub(super) fn risk(dir: &Path) -> Vec<StructureCase> {
    let mut cases = audit21::prepare(dir);
    cases.truncate(8);
    let frame = |k: &str, v: &str| make_v24_frame(k, [0, 0], &text_utf8(v));
    // In this test Alpha must be first, so it appears as a common value.
    let tag = make_v24_tag(&[
        frame("TALB", "Keep"),
        frame("TPE1", "Alpha"),
        frame("TPE1", "Beta"),
    ]);
    cases[4] = StructureCase::write(cases[4].path.clone(), [tag, sample_mp3_audio()].concat());
    for (name, key, first, second) in [
        ("A-Album", "TALB", "Alpha", Some("Beta")),
        ("B-Album", "TALB", "Alpha", None),
        ("C-Year", "TDRC", "2020", Some("2021")),
        ("D-Year", "TDRC", "2020", None),
        ("E-Disc", "TPOS", "1/3", Some("2/3")),
        ("F-Disc", "TPOS", "1/3", None),
        ("G-Control", "TALB", "Alpha", None),
        ("H-Control", "TALB", "Alpha", None),
    ] {
        let mut parts = vec![frame("TIT2", "Keep"), frame(key, first)];
        if let Some(value) = second {
            parts.push(frame(key, value));
        }
        cases.push(StructureCase::write(
            dir.join(format!("Field-{name}.mp3")),
            [make_v24_tag(&parts), sample_mp3_audio()].concat(),
        ));
    }
    cases
}
