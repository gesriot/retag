use super::*;

const KEYS: [&str; 9] = [
    "TCOM", "TCON", "TCOM", "TCOM", "TCON", "TCOM", "TPE1", "TCOM", "TCON",
];

fn frames(index: usize, stage: usize) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let value = match (index, stage) {
        (5, 0) => Some("Original"),
        (0..=4, 0) | (5, _) => None,
        (6..=8, 0) => Some("Old\0Old"),
        (3, 2..) => Some("First\0Second"),
        (6, 3) => Some("Old\0Extra\0New\0Draft"),
        (7, 3) => Some("Old\0Extra\0Draft"),
        (8, 3) => Some("New\0Extra\0Old"),
        (6..=8, _) => Some("Old\0Extra\0Old"),
        _ => Some("External"),
    };
    let frame = |key: &str, text| (key.to_owned(), [0, 0], text_utf8(text));
    let mut frames = vec![frame("TALB", if stage == 0 { "Keep" } else { "Outside" })];
    if let Some(value) = value {
        frames.push(frame(KEYS[index], value));
    }
    frames
}

fn file(index: usize, stage: usize) -> Vec<u8> {
    let tag = make_v24_tag(
        &frames(index, stage)
            .iter()
            .map(|(key, flags, payload)| make_v24_frame(key, *flags, payload))
            .collect::<Vec<_>>(),
    );
    [tag, sample_mp3_audio()].concat()
}

pub(super) fn replace(cases: &mut [StructureCase]) {
    for (index, case) in cases.iter_mut().enumerate() {
        case.assert_intact();
        let temp = case.path.with_extension("external");
        let original = file(index, 1);
        fs::write(&temp, &original).unwrap();
        fs::rename(temp, &case.path).unwrap();
        let metadata = fs::metadata(&case.path).unwrap();
        *case = StructureCase {
            path: case.path.clone(),
            original,
            inode: metadata.ino(),
            mtime: metadata.modified().unwrap(),
        };
    }
}

pub(super) fn prepare(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    (0..KEYS.len())
        .map(|i| StructureCase::write(dir.join(format!("Fields-{i}.mp3")), file(i, 0)))
        .collect()
}

pub(super) fn verify(cases: &[StructureCase], stage: usize) {
    for (i, case) in cases.iter().enumerate() {
        if i == 3 && stage >= 2 || i >= 6 && stage == 3 {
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
