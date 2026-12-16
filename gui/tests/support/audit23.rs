use super::*;
type Sample = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);
pub(super) const DATA: [Sample; 19] = [
    ("A-Title", "TIT2", Some("  Old  "), Some("  New  ")),
    ("B-Album", "TALB", Some("  Old  "), Some("  New  ")),
    ("C-Lines", "TIT2", Some("\r\nOld\n"), Some("\r\nNew\n")),
    ("D-AlbumLines", "TALB", Some("\nOld\r"), Some("\nNew\r")),
    (
        "E-Nbsp",
        "TIT2",
        Some("\u{a0}Old\u{a0}"),
        Some("\u{a0}New\u{a0}"),
    ),
    ("F-Inner", "TIT2", Some("One\nOld"), Some("One\nNew")),
    ("G-Unicode", "TIT2", Some("Old"), Some(" Café ")),
    ("H-Plain", "TALB", Some("Old"), Some("New")),
    ("I-Batch", "TALB", Some("\nOld\r"), Some("\nNew\r")),
    ("J-Batch", "TALB", Some("\nOld\r"), Some("\nNew\r")),
    ("K-Comment", "COMM", None, None),
    ("L-Lyrics", "USLT", None, None),
    ("M-Composer", "TCOM", None, None),
    ("N-Genre", "TCON", None, None),
    ("O-EraseComposer", "TCOM", None, None),
    ("P-EraseGenre", "TCON", None, None),
    ("Q-Cancel", "COMM", None, None),
    ("R-Remove", "COMM", Some("Saved"), None),
    ("S-Add", "USLT", None, Some("Draft")),
];

fn frames(i: usize, after: bool) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let (_, k, from, to) = DATA[i];
    let keep = if i < 10 { "TPE1" } else { "TIT2" };
    let mut out = vec![(keep.to_owned(), [0, 0], text_utf8("Keep"))];
    if let Some(v) = if after { to } else { from } {
        let content = if matches!(k, "COMM" | "USLT") {
            format!("und\0{v}")
        } else {
            v.to_owned()
        };
        out.push((k.to_owned(), [0, 0], text_utf8(&content)));
    }
    out.sort();
    out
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
            && (stable || DATA[i].2 != DATA[i].3);
        eprintln!("[disk23] {} ok={ok} stable={stable} {got:?}", DATA[i].0);
        if !ok {
            count += 1;
        }
    }
    count
}

pub(super) fn prepare_editor(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    let cyrillic = [0, 0xd2, 0xe5, 0xf1, 0xf2];
    let many = (0..48).map(|i| {
        let payload = [format!("\0engNote {i}\0").as_bytes(), &cyrillic[1..]].concat();
        make_v24_frame("COMM", [0, 0], &payload)
    }).collect::<Vec<_>>();
    [
        ("T-Guard", make_v24_tag(&[make_v24_frame("TIT2", [0x40, 0], &text_utf8("Keep"))])),
        ("Legacy", make_v23_tag(&[make_v23_frame("TALB", [0, 0], b"\0Old album")])),
        ("Reading", make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &cyrillic)])),
        ("Conflict", make_v24_tag(&[
            make_v24_frame("TPE1", [0, 0], &text_utf8("Alpha")),
            make_v24_frame("TPE1", [0, 0], &text_utf8("Beta")),
        ])),
        ("Long", make_v24_tag(&many)),
    ].into_iter().map(|(name, tag)| {
        StructureCase::write(dir.join(format!("{name}.mp3")), [tag, sample_mp3_audio()].concat())
    }).collect()
}

pub(super) fn check_review_write(case: &StructureCase) {
    let mut frames = read_raw_v24_frames(&case.path);
    frames.sort();
    assert_eq!(frames, [
        ("TIT2".into(), [0, 0], text_utf8("Тест")),
        ("USLT".into(), [0, 0], text_utf8("und\0Draft")),
    ]);
    assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
}
