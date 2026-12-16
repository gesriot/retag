use super::*;

pub(super) const NAMES: [&str; 19] = [
    "A-Shape",
    "B-Shape",
    "C-Legacy",
    "D-Literal",
    "E-Duplicate",
    "F-Single",
    "G-Left",
    "H-Right",
    "I-Left",
    "J-Right",
    "K-Title",
    "L-Album",
    "M-Flag",
    "N-Track",
    "O-Disc",
    "P-Year",
    "Q-Artist",
    "R-Changed",
    "S-Other",
];

fn frames(index: usize, stage: usize) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let text = |id: &str, value| (id.to_owned(), [0, 0], text_utf8(value));
    let mut frames = vec![text(
        "TALB",
        if index == 18 && stage >= 2 {
            "Changed"
        } else if (6..=7).contains(&index) && stage > 0 {
            "Outside"
        } else {
            "Keep"
        },
    )];
    let row = match (index, stage) {
        (0..=1, _) => text("TPE1", "  Cafe\u{301}  \0\0Old"),
        (2, 3) => text("TPE1", "Тест\0Old"),
        (2, _) => ("TPE1".into(), [0, 0], b"\0\xd2\xe5\xf1\xf2\0Old".to_vec()),
        (3, _) => text("TPE1", "Òåñò\0Old"),
        (4, 3) => text("TPE1", "Beta"),
        (4..=5, _) => {
            if index == 4 {
                frames.push(text("TPE1", "Beta"));
            }
            text("TPE1", "Alpha")
        }
        (6..=7, 0) => text("TPE1", "Old\0Old"),
        (6, 3) => text("TPE1", "Old\0Extra\0Old\0Draft-G"),
        (7, 3) => text("TPE1", "Old\0Extra\0Old\0Draft-H"),
        (6..=7, _) => text("TPE1", "Old\0Extra\0Old"),
        (8..=9, 0..=1) => text("TPE1", "Alpha\0Beta"),
        (8..=9, _) => text("TPE1", "Alpha\0Beta\0New"),
        (10 | 18, _) => text("TIT2", "One\0Two"),
        (11, _) => {
            frames.clear();
            text("TALB", "One\0Two")
        }
        (12, _) => ("TIT2".into(), [0x40, 0], text_utf8("Guard")),
        (13, _) => text("TRCK", "003/012"),
        (14, _) => text("TPOS", "02/04"),
        (15, _) => text("TDRC", "2020-04-02"),
        (16, _) => text("TPE1", "Left\0Right"),
        (17, 0..=1) => text("TIT2", "One"),
        (17, _) => text("TIT2", "Changed"),
        _ => unreachable!(),
    };
    frames.push(row);
    frames
}

fn file(index: usize, stage: usize) -> Vec<u8> {
    let parts: Vec<_> = frames(index, stage)
        .into_iter()
        .map(|(key, flags, payload)| make_v24_frame(&key, flags, &payload))
        .collect();
    [make_v24_tag(&parts), sample_mp3_audio()].concat()
}

pub(super) fn prepare(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| StructureCase::write(dir.join(format!("{name}.mp3")), file(i, 0)))
        .collect()
}

pub(super) fn replace(cases: &mut [StructureCase]) {
    for i in 6..=7 {
        let case = &mut cases[i];
        case.assert_intact();
        let temp = case.path.with_extension("outside");
        let bytes = file(i, 1);
        fs::write(&temp, &bytes).unwrap();
        fs::rename(&temp, &case.path).unwrap();
        let metadata = fs::metadata(&case.path).unwrap();
        case.original = bytes;
        case.inode = metadata.ino();
        case.mtime = metadata.modified().unwrap();
    }
}

pub(super) fn verify(cases: &[StructureCase], stage: usize) {
    for (i, case) in cases.iter().enumerate() {
        let changed = matches!(i, 8 | 9 | 17 | 18) || stage == 3 && matches!(i, 2 | 4 | 6 | 7);
        if changed {
            let mut got = read_raw_v24_frames(&case.path);
            let mut want = frames(i, stage);
            got.sort();
            want.sort();
            assert_eq!(got, want, "{}", case.path.display());
            assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
        } else {
            case.assert_intact();
        }
    }
}
