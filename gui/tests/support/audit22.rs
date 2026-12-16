use super::*;

pub(super) const DATA: [(&str, &str, &str, u8); 19] = [
    ("A-Title", "TIT2", "One\r\nTwo\0Three", 0),
    ("B-Album", "TALB", "Line\nBreak", 0),
    ("C-Flag", "TIT2", "Hi\rThere", 64),
    ("D-Artist", "TPE1", "First\nLast\0Old", 0),
    ("E-Accent", "TPE1", "Café\0Old", 0),
    ("F-Single", "TIT2", "\n", 0),
    ("G-Stable", "TPE1", "Café\0Old", 0),
    ("H-Other", "TIT2", "One\nTwo", 0),
    ("I-Changed", "TIT2", "Before", 0),
    ("J-Comment", "COMM", "Guard", 64),
    ("K-Lyrics", "USLT", "Guard", 32),
    ("L-Plain", "COMM", "Hello", 0),
    ("M-Accent", "USLT", "Café", 0),
    ("N-Windows", "COMM", "One\r\nTwo", 0),
    ("O-Mac", "USLT", "One\rTwo", 0),
    ("P-Composer", "TCOM", "Café\0Old", 0),
    ("Q-Genre", "TCON", "Café\0Old", 0),
    ("R-Control", "COMM", "One\nTwo", 0),
    ("S-Change", "USLT", "Before", 0),
];

fn frames(i: usize, after: bool) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let (_, k, v, f) = DATA[i];
    let val = if after && matches!(i, 8 | 18) {
        "Changed"
    } else {
        v
    };
    let mut out = vec![];
    let content = if matches!(k, "COMM" | "USLT") {
        format!("und\0{val}")
    } else {
        val.to_owned()
    };
    out.push((k.to_owned(), [f, 0], text_utf8(&content)));
    if k != "TALB" {
        out.push((
            "TALB".into(),
            [0, 0],
            text_utf8(if after && i == 7 { "Changed" } else { "Keep" }),
        ))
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
            && (stable || matches!(i, 7 | 8 | 18));
        eprintln!("[disk22] {} ok={ok} stable={stable} {got:?}", DATA[i].0);
        if !ok {
            count += 1;
        }
    }
    count
}

pub(super) fn selection_cases(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    ["A", "B", "C"]
        .into_iter()
        .map(|name| {
            let tag = make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &text_utf8("Before"))]);
            StructureCase::write(
                dir.join(format!("Rapid-{name}.mp3")),
                [tag, sample_mp3_audio()].concat(),
            )
        })
        .collect()
}

pub(super) fn check_title(case: &StructureCase, title: &str) {
    let frames = read_raw_v24_frames(&case.path);
    assert_eq!(frames, [("TIT2".into(), [0, 0], text_utf8(title))]);
    assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
}
