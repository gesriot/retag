use super::*;

const KEYS: [&str; 5] = ["TPE1", "TCOM", "TPE1", "TCON", "TCOM"];

fn file(index: usize, stage: usize) -> Vec<u8> {
    let album = if stage > 0 && index != 2 {
        "Outside"
    } else {
        "Keep"
    };
    let key = KEYS[index];
    let frames = if index != 3 && stage < 2 || index == 4 {
        let text: &[u8] = match index {
            2 => b"\0One / \xd2\xe5\xf1\xf2",
            4 if stage > 0 => b"\0New / Other",
            _ => b"\0One / Two",
        };
        make_v23_tag(&[
            make_v23_frame("TALB", [0, 0], &[b"\0", album.as_bytes()].concat()),
            make_v23_frame(key, [0, 0], text),
        ])
    } else {
        let value = match (index, stage) {
            (0, _) => "Changed\0Two",
            (1, _) => "Two",
            (2, _) => "Changed\0Тест",
            (3, 0) => "Two\0One",
            (3, 1) => "Different",
            (3, _) => "Different\0First\0Second",
            _ => unreachable!(),
        };
        make_v24_tag(&[
            make_v24_frame("TALB", [0, 0], &text_utf8(album)),
            make_v24_frame(key, [0, 0], &text_utf8(value)),
        ])
    };
    [frames, sample_mp3_audio()].concat()
}

pub(super) fn prepare(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    (0..KEYS.len())
        .map(|i| StructureCase::write(dir.join(format!("Lists-{i}.mp3")), file(i, 0)))
        .collect()
}

pub(super) fn replace(cases: &mut [StructureCase]) {
    for (i, case) in cases.iter_mut().enumerate().filter(|(i, _)| *i != 2) {
        case.assert_intact();
        let temp = case.path.with_extension("external");
        let bytes = file(i, 1);
        fs::write(&temp, &bytes).unwrap();
        fs::rename(temp, &case.path).unwrap();
        *case = StructureCase {
            path: case.path.clone(),
            original: bytes,
            inode: fs::metadata(&case.path).unwrap().ino(),
            mtime: fs::metadata(&case.path).unwrap().modified().unwrap(),
        };
    }
}

pub(super) fn verify(dir: &Path, cases: &[StructureCase]) {
    cases[4].assert_intact();
    for (i, case) in cases[..4].iter().enumerate() {
        let expected_path = dir.join("reference19.bin");
        fs::write(&expected_path, file(i, 2)).unwrap();
        let mut got = read_raw_v24_frames(&case.path);
        let mut want = read_raw_v24_frames(&expected_path);
        got.sort();
        want.sort();
        assert_eq!(got, want, "{}", case.path.display());
        assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
    }
}
