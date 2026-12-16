use super::*;

pub(super) const LINES: [&str; 5] = ["\nAlpha", "\n\nBeta\nGamma", "Delta", "\n", "e\u{301}"];
pub(super) const SUFFIX: &str = "\n\n Кириллица 🎵 \"<&> \n\n";
fn record(id: &str, language: &str, desc: &str, text: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &[b"\x03".as_slice(), language.as_bytes(), desc.as_bytes(), b"\0", text.as_bytes()].concat())
}

pub(super) fn file(i: usize, stage: usize) -> Vec<u8> {
    let kind = if [1,3,7].contains(&i) { "USLT" } else { "COMM" };
    let mut frames = vec![make_v24_frame("TALB", [0,0], if i < 6 && stage > 0 { b"\x03Outside" } else { b"\x03Keep" })];
    if i < 6 {
        let desc = [" ","\u{a0}"," "," ","Archive","Archive"][i];
        if stage == 0 {
            let (d,v) = if [0,1,4].contains(&i) { (desc,"Named") } else { ("","Original") };
            frames.push(record(kind,"und",d,v));
        } else if [0,1,4].contains(&i) {
            frames.push(record(kind,"und","",if stage == 3 && i == 1 { "Draft" } else { "External" }));
        } else if i == 2 {
            frames.push(record(kind,"und",desc,"Renamed"));
            if stage == 3 { frames.push(record(kind,"und","","Draft")); }
        } else {
            frames.push(record(kind,"und","",if stage == 1 { "Original" } else { "Draft" }));
            frames.push(record(kind,"und",desc,"Named"));
        }
    } else if i < 11 {
        if stage == 0 { frames.push(record(kind,"und","",LINES[i-6])); }
        else if i != 8 {
            let source = if i == 10 { "é" } else { LINES[i-6] };
            frames.push(record(kind,"und","",&format!("{source}{SUFFIX}")));
        }
        frames.push(record(kind,"eng","","e\u{301}"));
    } else if stage != 0 {
        frames.push(record("COMM","und","",SUFFIX));
        frames.push(record("USLT","und","","\n"));
    }
    [make_v24_tag(&frames), sample_mp3_audio()].concat()
}

pub(super) fn prepare(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    (0..12).map(|i| StructureCase::write(root.join(format!("{}.mp3", (b'A'+i as u8) as char)), file(i,0))).collect()
}

pub(super) fn verify(root: &Path, cases: &[StructureCase], indices: std::ops::Range<usize>, stage: usize) {
    for i in indices {
        let c = &cases[i];
        if stage == 0 || (i < 6 && ([0,4].contains(&i) || (stage == 2 && [1,2].contains(&i)))) {
            c.assert_intact();
        } else {
            let reference = root.join("reference.bin");
            fs::write(&reference, file(i,stage)).unwrap();
            let mut actual = read_raw_v24_frames(&c.path);
            let mut expected = read_raw_v24_frames(&reference);
            actual.sort();
            expected.sort();
            assert_eq!(actual, expected, "{}", c.path.display());
            let bytes = fs::read(&c.path).unwrap();
            let end = 10 + bytes[6..10].iter().fold(0, |a,&b| (a<<7) | usize::from(b));
            assert_eq!(&bytes[end..], sample_mp3_audio());
        }
    }
}
