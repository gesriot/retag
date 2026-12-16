use super::*;

fn records(i: usize) -> Vec<(&'static str, &'static [u8], &'static str)> {
    match i {
        0 => vec![("COMM", b"und", ""), ("COMM", b"\0\0\0", "")],
        1 => vec![("USLT", b"   ", ""), ("USLT", b"und", "")],
        2 => vec![("COMM", b"\0\0\0", "")],
        3 => vec![("USLT", b"und", "Archive"), ("USLT", b"   ", "Archive")],
        4 => vec![("USLT", b"e1g", "")],
        5 => vec![("COMM", b"XXX", ""), ("USLT", b"XXX", "")],
        6 => vec![("USLT", b"rus", ""), ("USLT", b"eng", "")],
        7 => vec![("COMM", b"und", ""), ("COMM", b"und", "Archive")],
        _ => unreachable!(),
    }
}

fn payload(language: &[u8], desc: &str) -> Vec<u8> {
    [b"\x03".as_slice(), language, desc.as_bytes(), b"\0Same"].concat()
}

fn mp3(frames: &[Vec<u8>]) -> Vec<u8> {
    [make_v24_tag(frames), sample_mp3_audio()].concat()
}

pub(super) fn reader(external: bool) -> Vec<u8> {
    let mut content = b"\x03eng\x02\x01Track\0START-A ".to_vec();
    content.extend("Привет! 🎵 ".repeat(1000).bytes());
    content.extend([b"\0".as_slice(), &42u32.to_be_bytes(), b"END-A\0", &99u32.to_be_bytes()].concat());
    let frame_id = if external {
        let len = content.len();
        content = b"demo.local\0EXTERNAL-B".to_vec();
        content.resize(len, b'-');
        "PRIV"
    } else { "SYLT" };
    mp3(&[make_v24_frame("TALB", [0,0], b"\x03Keep"), make_v24_frame(frame_id, [0,0], &content)])
}

pub(super) fn pages(last: u8) -> Vec<u8> {
    let mut logical = vec![b'P'; 131_077];
    logical[0..2].copy_from_slice(&[0xff,0xe1]);
    *logical.last_mut().unwrap() = last;
    let mut encoded = encode_synchsafe(logical.len() as u32).to_vec();
    encoded.extend_from_slice(&[0xff,0x00]);
    encoded.extend_from_slice(&logical[1..]);
    mp3(&[make_v24_frame("XABC", [0,3], &encoded)])
}

pub(super) fn prepare(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let mut cases = Vec::new();
    for (i, name) in ["A","B","C","D","E","F","G","H"].iter().enumerate() {
        let mut frames = vec![make_v24_frame("TALB", [0,0], b"\x03Keep")];
        frames.extend(records(i).into_iter().map(|(id, lang, desc)| make_v24_frame(id, [0,0], &payload(lang, desc))));
        cases.push(StructureCase::write(root.join(format!("{name}.mp3")), mp3(&frames)));
    }
    cases.push(StructureCase::write(root.join("Reader.mp3"), reader(false)));
    cases.push(StructureCase::write(root.join("Pages.mp3"), pages(b'Z')));
    cases
}

pub(super) fn check(cases: &[StructureCase], resolved: bool) {
    for (i, case) in cases[..8].iter().enumerate() {
        if i < 5 && !resolved { case.assert_intact(); continue; }
        let mut expected = vec![("TALB".to_owned(), [0,0], b"\x03Changed".to_vec())];
        expected.extend(records(i).into_iter().filter(|(_,lang,_)| lang.iter().all(u8::is_ascii_alphabetic))
            .map(|(id, lang, desc)| (id.to_owned(), [0,0], payload(lang, desc))));
        let mut disk = read_raw_v24_frames(&case.path);
        expected.sort();
        disk.sort();
        assert_eq!(disk, expected, "{}", case.path.display());
        let bytes = fs::read(&case.path).unwrap();
        let tag_end = 10 + bytes[6..10].iter().fold(0, |acc, &b| (acc << 7) | usize::from(b));
        assert_eq!(&bytes[tag_end..], sample_mp3_audio());
    }
}
