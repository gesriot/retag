//! Binary fixture builders for comprehensive T1–T10 acceptance tests.

#![allow(dead_code)]

pub mod form;

use retag::mpeg::make_valid_mp3_frames;
use retag::tags::id3v2::{apply_unsync, encode_synchsafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

pub struct TempTestDir {
    pub path: PathBuf,
}

impl TempTestDir {
    pub fn new(prefix: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("retag-test-{prefix}-{pid}-{id}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn sample_mp3_audio() -> Vec<u8> {
    make_valid_mp3_frames(6)
}

pub fn sample_jpeg() -> Vec<u8> {
    sample_jpeg_with_luma(80, false)
}

pub fn sample_jpeg_with_luma(luma: u8, progressive: bool) -> Vec<u8> {
    let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_GRAYSCALE);
    encoder.set_fastest_defaults();
    encoder.set_size(16, 16);
    if progressive {
        encoder.set_progressive_mode();
    }
    let mut output = encoder.start_compress(Vec::new()).unwrap();
    output.write_scanlines(&[luma; 16 * 16]).unwrap();
    output.finish().unwrap()
}

pub fn sample_png() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut output = encoder.write_header().unwrap();
    output.write_image_data(&[40, 80, 160, 128]).unwrap();
    output.finish().unwrap();
    bytes
}

pub fn make_id3v1(
    title: &[u8],
    artist: &[u8],
    album: &[u8],
    year: &[u8],
    comment: &[u8],
    track: Option<u8>,
    genre: u8,
    pad_byte: u8,
) -> Vec<u8> {
    let mut tag = vec![pad_byte; 128];
    tag[0..3].copy_from_slice(b"TAG");
    let copy_field = |dst: &mut [u8], src: &[u8]| {
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
    };
    copy_field(&mut tag[3..33], title);
    copy_field(&mut tag[33..63], artist);
    copy_field(&mut tag[63..93], album);
    copy_field(&mut tag[93..97], year);
    if let Some(tr) = track {
        copy_field(&mut tag[97..125], comment);
        tag[125] = 0x00;
        tag[126] = tr;
    } else {
        copy_field(&mut tag[97..127], comment);
    }
    tag[127] = genre;
    tag
}

pub fn make_v22_frame(id3: &str, payload: &[u8]) -> Vec<u8> {
    assert_eq!(id3.len(), 3);
    let mut f = Vec::new();
    f.extend_from_slice(id3.as_bytes());
    let len = payload.len() as u32;
    f.push(((len >> 16) & 0xFF) as u8);
    f.push(((len >> 8) & 0xFF) as u8);
    f.push((len & 0xFF) as u8);
    f.extend_from_slice(payload);
    f
}

pub fn make_v22_tag(frames: &[Vec<u8>], unsync: bool) -> Vec<u8> {
    let mut body = Vec::new();
    for f in frames {
        body.extend_from_slice(f);
    }
    let body = if unsync { apply_unsync(&body) } else { body };
    let mut tag = Vec::new();
    tag.extend_from_slice(b"ID3");
    tag.push(2);
    tag.push(0);
    tag.push(if unsync { 0x80 } else { 0 });
    tag.extend_from_slice(&encode_synchsafe(body.len() as u32));
    tag.extend_from_slice(&body);
    tag
}

pub fn make_v23_frame(id4: &str, flags: [u8; 2], payload: &[u8]) -> Vec<u8> {
    assert_eq!(id4.len(), 4);
    let mut f = Vec::new();
    f.extend_from_slice(id4.as_bytes());
    f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    f.extend_from_slice(&flags);
    f.extend_from_slice(payload);
    f
}

pub fn make_v23_tag(frames: &[Vec<u8>], unsync: bool, ext_header: bool, padding: usize) -> Vec<u8> {
    let mut body = Vec::new();
    if ext_header {
        // v2.3 extended header: size=6 (4 bytes), flags=0 (2 bytes), padding_size (4 bytes)
        body.extend_from_slice(&6u32.to_be_bytes());
        body.extend_from_slice(&[0u8; 2]);
        body.extend_from_slice(&(padding as u32).to_be_bytes());
    }
    for f in frames {
        body.extend_from_slice(f);
    }
    body.extend(std::iter::repeat_n(0u8, padding));
    let body = if unsync { apply_unsync(&body) } else { body };
    let mut flags = 0u8;
    if unsync {
        flags |= 0x80;
    }
    if ext_header {
        flags |= 0x40;
    }
    let mut tag = Vec::new();
    tag.extend_from_slice(b"ID3");
    tag.push(3);
    tag.push(0);
    tag.push(flags);
    tag.extend_from_slice(&encode_synchsafe(body.len() as u32));
    tag.extend_from_slice(&body);
    tag
}

pub fn make_v24_frame(id4: &str, flags: [u8; 2], payload: &[u8]) -> Vec<u8> {
    assert_eq!(id4.len(), 4);
    let mut f = Vec::new();
    f.extend_from_slice(id4.as_bytes());
    f.extend_from_slice(&encode_synchsafe(payload.len() as u32));
    f.extend_from_slice(&flags);
    f.extend_from_slice(payload);
    f
}

pub fn make_v24_tag(
    frames: &[Vec<u8>],
    unsync_header_flag: bool,
    ext_header: bool,
    footer: bool,
    padding: usize,
) -> Vec<u8> {
    let mut body = Vec::new();
    if ext_header {
        // Minimal v2.4 extended header: synchsafe size = 6, num_flag_bytes = 1, flags = 0
        body.extend_from_slice(&encode_synchsafe(6));
        body.push(1);
        body.push(0);
    }
    for f in frames {
        body.extend_from_slice(f);
    }
    if !footer {
        body.extend(std::iter::repeat_n(0u8, padding));
    }
    let mut flags = 0u8;
    if unsync_header_flag {
        flags |= 0x80;
    }
    if ext_header {
        flags |= 0x40;
    }
    if footer {
        flags |= 0x10;
    }
    let sz = encode_synchsafe(body.len() as u32);
    let mut tag = Vec::new();
    tag.extend_from_slice(b"ID3");
    tag.push(4);
    tag.push(0);
    tag.push(flags);
    tag.extend_from_slice(&sz);
    tag.extend_from_slice(&body);
    if footer {
        tag.extend_from_slice(b"3DI");
        tag.push(4);
        tag.push(0);
        tag.push(flags);
        tag.extend_from_slice(&sz);
    }
    tag
}

pub fn text_payload_utf8(s: &str) -> Vec<u8> {
    let mut p = vec![3u8];
    p.extend_from_slice(s.as_bytes());
    p
}

pub fn text_payload_utf8_multi(vals: &[&str]) -> Vec<u8> {
    let mut p = vec![3u8];
    for (i, s) in vals.iter().enumerate() {
        if i > 0 {
            p.push(0);
        }
        p.extend_from_slice(s.as_bytes());
    }
    p
}

pub fn text_payload_latin1(bytes: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8];
    p.extend_from_slice(bytes);
    p
}

