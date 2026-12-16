use super::*;

const KEYS: [&str; 4] = ["TPE1", "TCOM", "TCON", "TPE1"];
pub(super) fn file(i: usize, saved: bool) -> Vec<u8> {
    let first = ["  Cafe\u{301}\n  ", "AC/DC; X, Y", "Jazz\0", ""][i];
    let value = if i == 3 {
        b"\0\xd2\xe5\0Old".to_vec()
    } else {
        format!("\x03{first}\0{}", if saved { "Changed" } else { "Old" }).into_bytes()
    };
    let frames = [
        make_v24_frame("TALB", [0, 0], b"\x03Keep"),
        make_v24_frame(KEYS[i], [0, 0], &value),
    ];
    [make_v24_tag(&frames), sample_mp3_audio()].concat()
}
pub(super) fn prepare(dir: &Path) -> Vec<StructureCase> {
    fs::create_dir(dir).unwrap();
    (0..4)
        .map(|i| StructureCase::write(dir.join(format!("{i}.mp3")), file(i, false)))
        .collect()
}
pub(super) fn verify(dir: &Path, cases: &[StructureCase]) {
    cases[3].assert_intact();
    for (i, case) in cases[..3].iter().enumerate() {
        let path = dir.join("expected18.bin");
        fs::write(&path, file(i, true)).unwrap();
        let mut expected = read_raw_v24_frames(&path);
        let mut actual = read_raw_v24_frames(&case.path);
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected);
        let bytes = fs::read(&case.path).unwrap();
        let end = 10
            + bytes[6..10]
                .iter()
                .fold(0, |n, &b| (n << 7) | usize::from(b));
        assert_eq!(&bytes[end..], sample_mp3_audio());
    }
}