pub fn text_payload_utf16_le(s: &str) -> Vec<u8> {
    let mut p = vec![1u8, 0xFF, 0xFE];
    for u in s.encode_utf16() {
        p.extend_from_slice(&u.to_le_bytes());
    }
    p
}

pub fn comm_payload_utf8(lang: &str, desc: &str, text: &str) -> Vec<u8> {
    let mut p = vec![3u8];
    p.extend_from_slice(lang.as_bytes());
    p.extend_from_slice(desc.as_bytes());
    p.push(0);
    p.extend_from_slice(text.as_bytes());
    p
}

pub fn apic_payload_utf8(mime: &str, pic_type: u8, desc: &str, img: &[u8]) -> Vec<u8> {
    let mut p = vec![3u8];
    p.extend_from_slice(mime.as_bytes());
    p.push(0);
    p.push(pic_type);
    p.extend_from_slice(desc.as_bytes());
    p.push(0);
    p.extend_from_slice(img);
    p
}

pub fn txxx_payload_utf8(desc: &str, val: &str) -> Vec<u8> {
    let mut p = vec![3u8];
    p.extend_from_slice(desc.as_bytes());
    p.push(0);
    p.extend_from_slice(val.as_bytes());
    p
}

pub fn cp1251_bytes(s: &str) -> Vec<u8> {
    encoding_rs::WINDOWS_1251.encode(s).0.into_owned()
}

pub fn write_and_add_one(
    dir: &TempTestDir,
    name: &str,
    bytes: &[u8],
) -> (PathBuf, retag::workspace::Workspace, u64) {
    let p = dir.write_file(name, bytes);
    let mut ws = retag::workspace::Workspace::new();
    let rep = ws.add_files(&[p.clone()]);
    assert_eq!(rep.added_ids.len(), 1, "failed to add {name}: {rep:?}");
    let id = rep.added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();
    (p, ws, id)
}

pub fn save_and_verify_ok(ws: &mut retag::workspace::Workspace, id: u64) {
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert!(
        plan.not_ready_ids.is_empty(),
        "not ready: {:?}",
        plan.not_ready_reasons
    );
    let rep = ws.execute_save_plan(&plan, None);
    assert!(rep.errors.is_empty(), "save errors: {:?}", rep.errors);
    assert!(rep.skipped.is_empty(), "skipped: {:?}", rep.skipped);
    assert!(
        rep.unsupported.is_empty(),
        "unsupported: {:?}",
        rep.unsupported
    );
}

pub fn read_file_bytes(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}
