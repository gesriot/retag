//! Autonomous reproducible end-to-end test driving the REAL macOS `tao` + `wry` WKWebView
//! with genuine bidirectional IPC (`window.ipc.postMessage` <-> `handle_ipc_raw` <-> `evaluate_script`).
//!
//! Uses ONLY synthetic MP3 files generated in a temporary directory (zero dependency on private files
//! in `dist/`!). Runs with `harness = false` directly on macOS's main thread.
//!
//! Covers:
//! 1. Empty window visual rules (title "Retag", 15.5px header without second "Retag", center drop zone only)
//! 2. Drag highlight, mixed folder+file drop deduplication, subfolder modal OFF by default, cancel/confirm
//! 3. Non-overlapping toasts verified via `document.elementFromPoint` at exact center of `#btnSave`
//! 4. Batch empty/whitespace Replace protection (album/year/disc/artists) preserving individual values
//! 5. 4-file synthetic batch edit + 2 artists (+ blank row) + autonumber `01/4`–`04/4` + 1-click save + Unchanged 2nd save
//! 6. Responsive 900x600 & 1220x780 table alignment + Light & Dark macOS appearance check
//! 7. Rapid <5ms single-file Title+Album input + immediate Save; batch group switch without cross-group leak
//! 8. Real Cmd+E / Additional Metadata: empty `+ Композитор` writes nothing, `+ Жанр` auto-commits on "Готово",
//!    live `updateSummary` preserves active typing, Cmd+S never bypasses open Summary, Cmd+Q `unsavedSave`
//!    works while Summary is open including unsaved drafts outside the current selection!
//! 9. Encodings (CP1251), conflicts, checkboxes, "Разделить по /", both reload modes + ReloadMismatch UI
//!    buttons, and T4 read-only "Оставить исходное значение" vs "Исключить кадр"
//! 10. Full-clear server token security (forged token rejected, edit invalidates token, valid token writes P0)
//!     + busy bar "Остановить" clickable OVER open Summary (`elementFromPoint`)
//! 11. Disk Inspector (Cmd+I) single-only enforcement + XABC DLI logical payload ("Hello" = 5 bytes!) + clean close
//! 12. T9 scenarios in real WKWebView: 100 clean (1 click), 100 mixed (95 ready + 5 unconfirmed CP1251 in 2 clicks),
//!     95 ready + 5 input errors (`13/12` / `202я`), 0 ready needing decision, P0 cancel, close blocked after partial write!
//! 13. Task 03 Focus & Escape restoration on 4 files: click row -> Cmd+I -> Close -> Cmd+A -> Cmd+E -> Escape,
//!     Cmd+A inside input selects text only, Escape safely closes Unsaved & Full-Clear without confirming!
//! 14. Task 03 Synthetic single-file `before.bin` probe (1-click Album edit preserving multi-value TDRC,
//!     multi-value TXXX ReplayGain, and read-only TSSE with exact trailing NUL + flags)
//! 15. Task 03 8-file group (`date`, `gain`, `sync`, `people`, `music`, `title`, `count`, `control`):
//!     partial save writes 3 cleanly, skips 5 with unchanged bytes/mtime/drafts, then choosing candidate #1
//!     for all 5 conflicts writes candidate #1 on disk and reopens cleanly!
//! 16. Task 03 Full T9 typical 100-file group per spec lines 1060-1083 saved in <= 2 clicks through 1 Summary!
//! 17. Task 07 known and ambiguous tag damage, raw inspection, partial save, and guarded removal.
//! 18. Task 08 ID3v1 field damage, confirmed tail layouts, selective encoding, and guarded removal after reload.
//! 19. Task 09 source-bound exclusions, stale review actions, guarded edits, and partial saves.

#[path = "../../tests/common/form.rs"]
mod form_driver;
use form_driver::{FormField, FormTestExt};

use retag::encoding::sha256_hex;
use retag::model::{FieldEdit, LastOperation};
use retag::tags::id3v2::{ParsedFrameContent, encode_synchsafe};
use retag::tags::scan_mp3_file;
use retag::workspace::{Workspace, read_new_picture};
use retag_gui::app::{
    AppState, UserEvent, handle_retagimg_request, handle_user_event, push_sync, ui_html,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Window, WindowBuilder};
use wry::{WebContext, WebView, WebViewBuilder};

#[path = "../../tests/common/audit15_images.rs"]
mod audit15_images;
#[path = "support/audit16.rs"]
mod audit16;
#[path = "support/audit17.rs"]
mod audit17;
#[path = "support/audit18.rs"]
mod audit18;
#[path = "support/audit19.rs"]
mod audit19;
#[path = "support/audit20.rs"]
mod audit20;
#[path = "support/audit21.rs"]
mod audit21;
#[path = "support/audit22.rs"]
mod audit22;
#[path = "support/audit23.rs"]
mod audit23;
#[path = "support/audit24.rs"]
mod audit24;
#[path = "support/snapshot.rs"]
mod snapshot;

// ============================================================================
// Synthetic MP3 & ID3v2 Builders (100% self-contained, zero external files)
// ============================================================================

fn sample_mp3_audio() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    for (i, b) in frame[4..].iter_mut().enumerate() {
        *b = ((i * 31 + 7) & 0xFF) as u8;
    }
    let mut out = Vec::with_capacity(417 * 3);
    for _ in 0..3 {
        out.extend_from_slice(&frame);
    }
    out
}

fn make_v24_frame(id: &str, flags: [u8; 2], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(id.as_bytes());
    out.extend_from_slice(&encode_synchsafe(payload.len() as u32));
    out.extend_from_slice(&flags);
    out.extend_from_slice(payload);
    out
}

fn make_v23_frame(id: &str, flags: [u8; 2], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(id.as_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&flags);
    out.extend_from_slice(payload);
    out
}

fn make_v24_tag(frames: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = frames.iter().flat_map(|f| f.iter().copied()).collect();
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(b"ID3\x04\x00\x00");
    out.extend_from_slice(&encode_synchsafe(body.len() as u32));
    out.extend_from_slice(&body);
    out
}

fn make_v23_tag(frames: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = frames.iter().flat_map(|f| f.iter().copied()).collect();
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(b"ID3\x03\x00\x00");
    out.extend_from_slice(&encode_synchsafe(body.len() as u32));
    out.extend_from_slice(&body);
    out
}

fn text_utf8(s: &str) -> Vec<u8> {
    let mut p = vec![0x03];
    p.extend_from_slice(s.as_bytes());
    p
}

fn text_utf16_le(s: &str) -> Vec<u8> {
    let mut p = vec![0x01, 0xFF, 0xFE];
    for u in s.encode_utf16() {
        p.extend_from_slice(&u.to_le_bytes());
    }
    p
}

fn make_id3v1_block(
    title: &[u8],
    artist: &[u8],
    album: &[u8],
    year: &[u8],
    comment: &[u8],
    track_v11: Option<u8>,
    genre: u8,
) -> Vec<u8> {
    let mut tag = vec![0u8; 128];
    tag[0..3].copy_from_slice(b"TAG");
    let put = |dst: &mut [u8], src: &[u8]| {
        let n = dst.len().min(src.len());
        dst[..n].copy_from_slice(&src[..n]);
    };
    put(&mut tag[3..33], title);
    put(&mut tag[33..63], artist);
    put(&mut tag[63..93], album);
    put(&mut tag[93..97], year);
    put(&mut tag[97..127], comment);
    if let Some(tr) = track_v11 {
        tag[125] = 0;
        tag[126] = tr;
    }
    tag[127] = genre;
    tag
}

fn make_sylt_utf8_payload(lang: &str, desc: &str, entries: &[(&str, u32)]) -> Vec<u8> {
    let mut p = vec![0x03];
    p.extend_from_slice(lang.as_bytes());
    p.push(0x02); // ms
    p.push(0x01); // lyrics
    p.extend_from_slice(desc.as_bytes());
    p.push(0);
    for (txt, ts) in entries {
        p.extend_from_slice(txt.as_bytes());
        p.push(0);
        p.extend_from_slice(&ts.to_be_bytes());
    }
    p
}

fn make_sylt_utf16_payload(lang: &str, desc: &str, entries: &[(&str, u32)]) -> Vec<u8> {
    let mut p = vec![0x01];
    p.extend_from_slice(lang.as_bytes());
    p.push(0x02); // ms
    p.push(0x01); // lyrics
    p.extend_from_slice(&[0xFF, 0xFE]);
    for u in desc.encode_utf16() {
        p.extend_from_slice(&u.to_le_bytes());
    }
    p.extend_from_slice(&[0, 0]);
    for (txt, ts) in entries {
        p.extend_from_slice(&[0xFF, 0xFE]);
        for u in txt.encode_utf16() {
            p.extend_from_slice(&u.to_le_bytes());
        }
        p.extend_from_slice(&[0, 0]);
        p.extend_from_slice(&ts.to_be_bytes());
    }
    p
}

fn read_raw_v24_frames(p: &Path) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let data = fs::read(p).expect("read mp3");
    assert!(data.len() >= 10 && &data[0..3] == b"ID3" && data[3] == 4, "Expected ID3v2.4 in {}", p.display());
    let decode_ss = |b: &[u8]| -> usize {
        (((b[0] & 0x7F) as usize) << 21)
            | (((b[1] & 0x7F) as usize) << 14)
            | (((b[2] & 0x7F) as usize) << 7)
            | ((b[3] & 0x7F) as usize)
    };
    let tag_end = 10 + decode_ss(&data[6..10]);
    let mut pos = 10usize;
    let mut out = Vec::new();
    while pos + 10 <= tag_end && data[pos] != 0 {
        let id = String::from_utf8_lossy(&data[pos..pos + 4]).to_string();
        let sz = decode_ss(&data[pos + 4..pos + 8]);
        let flags = [data[pos + 8], data[pos + 9]];
        let payload = data[pos + 10..pos + 10 + sz].to_vec();
        out.push((id, flags, payload));
        pos += 10 + sz;
    }
    out
}

fn make_audit04_cases(root: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let text = |id, value| make_v24_frame(id, [0, 0], &text_utf8(value));
    let broken = make_v24_tag(&[
        text("TIT2", "Test"),
        make_v24_frame("TCON", [0, 0], b"\x03\xff"),
    ]);
    let audio = sample_mp3_audio();
    fs::create_dir(root).unwrap();
    let dates = make_v24_tag(&[text("TDRC", "2020\02021")]);
    let lists = make_v24_tag(&[
        text("TIT2", "A\0\0B"),
        text("TPE1", "A\0\0B"),
        text("TCON", "Ambient\0Jazz\0Ambient"),
    ]);
    [
        ("NoEdits", broken.clone()),
        ("BrokenGenre", broken),
        ("Audit04", lists),
        ("LiteralGenre", make_v24_tag(&[text("TCON", "((Live))")])),
        ("DoubleDate", [dates.as_slice(), dates.as_slice()].concat()),
    ]
    .into_iter()
    .map(|(name, mut bytes)| {
        bytes.extend_from_slice(&audio);
        let path = root.join(format!("{name}.mp3"));
        fs::write(&path, &bytes).unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        (path, bytes, mtime)
    })
    .collect()
}

fn make_audit05_cases(root: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let user_text = |body| make_v24_frame("TXXX", [0, 0], body);
    let audio = sample_mp3_audio();
    fs::create_dir(root).unwrap();
    [
        ("Split", [
            make_v24_tag(&[user_text(b"\0\xd2\xe5\xf1\xf2\0One")]),
            make_v24_tag(&[user_text("\x03Òåñò\0One".as_bytes())]),
        ].concat()),
        ("Keys", [
            make_v24_tag(&[user_text("\x03Тест\0One".as_bytes())]),
            make_v24_tag(&[user_text(b"\0\xd2\xe5\xf1\xf2\0Two")]),
        ].concat()),
        ("Links", make_v24_tag(&[
            make_v24_frame("TIT2", [0, 0], &text_utf8("Links")),
            make_v24_frame("WOAR", [0, 0], b"https://example.org/one\0\0https://example.org/two"),
        ])),
    ].into_iter().map(|(name, mut bytes)| {
        let path = root.join(format!("{name}.mp3"));
        bytes.extend_from_slice(&audio);
        fs::write(&path, &bytes).unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        (path, bytes, mtime)
    }).collect()
}

fn make_audit06_cases(root: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let text = |id, value| make_v24_frame(id, [0, 0], &text_utf8(value));
    let tag = |number, disc| make_v24_tag(&[text("TRCK", number), text("TPOS", disc)]);
    let ordinary = make_v24_tag(&[text("TCOM", "A")]);
    let protected = make_v24_tag(&[make_v24_frame("TCOM", [0x10, 0], b"\x03B")]);
    let flags = make_v24_tag(&[make_v24_frame("TIT2", [0x10, 0], b"\x03Test")]);
    fs::create_dir(root).unwrap();
    [
        ("A-Zero", tag("00/012", "1/2")),
        ("B-Conflict", [tag("3/12", "1/2"), tag("3/13", "1/2")].concat()),
        ("C-Valid", tag("03/012", "2/2")),
        ("CreditA", [ordinary.clone(), protected.clone()].concat()),
        ("CreditB", [protected, ordinary].concat()),
        ("Flags", flags),
    ].into_iter().map(|(name, mut bytes)| {
        let path = root.join(format!("{name}.mp3"));
        bytes.extend_from_slice(&sample_mp3_audio());
        fs::write(&path, &bytes).unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        (path, bytes, mtime)
    }).collect()
}

fn verify_audit06_frame(path: &Path, id: &str, flags: [u8; 2], value: &[u8]) {
    let frames = read_raw_v24_frames(path);
    let matches: Vec<_> = frames.iter().filter(|frame| frame.0 == id).collect();
    assert_eq!(matches.len(), 1, "{}: {id}", path.display());
    assert_eq!(matches[0].1, flags);
    assert_eq!(matches[0].2, value);
    assert!(fs::read(path).unwrap().ends_with(&sample_mp3_audio()));
}

struct StructureCase {
    path: PathBuf,
    original: Vec<u8>,
    inode: u64,
    mtime: SystemTime,
}

impl StructureCase {
    fn write(path: PathBuf, original: Vec<u8>) -> Self {
        fs::write(&path, &original).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        Self { path, original, inode: metadata.ino(), mtime: metadata.modified().unwrap() }
    }

    fn assert_intact(&self) {
        assert_eq!(fs::read(&self.path).unwrap(), self.original, "{:?}", self.path);
        let metadata = fs::metadata(&self.path).unwrap();
        assert_eq!(metadata.ino(), self.inode);
        assert_eq!(metadata.modified().unwrap(), self.mtime);
    }
}

fn make_audit07_cases(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let mut contradictory_ape = retag::tags::apev2::build_apev2_tag(&[], true);
    contradictory_ape[44..48].copy_from_slice(&449u32.to_le_bytes());
    [
        ("A-Extension", b"ID3\x04\0\x40\0\0\0\x0b\0\0\0\x0b\x01\x01\x04DATA".to_vec()),
        ("B-CRC", b"ID3\x03\0\xc0\0\0\0\x0a\0\0\0\x06\x80\0\0\0\0\0".to_vec()),
        ("C-Ape", contradictory_ape),
        ("D-Empty", make_v24_tag(&[])),
    ].into_iter().map(|(name, mut original)| {
        original.extend(sample_mp3_audio());
        StructureCase::write(root.join(format!("{name}.mp3")), original)
    }).collect()
}

fn audit08_tail_title() -> String {
    format!("TAG{}", "v".repeat(115))
}

fn make_audit08_cases(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let v1 = |title: &[u8], artist: &[u8]| make_id3v1_block(title, artist, b"", b"", b"", None, 255);
    let mut tail = make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &text_utf8(&audit08_tail_title()))]);
    tail[5] = 0x10;
    let descriptor = tail[3..10].to_vec();
    tail.extend_from_slice(b"3DI");
    tail.extend_from_slice(&descriptor);
    let mut artwork = [0; 96];
    artwork[..3].copy_from_slice(b"TAG");
    let ape = retag::tags::apev2::build_apev2_tag(&[("Artwork", &artwork, true)], false);
    let lyrics = retag::tags::lyrics3::build_lyrics3v2(&[b"LYR00113TAG".as_slice(), &[b'x'; 110]].concat());
    [
        ("A-Inside", v1(b"\0Hidden title", b"")),
        ("B-Artist", v1(b"", b"Alice\0Bob")),
        ("C-Title", tail),
        ("D-Ape", ape),
        ("E-Lyrics", lyrics),
        ("F-Encoding", v1(b"\xd2\xe5\xf1\xf2\xee\xe2\xe0\xff \xe7\xe0\xef\xe8\xf1\xfc", b"")),
    ].into_iter().map(|(name, tail)| {
        StructureCase::write(root.join(format!("{name}.mp3")), [sample_mp3_audio(), tail].concat())
    }).collect()
}

fn make_audit09_cases(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let title = |flags, value| make_v24_frame("TIT2", [flags, 0], &text_utf8(value));
    let comment = |value| {
        let mut payload = comm_utf8("eng", "", value);
        payload[0] = 0;
        make_v24_frame("COMM", [0x10, 0], &payload)
    };
    let album = make_v24_frame("TALB", [0, 0], b"\x03Keep");
    [
        ("A-Alter", title(0x40, "Alpha"), Some(title(0x40, "Beta"))),
        ("B-Comment", comment("Alpha"), Some(comment("Beta"))),
        ("C-Edit", title(0, "Alpha"), Some(title(0x10, "Beta"))),
        ("D-Protected", title(0x10, "Protected"), None),
    ].into_iter().map(|(name, first, second)| {
        let mut data = make_v24_tag(&[first, album.clone()]);
        if let Some(second) = second {
            data.extend(make_v24_tag(&[second]));
        }
        data.extend(sample_mp3_audio());
        StructureCase::write(root.join(format!("{name}.mp3")), data)
    }).collect()
}

const AUDIT09_REVIEW: &str = r#"
window.auditReviewHelpers = name => {
  const wait = async (test, label) => {
    const deadline = performance.now() + 3000;
    while (!test()) {
      if (performance.now() > deadline) throw new Error(name + ': ' + label);
      await new Promise(resolve => requestAnimationFrame(resolve));
    }
  };
  const key = key => document.dispatchEvent(new KeyboardEvent('keydown', {
    key, metaKey: key !== 'Escape', bubbles:true, cancelable:true
  }));
  const pick = async id => {
    probeSelect([id]);
    await wait(() => state.selectedIds.length === 1 && state.selectedIds[0] === id, 'selected ' + id);
  };
  const open = async (count, fileId) => {
    key('s');
    await wait(() => summaryData?.files.length === count &&
      (fileId == null || summaryData.files[0].id === fileId), 'summary for ' + (fileId ?? count));
  };
  const close = async () => {
    key('Escape');
    await wait(() => !summaryData, 'Escape closed summary');
  };
  const row = id => summaryData?.unsupportedItems.find(item => item.fileId === id);
  const choose = async (id, index) => {
    await wait(() => summaryData?.conflicts.some(item => item.fileId === id), 'source choices for ' + id);
    const conflict = summaryData.conflicts.find(item => item.fileId === id).conflict;
    [...document.getElementsByName('conf_' + id + '_' + conflict.id)][index].click();
    await wait(() => summaryData.conflicts.find(item => item.fileId === id)?.conflict.chosenIndex === index,
      'accepted source ' + index + ' for ' + id);
  };
  const toggle = id => {
    const issue = row(id);
    const tr = [...$('sumBody').querySelectorAll('tr')]
      .find(tr => tr.cells[0]?.textContent === issue.fileName && tr.querySelector('label.chk input'));
    tr.querySelector('label.chk input').click();
  };
  const set = (id, value) => {
    const input = $(id);
    input.focus();
    input.value = value;
    input.dispatchEvent(new Event('input', {bubbles:true}));
    input.blur();
  };
  const ready = id => summaryData.savePlan.readyToWriteIds.includes(id);
  const save = () => $('sumFoot').querySelector('.primary').click();
  const report = (tag, fields) => window.ipc.postMessage(JSON.stringify({__e2e:tag, ...fields}));
  return {wait,pick,open,close,choose,row,toggle,set,ready,save,report};
};
window.audit09Review = async ([a, b, c, d]) => {
  const helpers = auditReviewHelpers('Audit09');
  const {wait,pick,open,close,choose,row,toggle,set,ready,report} = helpers;
  window.audit09 = {a,b,c,d,...helpers};

  for (const id of [a, b]) {
    await pick(id);
    await open(1, id);
    await choose(id, 0);
    const alpha = row(id);
    if (!alpha.sourceLabel.includes('Alpha')) throw new Error('Audit09: Alpha source label');
    toggle(id);
    await wait(() => row(id)?.explicitlyExcluded && ready(id), 'Alpha excluded');
    if (id === b) {
      await close();
      await open(1, id);
      if (!row(id)?.explicitlyExcluded) throw new Error('Audit09: reopened Alpha exclusion');
    }
    await choose(id, 1);
    const beta = row(id);
    if (beta.explicitlyExcluded || !beta.sourceLabel.includes('Beta') || beta.reviewToken === alpha.reviewToken
        || !$('sumFoot').querySelector('.primary').disabled
        || $('sumBody').querySelector('summary').textContent.trim() !== 'Нерешённые вопросы 1') {
      throw new Error('Audit09: Beta must have one unresolved issue');
    }
    send({cmd:'setExtraIncluded',fileId:id,extraId:alpha.extraId,reviewToken:alpha.reviewToken,included:false});
    await close();
  }
  set('fAlbum', 'Черновик');
  await pick(c);
  await open(1, c);
  await choose(c, 0);
  await close();
  set('fTitle', 'Changed');
  selectAllRows();
  await wait(() => state.selectedIds.length === 4, 'selected whole group');
  await open(4);
  report('audit09GroupReady', {
    ready: summaryData.savePlan.readyToWriteIds,
    blocked: summaryData.savePlan.notReadyIds,
    questions: $('sumBody').querySelector('summary').textContent.trim(),
    unresolved: summaryData.unsupportedItems.filter(x => !x.explicitlyExcluded).length,
  });
};
"#;

fn make_audit10_cases(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let frame = |id, flags, value: &str| make_v23_frame(id, [flags, 0], &[&[0], value.as_bytes()].concat());
    let year = || frame("TYER", 0, "2020");
    let day = || frame("TDAT", 0, "0102");
    let time = || frame("TIME", 0, "1234");
    let protected = || frame("TYER", 0x20, "2020");
    let mut many = Vec::new();
    for i in 1..=28 {
        many.extend([
            frame("TYER", 0, &format!("{}", 2000 + i)),
            frame("TDAT", 0, &format!("{i:02}01")),
            frame("TIME", 0, &format!("12{i:02}")),
        ]);
    }
    [
        ("A-Day", vec![year(), frame("TDAT", 0x80, "0102"), frame("TDAT", 0x80, "0203")]),
        ("B-Time", vec![year(), day(), frame("TIME", 0x20, "1234"), frame("TIME", 0x20, "2145")]),
        ("C-Dup", vec![year(), protected(), day(), time()]),
        ("D-Flip", vec![protected(), year(), day(), time()]),
        ("E-Artist", vec![frame("TPE1", 0, "Alpha / Beta"), frame("TPE1", 0x20, "Other / Locked")]),
        ("F-Composer", vec![frame("TCOM", 0x20, "Other / Locked"), frame("TCOM", 0, "Alpha / Beta")]),
        ("G-Plain", vec![year(), day(), frame("TDAT", 0, "0203")]),
        ("H-Many", many),
        ("I-Clear", vec![protected(), day()]),
    ].into_iter().map(|(name, mut frames)| {
        if name != "I-Clear" {
            frames.insert(0, frame("TALB", 0, "Keep"));
        }
        StructureCase::write(root.join(format!("{name}.mp3")), [make_v23_tag(&frames), sample_mp3_audio()].concat())
    }).collect()
}

const AUDIT10_REVIEW: &str = r#"
window.audit10Review = async ([a,b,c,d,e,f,g,h,i]) => {
  const helpers = window.audit10 = auditReviewHelpers('Audit10');
  const {wait,pick,open,close,choose,row,toggle,ready,report} = helpers;
  Object.assign(helpers, {a,b,i});
  await pick(h);
  await open(1, h);
  const options = summaryData.conflicts.map(item => item.conflict.candidates.length);
  if (JSON.stringify(options) !== '[28,28,28]' || ready(h)) throw new Error('Audit10: date component choices');
  await close();
  await wait(() => $('fAlbum'), 'album field');
  const album = $('fAlbum');
  album.focus();
  const start = performance.now();
  album.value = 'Draft from ordinary input';
  album.dispatchEvent(new Event('input', { bubbles:true }));
  await wait(() => formTextTest('album') === 'Draft from ordinary input', 'album input acknowledged');
  const inputMs = await new Promise(resolve => requestAnimationFrame(() => resolve(performance.now() - start)));

  for (const [id, component, firstDate, secondDate] of [
    [a,'TDAT','2020-02-01','2020-03-02'],
    [b,'TIME','2020-02-01T12:34','2020-02-01T21:45'],
  ]) {
    await pick(id);
    await open(1, id);
    await choose(id, 0);
    const first = row(id);
    if (!first.reason.includes(firstDate) || !first.sourceLabel.includes(component)) throw new Error('Audit10: first source');
    toggle(id);
    await wait(() => row(id)?.explicitlyExcluded && ready(id), 'first date excluded');
    await close();
    await open(1, id);
    if (!row(id)?.explicitlyExcluded) throw new Error('Audit10: reopened date exclusion');
    await choose(id, 1);
    const second = row(id);
    if (!second.reason.includes(secondDate) || second.explicitlyExcluded || second.reviewToken === first.reviewToken
        || summaryData.files[0].decisionCount !== 1 || !$('sumFoot').querySelector('.primary').disabled) {
      throw new Error('Audit10: second date must require its own exclusion');
    }
    send({cmd:'setExtraIncluded',fileId:id,extraId:first.extraId,reviewToken:first.reviewToken,included:false});
    await close();
  }

  for (const id of [c,d]) {
    await pick(id);
    await open(1, id);
    if (!row(id)?.sourceLabel.includes('TYER') || !row(id)?.reason.includes('2020-02-01T12:34')
        || row(id)?.explicitlyExcluded || ready(id)) throw new Error('Audit10: duplicate protection');
    await close();
  }
  for (const [id, index] of [[e,0],[f,1]]) {
    await pick(id);
    await open(1, id);
    await choose(id, index);
    const preview = summaryData.slashItems.find(item => item.fileId === id);
    if (JSON.stringify(preview?.previewParts) !== '["Alpha","Beta"]') throw new Error('Audit10: split preview');
    await choose(id, 1 - index);
    send({cmd:'applySlashSplit',fileId:id,frameId:preview.frameId,reviewToken:preview.reviewToken});
    if (summaryData.slashItems.some(item => item.fileId === id)) throw new Error('Audit10: protected preview');
    await choose(id, index);
    const button = [...$('sumBody').querySelectorAll('button')].find(button => button.textContent === 'Разделить по /');
    button.closest('details').open = true;
    button.click();
    await wait(() => !summaryData.slashItems.length, 'split applied');
    await close();
  }
  await pick(g);
  await open(1, g);
  await choose(g, 1);
  await close();
  probeSelect([a,b,c,d,e,f,g]);
  await wait(() => state.selectedIds.length === 7, 'seven files selected');
  await open(7);
  report('audit10GroupReady', {
    ready: summaryData.savePlan.readyToWriteIds,
    blocked: summaryData.savePlan.notReadyIds,
    questions: summaryData.files.reduce((count, row) => count + row.decisionCount, 0),
    options, inputMs,
  });
};
"#;

fn make_audit11_cases(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let legacy = |id, value: &str, flags| make_v23_frame(id, [flags, 0], &[&[0], value.as_bytes()].concat());
    let old = |mut frames: Vec<Vec<u8>>| {
        frames.insert(0, legacy("TALB", "Keep", 0));
        [make_v23_tag(&frames), sample_mp3_audio()].concat()
    };
    let iso = |date: &str| {
        [make_v24_tag(&[
            make_v24_frame("TALB", [0, 0], b"\x03Keep"),
            make_v24_frame("TDRC", [0, 0], &text_utf8(date)),
        ]), sample_mp3_audio()].concat()
    };
    let v1 = |year: &[u8]| make_id3v1_block(b"", b"", b"", year, b"", None, 255);
    [
        ("A-Artist", old(vec![legacy("TPE1", "One / Two", 0x80)])),
        ("B-Outside", [old(vec![legacy("TPE1", "One / Two", 0x40)]), v1(b"")].concat()),
        ("C-Composer", old(vec![legacy("TCOM", "One / Two", 0x80)])),
        ("D-Multi", old(vec![
            legacy("TYER", "2020", 0), legacy("TYER", "2021", 0),
            legacy("TDAT", "0102", 0), legacy("TDAT", "0203", 0),
            legacy("TIME", "1234", 0),
        ])),
        ("E-Broken", iso("2020-01-02\0bad\02021-03-04")),
        ("F-Priority", [iso("2022-04-03"), v1(b"n/a")].concat()),
        ("G-Input", old(vec![])),
        ("H-Plain", old(vec![legacy("TPE1", "One / Two", 0)])),
    ].into_iter().map(|(name, data)| StructureCase::write(root.join(format!("{name}.mp3")), data)).collect()
}

const AUDIT11_REVIEW: &str = r#"
window.audit11Review = async (ids) => {
  const [a,b,c,d,e,f,g,h] = ids;
  const helpers = window.audit11 = auditReviewHelpers('Audit11');
  const {wait,pick,open,close,choose,row,set,ready,report} = helpers;
  Object.assign(helpers, {ids,a,b,c,g});

  if ($('reportModal').classList.contains('on')) {
    document.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true, cancelable:true}));
    await wait(() => !$('reportModal').classList.contains('on'), 'previous report dismissed');
  }
  for (const [id, flag] of [[a,'tag-alter'], [b,'file-alter'], [c,'tag-alter']]) {
    await pick(id);
    await open(1, id);
    if (summaryData.slashItems.length || !row(id)?.reason.includes(flag) || ready(id)
        || summaryData.files[0].decisionCount !== 1 || !$('sumFoot').querySelector('.primary').disabled) {
      throw new Error('Audit11: restricted slash row');
    }
    await close();
  }

  await pick(d);
  set('fYear', '202x');
  await wait(() => state.inspector.single?.inputErrors.some(x => x.field === 'year'), 'invalid year alongside pending source');
  await pick(h);
  await pick(d);
  if ($('fYear').value !== '202x' || !$('fYear').classList.contains('invalid')) throw new Error('Audit11: invalid draft after switching');
  set('fYear', '2024');
  await wait(() => formTextTest('year') === '2024' && !state.inspector.single.inputErrors.length, 'valid manual year');
  await pick(h);
  await pick(d);
  if ($('fYear').value !== '2024') throw new Error('Audit11: valid draft after switching');
  await open(1, d);
  const changes = summaryData.basicChanges[0]?.summary;
  if (!changes?.includes('2024') || !changes.includes('ожидается выбор TDAT') || changes.includes('очищена')
      || summaryData.conflicts.length !== 1 || !summaryData.conflicts[0].conflict.id.endsWith(':TDAT')) {
    throw new Error('Audit11: pending TDAT with manual year');
  }
  await close();
  if ($('fYear').value !== '2024') throw new Error('Audit11: draft after closing summary');
  await open(1, d);
  await choose(d, 1);
  if (!ready(d)) throw new Error('Audit11: year and day are resolved');
  await close();

  await pick(e);
  await open(1, e);
  const conflict = summaryData.conflicts[0]?.conflict;
  if (summaryData.files[0].decisionCount !== 1 || summaryData.conflicts.length !== 1
      || !conflict.id.startsWith('date-parts:') || !conflict.candidates[1].valuePreview.includes('значение 3')) {
    throw new Error('Audit11: one positional choice');
  }
  await choose(e, 1);
  if (!ready(e)) throw new Error('Audit11: repaired date must be ready');
  await close();

  await pick(g);
  set('fYear', '2024-05-06');
  await wait(() => state.inspector.single?.inputErrors.some(x => x.field === 'year'), 'full manual date rejected');
  await pick(h);
  await open(1, h);
  const split = summaryData.slashItems[0];
  if (JSON.stringify(split?.previewParts) !== '["One","Two"]') throw new Error('Audit11: ordinary slash preview');
  [...$('sumBody').querySelectorAll('button')].find(button => button.textContent === 'Разделить по /').click();
  await wait(() => summaryData.slashItems.length === 0, 'ordinary split applied');
  await close();
  probeSelect(ids);
  await wait(() => state.selectedIds.length === 8, 'eight files selected');
  await open(8);
  const priority = summaryData.nonBlockingConflicts.find(row => row.fileId === f)?.conflict;
  if (priority?.blocking !== false || !ready(f) || !priority.candidates.some(candidate => candidate.isId3v1 && candidate.valuePreview.includes('n/a'))) {
    throw new Error('Audit11: priority of valid ID3v2');
  }
  if ($('sumBody').querySelector('summary').textContent.trim() !== 'Нерешённые вопросы 3') {
    throw new Error('Audit11: non-blocking alternative counted as a question');
  }
  report('audit11GroupReady', {ready:summaryData.savePlan.readyToWriteIds, blocked:summaryData.savePlan.notReadyIds});
};
"#;

fn make_audit12_cases(root: &Path, return_year: bool) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let album = || make_v24_frame("TALB", [0, 0], b"\x03Keep");
    let date = |flags| make_v24_frame("TDRC", [flags, 0], b"\x032020-03-02T12:34");
    let outer = || make_id3v1_block(b"", b"", b"", b"2020", b"", None, 255);
    let modern = |mut frames: Vec<Vec<u8>>| {
        frames.insert(0, album());
        [make_v24_tag(&frames), sample_mp3_audio()].concat()
    };
    let old = |id, s: &str| make_v23_frame(id, [0, 0], &[b"\0".as_slice(), s.as_bytes()].concat());
    let legacy_date = |year: Option<&str>| {
        let mut frames = vec![old("TALB", "Keep"), old("TDAT", "2902"), old("TIME", "1345")];
        if let Some(year) = year {
            frames.push(old("TYER", year));
        }
        [make_v23_tag(&frames), sample_mp3_audio()].concat()
    };
    let literal = |id| make_v24_frame(id, [0, 0], &text_utf8("Òåñò"));
    let cp = b"\0\xd2\xe5\xf1\xf2";
    let mut cases = vec![
        ("A-Tag", [modern(vec![date(0x40)]), outer()].concat()),
        ("B-Outside", [modern(vec![date(0x20)]), outer()].concat()),
        ("C-Flag", modern(vec![date(0x20)])),
    ];
    if !return_year {
        cases.extend([
            ("D-ReadOnly", modern(vec![date(0x10)])),
            ("E-NoYear", legacy_date(None)),
            ("F-Leap", legacy_date(Some("2021"))),
            ("G-Title", modern(vec![literal("TIT2"), make_v24_frame("TIT2", [0, 0], cp)])),
            ("H-Artist", [make_v24_tag(&[album(), literal("TPE1")]),
                make_v23_tag(&[make_v23_frame("TPE1", [0, 0], cp)]), sample_mp3_audio()].concat()),
            ("I-Reverse", modern(vec![make_v24_frame("TIT2", [0, 0], cp), literal("TIT2")])),
            ("J-Plain", modern(vec![date(0)])),
        ]);
    }
    cases.into_iter().map(|(name, data)| StructureCase::write(root.join(format!("{name}.mp3")), data)).collect()
}

const AUDIT12_REVIEW: &str = r#"
window.audit12Review = async ids => {
  const [a,b,c,d,e,f,g,h,i,j] = ids;
  const helpers = window.audit12 = auditReviewHelpers('Audit12');
  const {wait,pick,open,close,row,set,ready,report} = helpers;
  Object.assign(helpers, {ids,a,b,d,g,h,i});
  if ($('reportModal').classList.contains('on')) {
    document.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true, cancelable:true}));
    await wait(() => !$('reportModal').classList.contains('on'), 'previous report dismissed');
  }
  for (const [id, flag] of [[a,'tag-alter'],[b,'file-alter']]) {
    await pick(id);
    if ($('fYear').value !== '2020' || state.inspector.single.restrictedSourceDate !== '2020-03-02T12:34') {
      throw new Error('Audit12: source date and year must be visible');
    }
    await open(1, id);
    if (!row(id)?.reason.includes(flag) || ready(id)) throw new Error('Audit12: initial date restriction');
    await close();
  }
  for (const id of [a,b,c,d,e,f,j]) {
    await pick(id);
    set('fYear', '2024');
    await wait(() => formTextTest('year') === '2024', 'draft year shown');
    if ([e,f].includes(id) && state.inspector.single.fullDate !== '2024-02-29T13:45') {
      throw new Error('Audit12: repaired leap date');
    }
  }
  await pick(g);
  await open(1, g);
  if (summaryData.encodingItems.length !== 1 || ready(g) || !$('sumFoot').querySelector('.primary').disabled) {
    throw new Error('Audit12: ordinary Cmd+S must stop pending encoding');
  }
  await close();
  probeSelect(ids);
  await wait(() => state.selectedIds.length === 10, 'group selected');
  await open(10);
  if ([a,b,d].some(id => !row(id)?.reason.includes('2020-03-02T12:34')
         || row(id).explicitlyExcluded || summaryData.files.find(x => x.id === id).decisionCount !== 1)) {
    throw new Error('Audit12: partial year change must keep one restriction');
  }
  for (const id of [g,h,i]) {
    const encoding = summaryData.encodingItems.find(x => x.fileId === id)?.item;
    if (!encoding?.analysis.options.some(o => o.encoding === 'windows1251' && o.decoded === 'Тест')
        || encoding.confirmed) throw new Error('Audit12: source values remain undecided');
  }
  report('audit12GroupReady', {ready:summaryData.savePlan.readyToWriteIds, blocked:summaryData.savePlan.notReadyIds});
};
"#;

const AUDIT04_CMD_S: &str = "document.dispatchEvent(new KeyboardEvent('keydown', {key:'s',metaKey:true,bubbles:true,cancelable:true}))";

fn audit13_reload_tag(album: &str, id: &str) -> Vec<u8> {
    [make_v23_tag(&[
        make_v23_frame("TALB", [0, 0], &[b"\0".as_slice(), album.as_bytes()].concat()),
        make_v23_frame(id, [0, 0], b"\0One / Two"),
    ]), sample_mp3_audio()].concat()
}

fn make_audit13_cases(root: &Path) -> Vec<StructureCase> {
    fs::create_dir(root).unwrap();
    let album = || make_v24_frame("TALB", [0, 0], b"\x03Keep");
    let legacy = |id, value: &str, flags| make_v23_frame(id, [flags, 0], &[b"\0".as_slice(), value.as_bytes()].concat());
    let day = || make_v23_tag(&[legacy("TYER", "2020", 0), legacy("TDAT", "0203", 0)]);
    let timed = || make_v23_tag(&[legacy("TYER", "2021", 0), legacy("TDAT", "0203", 0), legacy("TIME", "2145", 0)]);
    let modern = |frames| [make_v24_tag(frames), sample_mp3_audio()].concat();
    let cp = b"\0Mix\0\xd2\xe5\xf1\xf2\0Guitar\0Sam";
    let literal = |id, role| make_v24_frame(id, [0, 0], &text_utf8(&format!("{role}\0Òåñò\0Guitar\0Sam")));
    let cases = [
        ("A-People", modern(&[album(), literal("TIPL", "Mix"), make_v24_frame("TIPL", [0, 0], cp)])),
        ("B-Musician", modern(&[album(), literal("TMCL", "Mix"), make_v24_frame("TMCL", [0, 0], cp)])),
        ("C-OldPeople", [make_v24_tag(&[album(), literal("TIPL", "Mix")]),
            make_v23_tag(&[make_v23_frame("IPLS", [0, 0], cp)]), sample_mp3_audio()].concat()),
        ("D-Reverse", modern(&[album(), make_v24_frame("TIPL", [0, 0], cp), literal("TIPL", "Mix")])),
        ("E-Day", [day(), timed(), sample_mp3_audio()].concat()),
        ("F-Flipped", [timed(), day(), sample_mp3_audio()].concat()),
        ("G-Modern", modern(&[album(), make_v24_frame("TDRC", [0, 0], b"\x032020-03-02"),
            make_v24_frame("TDRC", [0, 0], b"\x032021-03-02T21:45")])),
        ("H-Guard", [make_v23_tag(&[legacy("TYER", "2020", 0), legacy("TYER", "2021", 0x20),
            legacy("TDAT", "0203", 0)]), sample_mp3_audio()].concat()),
        ("I-Artist", audit13_reload_tag("Keep", "TPE1")),
        ("J-Composer", audit13_reload_tag("Keep", "TCOM")),
    ];
    cases.into_iter().map(|(name, data)| StructureCase::write(root.join(format!("{name}.mp3")), data)).collect()
}

const AUDIT13_REVIEW: &str = r#"
window.audit13Main = async (ids) => {
  const h = window.audit13 = auditReviewHelpers('Audit13');
  const {wait,pick,open,close,set,choose,ready,save} = h;
  await pick(ids[0]);
  await open(1, ids[0]);
  const item = summaryData.encodingItems[0]?.item;
  if (!item || !item.fieldLabel.includes('пара 1 · имя') || ready(ids[0])
      || !$('sumFoot').querySelector('.primary').disabled) throw new Error('Audit13: A must require reading');
  await close();
  for (const id of ids.slice(4)) {
    await pick(id);
    await open(1, id);
    const conflict = summaryData.conflicts.find(row => row.fileId === id).conflict;
    const day = conflict.candidates.find(candidate => candidate.valuePreview === '2020-03-02');
    await choose(id, day.index);
    await close();
    await wait(() => state.inspector.single?.fullDate === '2020-03-02', 'original chosen day');
    set('fYear','2024');
    await wait(() => state.inspector.single?.fullDate === '2024-03-02', 'edited day without time');
  }
  probeSelect(ids);
  await wait(() => state.selectedIds.length === 8, 'selection A–H');
  await open(8);
  if (!ids.slice(4).every(ready) || ids.slice(0,4).some(ready)
      || $('sumFoot').querySelector('.primary').disabled) throw new Error('Audit13: first selective save');
  save();
};
window.audit13People = async (ids) => {
  const {wait,open,choose,ready,save} = audit13;
  await wait(() => $('reportModal').classList.contains('on'), 'partial save report');
  if (!$('repBody').textContent.includes('Пропущено: 4')) throw new Error('Audit13: four skipped sources');
  handleGlobalEscape();
  probeSelect(ids);
  await wait(() => state.selectedIds.length === 4, 'selection A–D');
  await open(4);
  for (const id of ids) {
    const item = summaryData.encodingItems.find(row => row.fileId === id)?.item;
    if (!item || item.confirmed) throw new Error('Audit13: reading must still be pending');
    document.getElementsByName('enc_' + id + '_' + item.id)[item.analysis.options.findIndex(o => o.encoding === 'windows1251')].click();
    await wait(() => summaryData.conflicts.some(row => row.fileId === id), 'decoded source conflict');
    const conflict = summaryData.conflicts.find(row => row.fileId === id).conflict;
    const choice = conflict.candidates.find(x => x.valuePreview.includes('Тест'));
    if (!choice || !conflict.candidates.some(x => x.valuePreview.includes('Òåñò')) || ready(id)) {
      throw new Error('Audit13: confirm reading before choosing source');
    }
    await choose(id, choice.index);
    await wait(() => ready(id), 'chosen Cyrillic pair');
  }
  save();
};
window.audit13Drafts = async (ids) => {
  const {wait,pick,close,set,report} = audit13;
  for (const id of ids) {
    await pick(id);
    set('fTitle','User');
    await wait(() => formTextTest('title') === 'User', 'retained title draft');
    document.dispatchEvent(new KeyboardEvent('keydown', {key:'e',metaKey:true,bubbles:true,cancelable:true}));
    await wait(() => summaryData?.slashItems.length === 1, 'slash preview');
    const item = summaryData.slashItems[0];
    const action = [...$('sumBody').querySelectorAll('button')].find(b => b.textContent === 'Разделить по /');
    if (!action || action.disabled || item.currentValue !== 'One / Two' || item.previewParts.join(',') !== 'One,Two') {
      throw new Error('Audit13: explicit slash preview');
    }
    action.click();
    await wait(() => summaryData?.slashItems.length === 0, 'split confirmed');
    await close();
  }
  probeSelect(ids);
  await wait(() => state.selectedIds.length === 2, 'selection I–J');
  report('audit13Drafts', {});
};
window.audit13Reload = async (ids) => {
  const {wait,pick,report} = audit13;
  await wait(() => $('reportModal').classList.contains('on'), 'external changes report');
  if (!$('repBody').textContent.includes('Пропущено: 2')) throw new Error('Audit13: external writes must be skipped');
  handleGlobalEscape();
  await wait(() => state.inspector.externallyModifiedIds.length === 2, 'group reload banner');
  const inspector = state.inspector;
  try {
    for (const [count, word] of [[1,'файл'],[2,'файла'],[5,'файлов'],[11,'файлов'],[21,'файл'],[22,'файла']]) {
      const ids = Array.from({length:count}, (_, i) => i);
      state.inspector = {...inspector, externallyModifiedIds:ids, restrictedReloadableIds:ids, anyRestrictedReloadable:true};
      renderInspector();
      const banners = [...$('inspBody').querySelectorAll('.banner > div:first-child')].map(el => el.textContent.trim());
      if (!banners.includes(`Изменены извне: ${count} ${word}`) || !banners.includes(`Недоступны / заглушки: ${count} ${word}`)) {
        throw new Error('Audit13: banner inflection ' + count);
      }
    }
  } finally {
    state.inspector = inspector;
    renderInspector();
  }
  [...$('inspBody').querySelectorAll('button')].find(b => b.textContent === 'Перечитать и применить правки').click();
  await wait(() => !state.inspector.anyExternallyModified, 'fresh reload');
  for (const id of ids) {
    await pick(id);
    await wait(() => formTextTest('title') === 'User' && formTextTest('album') === 'New Album', 'reapplied title and fresh album');
  }
  probeSelect(ids);
  await wait(() => state.selectedIds.length === 2, 'reloaded group selected');
  report('audit13Reloaded', {});
};
"#;

struct Audit14Cases {
    files: Vec<StructureCase>,
    red: Vec<u8>,
    blue: Vec<u8>,
    green: Vec<u8>,
    replacement: PathBuf,
    invalid: PathBuf,
}

fn make_audit14_cases(root: &Path) -> Audit14Cases {
    fn color(rgb: [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::NoCompression);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&rgb.repeat(64)).unwrap();
        writer.finish().unwrap();
        bytes
    }
    fn apic(kind: u8, desc: &str, bytes: &[u8], flags: u8) -> Vec<u8> {
        make_v24_frame("APIC", [flags, 0], &[b"\x03image/png\0".as_slice(), &[kind], desc.as_bytes(), b"\0", bytes].concat())
    }
    fs::create_dir(root).unwrap();
    let red = color([230, 35, 55]);
    let blue = color([37, 83, 240]);
    let green = color([22, 172, 90]);
    let bad = &green[..45];
    let front = |bytes| apic(3, "Front", bytes, 0);
    let mut files = Vec::new();
    for (name, first, second) in [
        ("A-Choose", front(&red), front(&blue)),
        ("B-Reversed", front(&blue), front(&red)),
        ("C-Unavailable", front(&red), front(bad)),
        ("D-Duplicate", front(&red), front(&red)),
        ("E-KeepBack", front(&red), apic(4, "Front cover", &blue, 0)),
        ("F-ExcludeBack", front(&red), apic(4, "Front cover", &blue, 0x40)),
    ] {
        let data = [make_v24_tag(&[make_v24_frame("TALB", [0, 0], b"\x03Keep"), first, second]), sample_mp3_audio()].concat();
        files.push(StructureCase::write(root.join(format!("{name}.mp3")), data));
    }
    let invalid = root.join("partial.png");
    let replacement = root.join("green.png");
    fs::write(&invalid, bad).unwrap();
    fs::write(&replacement, &green).unwrap();
    Audit14Cases { files, red, blue, green, replacement, invalid }
}

fn audit28_frames(index: usize, covers: &Audit14Cases, saved: bool) -> Vec<(String, [u8; 2], Vec<u8>)> {
    let text = |id: &str, value: &str| (id.into(), [0, 0], text_utf8(value));
    let picture = |kind, description: &str, bytes: &[u8]| {
        let payload = [b"\x03image/png\0".as_slice(), &[kind], description.as_bytes(), b"\0", bytes].concat();
        ("APIC".into(), [0, 0], payload)
    };
    let mut frames = vec![
        text("TIT2", ["Leap date", "First cover", "Second cover"][index]),
        text("TALB", "Keep"),
        text("TPE1", "First\0Second"),
    ];
    if index == 0 {
        frames.push(text("TDRC", if saved { "2021" } else { "2020-02-29T12:34" }));
    } else {
        if !saved {
            frames.push(picture(3, "Front", &covers.red));
        }
        frames.push(picture(4, "Back", &covers.blue));
    }
    frames
}

fn audit14_cover_loaded(state: &AppState, ids: &[u64], path: &Path) -> UserEvent {
    let ws = state.ws.lock().unwrap();
    let targets = ids.iter().map(|&id| {
        let entry = ws.entry(id).unwrap();
        (id, entry.content_generation, entry.draft_version)
    }).collect();
    drop(ws);
    UserEvent::CoverLoaded {
        req_seq: state.cover_req_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
        targets,
        result: read_new_picture(path),
    }
}

const AUDIT14_REVIEW: &str = r#"
window.audit14 = auditReviewHelpers('Audit14');
window.audit14Compare = async ([a,b,c,d,e,f]) => {
  const {wait,pick,close,choose,report} = audit14;
  selectAllRows();
  await wait(() => state.selectedIds.length === 6, 'six files selected');
  $('inspectorReview').click();
  await wait(() => summaryData?.files.length === 6, 'compare summary');
  const row = id => summaryData?.conflicts.find(row => row.fileId === id && row.conflict.kind === 'frontCover');
  const card = id => document.getElementsByName('conf_' + id + '_conflict:APIC_FRONT')[0].closest('.conf-card');
  if (row(d) || !row(a) || !row(b) || !row(c) || $('sumBody').querySelector('.cover-choice-preview')) {
    throw new Error('Audit14: duplicates and on-demand cover previews');
  }
  const original = row(a).coverPreviewUrls.slice();
  const reversed = row(b).coverPreviewUrls.slice();
  const unavailable = row(c).coverPreviewUrls[1];
  const oldToken = row(a).reviewToken;
  for (const id of [a,b,c]) card(id).querySelector('button[aria-expanded="false"]').click();
  await wait(() => [a,b].every(id => {
    const images = [...card(id).querySelectorAll('.cover-choice-preview')];
    return images.length === 2 && images.every(img => img.naturalWidth === 8 && img.alt.includes('кадр'));
  }), 'four distinct live thumbnails');
  await wait(() => [...card(c).querySelectorAll('span')].some(span => !span.hidden && span.textContent === 'Предпросмотр недоступен'), 'fallback for unreadable image');
  if (!card(a).textContent.includes('(по приоритету)') || !card(a).textContent.includes('SHA-256')) {
    throw new Error('Audit14: missing priority or candidate identity');
  }
  await choose(a,1);
  await choose(a,0);
  await choose(a,1);
  await choose(b,0);
  send({cmd:'resolveConflict',fileId:a,conflictId:'conflict:APIC_FRONT',reviewToken:oldToken,chosenIndex:0});
  await close();
  openMetadata();
  await wait(() => row(a)?.conflict.chosenIndex === 1 && row(b)?.conflict.chosenIndex === 0, 'chosen blue on reopen');
  if ($('sumBody').querySelector('.cover-choice-preview')) throw new Error('Audit14: reopening fetched previews eagerly');
  await close();
  await pick(e);
  $('toasts').replaceChildren();
  report('audit14Compared', {original,reversed,unavailable});
};
window.audit14Save = async ([a,b,e,f]) => {
  const {wait,open,toggle,ready,save} = audit14;
  send({cmd:'select',ids:[a,b,e,f]});
  await wait(() => state.selectedIds.length === 4, 'selected four files for writing');
  await open(4);
  const changed = id => summaryData.basicChanges.find(row => row.fileId === id)?.summary;
  if (ready(f) || !summaryData.unsupportedItems.find(row => row.fileId === f)?.reason.includes('tag-alter')
      || !changed(e)?.includes('«Front cover (2)»') || !changed(f)?.includes('«Front cover»')) {
    throw new Error('Audit14: the blocked back cover must not reserve a description');
  }
  toggle(f);
  await wait(() => ready(f) && changed(f)?.includes('«Front cover»'), 'released description');
  if (!changed(e)?.includes('«Front cover (2)»')) throw new Error('Audit14: changed a different file description');
  if ($('sumFoot').querySelector('.primary').disabled) throw new Error('Audit14: expected ready save button');
  save();
};
"#;

fn audit15_lyrics(language: &[u8], unit: u8, kind: u8) -> Vec<u8> {
    [b"\x03".as_slice(), language, &[unit, kind], b"Track\0Hello\0", &1250u32.to_be_bytes(),
        b"World\0", &3875u32.to_be_bytes()].concat()
}

fn make_audit15_cases(root: &Path, covers: &Audit14Cases) -> Vec<StructureCase> {
    use audit15_images::*;
    fs::create_dir(root).unwrap();
    for (index, data) in [NOPALETTE, INDEXBAD, CUT4, EXTRAROW, INDEXOK, GRAY, &CUT4[..11], NOPALETTE]
        .into_iter().enumerate()
    {
        let extension = if index == 5 { "jpg" } else { "png" };
        fs::write(root.join(format!("{index}.{extension}")), data).unwrap();
    }
    let picture = |kind, image: &[u8]| make_v24_frame("APIC", [0, 0],
        &[b"\x03image/png\0".as_slice(), &[kind], if kind == 3 { b"Front\0" } else { b"Back\0" }, image].concat());
    let lyric = |lang, unit, kind| make_v24_frame("SYLT", [0, 0], &audit15_lyrics(lang, unit, kind));
    let mut cases: Vec<_> = (b'A'..=b'H').map(|name| (name, vec![picture(3, &covers.red), picture(4, &covers.blue)])).collect();
    let damaged = || lyric(b"\xff\0a", 2, 1);
    let mut long = b"\x03XXX\x01\x01Track\0  First\n\t".to_vec();
    long.extend_from_slice("страница ".repeat(1300).as_bytes());
    long.extend_from_slice(&[b"  End\0".as_slice(), &21u32.to_be_bytes()].concat());
    cases.extend([
        (b'I', vec![damaged()]),
        (b'J', vec![lyric(b"und", 2, 1), damaged()]),
        (b'K', vec![lyric(b"eng", 2, 1)]),
        (b'L', vec![lyric(b"eng", 0xff, 1)]),
        (b'M', vec![lyric(b"eng", 2, 0xff)]),
        (b'N', vec![make_v24_frame("SYLT", [0, 0], &long)]),
    ]);
    cases.into_iter().map(|(name, mut frames)| {
        frames.insert(0, make_v24_frame("TALB", [0, 0], b"\x03Keep"));
        StructureCase::write(root.join(format!("{}.mp3", name as char)),
            [make_v24_tag(&frames), sample_mp3_audio()].concat())
    }).collect()
}

const AUDIT15_REVIEW: &str = r#"
window.audit15 = auditReviewHelpers('Audit15');
window.audit15Cover = async (ids) => {
  const {wait, report} = audit15;
  send({cmd:'select', ids});
  await wait(() => JSON.stringify(state.selectedIds) === JSON.stringify(ids), 'cover selection');
  $('toasts').replaceChildren();
  report('audit15Cover', {});
};
window.audit15CoverError = async () => {
  const {wait, report} = audit15;
  await wait(() => $('toasts').textContent.includes('PNG повреждён'), 'PNG error');
  report('audit15CoverError', {});
};
window.audit15CoverSave = async (ids) => {
  const {wait, close, ready} = audit15;
  send({cmd:'select', ids});
  await wait(() => JSON.stringify(state.selectedIds) === JSON.stringify(ids), 'two accepted cover drafts selected');
  openMetadata();
  await wait(() => summaryData?.files.length === 2, 'cover review');
  if (!ids.every(ready)) {
    throw new Error('Audit15: cover drafts after rejected single and batch picks ' + JSON.stringify(summaryData.savePlan));
  }
  await close();
  document.dispatchEvent(new KeyboardEvent('keydown', {key:'s',metaKey:true,bubbles:true,cancelable:true}));
};
window.audit15Inspect = async (id, check) => {
  const {wait,pick} = audit15;
  await pick(id);
  openSelectedDiskInspector();
  await wait(() => $('inspectModal').classList.contains('on'), 'disk inspector');
  const text = $('inspModalBody').innerText;
  await check(text);
  closeDiskInspector();
  await wait(() => !$('inspectModal').classList.contains('on'), 'disk inspector closed');
};
window.audit15Good = (language, album, text) => {
  for (const expected of [language, album, 'Тип содержимого', 'миллисекунды', 'Фрагменты – 2', '[1250 мс] Hello', '[3875 мс] World']) {
    if (!text.includes(expected)) throw new Error('Audit15: missing visible inspector text ' + expected);
  }
};
window.audit15Lyrics = async ([i,j,k,l,m,n]) => {
  const {wait,pick,open,set,ready,save} = audit15;
  handleGlobalEscape();
  await audit15Inspect(i, text => {
    if (text.includes('Язык – und') || !text.includes('код языка')) throw new Error('Audit15: invalid language');
  });
  await audit15Inspect(j, async text => {
    if (!text.includes('Язык – und') || !text.includes('код языка')) throw new Error('Audit15: separate invalid language in J');
    [...$('inspModalBody').querySelectorAll('tr')].find(tr => tr.innerText.includes('код языка')).querySelector('button').click();
    await wait(() => $('rawSliceModal').classList.contains('on'), 'raw page');
    if (!$('rawSliceModal').innerText.includes('FF 00 61')) throw new Error('Audit15: raw invalid language');
    handleGlobalEscape();
  });
  await audit15Inspect(k, text => audit15Good('Язык – eng','Keep',text));
  await audit15Inspect(n, async text => {
    if (!text.includes('номера MPEG-кадров') || text.includes('First')) throw new Error('Audit15: long inspector summary');
    [...$('inspModalBody').querySelectorAll('button')].find(x => x.textContent.includes('весь синхронизированный текст')).click();
    await wait(() => $('syltPageText').textContent.includes('[MPEG-кадр 21]   First\n\t'), 'long first page and whitespace');
    while (!$('syltPageNext').disabled) {
      const previous = $('syltPageText').textContent;
      $('syltPageNext').click();
      await wait(() => $('syltPageText').textContent !== 'Загрузка…' && $('syltPageText').textContent !== previous, 'next complete page');
    }
    if (!$('syltPageText').textContent.endsWith('  End\n')) throw new Error('Audit15: entire long text');
    handleGlobalEscape();
  });
  for (const id of [i,j,k,l,m]) {
    await pick(id);
    set('fAlbum', 'Changed');
    await wait(() => formTextTest('album') === 'Changed', 'album draft');
  }
  await audit15Inspect(k, text => audit15Good('Язык – eng','Keep',text));
  send({cmd:'select',ids:[i,j,k,l,m]});
  await wait(() => state.selectedIds.length === 5, 'five lyrics selected');
  await open(5);
  const blocked = summaryData.unsupportedItems;
  if (!ready(k) || blocked.length !== 4 || [i,j,l,m].some(id => ready(id)
      || !blocked.find(row => row.fileId === id)?.reason.includes('кадр'))) throw new Error('Audit15: first lyrics plan');
  save();
};
window.audit15Resolve = async (ids) => {
  const {wait,open,row,toggle,ready,save} = audit15;
  await wait(() => $('reportModal').classList.contains('on'), 'first lyrics report');
  handleGlobalEscape();
  await open(5);
  for (const id of ids) {
    toggle(id);
    await wait(() => row(id)?.explicitlyExcluded && ready(id), 'exact damaged frame excluded');
  }
  save();
};
window.audit15Reopened = async (j,k) => {
  const {report} = audit15;
  if ($('reportModal').classList.contains('on')) handleGlobalEscape();
  for (const [id,lang] of [[j,'und'],[k,'eng']]) {
    await audit15Inspect(id, text => {
      audit15Good('Язык – ' + lang, 'Changed', text);
      if (text.includes('код языка')) throw new Error('Audit15: damaged text reappeared');
    });
  }
  report('audit15Reopened', {});
};
"#;

fn geob_payload(mime: &str, fname: &str, desc: &str, data: &[u8]) -> Vec<u8> {
    let mut p = vec![0x03];
    p.extend_from_slice(mime.as_bytes());
    p.push(0);
    p.extend_from_slice(fname.as_bytes());
    p.push(0);
    p.extend_from_slice(desc.as_bytes());
    p.push(0);
    p.extend_from_slice(data);
    p
}

fn comm_utf8(lang: &str, desc: &str, text: &str) -> Vec<u8> {
    let mut p = vec![0x03];
    p.extend_from_slice(lang.as_bytes());
    p.extend_from_slice(desc.as_bytes());
    p.push(0);
    p.extend_from_slice(text.as_bytes());
    p
}

fn read_exact_geob_frames(p: &Path) -> Vec<Vec<u8>> {
    let mut f = File::open(p).expect("open mp3");
    let sc = scan_mp3_file(&mut f).expect("scan mp3");
    let all = fs::read(p).expect("read bytes");
    let mut out = Vec::new();
    for blk in &sc.id3v2_blocks {
        for fr in &blk.frames {
            if fr.original_id == "GEOB" {
                let s = fr.raw_frame_offset as usize;
                let e = s + fr.raw_frame_len;
                out.push(all[s..e].to_vec());
            }
        }
    }
    out
}

fn read_preserved_sha256(p: &Path) -> String {
    let mut f = File::open(p).expect("open mp3");
    let sc = scan_mp3_file(&mut f).expect("scan mp3");
    let all = fs::read(p).expect("read bytes");
    let s = sc.preserved_start as usize;
    let e = s + sc.preserved_len as usize;
    sha256_hex(&all[s..e])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WaitInit,
    CheckEmptyUi,
    CheckDragOverOn,
    CheckDragOverOff,
    WaitDropModalCancel,
    WaitDropCancelled,
    WaitDropModalConfirm,
    WaitFourFilesLoaded,
    WaitAllFourSelected,
    CheckToastNotBlockingSaveAfterAdd,
    WaitBrowseSummaryOpen,
    WaitBrowseSummaryClosed,
    CheckEmptyBatchReplacePreservesAlbums,
    WaitBatchAndAutonumApplied,
    CheckToastNotBlockingSaveAfterAutonum,
    WaitFirstSaveDone,
    WaitSecondSaveUnchanged,
    WaitResize900Layout,
    WaitSingleSelectedForRapid,
    WaitRapidSaveDone,
    WaitGroupASelected,
    WaitGroupBSelected,
    WaitCmdEExtrasOpen,
    WaitCmdEBlockedByCmdS,
    WaitCmdEDonePreservedGenre,
    WaitSummaryOpenBeforeQuitPrompt,
    WaitUnsavedPromptOnQuitFromSummary,
    WaitUnsavedSaveFromSummaryDone,
    WaitComplexFilesLoaded,
    WaitComplexSummaryResolvedAndSaved,
    WaitReloadMismatchResolved,
    WaitReadOnlyHandled,
    WaitForgedFullClearModal,
    WaitInvalidatedTokenRejected,
    WaitValidFullClearModal,
    WaitFullClearSaved,
    CheckBusyStopAboveSummary,
    WaitInspectorRefusedMulti,
    WaitInspectorOpenedSingleDli,
    WaitRawSliceDliLogicalVerified,
    WaitInspectorClosed,
    // T9 in real WKWebView (100 clean, 100 mixed 95+5 encodings, 95+5 input errors, 0 ready, P0 cancel, partial close)
    T9Load100Clean,
    T9Save100CleanOneClick,
    T9Load5Cp1251AndRunMixed95Of100,
    T9ConfirmMixed95SaveTwoClicks,
    T9CheckCloseBlockedAfterPartial,
    T9Run95Plus5InputErrorsAndZeroReady,
    T9CheckP0CancelPreservesDrafts,
    // Task 03 Focus & Escape chain on 4 files
    FocusLoad4Files,
    FocusClickRow0AndCmdI,
    FocusCloseInspectAndCmdA,
    FocusCmdEAndEscape,
    FocusInputCmdAAndModalEscapes,
    // Task 03 Synthetic single-file before.bin probe
    BeforeBinLoadAndSaveOneClick,
    BeforeBinVerifyDisk,
    // Task 03 8-file group scenario (audit_03_gui + choosing candidate #1 + disk/reopen verify)
    Audit03Load8Files,
    Audit03PartialSave3Of8,
    Audit03OpenSummaryAndChooseSecondVariant,
    Audit03Verify5ResolvedSavedAndReopen,
    Audit03VerifyReopened5,
    // Task 03 Full T9 Typical 100-file group per spec lines 1060-1083
    T9TypicalLoad100,
    T9TypicalSave100TwoClicks,
    Audit04LoadSingle,
    Audit04SingleSummary,
    Audit04LoadBatch,
    Audit04BatchSummary,
    Audit04BatchSaved,
    Audit04Reopen,
    Audit04Repair,
    Audit05Load,
    Audit05Encoding,
    Audit05KeysBlocked,
    Audit05Partial,
    Audit05Resolve,
    Audit05Reopen,
    Audit06LoadTracks,
    Audit06Preview,
    Audit06Draft,
    Audit06Partial,
    Audit06ChooseTotal,
    Audit06LoadProtection,
    Audit06RevertTitle,
    Audit06SelectComposers,
    Audit06ChooseComposers,
    Audit06Reopen,
    Audit07Load,
    Audit07Single,
    Audit07Inspect,
    Audit07EditBlocked,
    Audit07GroupSelect,
    Audit07Group,
    Audit07Exclude,
    Audit07CancelClear,
    Audit07ConfirmClear,
    Audit07Reopen,
    Audit08Load,
    Audit08Single,
    Audit08Inspect,
    Audit08BareGroup,
    Audit08Draft,
    Audit08Group,
    Audit08Encoding,
    Audit08Partial,
    Audit08Exclude,
    Audit08Cancel,
    Audit08Reload,
    Audit08FreshExclusion,
    Audit08ConfirmClear,
    Audit08Reopen,
    Audit09Load,
    Audit09Review,
    Audit09Partial,
    Audit09Resolved,
    Audit09Protected,
    Audit09Reopen,
    Audit10Load,
    Audit10Review,
    Audit10Partial,
    Audit10Resolved,
    Audit10ClearCancel,
    Audit10ClearConfirm,
    Audit10Reopen,
    Audit11Load,
    Audit11Review,
    Audit11Partial,
    Audit11Resolved,
    Audit11Reopen,
    Audit12Load,
    Audit12Review,
    Audit12Partial,
    Audit12Resolved,
    Audit12Reopen,
    Audit12ReturnLoad,
    Audit12Return,
    Audit13DropPrepare,
    Audit13DropPending,
    Audit13DropRejected,
    Audit13DropImported,
    Audit13DropCancel,
    Audit13DropRepeat,
    Audit13Load,
    Audit13Partial,
    Audit13Resolved,
    Audit13Reopen,
    Audit13ReloadLoad,
    Audit13Drafts,
    Audit13Skipped,
    Audit13Reapplied,
    Audit13ReloadSaved,
    Audit13ReloadReopen,
    Audit14Load,
    Audit14Compare,
    Audit14InvalidSingle,
    Audit14InvalidBatch,
    Audit14CoverPending,
    Audit14CoverApplied,
    Audit14Save,
    Audit14Reopen,
    Audit15Load,
    Audit15CoverSelect(usize),
    Audit15CoverResult(usize),
    Audit15CoverSave,
    Audit15LyricsFirst,
    Audit15LyricsResolved,
    Audit15Reopen,
    Audit16Load,
    Audit16First,
    Audit16Resolved,
    Audit16Reopen,
    Audit16Reader,
    Audit16Delayed,
    Audit17Load,
    Audit17Noops,
    Audit17TextSaved,
    Audit17Drafts,
    Audit17External,
    Audit17Partial,
    Audit17Resolved,
    Audit17Reopen,
    Audit18Load,
    Audit18Noops,
    Audit18Saved,
    Audit18Reopen,
    Audit19Load,
    Audit19Drafts,
    Audit19External,
    Audit19Saved,
    Audit19Reopen,
    Audit20Load,
    Audit20Drafts,
    Audit20External,
    Audit20BeforeWrite,
    Audit20FirstSave,
    Audit20Resolved,
    Audit20Reopen,
    Audit21BatchLoad,
    Audit21BatchCheck,
    Audit21Load,
    Audit21Drafts,
    Audit21External,
    Audit21Edits,
    Audit21FirstSave,
    Audit21Resolved,
    Audit21Reopen,
    Audit22Load,
    Audit22Edits,
    Audit22Save,
    Audit22Quick,
    Audit22Reopen,
    Audit22ReloadEdit,
    Audit22SelectionLoad,
    Audit22SelectionScope,
    Audit22SelectAll,
    Audit22Newer,
    Audit23Load,
    Audit23Edits,
    Audit23Save,
    Audit23EditorLoad,
    Audit23Editor,
    Audit23EditorSave,
    Audit23EditorReload,
    Audit23EditorReopened,
    Audit24Load,
    Audit24Edits,
    Audit24Save,
    Audit24Risk,
    Audit24Drafts,
    Audit24External,
    Audit24Check,
    Audit26Load,
    Audit26,
    Audit27Load,
    Audit27,
    Audit28Load,
    Audit28,
    Done,
}

struct SynthFileInfo {
    path: PathBuf,
    orig_geobs: Vec<Vec<u8>>,
    orig_preserved_sha: String,
}

struct E2eContext {
    phase: Phase,
    started_at: Instant,
    phase_entered: Instant,
    temp_root: PathBuf,
    album_dir: PathBuf,
    complex_dir: PathBuf,
    t9_clean_dir: PathBuf,
    t9_enc_dir: PathBuf,
    focus4_dir: PathBuf,
    before_bin_path: PathBuf,
    synth4: Vec<SynthFileInfo>,
    e2e_reports: Arc<Mutex<Vec<Value>>>,
    js_errors: Arc<Mutex<Vec<String>>>,
    file_ids: Vec<u64>,
    complex_ids: Vec<u64>,
    t9_clean_ids: Vec<u64>,
    t9_enc_ids: Vec<u64>,
    focus4_ids: Vec<u64>,
    audit03_files: Vec<(String, PathBuf, Vec<u8>, SystemTime)>,
    audit03_audio: Vec<u8>,
    t9_typical_paths: Vec<PathBuf>,
    t9_typical_audio: Vec<u8>,
    audit04_cases: Vec<(PathBuf, Vec<u8>, SystemTime)>,
    audit05_cases: Vec<(PathBuf, Vec<u8>, SystemTime)>,
    audit06_cases: Vec<(PathBuf, Vec<u8>, SystemTime)>,
    audit07_cases: Vec<StructureCase>,
    audit08_cases: Vec<StructureCase>,
    audit08_old_exclusion: String,
    audit08_old_token: String,
    audit09_cases: Vec<StructureCase>,
    audit10_cases: Vec<StructureCase>,
    audit11_cases: Vec<StructureCase>,
    audit12_cases: Vec<StructureCase>,
    audit12_return: Vec<StructureCase>,
    audit13_cases: Vec<StructureCase>,
    audit13_drop_cancelled: Option<u64>,
    audit14: Audit14Cases,
    audit14_pending: Option<UserEvent>,
    audit14_drafts: [u64; 2],
    audit19_cases: Vec<StructureCase>,
    audit19_ids: Vec<u64>,
    audit20_cases: Vec<StructureCase>,
    audit20_ids: Vec<u64>,
    audit21_cases: Vec<StructureCase>,
    audit21_ids: Vec<u64>,
    failures22: usize,
    failures23: usize,
    failures24: usize,
    audit18_cases: Vec<StructureCase>,
    audit18_ids: Vec<u64>,
    audit17_cases: Vec<StructureCase>,
    audit17_ids: Vec<u64>,
    audit16_cases: Vec<StructureCase>,
    audit16_ids: Vec<u64>,
    audit15_cases: Vec<StructureCase>,
    audit15_ids: Vec<u64>,
    audit15_cover_drafts: Vec<u64>,
    before_second_save: HashMap<PathBuf, (Vec<u8>, SystemTime)>,
    pending_eval_sent: bool,
    step_flag: bool,
}

impl E2eContext {
    fn enter(&mut self, next: Phase) {
        eprintln!("[e2e] Phase {:?} -> {:?}", self.phase, next);
        self.phase = next;
        self.phase_entered = Instant::now();
        self.pending_eval_sent = false;
        self.step_flag = false;
    }

    fn take_report(&self, tag: &str) -> Option<Value> {
        let mut q = self.e2e_reports.lock().unwrap();
        if let Some(pos) = q
            .iter()
            .position(|v| v.get("__e2e").and_then(|s| s.as_str()) == Some(tag))
        {
            Some(q.remove(pos))
        } else {
            None
        }
    }

    fn assert_no_js_errors(&self) {
        let errs = self.js_errors.lock().unwrap();
        if !errs.is_empty() {
            panic!(
                "[e2e] Immediate JS runtime error(s) in phase {:?}: {:?}",
                self.phase, *errs
            );
        }
    }
}

fn send_report_js(tag: &str, expr_obj: &str) -> String {
    format!(
        "(() => {{ try {{ const _r = ({expr_obj}); window.ipc.postMessage(JSON.stringify(Object.assign({{__e2e:'{tag}'}}, _r))); }} catch(e) {{ window.ipc.postMessage(JSON.stringify({{__e2e:'{tag}', error: String(e) + (e && e.stack ? ' ' + e.stack : '')}})); }} }})()"
    )
}

fn eval_checked(wv: &WebView, js: String) {
    if let Err(e) = wv.evaluate_script(&js) {
        panic!("[e2e] evaluate_script failed: {e}");
    }
}

fn main() {
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let temp_root = std::env::temp_dir().join(format!("retag-e2e-synth-{}-{ts}", std::process::id()));
    let album_dir = temp_root.join("album");
    let complex_dir = temp_root.join("complex");
    let t9_clean_dir = temp_root.join("t9_clean");
    let t9_enc_dir = temp_root.join("t9_enc");
    let focus4_dir = temp_root.join("focus4");
    let audit03_dir = temp_root.join("audit03");
    let t9_typical_dir = temp_root.join("t9_typical");
    let web_ctx_dir = temp_root.join("webview-data");
    for d in [
        &album_dir,
        &complex_dir,
        &t9_clean_dir,
        &t9_enc_dir,
        &focus4_dir,
        &audit03_dir,
        &t9_typical_dir,
        &web_ctx_dir,
    ] {
        fs::create_dir_all(d).expect("create temp dir");
    }

    let audio = sample_mp3_audio();

    // Build 4 synthetic MP3s with GEOB + TSSE="Google" (+ XABC with DLI "Hello" on file 0)
    // and differing initial albums (Альбом 1 on 0..2, Альбом 2 on 2..4) to test empty batch Replace!
    let mut synth4 = Vec::new();
    let synth_names = [
        "01_Как_мозг_выбирает_победителя_в_битве_глаз.mp3",
        "02_Как_мозг_склеивает_кадры_в_непрерывный_фильм.mp3",
        "03_Как_мозг_удерживает_образ_в_темноте.mp3",
        "04_Как_нейроны_воюют_за_наше_сознание.mp3",
    ];
    for (idx, name) in synth_names.iter().enumerate() {
        let mut frames = vec![
            make_v24_frame("TALB", [0, 0], &text_utf8(if idx < 2 { "Альбом 1" } else { "Альбом 2" })),
            make_v24_frame("TSSE", [0, 0], &text_utf8("Google")),
            make_v24_frame(
                "GEOB",
                [0, 0],
                &geob_payload("application/c2pa", "", "c2pa", &vec![(0xA0 + idx) as u8; 512]),
            ),
        ];
        if idx == 0 {
            let mut dli_pay = encode_synchsafe(5).to_vec();
            dli_pay.extend_from_slice(b"Hello");
            frames.push(make_v24_frame("XABC", [0, 1], &dli_pay));
        }
        let mut bytes = make_v24_tag(&frames);
        bytes.extend_from_slice(&audio);
        let p = album_dir.join(name);
        fs::write(&p, &bytes).unwrap();
        synth4.push(SynthFileInfo {
            orig_geobs: read_exact_geob_frames(&p),
            orig_preserved_sha: read_preserved_sha256(&p),
            path: p,
        });
    }

    // Complex synthetic files for §3.1:
    // complex_0.mp3: v2.3 with CP1251 TIT2 ("Привет"), TPE1="AC/DC", COMM:eng:="OrigComm", + second v2.3 block with conflicting TALB
    {
        let mut cp_tit2 = vec![0x00];
        cp_tit2.extend_from_slice(&[0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]); // "Привет" in CP1251
        let blk1 = make_v23_tag(&[
            make_v23_frame("TIT2", [0, 0], &cp_tit2),
            make_v23_frame("TALB", [0, 0], &text_utf8("AlbumFirst")),
            make_v23_frame("TPE1", [0, 0], &text_utf8("AC/DC")),
            make_v23_frame("COMM", [0, 0], &comm_utf8("eng", "", "OrigComm")),
        ]);
        let blk2 = make_v23_tag(&[make_v23_frame("TALB", [0, 0], &text_utf8("AlbumSecond"))]);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&blk1);
        bytes.extend_from_slice(&blk2);
        bytes.extend_from_slice(&audio);
        fs::write(complex_dir.join("complex_0.mp3"), &bytes).unwrap();
    }
    // complex_1.mp3: v2.4 with read-only TIT2 ("LockedTitle") and normal TALB ("NormalAlb")
    {
        let mut bytes = make_v24_tag(&[
            make_v24_frame("TIT2", [0x10, 0], &text_utf8("LockedTitle")),
            make_v24_frame("TALB", [0, 0], &text_utf8("NormalAlb")),
        ]);
        bytes.extend_from_slice(&audio);
        fs::write(complex_dir.join("complex_1.mp3"), &bytes).unwrap();
    }

    // T9: 100 clean P4 files + 5 CP1251 encoding-decision files
    for i in 0..100 {
        let mut bytes = make_v24_tag(&[make_v24_frame(
            "TIT2",
            [0, 0],
            &text_utf8(&format!("Clean Track {i:03}")),
        )]);
        bytes.extend_from_slice(&audio);
        fs::write(t9_clean_dir.join(format!("c_{i:03}.mp3")), &bytes).unwrap();
    }
    for i in 0..5 {
        let mut cp_tit2 = vec![0x00];
        cp_tit2.extend_from_slice(&[0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]); // CP1251 "Привет"
        let mut bytes = make_v23_tag(&[make_v23_frame("TIT2", [0, 0], &cp_tit2)]);
        bytes.extend_from_slice(&audio);
        fs::write(t9_enc_dir.join(format!("e_{i:02}.mp3")), &bytes).unwrap();
    }

    // Task 03 Focus & Escape 4 synthetic files
    for i in 0..4 {
        let mut bytes = make_v24_tag(&[
            make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("Focus Track {i}"))),
            make_v24_frame("TALB", [0, 0], &text_utf8("Focus Orig Album")),
        ]);
        bytes.extend_from_slice(&audio);
        fs::write(focus4_dir.join(format!("focus_{i:02}.mp3")), &bytes).unwrap();
    }

    // Task 03 Synthetic single-file `before.bin` probe (100% synthetic, zero dist/ dependency!)
    let audit03_audio = retag::mpeg::make_valid_mp3_frames(6);
    let before_bin_path = temp_root.join("synth_before_bin.mp3");
    {
        let mut bytes = make_v24_tag(&[
            make_v24_frame("TDRC", [0, 0], b"\x032020\x002021"),
            make_v24_frame("TXXX", [0, 0], b"\x03REPLAYGAIN_TRACK_GAIN\x00-6.00 dB\x00-8.00 dB"),
            make_v24_frame("TSSE", [0x10, 0x00], b"\x03Google\x00"),
        ]);
        bytes.extend_from_slice(&audit03_audio);
        fs::write(&before_bin_path, &bytes).unwrap();
    }

    // Task 03 8-file group scenario (`date`, `gain`, `sync`, `people`, `music`, `title`, `count`, `control`)
    let mut audit03_files: Vec<(String, PathBuf, Vec<u8>, SystemTime)> = Vec::new();
    {
        let sylt_f = |t: u32| {
            make_v24_frame(
                "SYLT",
                [0, 0],
                &[&b"\x03eng\x02\x01\0One\0"[..], &t.to_be_bytes()].concat(),
            )
        };
        let cases: [(&str, Vec<u8>); 8] = [
            ("date", make_v24_tag(&[make_v24_frame("TDRC", [0, 0], b"\x032020\x002021")])),
            (
                "gain",
                make_v24_tag(&[make_v24_frame(
                    "TXXX",
                    [0, 0],
                    b"\x03REPLAYGAIN_TRACK_GAIN\x00-6.00 dB\x00-8.00 dB",
                )]),
            ),
            (
                "sync",
                [make_v24_tag(&[sylt_f(1000)]), make_v24_tag(&[sylt_f(2500)])].concat(),
            ),
            (
                "people",
                [
                    make_v24_tag(&[make_v24_frame("TIPL", [0, 0], b"\x03producer\0Alice")]),
                    make_v24_tag(&[make_v24_frame("TIPL", [0, 0], b"\x03producer\0Bob")]),
                ]
                .concat(),
            ),
            (
                "music",
                [
                    make_v24_tag(&[make_v24_frame("TMCL", [0, 0], b"\x03guitar\0Alice")]),
                    make_v24_tag(&[make_v24_frame("TMCL", [0, 0], b"\x03guitar\0Bob")]),
                ]
                .concat(),
            ),
            (
                "title",
                [
                    make_v24_tag(&[make_v24_frame("TIT2", [0, 0], b"\x03A / B")]),
                    make_v24_tag(&[make_v24_frame("TIT2", [0, 0], b"\x03A\0B")]),
                ]
                .concat(),
            ),
            (
                "count",
                [
                    make_v24_tag(&[make_v24_frame("PCNT", [0, 0], b"\0\0\0\x01")]),
                    make_v24_tag(&[make_v24_frame("PCNT", [0, 0], b"\0\0\0\x09")]),
                ]
                .concat(),
            ),
            ("control", make_v24_tag(&[make_v24_frame("TIT2", [0, 0], b"\x03OK")])),
        ];
        for (name, tag_bytes) in cases {
            let mut full = tag_bytes;
            full.extend_from_slice(&audit03_audio);
            let p = audit03_dir.join(format!("{name}.mp3"));
            fs::write(&p, &full).unwrap();
            let mt = fs::metadata(&p).unwrap().modified().unwrap();
            audit03_files.push((name.to_string(), p, full, mt));
        }
    }

    // Task 03 Full T9 Typical 100-File Group per spec lines 1060-1083
    let t9_typical_audio = sample_mp3_audio();
    let mut t9_typical_paths: Vec<PathBuf> = Vec::with_capacity(100);
    for i in 0..100usize {
        let bytes: Vec<u8> = match i / 10 {
            // 0..10: Equivalent copies across ID3v2.4 UTF-8 + ID3v1 ASCII
            0 => {
                let mut b = make_v24_tag(&[
                    make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("Eq Track {i:02}"))),
                    make_v24_frame("TPE1", [0, 0], &text_utf8("Same Artist")),
                    make_v24_frame("TALB", [0, 0], &text_utf8("Same Album")),
                    make_v24_frame("TDRC", [0, 0], &text_utf8("2022")),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b.extend_from_slice(&make_id3v1_block(
                    format!("Eq Track {i:02}").as_bytes(),
                    b"Same Artist",
                    b"Same Album",
                    b"2022",
                    b"",
                    None,
                    255,
                ));
                b
            }
            // 10..20: 3 (ID3v1.1) vs 3/12 (ID3v2.3 TRCK)
            1 => {
                let mut b = make_v23_tag(&[
                    make_v23_frame("TIT2", [0, 0], &text_utf16_le(&format!("TrackFrac {i:02}"))),
                    make_v23_frame("TRCK", [0, 0], &text_utf8("3/12")),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b.extend_from_slice(&make_id3v1_block(
                    format!("TrackFrac {i:02}").as_bytes(),
                    b"",
                    b"",
                    b"",
                    b"",
                    Some(3),
                    255,
                ));
                b
            }
            // 20..30: Year (2020 in ID3v1) vs full date (2020-02-29 in v2.4 TDRC or v2.3 TYER+TDAT)
            2 => {
                let mut b = if i % 2 == 0 {
                    make_v24_tag(&[
                        make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("FullDate v24 {i:02}"))),
                        make_v24_frame("TDRC", [0, 0], &text_utf8("2020-02-29")),
                    ])
                } else {
                    make_v23_tag(&[
                        make_v23_frame("TIT2", [0, 0], &text_utf16_le(&format!("FullDate v23 {i:02}"))),
                        make_v23_frame("TYER", [0, 0], &text_utf8("2020")),
                        make_v23_frame("TDAT", [0, 0], &text_utf8("2902")),
                    ])
                };
                b.extend_from_slice(&t9_typical_audio);
                b.extend_from_slice(&make_id3v1_block(
                    b"",
                    b"",
                    b"",
                    b"2020",
                    b"",
                    None,
                    255,
                ));
                b
            }
            // 30..40: Short ID3v1 name padded with 0x20 spaces and 0x00 bytes + full ID3v2 title
            3 => {
                let mut b = make_v24_tag(&[
                    make_v24_frame("TIT2", [0, 0], &text_utf8("Very Long Descriptive Track Title Exceeding 30 Chars")),
                    make_v24_frame("TPE1", [0, 0], &text_utf8("Padded Artist")),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b.extend_from_slice(&make_id3v1_block(
                    b"Very Long Descriptive Track   ",
                    b"Padded Artist    \0\0\0",
                    b"OldPad   ",
                    b"",
                    b"",
                    None,
                    255,
                ));
                b
            }
            // 40..50: Cyrillic UTF-8/UTF-16 ID3v2 vs CP1251 raw bytes in ID3v1 (read as Latin-1)
            4 => {
                let mut b = if i % 2 == 0 {
                    make_v24_tag(&[
                        make_v24_frame("TIT2", [0, 0], &text_utf8("Привет мир")),
                        make_v24_frame("TPE1", [0, 0], &text_utf8("Кино")),
                    ])
                } else {
                    make_v23_tag(&[
                        make_v23_frame("TIT2", [0, 0], &text_utf16_le("Привет мир")),
                        make_v23_frame("TPE1", [0, 0], &text_utf16_le("Кино")),
                    ])
                };
                b.extend_from_slice(&t9_typical_audio);
                // "Привет мир" and "Кино" in Windows-1251 bytes inside ID3v1
                b.extend_from_slice(&make_id3v1_block(
                    &[0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2, 0x20, 0xEC, 0xE8, 0xF0],
                    &[0xCA, 0xE8, 0xED, 0xEE],
                    b"",
                    b"",
                    b"",
                    None,
                    255,
                ));
                b
            }
            // 50..60: ID3v1 genre=255 (absent) + clean v2.3 UTF-16 title
            5 => {
                let mut b = make_v23_tag(&[
                    make_v23_frame("TIT2", [0, 0], &text_utf16_le(&format!("Genre255 {i:02}"))),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b.extend_from_slice(&make_id3v1_block(
                    format!("Genre255 {i:02}").as_bytes(),
                    b"",
                    b"",
                    b"",
                    b"",
                    None,
                    255,
                ));
                b
            }
            // 60..70: Lennon/McCartney literal slash artist (no slash split prompt!)
            6 => {
                let mut b = make_v24_tag(&[
                    make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("SlashTrack {i:02}"))),
                    make_v24_frame("TPE1", [0, 0], &text_utf8("Lennon/McCartney")),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b
            }
            // 70..80: TSSE, TIT1, TIT3, TLAN, TMED, TOAL + standard W* URLs
            7 => {
                let mut b = make_v24_tag(&[
                    make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("StdExtras {i:02}"))),
                    make_v24_frame("TSSE", [0, 0], &text_utf8("LAME 3.100")),
                    make_v24_frame("TIT1", [0, 0], &text_utf8("Classical Grouping")),
                    make_v24_frame("TIT3", [0, 0], &text_utf8("Live Acoustic")),
                    make_v24_frame("TLAN", [0, 0], &text_utf8("eng")),
                    make_v24_frame("TMED", [0, 0], &text_utf8("DIG")),
                    make_v24_frame("TOAL", [0, 0], &text_utf8("Original Source Album")),
                    make_v24_frame("WOAR", [0, 0], b"https://example.org/artist"),
                    make_v24_frame("WPUB", [0, 0], b"https://example.org/pub"),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b
            }
            // 80..90: Multi-fragment valid SYLT (v2.4 UTF-8 even, v2.3 UTF-16LE odd)
            8 => {
                let sylt_entries = [("Line one", 1000u32), ("Line two", 2000u32), ("Line three", 3500u32)];
                let mut b = if i % 2 == 0 {
                    make_v24_tag(&[
                        make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("Sylt v24 {i:02}"))),
                        make_v24_frame("SYLT", [0, 0], &make_sylt_utf8_payload("eng", "Karaoke", &sylt_entries)),
                    ])
                } else {
                    make_v23_tag(&[
                        make_v23_frame("TIT2", [0, 0], &text_utf16_le(&format!("Sylt v23 {i:02}"))),
                        make_v23_frame("SYLT", [0, 0], &make_sylt_utf16_payload("eng", "Karaoke", &sylt_entries)),
                    ])
                };
                b.extend_from_slice(&t9_typical_audio);
                b
            }
            // 90..100: Valid MCDI with required valid TRCK dependency
            _ => {
                let mut b = make_v24_tag(&[
                    make_v24_frame("TIT2", [0, 0], &text_utf8(&format!("McdiTrack {i:02}"))),
                    make_v24_frame("TRCK", [0, 0], &text_utf8("1/10")),
                    make_v24_frame("MCDI", [0, 0], &[0x01, 0x02, 0xAA, 0xBB, 0xCC, 0xDD]),
                ]);
                b.extend_from_slice(&t9_typical_audio);
                b
            }
        };
        if bytes.len() == 0 {
            unreachable!();
        }
        let p = t9_typical_dir.join(format!("typ_{i:03}.mp3"));
        fs::write(&p, &bytes).unwrap();
        t9_typical_paths.push(p);
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window: Window = WindowBuilder::new()
        .with_title("Retag")
        .with_inner_size(LogicalSize::new(1220.0, 780.0))
        .with_min_inner_size(LogicalSize::new(900.0, 600.0))
        .build(&event_loop)
        .expect("build tao window");
    assert_eq!(window.title(), "Retag");

    let ws = Arc::new(Mutex::new(Workspace::new()));
    let ws_proto = ws.clone();
    let p_ipc = proxy.clone();
    let e2e_reports: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let e2e_reports_ipc = e2e_reports.clone();
    let js_errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let js_errors_ipc = js_errors.clone();
    let saw_init = Arc::new(Mutex::new(false));
    let saw_init_ipc = saw_init.clone();
    let preview_responses = Arc::new(Mutex::new(HashMap::new()));
    let preview_responses_protocol = preview_responses.clone();

    let mut web_context = WebContext::new(Some(web_ctx_dir));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(ui_html())
        .with_navigation_handler(|uri| !uri.starts_with("file://"))
        .with_custom_protocol("retagimg".into(), move |_id, request| {
            let uri = request.uri().to_string();
            let response = handle_retagimg_request(&ws_proto, &uri);
            if uri.starts_with("retagimg://choice/") {
                let hash = response.status().is_success().then(|| sha256_hex(response.body()));
                preview_responses_protocol.lock().unwrap().insert(uri, hash);
            }
            response
        })
        .with_ipc_handler(move |req| {
            let body = req.body().clone();
            if body.contains("\"__e2e_jserr\"") {
                js_errors_ipc.lock().unwrap().push(body);
                return;
            }
            if body.contains("\"__e2e\"") {
                if let Ok(v) = serde_json::from_str::<Value>(&body) {
                    e2e_reports_ipc.lock().unwrap().push(v);
                }
                return;
            }
            if body.contains("\"cmd\":\"ready\"") {
                *saw_init_ipc.lock().unwrap() = true;
            }
            let _ = p_ipc.send_event(UserEvent::Ipc(body));
        })
        .build(&window)
        .expect("build wry webview");

    let mut state = AppState::new(ws);
    let mut ctx = E2eContext {
        phase: Phase::WaitInit,
        started_at: Instant::now(),
        phase_entered: Instant::now(),
        temp_root: temp_root.clone(),
        album_dir,
        complex_dir,
        t9_clean_dir,
        t9_enc_dir,
        focus4_dir,
        before_bin_path,
        synth4,
        e2e_reports,
        js_errors,
        file_ids: Vec::new(),
        complex_ids: Vec::new(),
        t9_clean_ids: Vec::new(),
        t9_enc_ids: Vec::new(),
        focus4_ids: Vec::new(),
        audit03_files,
        audit03_audio,
        t9_typical_paths,
        t9_typical_audio,
        audit04_cases: make_audit04_cases(&temp_root.join("audit04")),
        audit05_cases: make_audit05_cases(&temp_root.join("audit05")),
        audit06_cases: make_audit06_cases(&temp_root.join("audit06")),
        audit07_cases: make_audit07_cases(&temp_root.join("audit07")),
        audit08_cases: make_audit08_cases(&temp_root.join("audit08")),
        audit08_old_exclusion: String::new(),
        audit08_old_token: String::new(),
        audit09_cases: make_audit09_cases(&temp_root.join("audit09")),
        audit10_cases: make_audit10_cases(&temp_root.join("audit10")),
        audit11_cases: make_audit11_cases(&temp_root.join("audit11")),
        audit12_cases: make_audit12_cases(&temp_root.join("audit12"), false),
        audit12_return: make_audit12_cases(&temp_root.join("audit12-return"), true),
        audit13_cases: make_audit13_cases(&temp_root.join("audit13")),
        audit13_drop_cancelled: None,
        audit14: make_audit14_cases(&temp_root.join("audit14")),
        audit14_pending: None,
        audit14_drafts: [0; 2],
        audit19_cases: Vec::new(),
        audit19_ids: Vec::new(),
        audit20_cases: Vec::new(),
        audit20_ids: Vec::new(),
        audit21_cases: Vec::new(),
        audit21_ids: Vec::new(),
        failures22: 0,
        failures23: 0,
        failures24: 0,
        audit18_cases: Vec::new(),
        audit18_ids: Vec::new(),
        audit17_cases: Vec::new(),
        audit17_ids: Vec::new(),
        audit16_cases: Vec::new(),
        audit16_ids: Vec::new(),
        audit15_cases: Vec::new(),
        audit15_ids: Vec::new(),
        audit15_cover_drafts: Vec::new(),
        before_second_save: HashMap::new(),
        pending_eval_sent: false,
        step_flag: false,
    };

    let review_shots = std::env::var_os("RETAG_REVIEW_SHOTS_DIR").map(PathBuf::from);
    let mut review_shot = None::<String>;
    let form_shots = std::env::var_os("RETAG_FORM_SHOTS_DIR").map(PathBuf::from);
    let reset_shots = std::env::var_os("RETAG_RESET_SHOTS_DIR").map(PathBuf::from);
    let replay_form_audits = std::env::var("RETAG_REPLAY_FORM_AUDITS").as_deref() == Ok("1");
    let mut form_shot = None::<String>;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(45));
        ctx.assert_no_js_errors();

        if ctx.started_at.elapsed() > Duration::from_secs(180) {
            let _ = fs::remove_dir_all(&ctx.temp_root);
            panic!(
                "[e2e] Global 180s timeout in phase {:?} (in phase for {:?})",
                ctx.phase,
                ctx.phase_entered.elapsed()
            );
        }

        let eval = |js: String| eval_checked(&webview, js);

        match event {
            Event::WindowEvent {
                event: WindowEvent::Resized(phys),
                ..
            } => {
                let scale = window.scale_factor();
                state.window_logical_width = phys.width as f64 / scale.max(1.0);
            }
            Event::UserEvent(ev) => {
                if ctx.phase == Phase::Audit16Delayed && !ctx.step_flag
                    && let UserEvent::RawPageReady { result, .. } = &ev
                {
                    // The worker finished on version A. Change the same inode before UI dispatch.
                    assert_eq!(result.as_ref().unwrap().page_offset, 65_536);
                    let case = &ctx.audit16_cases[9];
                    case.assert_intact();
                    fs::write(&case.path, audit16::pages(b'Y')).unwrap();
                    File::options().write(true).open(&case.path).unwrap().set_modified(case.mtime).unwrap();
                    assert_eq!(fs::metadata(&case.path).unwrap().ino(), case.inode);
                    ctx.step_flag = true;
                }
                if let UserEvent::SaveFinished { report, .. } = &ev {
                    if ctx.phase == Phase::Audit04BatchSaved {
                        assert_eq!(report.saved.len(), 3);
                        assert_eq!(report.skipped.len(), 1);
                        assert_eq!(report.skipped[0].1, "BrokenGenre.mp3");
                        assert!(report.errors.is_empty());
                        ctx.step_flag = true;
                    }
                }
                if let UserEvent::SaveFinished { report, .. } = &ev {
                    if ctx.phase == Phase::Audit05Partial {
                        assert_eq!(report.saved.len(), 1);
                        assert_eq!(report.saved[0].1, "Split.mp3");
                        assert_eq!(report.skipped.len(), 2);
                        assert!(report.errors.is_empty());
                        ctx.step_flag = true;
                    }
                    if ctx.phase == Phase::Audit05Resolve {
                        assert_eq!(report.saved.len(), 2);
                        assert!(report.errors.is_empty() && report.skipped.is_empty());
                        ctx.step_flag = true;
                    }
                }
                if let UserEvent::SaveFinished { report, .. } = &ev {
                    if ctx.phase == Phase::Audit07Group {
                        assert_eq!(report.saved.len(), 1, "{report:?}");
                        assert_eq!(report.skipped.len(), 2, "{report:?}");
                        assert_eq!(report.unsupported.len(), 1, "{report:?}");
                        assert!(report.errors.is_empty(), "{report:?}");
                        ctx.step_flag = true;
                    }
                    let expect = match ctx.phase {
                        Phase::Audit06Partial => Some((2, 1)),
                        Phase::Audit06ChooseTotal | Phase::Audit06RevertTitle => Some((1, 0)),
                        Phase::Audit06ChooseComposers => Some((2, 0)),
                        Phase::Audit07ConfirmClear | Phase::Audit08ConfirmClear => Some((1, 0)),
                        Phase::Audit08Partial => Some((2, 4)),
                        Phase::Audit09Partial => Some((1, 2)),
                        Phase::Audit09Resolved => Some((2, 0)),
                        Phase::Audit09Protected => Some((1, 0)),
                        Phase::Audit10Partial => Some((3, 4)),
                        Phase::Audit10Resolved => Some((2, 0)),
                        Phase::Audit10ClearConfirm => Some((1, 0)),
                        Phase::Audit11Partial => Some((4, 4)),
                        Phase::Audit11Resolved => Some((4, 0)),
                        Phase::Audit12Partial => Some((4, 6)),
                        Phase::Audit12Resolved => Some((6, 0)),
                        Phase::Audit13Partial => Some((4, 4)),
                        Phase::Audit13Resolved => Some((4, 0)),
                        Phase::Audit13ReloadSaved => Some((2, 0)),
                        Phase::Audit13Skipped => Some((0, 2)),
                        Phase::Audit14Save => Some((4, 0)),
                        Phase::Audit18Saved => Some((3,1)),
                        Phase::Audit19External => Some((0,4)),
                        Phase::Audit19Saved => Some((4,1)),
                        Phase::Audit20External => Some((0,9)),
                        Phase::Audit20FirstSave => {
                            assert_eq!(report.unchanged.len(),5,"{report:?}");
                            Some((1,3))
                        }
                        Phase::Audit20Resolved => Some((3,0)),
                        Phase::Audit21External => Some((0,2)),
                        Phase::Audit21FirstSave => {
                            assert_eq!(report.unchanged.len(), 11, "{report:?}");
                            Some((4,4))
                        }
                        Phase::Audit21Resolved => Some((4,0)),
                        Phase::Audit22Save | Phase::Audit22Quick => {
                            eprintln!("[save22] saved {:?}, unchanged {:?}", report.saved, report.unchanged);
                            assert!(report.errors.is_empty() && report.skipped.is_empty());
                            ctx.step_flag = true;
                            None
                        }
                        Phase::Audit22SelectAll => Some((2, 0)),
                        Phase::Audit24External => Some((0, 2)),
                        Phase::Audit24Save => {
                            eprintln!("[save24] saved {}, unchanged {}", report.saved.len(), report.unchanged.len());
                            assert!(report.errors.is_empty() && report.skipped.is_empty());
                            ctx.failures24 += usize::from(report.saved.len()!=20 || report.unchanged.len()!=6);
                            ctx.step_flag = true;
                            None
                        }
                        Phase::Audit23Save => {
                            eprintln!("[save23] saved {:?}, unchanged {:?}", report.saved, report.unchanged);
                            assert!(report.errors.is_empty() && report.skipped.is_empty());
                            ctx.failures23 += usize::from(report.saved.len()!=12 || report.unchanged.len()!=7);
                            ctx.step_flag = true;
                            None
                        }
                        Phase::Audit23EditorSave => {
                            assert_eq!(report.saved.iter().map(|row| row.0).collect::<Vec<_>>(),ctx.audit21_ids[2..3]);
                            assert_eq!(report.skipped.iter().map(|row| row.0).collect::<Vec<_>>(),[ctx.audit21_ids[1],ctx.audit21_ids[3]]);
                            assert!(report.skipped.iter().all(|row| row.2 == "Исключён пользователем из текущей операции"));
                            Some((1, 2))
                        }
                        Phase::Audit22Newer => Some((1, 0)),
                        Phase::Audit17TextSaved => Some((6,0)),
                        Phase::Audit17External => Some((0,6)),
                        Phase::Audit17Partial => Some((2,4)),
                        Phase::Audit17Resolved => Some((2,0)),
                        Phase::Audit16First => Some((3, 5)),
                        Phase::Audit16Resolved => Some((5, 0)),
                        Phase::Audit15CoverSave => Some((2, 0)),
                        Phase::Audit15LyricsFirst => Some((1, 4)),
                        Phase::Audit15LyricsResolved => Some((4, 0)),
                        _ => None,
                    };
                    if let Some((saved, skipped)) = expect {
                        assert_eq!(report.saved.len(), saved, "{report:?}");
                        assert_eq!(report.skipped.len(), skipped, "{report:?}");
                        assert!(report.errors.is_empty(), "{report:?}");
                        ctx.step_flag = true;
                    }
                }
                let should_exit = handle_user_event(
                    ev,
                    &mut state,
                    &eval,
                    &proxy,
                    #[cfg(target_os = "macos")]
                    None,
                );
                if should_exit {
                    // Expected ONLY if our quit test explicitly succeeded (Phase::WaitUnsavedSaveFromSummaryDone)
                    if ctx.phase == Phase::WaitUnsavedSaveFromSummaryDone {
                        eprintln!("[e2e] Confirmed clean ForceQuit ONLY after ALL unsaved drafts (selected + unselected) were saved!");
                        // Verify both id1 & id2 saved on disk, then proceed to next test phases!
                        assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                        // Reset workspace and add complex files for §3.1!
                        let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                        state.ws.lock().unwrap().remove_entries(&all_ids);
                        let _ = proxy.send_event(UserEvent::NativeDrop {
                            paths: vec![
                                ctx.complex_dir.join("complex_0.mp3"),
                                ctx.complex_dir.join("complex_1.mp3"),
                            ],
                            position: None,
                        });
                        ctx.enter(Phase::WaitComplexFilesLoaded);
                    } else {
                        let _ = fs::remove_dir_all(&ctx.temp_root);
                        panic!("[e2e] Unexpected ForceQuit during phase {:?}", ctx.phase);
                    }
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) | Event::MainEventsCleared => {
                if matches!(ctx.phase, Phase::Audit23Editor | Phase::Audit23EditorSave) {
                    if let Some(report) = ctx.take_report("reviewShot23") {
                        let name = report["name"].as_str().unwrap();
                        assert!(matches!(name, "metadata-editor" | "metadata-addressed" | "metadata-save-summary"));
                        if let Some(dir) = &review_shots {
                            assert!(review_shot.is_none());
                            snapshot::trigger_webview_png_snapshot(&webview, dir.join(format!("{name}.png")));
                            review_shot = Some(name.to_owned());
                        } else {
                            eval(format!("window.reviewShot23={name:?}"));
                        }
                    }
                    if review_shot.is_some() && snapshot::take_snapshot_finished().expect("metadata screenshot") {
                        let name = review_shot.take().unwrap();
                        eprintln!("[audit23] screenshot {name}");
                        eval(format!("window.reviewShot23={name:?}"));
                    }
                }

                let active_form_shots = match ctx.phase {
                    Phase::Audit26 => form_shots.as_ref(),
                    Phase::Audit27 => reset_shots.as_ref(),
                    _ => None,
                };
                if let Some(dir) = active_form_shots {
                    if let Some(report) = ctx.take_report("formAppearance26") {
                        let dark = report["dark"].as_bool().expect("requested form theme");
                        snapshot::set_window_dark_mode(&webview, dark);
                        eval(format!("window.formAppearance26 = {dark}"));
                    }
                    if let Some(report) = ctx.take_report("formShot26") {
                        let name = report["name"].as_str().expect("form screenshot name");
                        assert!(matches!(name, "warning-light" | "warning-dark" | "done-light" | "done-dark" | "reset-light" | "reset-dark"));
                        assert!(form_shot.is_none());
                        snapshot::trigger_webview_png_snapshot(&webview, dir.join(format!("{name}.png")));
                        form_shot = Some(name.to_owned());
                    }
                    if form_shot.is_some() && snapshot::take_snapshot_finished().expect("form screenshot") {
                        let name = form_shot.take().expect("form screenshot was requested");
                        eprintln!("[{:?}] screenshot {name}", ctx.phase);
                        eval(format!("window.formShot26 = {name:?}"));
                    }
                }

                match ctx.phase {
                    Phase::WaitInit => {
                        if *saw_init.lock().unwrap() && ctx.phase_entered.elapsed() > Duration::from_millis(200) {
                            // Install test-only JS error listener & DOM selection helper (never in production code!)
                            eval(
                                r#"(() => {
                                    window.addEventListener('error', ev => {
                                        window.ipc.postMessage(JSON.stringify({__e2e_jserr: String(ev.message), line: ev.lineno}));
                                    });
                                    window.addEventListener('unhandledrejection', ev => {
                                        window.ipc.postMessage(JSON.stringify({__e2e_jserr: 'rejection: ' + String(ev.reason)}));
                                    });
                                    window.formFieldTest = field => state.inspector?.form?.fields.find(f=>f.field===field);
                                    window.formTextTest = field => formFieldTest(field)?.slots[0]?.text;
                                    window.waitFormTest = async (test, label) => {
                                        const deadline = performance.now() + 3000;
                                        while (!test() && performance.now() < deadline) {
                                            await new Promise(resolve=>requestAnimationFrame(resolve));
                                        }
                                        if (!test()) throw Error('Form did not settle: '+label);
                                    };
                                    window.settleFormTest = async () => {
                                        await waitFormTest(() => !pendingFormInputs.size && !sentFormInputs.size, 'input acknowledgement');
                                        await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
                                    };
                                    window.setFormTest = (id, value) => {
                                        const input = $(id);
                                        input.focus();
                                        input.value = value;
                                        input.dispatchEvent(new Event('input',{bubbles:true}));
                                    };
                                    window.probeSelect = ids => {
                                        const rows = Array.from(document.querySelectorAll('.vrow'));
                                        const byId = id => document.querySelector('.vrow[data-id="'+id+'"]');
                                        const first = byId(ids[0]);
                                        if (first) {
                                            first.dispatchEvent(new MouseEvent('mousedown', {bubbles: true, shiftKey: false}));
                                            if (ids.length > 1) {
                                                const last = byId(ids[ids.length - 1]);
                                                if (last) last.dispatchEvent(new MouseEvent('mousedown', {bubbles: true, shiftKey: true}));
                                            }
                                            return;
                                        }
                                        // Virtualized selection fallback for 100-row groups: selectAll or IPC select
                                        send({cmd: 'select', ids});
                                    };
                                    window.probeHitSave = () => {
                                        const btn = $('btnSave');
                                        const r = btn.getBoundingClientRect();
                                        const el = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
                                        return {
                                            hitOk: el === btn || (el && btn.contains(el)),
                                            hitTag: el ? el.tagName : null,
                                            hitClass: el ? el.className : null,
                                            toastCount: $('toasts').children.length
                                        };
                                    };
                                })()"#
                                    .into(),
                            );
                            if replay_form_audits {
                                eprintln!("[e2e] Focused replay of Audit24 and Audit26–28");
                                for script in [
                                    AUDIT09_REVIEW,
                                    include_str!("support/audit17.js"),
                                    include_str!("support/audit18.js"),
                                    include_str!("support/audit20.js"),
                                    include_str!("support/audit21.js"),
                                    include_str!("support/audit22.js"),
                                    include_str!("support/audit23.js"),
                                ] {
                                    eval(script.into());
                                }
                                ctx.audit21_cases = audit24::prepare(&ctx.temp_root.join("audit24"));
                                let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                                window.set_inner_size(LogicalSize::new(1080.0, 860.0));
                                let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                                ctx.enter(Phase::Audit24Load);
                            } else {
                                ctx.enter(Phase::CheckEmptyUi);
                            }
                        }
                    }

                    Phase::CheckEmptyUi => {
                        if !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "empty",
                                r#"{
                                    brandText: (document.querySelector('.brand-line')?.textContent || '').trim(),
                                    brandFullText: (document.querySelector('.brand')?.textContent || '').trim(),
                                    brandFontSize: parseFloat(getComputedStyle(document.querySelector('.brand-line')).fontSize),
                                    homeVisible: getComputedStyle($('homeWrap')).display !== 'none',
                                    dropText: (document.querySelector('#homeDropZone .drop-text')?.textContent || '').trim(),
                                    homeButtonCount: $('homeWrap').querySelectorAll('button').length,
                                    headerAddButtons: Array.from(document.querySelectorAll('header button')).map(b => b.textContent.trim())
                                }"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("empty") {
                            assert!(rep.get("error").is_none(), "JS error: {rep}");
                            assert_eq!(rep["brandText"].as_str(), Some("Редактор MP3-тегов · ID3v2.4 + UTF-8"));
                            assert!(!rep["brandFullText"].as_str().unwrap_or("").contains("Retag"));
                            let fs_px = rep["brandFontSize"].as_f64().unwrap_or(0.0);
                            assert!((15.0..=16.5).contains(&fs_px), "expected 15-16px, got {fs_px}");
                            assert_eq!(rep["homeVisible"].as_bool(), Some(true));
                            assert_eq!(rep["dropText"].as_str(), Some("Перетащите сюда MP3-файлы или папку"));
                            assert_eq!(rep["homeButtonCount"].as_u64(), Some(0));
                            let hdr = rep["headerAddButtons"].as_array().unwrap();
                            assert!(hdr.iter().any(|v| v.as_str().unwrap_or("").contains("Добавить файлы")));
                            assert!(hdr.iter().any(|v| v.as_str().unwrap_or("").contains("Папка")));

                            let _ = proxy.send_event(UserEvent::DragVisual { active: true, over_list: true });
                            ctx.enter(Phase::CheckDragOverOn);
                        }
                    }

                    Phase::CheckDragOverOn => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(60) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("dragOn", "{ active: $('homeDropZone').classList.contains('drop-active') }"));
                        }
                        if let Some(rep) = ctx.take_report("dragOn") {
                            assert_eq!(rep["active"].as_bool(), Some(true));
                            let _ = proxy.send_event(UserEvent::DragVisual { active: false, over_list: false });
                            ctx.enter(Phase::CheckDragOverOff);
                        }
                    }

                    Phase::CheckDragOverOff => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(60) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("dragOff", "{ active: $('homeDropZone').classList.contains('drop-active') }"));
                        }
                        if let Some(rep) = ctx.take_report("dragOff") {
                            assert_eq!(rep["active"].as_bool(), Some(false));
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: vec![ctx.album_dir.clone(), ctx.synth4[0].path.clone()],
                                position: None,
                            });
                            ctx.enter(Phase::WaitDropModalCancel);
                        }
                    }

                    Phase::WaitDropModalCancel => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(100) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "dropModal1",
                                "{ open: $('dropFolderModal').classList.contains('on'), subChecked: $('chkDropSubfolders').checked }",
                            ));
                        }
                        if let Some(rep) = ctx.take_report("dropModal1") {
                            assert_eq!(rep["open"].as_bool(), Some(true));
                            assert_eq!(rep["subChecked"].as_bool(), Some(false));
                            eval("cancelDropSubfolders()".into());
                            ctx.enter(Phase::WaitDropCancelled);
                        }
                    }

                    Phase::WaitDropCancelled => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(100) {
                            ctx.pending_eval_sent = true;
                            assert_eq!(state.ws.lock().unwrap().entries.len(), 0);
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: vec![ctx.album_dir.clone(), ctx.synth4[0].path.clone()],
                                position: None,
                            });
                            ctx.enter(Phase::WaitDropModalConfirm);
                        }
                    }

                    Phase::WaitDropModalConfirm => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(100) {
                            ctx.pending_eval_sent = true;
                            eval("confirmDropSubfolders()".into());
                            ctx.enter(Phase::WaitFourFilesLoaded);
                        }
                    }

                    Phase::WaitFourFilesLoaded => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 4
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready {
                            ctx.file_ids = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            eval("selectAllRows()".into());
                            ctx.enter(Phase::WaitAllFourSelected);
                        }
                    }

                    Phase::WaitAllFourSelected => {
                        if state.selected_ids.len() == 4 && ctx.phase_entered.elapsed() > Duration::from_millis(120) {
                            // Verify toast after adding files does NOT cover `#btnSave` center!
                            eval(send_report_js("hitAfterAdd", "probeHitSave()"));
                            ctx.enter(Phase::CheckToastNotBlockingSaveAfterAdd);
                        }
                    }

                    Phase::CheckToastNotBlockingSaveAfterAdd => {
                        if let Some(rep) = ctx.take_report("hitAfterAdd") {
                            assert_eq!(
                                rep["hitOk"].as_bool(),
                                Some(true),
                                "Toast must NOT block center of #btnSave after adding files: {rep}"
                            );
                            eval("openMetadata()".into());
                            ctx.enter(Phase::WaitBrowseSummaryOpen);
                        }
                    }

                    Phase::WaitBrowseSummaryOpen => {
                        if state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(120) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "summaryExtras",
                                r#"(() => {
                                    const json = JSON.stringify(summaryData || {});
                                    let geobCount = 0, tsseCount = 0;
                                    for (const cat of (summaryData?.extraCategories || [])) {
                                        for (const row of cat.items) {
                                            const lbl = (row.item.label || '') + ' ' + (row.item.logicalKey || '') + ' ' + (row.item.detail || '') + ' ' + (row.item.technicalId || '');
                                            if (lbl.includes('GEOB')) geobCount++;
                                            if (lbl.includes('TSSE')) tsseCount++;
                                        }
                                    }
                                    return {
                                        open: $('summaryModal').classList.contains('on'),
                                        forSave: summaryData?.forSave,
                                        geobCount,
                                        tsseCount,
                                        hasBinaryBlobInJson: json.includes('pictureBlob') || json.includes('"bytes":[')
                                    };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("summaryExtras") {
                            assert_eq!(rep["open"].as_bool(), Some(true));
                            assert_eq!(rep["forSave"].as_bool(), Some(false));
                            assert_eq!(rep["geobCount"].as_u64(), Some(4));
                            assert_eq!(rep["tsseCount"].as_u64(), Some(4));
                            assert_eq!(rep["hasBinaryBlobInJson"].as_bool(), Some(false));
                            eval("closeSummaryModal()".into());
                            ctx.enter(Phase::WaitBrowseSummaryClosed);
                        }
                    }

                    Phase::WaitBrowseSummaryClosed => {
                        if !state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(120) {
                            ctx.pending_eval_sent = true;
                            // Task 02 §1.1: "Разные значения" -> "Заменить" -> EMPTY input -> click Save directly!
                            // Albums on ALL 4 files MUST be preserved intact!
                            eval(
                                r#"(async () => {
                                    $('bseg_album').children[1].click();
                                    await waitFormTest(() => formFieldTest('album')?.mode === 'replace', 'album replace');
                                    setFormTest('bf_album','   ');
                                    $('bseg_artists').children[1].click();
                                    await waitFormTest(() => formFieldTest('artists')?.mode === 'replace', 'artists replace');
                                    setFormTest('bf_artist_0','');
                                    $('btnSave').click();
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::CheckEmptyBatchReplacePreservesAlbums);
                        }
                    }

                    Phase::CheckEmptyBatchReplacePreservesAlbums => {
                        if !state.busy_saving && ctx.phase_entered.elapsed() > Duration::from_millis(220) {
                            {
                                let ws = state.ws.lock().unwrap();
                                for (idx, &id) in ctx.file_ids.iter().enumerate() {
                                    let expected = if idx < 2 { "Альбом 1" } else { "Альбом 2" };
                                    assert_eq!(
                                        ws.entry(id).unwrap().analysis.as_ref().unwrap().album.as_deref(),
                                        Some(expected),
                                        "Empty batch Replace MUST NEVER delete individual album of file {idx}!"
                                    );
                                }
                            }
                            eprintln!("[e2e] Batch empty/whitespace Replace verified safe (all individual albums preserved)!");

                            // Now perform valid batch edit: Album="Проверка ё", Artists=["Лена", "Олег", ""], Autonumber 01/4..04/4
                            eval(
                                r#"(async () => {
                                    const alb = $('bf_album');
                                    alb.value = 'Проверка ё';
                                    alb.dispatchEvent(new Event('input'));
                                    const a0 = $('bf_artist_0');
                                    a0.value = 'Лена';
                                    a0.dispatchEvent(new Event('input'));
                                    $('addBatchArtist').click();
                                    await waitFormTest(() => $('bf_artist_1'), 'added artist');
                                    const a1 = $('bf_artist_1');
                                    a1.value = 'Олег';
                                    a1.dispatchEvent(new Event('input'));
                                    $('addBatchArtist').click();
                                    await waitFormTest(() => $('bf_artist_2'), 'extra empty artist');
                                    openAutonumberModal();
                                    $('anStart').value = '1';
                                    $('anDigits').value = '2';
                                    $('anSetTotal').checked = true;
                                    applyAutonumber();
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::WaitBatchAndAutonumApplied);
                        }
                    }

                    Phase::WaitBatchAndAutonumApplied => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.iter().all(|e| {
                                e.edits.album == FieldEdit::Set("Проверка ё".into())
                                    && e.analysis.as_ref().is_some_and(|analysis| analysis.artists == ["Лена", "Олег"])
                                    && matches!(e.edits.track, FieldEdit::Set(_))
                            })
                        };
                        if ready && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(100) {
                            ctx.pending_eval_sent = true;
                            // Task 02 §2: Immediately after autonumber toast, verify center of #btnSave via elementFromPoint!
                            eval(send_report_js("hitAfterAutonum", "probeHitSave()"));
                            ctx.enter(Phase::CheckToastNotBlockingSaveAfterAutonum);
                        }
                    }

                    Phase::CheckToastNotBlockingSaveAfterAutonum => {
                        if let Some(rep) = ctx.take_report("hitAfterAutonum") {
                            assert_eq!(
                                rep["hitOk"].as_bool(),
                                Some(true),
                                "Toast must NOT overlap #btnSave after autonumber: {rep}"
                            );
                            assert!(
                                rep["toastCount"].as_u64().unwrap_or(99) <= 2,
                                "Toast stack must stay capped <= 2: {rep}"
                            );
                            eval("$('btnSave').click()".into());
                            ctx.enter(Phase::WaitFirstSaveDone);
                        }
                    }

                    Phase::WaitFirstSaveDone => {
                        assert!(!state.summary_open, "4 clean files must save in 1 click without Summary!");
                        let done = !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(120)
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty();
                        if done {
                            let entries_order: Vec<(PathBuf, String)> = {
                                let ws = state.ws.lock().unwrap();
                                ws.entries
                                    .iter()
                                    .enumerate()
                                    .map(|(i, e)| (e.path.clone(), format!("{:02}/4", i + 1)))
                                    .collect()
                            };
                            for (p, expected_trck) in &entries_order {
                                let info = ctx.synth4.iter().find(|fi| fi.path == *p).unwrap();
                                let mut f = File::open(p).unwrap();
                                let sc = scan_mp3_file(&mut f).unwrap();
                                let frames = &sc.id3v2_blocks[0].frames;
                                let get_t = |id: &str| -> Vec<String> {
                                    match &frames.iter().find(|fr| fr.original_id == id).unwrap().content {
                                        ParsedFrameContent::Text { encoding_byte, values } => {
                                            assert_eq!(*encoding_byte, 3);
                                            values.iter().map(|v| v.decoded_initial.clone()).collect()
                                        }
                                        other => panic!("unexpected {id}: {other:?}"),
                                    }
                                };
                                assert_eq!(get_t("TRCK"), vec![expected_trck.clone()]);
                                assert_eq!(get_t("TALB"), vec!["Проверка ё".to_string()]);
                                assert_eq!(get_t("TPE1"), vec!["Лена".to_string(), "Олег".to_string()]);
                                assert_eq!(get_t("TSSE"), vec!["Google".to_string()]);
                                assert_eq!(read_exact_geob_frames(p), info.orig_geobs);
                                assert_eq!(read_preserved_sha256(p), info.orig_preserved_sha);
                                ctx.before_second_save
                                    .insert(p.clone(), (fs::read(p).unwrap(), fs::metadata(p).unwrap().modified().unwrap()));
                            }
                            eval("$('btnSave').click()".into());
                            ctx.enter(Phase::WaitSecondSaveUnchanged);
                        }
                    }

                    Phase::WaitSecondSaveUnchanged => {
                        if !state.busy_saving && ctx.phase_entered.elapsed() > Duration::from_millis(200) {
                            for (p, (old_b, old_m)) in &ctx.before_second_save {
                                assert_eq!(&fs::read(p).unwrap(), old_b);
                                assert_eq!(&fs::metadata(p).unwrap().modified().unwrap(), old_m);
                            }
                            window.set_inner_size(LogicalSize::new(900.0, 600.0));
                            ctx.enter(Phase::WaitResize900Layout);
                        }
                    }

                    Phase::WaitResize900Layout => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(240) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "layout900",
                                r#"(() => {
                                    // Trigger 3 rapid toasts and verify #btnSave center is STILL unobstructed at 900x600!
                                    app.toast('Уведомление 1', 'ok');
                                    app.toast('Уведомление 2', 'ok');
                                    app.toast('Уведомление 3', 'warn');
                                    const hit = probeHitSave();
                                    const vl = $('vlist');
                                    const overflow = vl.scrollWidth > vl.clientWidth;
                                    vl.scrollLeft = vl.scrollWidth;
                                    const vlRect = vl.getBoundingClientRect();
                                    const ths = Array.from($('tblHead').children).map(el => el.getBoundingClientRect());
                                    const row = document.querySelector('.vrow');
                                    const tds = row ? Array.from(row.children).map(el => el.getBoundingClientRect()) : [];
                                    let maxAlignDiff = 0;
                                    for (let i = 0; i < Math.min(ths.length, tds.length); i++) {
                                        maxAlignDiff = Math.max(maxAlignDiff, Math.abs(ths[i].left - tds[i].left), Math.abs(ths[i].width - tds[i].width));
                                    }
                                    const vis = r => r && r.right <= vlRect.right + 2 && r.left >= vlRect.left - 2;
                                    return {
                                        overflow,
                                        colCount: tds.length,
                                        maxAlignDiff,
                                        trackVisible: vis(tds[4]),
                                        discVisible: vis(tds[5]),
                                        statusVisible: vis(tds[6]),
                                        hitOk: hit.hitOk,
                                        toastCount: hit.toastCount
                                    };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("layout900") {
                            assert_eq!(rep["colCount"].as_u64(), Some(7));
                            assert_eq!(rep["overflow"].as_bool(), Some(true));
                            assert!(rep["maxAlignDiff"].as_f64().unwrap_or(99.0) <= 2.0);
                            assert_eq!(rep["trackVisible"].as_bool(), Some(true));
                            assert_eq!(rep["discVisible"].as_bool(), Some(true));
                            assert_eq!(rep["statusVisible"].as_bool(), Some(true));
                            assert_eq!(rep["hitOk"].as_bool(), Some(true), "900x600 toasts must NOT block #btnSave: {rep}");
                            assert!(rep["toastCount"].as_u64().unwrap_or(99) <= 2, "toasts capped <=2: {rep}");

                            window.set_inner_size(LogicalSize::new(1220.0, 780.0));
                            let id1 = ctx.file_ids[0];
                            eval(format!("probeSelect([{id1}])"));
                            ctx.enter(Phase::WaitSingleSelectedForRapid);
                        }
                    }

                    Phase::WaitSingleSelectedForRapid => {
                        if state.selected_ids == vec![ctx.file_ids[0]]
                            && !ctx.pending_eval_sent
                            && ctx.phase_entered.elapsed() > Duration::from_millis(140)
                        {
                            ctx.pending_eval_sent = true;
                            eval(
                                r#"(() => {
                                    const t = $('fTitle'), a = $('fAlbum');
                                    t.value = 'Быстрое название'; t.dispatchEvent(new Event('input'));
                                    a.value = 'Быстрый альбом'; a.dispatchEvent(new Event('input'));
                                    $('btnSave').click();
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::WaitRapidSaveDone);
                        }
                    }

                    Phase::WaitRapidSaveDone => {
                        let done = !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(160)
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty();
                        if done {
                            let p1 = state.ws.lock().unwrap().entry(ctx.file_ids[0]).unwrap().path.clone();
                            let mut f = File::open(&p1).unwrap();
                            let sc = scan_mp3_file(&mut f).unwrap();
                            let frames = &sc.id3v2_blocks[0].frames;
                            let get_one = |id: &str| {
                                frames.iter().find(|fr| fr.original_id == id).and_then(|fr| match &fr.content {
                                    ParsedFrameContent::Text { values, .. } => Some(values[0].decoded_initial.clone()),
                                    _ => None,
                                })
                            };
                            assert_eq!(get_one("TIT2").as_deref(), Some("Быстрое название"));
                            assert_eq!(get_one("TALB").as_deref(), Some("Быстрый альбом"));

                            let (id1, id2) = (ctx.file_ids[0], ctx.file_ids[1]);
                            eval(format!("probeSelect([{id1}, {id2}])"));
                            ctx.enter(Phase::WaitGroupASelected);
                        }
                    }

                    Phase::WaitGroupASelected => {
                        if state.selected_ids == vec![ctx.file_ids[0], ctx.file_ids[1]]
                            && !ctx.pending_eval_sent
                            && ctx.phase_entered.elapsed() > Duration::from_millis(140)
                        {
                            ctx.pending_eval_sent = true;
                            let (id3, id4) = (ctx.file_ids[2], ctx.file_ids[3]);
                            eval(format!(
                                r#"(() => {{
                                    const alb = $('bf_album');
                                    alb.value = 'Альбом Группы А';
                                    alb.dispatchEvent(new Event('input'));
                                    probeSelect([{id3}, {id4}]);
                                }})()"#
                            ));
                            ctx.enter(Phase::WaitGroupBSelected);
                        }
                    }

                    Phase::WaitGroupBSelected => {
                        if state.selected_ids == vec![ctx.file_ids[2], ctx.file_ids[3]]
                            && !ctx.pending_eval_sent
                            && ctx.phase_entered.elapsed() > Duration::from_millis(150)
                        {
                            ctx.pending_eval_sent = true;
                            {
                                let ws = state.ws.lock().unwrap();
                                assert_eq!(ws.entry(ctx.file_ids[0]).unwrap().edits.album, FieldEdit::Set("Альбом Группы А".into()));
                                assert_eq!(ws.entry(ctx.file_ids[1]).unwrap().edits.album, FieldEdit::Set("Альбом Группы А".into()));
                                assert_eq!(ws.entry(ctx.file_ids[2]).unwrap().edits.album, FieldEdit::Unchanged);
                                assert_eq!(ws.entry(ctx.file_ids[3]).unwrap().edits.album, FieldEdit::Unchanged);
                            }
                            // Select ONLY [id1], then trigger real Cmd+E menu action!
                            let id1 = ctx.file_ids[0];
                            eval(format!("probeSelect([{id1}])"));
                            ctx.enter(Phase::WaitCmdEExtrasOpen);
                        }
                    }

                    Phase::WaitCmdEExtrasOpen => {
                        if state.selected_ids == vec![ctx.file_ids[0]] && !ctx.step_flag {
                            ctx.step_flag = true;
                            // Exact Cmd+E native menu event!
                            let _ = proxy.send_event(UserEvent::Menu("meta.extras".into()));
                        }
                        if state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(200) {
                            ctx.pending_eval_sent = true;
                            let id1 = ctx.file_ids[0];
                            // Click real "+ Жанр" and "+ Композитор" buttons:
                            // Leave "+ Композитор" EMPTY, type "Джаз" in "+ Жанр" WITHOUT clicking "Добавить"!
                            // Trigger live background `updateSummary` while focused -> verify "Джаз" & focus survive!
                            eval(format!(
                                r#"(() => {{
                                    for (const label of ['+ Жанр', '+ Композитор']) {{
                                        Array.from($('sumBody').querySelectorAll('button')).find(el => el.textContent.trim() === label).click();
                                    }}
                                    const g = $('newex_{id1}_TCON');
                                    g.focus();
                                    g.value = 'Джаз';
                                    g.dispatchEvent(new Event('input'));
                                    // Simulate live background updateSummary while typing!
                                    app.updateSummary(summaryData);
                                    const gAfter = $('newex_{id1}_TCON');
                                    window.ipc.postMessage(JSON.stringify({{
                                        __e2e: 'cmdETyping',
                                        preservedVal: gAfter ? gAfter.value : null,
                                        preservedFocus: document.activeElement === gAfter,
                                        emptyComp: !!$('newex_{id1}_TCOM') && $('newex_{id1}_TCOM').value === ''
                                    }}));
                                }})()"#
                            ));
                        }
                        if let Some(rep) = ctx.take_report("cmdETyping") {
                            assert_eq!(rep["preservedVal"].as_str(), Some("Джаз"), "updateSummary must preserve active typing: {rep}");
                            assert_eq!(rep["preservedFocus"].as_bool(), Some(true), "updateSummary must preserve focus: {rep}");
                            assert_eq!(rep["emptyComp"].as_bool(), Some(true));
                            // Trigger real Cmd+S while browse Summary is open -> MUST NOT bypass summary!
                            let _ = proxy.send_event(UserEvent::Menu("file.save".into()));
                            ctx.enter(Phase::WaitCmdEBlockedByCmdS);
                        }
                    }

                    Phase::WaitCmdEBlockedByCmdS => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(140) {
                            ctx.pending_eval_sent = true;
                            assert!(state.summary_open, "Cmd+S must NOT bypass open Summary!");
                            assert!(!state.busy_saving, "Cmd+S must NOT start saving behind open browse Summary!");
                            // Click "Готово" WITHOUT clicking "Добавить" -> "Джаз" MUST persist, empty TCOM must NOT!
                            eval("closeSummaryModal()".into());
                            ctx.enter(Phase::WaitCmdEDonePreservedGenre);
                        }
                    }

                    Phase::WaitCmdEDonePreservedGenre => {
                        if !state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(140) {
                            ctx.pending_eval_sent = true;
                            let id1 = ctx.file_ids[0];
                            {
                                let ws = state.ws.lock().unwrap();
                                let ex = &ws.entry(id1).unwrap().edits.extra_edits;
                                assert!(
                                    ex.contains_key("TCON"),
                                    "Typed '+ Жанр' MUST be saved into drafts on 'Готово' without clicking 'Добавить'!"
                                );
                                assert!(
                                    !ex.contains_key("TCOM"),
                                    "Empty '+ Композитор' MUST write nothing!"
                                );
                            }
                            eprintln!("[e2e] '+ Жанр' auto-commit on 'Готово', empty '+ Композитор' no-op, live updateSummary preservation & Cmd+S non-bypass verified!");

                            // Task 02 §2: Open Summary on ONLY [id1] while BOTH id1 AND id2 (unselected!) have unsaved drafts,
                            // then press Cmd+Q -> click "Сохранить изменения" -> BOTH id1 & id2 must save cleanly!
                            let _ = proxy.send_event(UserEvent::Menu("meta.extras".into()));
                            ctx.enter(Phase::WaitSummaryOpenBeforeQuitPrompt);
                        }
                    }

                    Phase::WaitSummaryOpenBeforeQuitPrompt => {
                        if state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(120) {
                            ctx.pending_eval_sent = true;
                            let _ = proxy.send_event(UserEvent::Menu("app.quit".into()));
                            ctx.enter(Phase::WaitUnsavedPromptOnQuitFromSummary);
                        }
                    }

                    Phase::WaitUnsavedPromptOnQuitFromSummary => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(160) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "unsavedQuit",
                                "{ open: $('unsavedModal').classList.contains('on'), count: pendingUnsaved?.ids?.length || 0 }",
                            ));
                        }
                        if let Some(rep) = ctx.take_report("unsavedQuit") {
                            assert_eq!(rep["open"].as_bool(), Some(true));
                            assert_eq!(
                                rep["count"].as_u64(),
                                Some(2),
                                "Quit prompt must include BOTH selected id1 AND unselected id2: {rep}"
                            );
                            // Click "Сохранить изменения" while Summary was open!
                            eval("unsavedSave()".into());
                            ctx.enter(Phase::WaitUnsavedSaveFromSummaryDone);
                        }
                    }

                    Phase::WaitUnsavedSaveFromSummaryDone => {
                        // ForceQuit event handler transitions us to WaitComplexFilesLoaded once all unsaved files save!
                    }

                    Phase::WaitComplexFilesLoaded => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 2
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            ctx.complex_ids = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            let cid0 = ctx.complex_ids[0];
                            eval(format!("probeSelect([{cid0}])"));
                            ctx.enter(Phase::WaitComplexSummaryResolvedAndSaved);
                        }
                    }

                    Phase::WaitComplexSummaryResolvedAndSaved => {
                        let cid0 = ctx.complex_ids[0];
                        if state.selected_ids == vec![cid0] && !ctx.step_flag {
                            ctx.step_flag = true;
                            // Trigger Cmd+S -> opens Summary because complex_0 has CP1251 encoding + TALB conflict!
                            let _ = proxy.send_event(UserEvent::Menu("file.save".into()));
                        }
                        if state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(220) {
                            ctx.pending_eval_sent = true;
                            // Resolve CP1251 encoding, accept conflict, apply "Разделить по /" for AC/DC via real buttons!
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'confirmSuggestedEncodings',ids:[{cid0}]}});
                                    [...$('sumBody').querySelectorAll('button')]
                                        .find(x => x.textContent.startsWith('Принять предложенный приоритет')).click();
                                    [...$('sumBody').querySelectorAll('button')]
                                        .find(x => x.textContent === 'Разделить по /').click();
                                    // Edit COMM:eng: so we can test reload_reapply_edits mismatch resolution next!
                                    send({{cmd:'editExtra',fileId:{cid0},logicalKey:'COMM:eng:',kind:'comment',action:'set',value:'MyDraftComm'}});
                                }})()"#
                            ));
                        }
                        if ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(380) {
                            // Verify complex_0 is now Ready with split AC/DC -> ["AC", "DC"]!
                            {
                                let ws = state.ws.lock().unwrap();
                                let a = ws.entry(cid0).unwrap().analysis.as_ref().unwrap();
                                assert_eq!(a.title.as_deref(), Some("Привет"), "CP1251 encoding confirm failed");
                                assert_eq!(a.album.as_deref(), Some("AlbumFirst"), "Conflict priority accept failed");
                                assert_eq!(a.artists, vec!["AC", "DC"], "Slash split failed");
                            }
                            // Now modify complex_0 on disk removing COMM:eng: and trigger reloadFiles(reapplyEdits:true)!
                            let p0 = state.ws.lock().unwrap().entry(cid0).unwrap().path.clone();
                            let mut external_bytes = make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &text_utf8("ExternalTitle"))]);
                            external_bytes.extend_from_slice(&sample_mp3_audio());
                            fs::write(&p0, &external_bytes).unwrap();
                            eval(format!("reloadFiles([{cid0}], true)"));
                            ctx.enter(Phase::WaitReloadMismatchResolved);
                        }
                    }

                    Phase::WaitReloadMismatchResolved => {
                        let cid0 = ctx.complex_ids[0];
                        let has_mismatch = !state.ws.lock().unwrap().entry(cid0).unwrap().reload_mismatches.is_empty();
                        if has_mismatch && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            // Click real UI button "Применить правку" inside Summary!
                            eval(
                                r#"void (async () => {
                                    const btn = Array.from($('sumBody').querySelectorAll('button')).find(b => b.textContent.includes('Применить правку'));
                                    if (!btn) throw new Error('Missing ReloadMismatch resolution button in Summary!');
                                    btn.click();
                                    const deadline = performance.now() + 3000;
                                    while (summaryData.pictureIssues.some(row => row.decision.id === 'reload_mismatch:COMM:eng:')) {
                                        if (performance.now() > deadline) throw new Error('ReloadMismatch: comment was not confirmed');
                                        await new Promise(resolve => requestAnimationFrame(resolve));
                                    }
                                    const discard = [...$('sumBody').querySelectorAll('button')].find(b => b.textContent === 'Отбросить разделение');
                                    if (!discard) throw new Error('Removed AC/DC must require its own decision');
                                    discard.click();
                                })()"#
                                    .into(),
                            );
                        }
                        if ctx.pending_eval_sent
                            && state.ws.lock().unwrap().entry(cid0).unwrap().reload_mismatches.is_empty()
                        {
                            // Also test reloadFiles(reapplyEdits:false) discards drafts cleanly!
                            eval(format!("closeSummaryModal(); reloadFiles([{cid0}], false)"));
                            // Select complex_1 (read-only TIT2) and edit its title to test read-only UI actions!
                            let cid1 = ctx.complex_ids[1];
                            eval(format!("probeSelect([{cid1}])"));
                            ctx.enter(Phase::WaitReadOnlyHandled);
                        }
                    }

                    Phase::WaitReadOnlyHandled => {
                        let cid1 = ctx.complex_ids[1];
                        if state.selected_ids == vec![cid1] && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(200) {
                            ctx.step_flag = true;
                            eval(format!(
                                r#"(() => {{
                                    setFormTest('fTitle','ForbiddenRO');
                                    document.dispatchEvent(new KeyboardEvent('keydown', {{key:'s',metaKey:true,bubbles:true,cancelable:true}}));
                                }})()"#
                            ));
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(380) {
                            ctx.pending_eval_sent = true;
                            // Click real UI button "Оставить исходное значение" for read-only TIT2!
                            eval(
                                r#"(() => {
                                    const btn = Array.from($('sumBody').querySelectorAll('button')).find(b => b.textContent.includes('Оставить исходное значение'));
                                    if (!btn) throw new Error('Missing read-only revert button in Summary!');
                                    btn.click();
                                })()"#
                                    .into(),
                            );
                        }
                        if ctx.pending_eval_sent
                            && state.ws.lock().unwrap().entry(cid1).unwrap().edits.title == FieldEdit::Unchanged
                            && state.ws.lock().unwrap().entry(cid1).unwrap().analysis.as_ref().unwrap().title.as_deref() == Some("LockedTitle")
                        {
                            eprintln!("[e2e] Encodings, conflicts, slash split, both reload modes, ReloadMismatch UI button, and read-only revert UI button verified!");
                            eval("closeSummaryModal()".into());

                            // Full-clear forged token + valid token test on complex_0 (clean P4 with TIT2="ExternalTitle")!
                            let cid0 = ctx.complex_ids[0];
                            eval(format!(
                                r#"(async () => {{
                                    probeSelect([{cid0}]);
                                    await waitFormTest(() => state.inspector?.single?.id === {cid0}, 'full clear selection');
                                    setFormTest('fTitle','');
                                    send({{cmd:'startSave',ids:[{cid0}],fromSummary:false,confirmedFullClear:true}});
                                }})()"#
                            ));
                            ctx.enter(Phase::WaitForgedFullClearModal);
                        }
                    }

                    Phase::WaitForgedFullClearModal => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(160) {
                            ctx.pending_eval_sent = true;
                            assert!(state.pending_full_clear.is_some(), "Forged confirmedFullClear:true MUST be rejected!");
                            let tok = state.pending_full_clear.as_ref().unwrap().token.clone();
                            eval(format!(
                                r#"(() => {{
                                    setFormTest('fTitle','Keep');
                                    send({{cmd:'confirmFullClearSave',token:'{tok}'}});
                                }})()"#
                            ));
                            ctx.enter(Phase::WaitInvalidatedTokenRejected);
                        }
                    }

                    Phase::WaitInvalidatedTokenRejected => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(160) {
                            ctx.pending_eval_sent = true;
                            assert!(state.pending_full_clear.is_none());
                            let cid0 = ctx.complex_ids[0];
                            let p0 = state.ws.lock().unwrap().entry(cid0).unwrap().path.clone();
                            assert!(fs::read(&p0).unwrap().starts_with(b"ID3"));
                            eval(format!(
                                r#"(() => {{
                                    handleGlobalEscape();
                                    setFormTest('fTitle','');
                                    document.dispatchEvent(new KeyboardEvent('keydown', {{key:'s',metaKey:true,bubbles:true,cancelable:true}}));
                                }})()"#
                            ));
                            ctx.enter(Phase::WaitValidFullClearModal);
                        }
                    }

                    Phase::WaitValidFullClearModal => {
                        if state.pending_full_clear.is_some() && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(120) {
                            ctx.pending_eval_sent = true;
                            eval("proceedFullClear()".into());
                            ctx.enter(Phase::WaitFullClearSaved);
                        }
                    }

                    Phase::WaitFullClearSaved => {
                        let cid0 = ctx.complex_ids[0];
                        let done = !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(180)
                            && !state.ws.lock().unwrap().entry(cid0).unwrap().has_unsaved_changes();
                        if done {
                            let p0 = state.ws.lock().unwrap().entry(cid0).unwrap().path.clone();
                            assert!(!fs::read(&p0).unwrap().starts_with(b"ID3"), "Confirmed P0 clear must remove ID3");

                            // Check "Остановить" button sits ABOVE an open Summary modal (`elementFromPoint`)!
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'openSummary',ids:[{cid0}],forSave:true}});
                                    app.setBusy({{label:'Тест остановки…',cancellable:true,kind:'save'}});
                                }})()"#
                            ));
                            ctx.enter(Phase::CheckBusyStopAboveSummary);
                        }
                    }

                    Phase::CheckBusyStopAboveSummary => {
                        if state.summary_open && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(140) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "stopAboveSum",
                                r#"(() => {
                                    const btn = $('busyCancelBtn');
                                    const r = btn.getBoundingClientRect();
                                    const el = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
                                    app.setBusy(null);
                                    closeSummaryModal();
                                    return { hitStop: el === btn || (el && btn.contains(el)) };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("stopAboveSum") {
                            assert_eq!(rep["hitStop"].as_bool(), Some(true), "Busy 'Остановить' must be clickable ABOVE open Summary!");

                            // Add synth4[0] (has XABC with DLI "Hello") to test Disk Inspector Cmd+I + DLI logical view!
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: vec![ctx.synth4[0].path.clone()],
                                position: None,
                            });
                            ctx.enter(Phase::WaitInspectorRefusedMulti);
                        }
                    }

                    Phase::WaitInspectorRefusedMulti => {
                        let loaded = state.ws.lock().unwrap().entries.len() == 3 && !state.busy_importing;
                        if loaded && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            let ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            let dli_id = *ids.last().unwrap();
                            eval(format!(
                                r#"(() => {{
                                    probeSelect([{id0}, {dli_id}]);
                                    send({{cmd:'inspectDisk',id:{dli_id}}});
                                }})()"#,
                                id0 = ids[0],
                                dli_id = dli_id
                            ));
                        }
                        if ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(220) {
                            eval(send_report_js("inspMulti", "{ open: $('inspectModal').classList.contains('on') }"));
                        }
                        if let Some(rep) = ctx.take_report("inspMulti") {
                            assert_eq!(rep["open"].as_bool(), Some(false), "InspectDisk must be refused when >1 file selected!");
                            let dli_id = state.ws.lock().unwrap().entries.last().unwrap().id;
                            eval(format!("probeSelect([{dli_id}])"));
                            ctx.enter(Phase::WaitInspectorOpenedSingleDli);
                        }
                    }

                    Phase::WaitInspectorOpenedSingleDli => {
                        let dli_id = state.ws.lock().unwrap().entries.last().unwrap().id;
                        if state.selected_ids == vec![dli_id] && !ctx.step_flag {
                            ctx.step_flag = true;
                            // Exact Cmd+I native menu event!
                            let _ = proxy.send_event(UserEvent::Menu("meta.inspect".into()));
                        }
                        if ctx.step_flag && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(260) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "inspDli",
                                r#"(() => {
                                    const open = $('inspectModal').classList.contains('on');
                                    // Find the XABC row's paginated bytes button!
                                    const rows = Array.from($('inspModalBody').querySelectorAll('tr'));
                                    const xRow = rows.find(tr => tr.textContent.includes('XABC'));
                                    const btn = xRow ? xRow.querySelector('button[onclick*="openRawPager"]') : null;
                                    if (btn) btn.click();
                                    return { open, hasXabcBtn: !!btn };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("inspDli") {
                            assert_eq!(rep["open"].as_bool(), Some(true));
                            assert_eq!(rep["hasXabcBtn"].as_bool(), Some(true), "XABC frame button expected: {rep}");
                            ctx.enter(Phase::WaitRawSliceDliLogicalVerified);
                        }
                    }

                    Phase::WaitRawSliceDliLogicalVerified => {
                        if !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(160) {
                            ctx.step_flag = true;
                            eval("switchRawMode('logicalPayload'); switchRawView('text');".into());
                        }
                        if ctx.step_flag && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(320) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "dliLogical",
                                r#"{
                                    open: $('rawSliceModal').classList.contains('on'),
                                    totalLen: rawPager.lastResult ? rawPager.lastResult.totalLen : -1,
                                    text: rawPager.lastResult ? rawPager.lastResult.text : null
                                }"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("dliLogical") {
                            assert_eq!(rep["open"].as_bool(), Some(true));
                            assert_eq!(rep["totalLen"].as_u64(), Some(5), "XABC DLI logical length MUST be 5 (excluding 4-byte DLI): {rep}");
                            assert_eq!(rep["text"].as_str(), Some("Hello"), "XABC DLI logical text MUST be 'Hello': {rep}");
                            eval("closeDiskInspector()".into());
                            ctx.enter(Phase::WaitInspectorClosed);
                        }
                    }

                    Phase::WaitInspectorClosed => {
                        if state.active_inspect_file_id.is_none() && ctx.phase_entered.elapsed() > Duration::from_millis(100) {
                            eprintln!("[e2e] Cmd+I Disk Inspector + XABC DLI logical payload ('Hello' = 5 bytes) + clean close verified!");
                            // Clear workspace for T9 real WKWebView scenarios!
                            let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.ws.lock().unwrap().remove_entries(&all_ids);
                            let paths: Vec<PathBuf> = (0..100)
                                .map(|i| ctx.t9_clean_dir.join(format!("c_{i:03}.mp3")))
                                .collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::T9Load100Clean);
                        }
                    }

                    Phase::T9Load100Clean => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 100
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            ctx.t9_clean_ids = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            eval(
                                r#"(() => {
                                    selectAllRows();
                                    setTimeout(() => {
                                        const alb = $('bf_album');
                                        alb.value = 'T9 Clean 100';
                                        alb.dispatchEvent(new Event('input'));
                                        $('btnSave').click();
                                    }, 120);
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::T9Save100CleanOneClick);
                        }
                    }

                    Phase::T9Save100CleanOneClick => {
                        assert!(!state.summary_open, "T9: 100 clean files must save in 1 click without Summary!");
                        let done = !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(350)
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty()
                            && state.ws.lock().unwrap().entry(ctx.t9_clean_ids[0]).unwrap().analysis.as_ref().unwrap().album.as_deref() == Some("T9 Clean 100");
                        if done {
                            eprintln!("[e2e] T9: 100 clean files saved in 1 click without Summary!");
                            // Now add 5 CP1251 files, select 95 clean + 5 CP1251 = 100 mixed group!
                            let enc_paths: Vec<PathBuf> = (0..5)
                                .map(|i| ctx.t9_enc_dir.join(format!("e_{i:02}.mp3")))
                                .collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths: enc_paths, position: None });
                            ctx.enter(Phase::T9Load5Cp1251AndRunMixed95Of100);
                        }
                    }

                    Phase::T9Load5Cp1251AndRunMixed95Of100 => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 105
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            ctx.t9_enc_ids = state.ws.lock().unwrap().entries[100..105].iter().map(|e| e.id).collect();
                            let mut mix100: Vec<u64> = ctx.t9_clean_ids[0..95].to_vec();
                            mix100.extend_from_slice(&ctx.t9_enc_ids);
                            let mix_j = serde_json::to_string(&mix100).unwrap();
                            // Select 95 clean + 5 CP1251, batch edit album -> Click 1 ("Проверить и сохранить") opens Summary!
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'select',ids:{mix_j}}});
                                    setTimeout(() => {{
                                        const alb = $('bf_album');
                                        alb.value = 'T9 Mixed 95';
                                        alb.dispatchEvent(new Event('input'));
                                        $('btnSave').click();
                                    }}, 150);
                                }})()"#
                            ));
                            ctx.enter(Phase::T9ConfirmMixed95SaveTwoClicks);
                        }
                    }

                    Phase::T9ConfirmMixed95SaveTwoClicks => {
                        if state.summary_open && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(220) {
                            ctx.step_flag = true;
                            // Click 2: click real primary save button in Summary ("Сохранить готовые – 95 файлов, пропустить 5")!
                            eval(
                                r#"(() => {
                                    const btn = $('sumFoot').querySelector('button.primary');
                                    if (!btn || !btn.textContent.includes('95')) {
                                        throw new Error('Expected Summary save button for 95 ready, got: ' + (btn && btn.textContent));
                                    }
                                    btn.click();
                                })()"#
                                    .into(),
                            );
                        }
                        if ctx.step_flag
                            && !state.summary_open
                            && !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(500)
                        {
                            // Verify 95 clean saved, 5 CP1251 STILL unsaved/unconverted!
                            let unsaved = state.ws.lock().unwrap().unsaved_ids_in(None);
                            assert_eq!(unsaved.len(), 5, "5 skipped CP1251 files must remain unsaved after partial save!");
                            eprintln!("[e2e] T9: 100 mixed (95 ready + 5 unconfirmed CP1251) saved 95 in 2 clicks, skipped 5!");

                            // Trigger CloseRequested after partial save -> MUST block close and open #unsavedModal!
                            state.pending_close_check = true;
                            eval("app.flushBeforeClose()".into());
                            ctx.enter(Phase::T9CheckCloseBlockedAfterPartial);
                        }
                    }

                    Phase::T9CheckCloseBlockedAfterPartial => {
                        if !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(160) {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js(
                                "t9PartialClose",
                                "{ open: $('unsavedModal').classList.contains('on'), count: pendingUnsaved?.ids?.length || 0 }",
                            ));
                        }
                        if let Some(rep) = ctx.take_report("t9PartialClose") {
                            assert_eq!(rep["open"].as_bool(), Some(true), "Close after partial save MUST be blocked!");
                            assert_eq!(rep["count"].as_u64(), Some(5));
                            eval("closeModal('unsavedModal');".into());

                            // T9: Test 0 ready needing decision (5 CP1251 only) + 95 ready + 5 input errors (13/12 & 202я)!
                            let enc_j = serde_json::to_string(&ctx.t9_enc_ids).unwrap();
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'select',ids:{enc_j}}});
                                    setTimeout(() => $('btnSave').click(), 120);
                                }})()"#
                            ));
                            ctx.enter(Phase::T9Run95Plus5InputErrorsAndZeroReady);
                        }
                    }

                    Phase::T9Run95Plus5InputErrorsAndZeroReady => {
                        if state.summary_open && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(200) {
                            ctx.step_flag = true;
                            eval(send_report_js(
                                "t9ZeroReady",
                                r#"{
                                    btnDisabled: $('sumFoot').querySelector('button.primary')?.disabled === true,
                                    readyCount: summaryData?.savePlan?.readyToWriteIds?.length ?? -1
                                }"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("t9ZeroReady") {
                            assert_eq!(rep["readyCount"].as_u64(), Some(0));
                            assert_eq!(rep["btnDisabled"].as_bool(), Some(true), "0 ready must disable primary save button while allowing decisions!");
                            eval("closeSummaryModal()".into());

                            // Now test 95 clean ready + 5 input errors (`13/12` & `202я`)!
                            {
                                let mut ws = state.ws.lock().unwrap();
                                ws.replace_batch_field(&ctx.t9_clean_ids, FormField::Album, "T9 InputErr Mix");
                                ws.type_field(ctx.t9_clean_ids[95], FormField::Track, "13/12");
                                for &bid in &ctx.t9_clean_ids[96..100] {
                                    ws.type_field(bid, FormField::Year, "202я");
                                }
                            }
                            let c100_j = serde_json::to_string(&ctx.t9_clean_ids).unwrap();
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'select',ids:{c100_j}}});
                                    setTimeout(() => $('btnSave').click(), 120);
                                }})()"#
                            ));
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.pending_eval_sent
                            && !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(650)
                            && state.ws.lock().unwrap().entry(ctx.t9_clean_ids[0]).unwrap().analysis.as_ref().unwrap().album.as_deref() == Some("T9 InputErr Mix")
                            && !state.ws.lock().unwrap().entry(ctx.t9_clean_ids[0]).unwrap().has_unsaved_changes()
                        {
                            // Verify 95 saved, 5 input-error files kept their drafts (including 13/12 & 202я)!
                            {
                                let ws = state.ws.lock().unwrap();
                                assert_eq!(ws.entry(ctx.t9_clean_ids[95]).unwrap().edits.track, FieldEdit::Set("13/12".into()));
                                assert_eq!(ws.entry(ctx.t9_clean_ids[96]).unwrap().edits.year, FieldEdit::Set("202я".into()));
                            }
                            eprintln!("[e2e] T9: 0-ready Summary & 95-ready + 5-input-errors (13/12 & 202я) verified!");

                            // T9: Full-clear P0 cancel preserves drafts & file on disk!
                            let id_p0 = ctx.t9_clean_ids[0];
                            {
                                let mut ws = state.ws.lock().unwrap();
                                ws.type_field(id_p0, FormField::Title, "");
                                ws.type_field(id_p0, FormField::Album, "");
                            }
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'select',ids:[{id_p0}]}});
                                    setTimeout(() => $('btnSave').click(), 120);
                                }})()"#
                            ));
                            ctx.enter(Phase::T9CheckP0CancelPreservesDrafts);
                        }
                    }

                    Phase::T9CheckP0CancelPreservesDrafts => {
                        if state.pending_full_clear.is_some() && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval("cancelFullClear()".into());
                        }
                        if ctx.step_flag && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(240) {
                            ctx.pending_eval_sent = true;
                            let id_p0 = ctx.t9_clean_ids[0];
                            assert!(state.pending_full_clear.is_none());
                            assert!(state.ws.lock().unwrap().entry(id_p0).unwrap().has_unsaved_changes());
                            let p_p0 = state.ws.lock().unwrap().entry(id_p0).unwrap().path.clone();
                            assert!(fs::read(&p_p0).unwrap().starts_with(b"ID3"), "Cancelled P0 clear must keep file intact!");
                            eprintln!("[e2e] T9: Full-clear P0 cancel verified (drafts & file intact)!");

                            // Proceed to Task 03 Focus & Escape chain on 4 files!
                            eval("closeModal('reportModal');".into());
                            let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.ws.lock().unwrap().remove_entries(&all_ids);
                            state.selected_ids.clear();
                            let paths: Vec<PathBuf> = (0..4)
                                .map(|i| ctx.focus4_dir.join(format!("focus_{i:02}.mp3")))
                                .collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::FocusLoad4Files);
                        }
                    }

                    // =====================================================================
                    // Task 03: Focus & Escape Restoration Chain on 4 Files
                    // click row 0 -> Cmd+I -> "Закрыть" -> Cmd+A -> Cmd+E -> Escape
                    // + Cmd+A inside input + Escape on Unsaved & Full-Clear modals
                    // =====================================================================
                    Phase::FocusLoad4Files => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 4
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            ctx.focus4_ids = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            // Click real row 0 via mousedown -> triggers onRowClick -> focuses #vlist
                            eval(
                                r#"(() => {
                                    const row0 = document.querySelector('#vspacer .vrow[data-idx="0"]');
                                    if (!row0) throw new Error('Row 0 not found in #vspacer');
                                    row0.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::FocusClickRow0AndCmdI);
                        }
                    }

                    Phase::FocusClickRow0AndCmdI => {
                        if !ctx.step_flag
                            && state.selected_ids.len() == 1
                            && state.selected_ids[0] == ctx.focus4_ids[0]
                            && ctx.phase_entered.elapsed() > Duration::from_millis(120)
                        {
                            ctx.step_flag = true;
                            // Verify #vlist focused, then dispatch real Cmd+I keydown!
                            eval(send_report_js(
                                "focusBeforeI",
                                r#"(() => {
                                    const ae = document.activeElement ? document.activeElement.id : '';
                                    const modalOpen = hasAnyModalOpen();
                                    const selLen = state.selectedIds.length;
                                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'i', metaKey: true, bubbles: true, cancelable: true }));
                                    return { activeId: ae, modalOpen, selLen };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("focusBeforeI") {
                            assert_eq!(rep["modalOpen"].as_bool(), Some(false), "No modal should be open before Cmd+I!");
                            assert_eq!(rep["selLen"].as_u64(), Some(1), "Row 0 should be selected before Cmd+I!");
                            assert_eq!(rep["activeId"].as_str(), Some("vlist"), "Clicking row 0 must focus #vlist!");
                        }
                        if ctx.step_flag
                            && state.active_inspect_file_id == Some(ctx.focus4_ids[0])
                            && ctx.phase_entered.elapsed() > Duration::from_millis(260)
                        {
                            // Click real "Закрыть" button inside #inspectModal!
                            eval(send_report_js(
                                "focusCloseI",
                                r#"(() => {
                                    const wasOpen = $('inspectModal').classList.contains('on');
                                    const closeBtn = document.querySelector('#inspectModal .modal-foot button');
                                    if (!closeBtn) throw new Error('Close button missing in #inspectModal');
                                    closeBtn.click();
                                    const isClosed = !$('inspectModal').classList.contains('on');
                                    const ae = document.activeElement ? document.activeElement.id : '';
                                    return { wasOpen, isClosed, activeAfterClose: ae };
                                })()"#,
                            ));
                            ctx.enter(Phase::FocusCloseInspectAndCmdA);
                        }
                    }

                    Phase::FocusCloseInspectAndCmdA => {
                        if let Some(rep) = ctx.take_report("focusCloseI") {
                            assert_eq!(rep["wasOpen"].as_bool(), Some(true), "Cmd+I must open #inspectModal!");
                            assert_eq!(rep["isClosed"].as_bool(), Some(true), "Clicking Закрыть must close #inspectModal!");
                            assert_eq!(
                                rep["activeAfterClose"].as_str(),
                                Some("vlist"),
                                "Closing Disk Inspector must restore focus to #vlist!"
                            );
                            // Now dispatch real Cmd+A keydown on document!
                            eval(
                                r#"(() => {
                                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', metaKey: true, bubbles: true, cancelable: true }));
                                })()"#
                                    .into(),
                            );
                            ctx.step_flag = true;
                        }
                        if ctx.step_flag
                            && state.selected_ids.len() == 4
                            && !ctx.pending_eval_sent
                            && ctx.phase_entered.elapsed() > Duration::from_millis(180)
                        {
                            ctx.pending_eval_sent = true;
                            // Verify no HTML chrome text selected, then dispatch real Cmd+E!
                            eval(send_report_js(
                                "focusAfterA",
                                r#"(() => {
                                    const pageSel = (window.getSelection() ? window.getSelection().toString() : '');
                                    const ae = document.activeElement ? document.activeElement.id : '';
                                    const selCount = state.selectedIds.length;
                                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'e', metaKey: true, bubbles: true, cancelable: true }));
                                    return { pageSel, activeId: ae, selCount };
                                })()"#,
                            ));
                            ctx.enter(Phase::FocusCmdEAndEscape);
                        }
                    }

                    Phase::FocusCmdEAndEscape => {
                        if let Some(rep) = ctx.take_report("focusAfterA") {
                            assert_eq!(rep["selCount"].as_u64(), Some(4), "Cmd+A must select all 4 rows!");
                            assert_eq!(
                                rep["pageSel"].as_str(),
                                Some(""),
                                "Cmd+A on list must NEVER select page HTML text!"
                            );
                            assert_eq!(rep["activeId"].as_str(), Some("vlist"));
                        }
                        if state.summary_open && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(180) {
                            ctx.step_flag = true;
                            // Verify Summary opened for all 4 files, then press real Escape!
                            eval(send_report_js(
                                "focusCmdEEsc",
                                r#"(() => {
                                    const openCount = summaryData ? summaryData.files.length : 0;
                                    const isOpen = $('summaryModal').classList.contains('on');
                                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
                                    const closedAfterEsc = !$('summaryModal').classList.contains('on');
                                    const ae = document.activeElement ? document.activeElement.id : '';
                                    return { openCount, isOpen, closedAfterEsc, activeAfterEsc: ae };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("focusCmdEEsc") {
                            assert_eq!(rep["isOpen"].as_bool(), Some(true), "Cmd+E must open Summary modal!");
                            assert_eq!(rep["openCount"].as_u64(), Some(4), "Cmd+E Summary must include all 4 selected files!");
                            assert_eq!(rep["closedAfterEsc"].as_bool(), Some(true), "Escape must close Summary modal!");
                            assert_eq!(
                                rep["activeAfterEsc"].as_str(),
                                Some("vlist"),
                                "Escape from Summary must restore focus to #vlist!"
                            );
                            // Now test Cmd+A inside #bf_album input selects input text (NOT rows/page),
                            // and Escape on #unsavedModal & #fullClearModal does NOT confirm destructive actions!
                            eval(send_report_js(
                                "focusInputA",
                                r#"(() => {
                                    const alb = $('bf_album');
                                    alb.focus();
                                    alb.value = 'KeepDraft';
                                    alb.dispatchEvent(new Event('input'));
                                    alb.setSelectionRange(2, 2);
                                    handleSelectAllShortcut();
                                    const s0 = alb.selectionStart;
                                    const s1 = alb.selectionEnd;
                                    void settleFormTest().then(() => $('btnFinishBatch').click());
                                    return { s0, s1, valLen: alb.value.length };
                                })()"#,
                            ));
                            ctx.enter(Phase::FocusInputCmdAAndModalEscapes);
                        }
                    }

                    Phase::FocusInputCmdAAndModalEscapes => {
                        if let Some(rep) = ctx.take_report("focusInputA") {
                            assert_eq!(rep["s0"].as_u64(), Some(0), "Cmd+A inside input must select from 0!");
                            assert_eq!(rep["s1"].as_u64(), Some(9), "Cmd+A inside input must select full input text!");
                            // Trigger #unsavedModal by requesting removal of the 4 modified files!
                            let ids_j = serde_json::to_string(&ctx.focus4_ids).unwrap();
                            eval(format!(
                                r#"setTimeout(() => send({{cmd:'requestRemove',ids:{ids_j}}}), 100);"#
                            ));
                        }
                        if !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(320) {
                            ctx.step_flag = true;
                            eval(send_report_js(
                                "focusEscUnsaved",
                                r#"(() => {
                                    const wasOpen = $('unsavedModal').classList.contains('on');
                                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
                                    const isClosed = !$('unsavedModal').classList.contains('on');
                                    return { wasOpen, isClosed };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("focusEscUnsaved") {
                            assert_eq!(rep["wasOpen"].as_bool(), Some(true), "RequestRemove with drafts must open #unsavedModal!");
                            assert_eq!(rep["isClosed"].as_bool(), Some(true), "Escape must close #unsavedModal!");
                            // Verify ALL 4 files AND ALL 4 drafts are STILL intact (Escape did NOT discard/remove)!
                            let ws = state.ws.lock().unwrap();
                            assert_eq!(ws.entries.len(), 4, "Escape on #unsavedModal must NOT remove files!");
                            assert_eq!(ws.unsaved_ids_in(None).len(), 4, "Escape on #unsavedModal must NOT lose edits!");
                            drop(ws);

                            // Also verify Escape on #fullClearModal cancels P0 without deleting tags!
                            let f0 = ctx.focus4_ids[0];
                            {
                                let mut ws = state.ws.lock().unwrap();
                                ws.type_field(f0, FormField::Title, "");
                                ws.type_field(f0, FormField::Album, "");
                            }
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'select',ids:[{f0}]}});
                                    setTimeout(() => $('btnSave').click(), 120);
                                }})()"#
                            ));
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.pending_eval_sent && state.pending_full_clear.is_some() {
                            ctx.pending_eval_sent = false;
                            eval(send_report_js(
                                "focusEscFullClear",
                                r#"(() => {
                                    const wasOpen = $('fullClearModal').classList.contains('on');
                                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
                                    const isClosed = !$('fullClearModal').classList.contains('on');
                                    return { wasOpen, isClosed };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("focusEscFullClear") {
                            assert_eq!(rep["wasOpen"].as_bool(), Some(true), "#fullClearModal must be open!");
                            assert_eq!(rep["isClosed"].as_bool(), Some(true), "Escape must close #fullClearModal!");
                            assert!(state.pending_full_clear.is_none(), "Escape must cancel pending P0 token!");
                            assert!(
                                state.ws.lock().unwrap().entry(ctx.focus4_ids[0]).unwrap().has_unsaved_changes(),
                                "Escape on #fullClearModal must preserve drafts!"
                            );
                            eprintln!("[e2e] Task 03 Focus & Escape chain verified (row -> Cmd+I -> Close -> Cmd+A -> Cmd+E -> Escape + input Cmd+A + safe modal Escapes)!");

                            // Clear workspace and proceed to synthetic single-file `before.bin` probe!
                            let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.ws.lock().unwrap().remove_entries(&all_ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: vec![ctx.before_bin_path.clone()],
                                position: None,
                            });
                            ctx.enter(Phase::BeforeBinLoadAndSaveOneClick);
                        }
                    }

                    // =====================================================================
                    // Task 03: Synthetic Single-File `before.bin` Probe (1-Click Album Edit)
                    // =====================================================================
                    Phase::BeforeBinLoadAndSaveOneClick => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 1
                                && !state.busy_importing
                                && ws.entries[0].snapshot.is_some()
                                && !ws.entries[0].loading_snapshot
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            let id = {
                                let ws = state.ws.lock().unwrap();
                                assert_eq!(
                                    ws.entries[0].readiness(),
                                    retag::model::ReadinessKind::Ready,
                                    "Synthetic before.bin must be Ready!"
                                );
                                ws.entries[0].id
                            };
                            eval(format!(
                                r#"(() => {{
                                    send({{cmd:'select',ids:[{id}]}});
                                    setTimeout(() => {{
                                        const alb = $('fAlbum');
                                        alb.value = 'Album';
                                        alb.dispatchEvent(new Event('input'));
                                        setTimeout(() => $('btnSave').click(), 60);
                                    }}, 120);
                                }})()"#
                            ));
                            ctx.enter(Phase::BeforeBinVerifyDisk);
                        }
                    }

                    Phase::BeforeBinVerifyDisk => {
                        assert!(!state.summary_open, "Synthetic before.bin Album-only edit must save in 1 click without Summary!");
                        let done = !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(320)
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty()
                            && state.ws.lock().unwrap().entries[0].analysis.as_ref().unwrap().album.as_deref() == Some("Album");
                        if done {
                            let saved_bytes = fs::read(&ctx.before_bin_path).unwrap();
                            assert!(
                                saved_bytes.ends_with(&ctx.audit03_audio),
                                "Synthetic before.bin audio tail MUST be byte-for-byte identical!"
                            );
                            let frames = read_raw_v24_frames(&ctx.before_bin_path);
                            assert_eq!(frames.len(), 4, "Expected exactly 4 frames (TALB, TDRC, TXXX, TSSE), got {:?}", frames.iter().map(|f| &f.0).collect::<Vec<_>>());
                            let find_f = |id: &str| frames.iter().find(|f| f.0 == id).cloned().unwrap_or_else(|| panic!("Missing frame {id}"));
                            assert_eq!(find_f("TALB").2, b"\x03Album");
                            assert_eq!(find_f("TDRC").2, b"\x032020\x002021", "Multi-value TDRC must be preserved verbatim!");
                            assert_eq!(
                                find_f("TXXX").2,
                                b"\x03REPLAYGAIN_TRACK_GAIN\x00-6.00 dB\x00-8.00 dB",
                                "Multi-value TXXX ReplayGain must be preserved verbatim!"
                            );
                            let tsse = find_f("TSSE");
                            assert_eq!(tsse.1, [0x10, 0x00], "Read-only flag [0x10, 0x00] on TSSE must be preserved!");
                            assert_eq!(tsse.2, b"\x03Google\x00", "Read-only TSSE payload (incl. trailing NUL) must be preserved verbatim!");
                            eprintln!("[e2e] Task 03 Synthetic before.bin single-file 1-click Album edit verified byte-for-byte!");

                            // Clear workspace and drop the 8-file group!
                            let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.ws.lock().unwrap().remove_entries(&all_ids);
                            state.selected_ids.clear();
                            let paths: Vec<PathBuf> = ctx.audit03_files.iter().map(|(_, p, _, _)| p.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit03Load8Files);
                        }
                    }

                    // =====================================================================
                    // Task 03: 8-File Group Scenario (audit_03_gui) + Candidate #1 Choice
                    // =====================================================================
                    Phase::Audit03Load8Files => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 8
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            {
                                let ws = state.ws.lock().unwrap();
                                for e in &ws.entries {
                                    let stem = e.file_name.trim_end_matches(".mp3");
                                    match stem {
                                        "date" | "gain" | "control" => assert_eq!(
                                            e.readiness(),
                                            retag::model::ReadinessKind::Ready,
                                            "{stem} must be Ready!"
                                        ),
                                        "sync" | "people" | "music" | "title" | "count" => assert_eq!(
                                            e.readiness(),
                                            retag::model::ReadinessKind::NeedsDecision,
                                            "{stem} must be NeedsDecision!"
                                        ),
                                        other => panic!("Unexpected audit03 file {other}"),
                                    }
                                }
                            }
                            // Select all 8, batch set Album="Album", click #btnSave -> Summary opens!
                            eval(
                                r#"(() => {
                                    selectAllRows();
                                    setTimeout(() => {
                                        const alb = $('bf_album');
                                        alb.value = 'Album';
                                        alb.dispatchEvent(new Event('input'));
                                        $('btnSave').click();
                                    }, 140);
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::Audit03PartialSave3Of8);
                        }
                    }

                    Phase::Audit03PartialSave3Of8 => {
                        if state.summary_open && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(220) {
                            ctx.step_flag = true;
                            // Verify Summary shows 3 ready + 5 needing decision, click primary CTA WITHOUT resolving!
                            eval(send_report_js(
                                "audit03PartialSummary",
                                r#"(() => {
                                    const readyN = summaryData?.savePlan?.readyToWriteIds?.length ?? -1;
                                    const notReadyN = summaryData?.savePlan?.notReadyIds?.length ?? -1;
                                    const confN = summaryData?.conflicts?.length ?? -1;
                                    const previews = (summaryData?.conflicts || []).map(row => ({
                                        file: row.fileName,
                                        cands: row.conflict.candidates.map(c => c.valuePreview)
                                    }));
                                    const btn = $('sumFoot').querySelector('button.primary');
                                    btn.click();
                                    return { readyN, notReadyN, confN, previews };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("audit03PartialSummary") {
                            assert_eq!(rep["readyN"].as_u64(), Some(3), "Expected 3 ready (date, gain, control)!");
                            assert_eq!(rep["notReadyN"].as_u64(), Some(5), "Expected 5 needing decision!");
                            assert_eq!(rep["confN"].as_u64(), Some(5), "Expected 5 blocking conflicts!");
                            // Verify EVERY conflict has 2 visibly distinct previews!
                            for item in rep["previews"].as_array().unwrap() {
                                let cands = item["cands"].as_array().unwrap();
                                assert_eq!(cands.len(), 2);
                                assert_ne!(
                                    cands[0].as_str(),
                                    cands[1].as_str(),
                                    "Conflict candidates on {} must have visibly distinct previews!",
                                    item["file"]
                                );
                            }
                        }
                        if ctx.step_flag
                            && !state.summary_open
                            && !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(550)
                        {
                            // Verify disk bytes, mtime, audio tails, and preserved drafts for ALL 8 files!
                            let ws = state.ws.lock().unwrap();
                            for (name, path, orig_bytes, orig_mtime) in &ctx.audit03_files {
                                let cur_bytes = fs::read(path).unwrap();
                                assert!(
                                    cur_bytes.ends_with(&ctx.audit03_audio),
                                    "Audio tail altered on {name}!"
                                );
                                let entry = ws.entries.iter().find(|e| e.path == *path).unwrap();
                                match name.as_str() {
                                    "date" => {
                                        let frs = read_raw_v24_frames(path);
                                        assert_eq!(frs.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03Album");
                                        assert_eq!(frs.iter().find(|f| f.0 == "TDRC").unwrap().2, b"\x032020\x002021");
                                        assert!(!entry.has_unsaved_changes());
                                    }
                                    "gain" => {
                                        let frs = read_raw_v24_frames(path);
                                        assert_eq!(frs.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03Album");
                                        assert_eq!(
                                            frs.iter().find(|f| f.0 == "TXXX").unwrap().2,
                                            b"\x03REPLAYGAIN_TRACK_GAIN\x00-6.00 dB\x00-8.00 dB"
                                        );
                                        assert!(!entry.has_unsaved_changes());
                                    }
                                    "control" => {
                                        let frs = read_raw_v24_frames(path);
                                        assert_eq!(frs.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03Album");
                                        assert_eq!(frs.iter().find(|f| f.0 == "TIT2").unwrap().2, b"\x03OK");
                                        assert!(!entry.has_unsaved_changes());
                                    }
                                    "sync" | "people" | "music" | "title" | "count" => {
                                        assert_eq!(
                                            &cur_bytes, orig_bytes,
                                            "Unresolved conflict file {name} MUST NOT be altered on disk!"
                                        );
                                        let cur_mtime = fs::metadata(path).unwrap().modified().unwrap();
                                        assert_eq!(
                                            cur_mtime, *orig_mtime,
                                            "Unresolved conflict file {name} mtime MUST NOT change!"
                                        );
                                        assert!(
                                            entry.has_unsaved_changes(),
                                            "Skipped conflict file {name} MUST keep its unsaved Album draft!"
                                        );
                                        assert_eq!(
                                            entry.edits.album,
                                            FieldEdit::Set("Album".into()),
                                            "Draft Album='Album' must remain on {name}!"
                                        );
                                    }
                                    _ => unreachable!(),
                                }
                            }
                            let skipped_ids: Vec<u64> = ws
                                .entries
                                .iter()
                                .filter(|e| e.has_unsaved_changes())
                                .map(|e| e.id)
                                .collect();
                            assert_eq!(skipped_ids.len(), 5);
                            drop(ws);
                            eprintln!("[e2e] Task 03 8-file group partial save verified: 3 saved intact, 5 skipped with identical bytes/mtime & preserved drafts!");

                            // Now close any save report modal, select the 5 skipped files, and open Summary to choose candidate #1!
                            let s_j = serde_json::to_string(&skipped_ids).unwrap();
                            eval(format!(
                                r#"(() => {{
                                    closeModal('reportModal');
                                    send({{cmd:'select',ids:{s_j}}});
                                    setTimeout(() => $('btnSave').click(), 120);
                                }})()"#
                            ));
                            ctx.enter(Phase::Audit03OpenSummaryAndChooseSecondVariant);
                        }
                    }

                    Phase::Audit03OpenSummaryAndChooseSecondVariant => {
                        if state.summary_open && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(200) {
                            ctx.step_flag = true;
                            // Click the 2nd radio button (index 1) in EVERY .conf-card!
                            eval(
                                r#"(() => {
                                    const cards = Array.from(document.querySelectorAll('#sumBody .conf-card'));
                                    if (cards.length !== 5) throw new Error('Expected 5 conf-cards, got ' + cards.length);
                                    for (const card of cards) {
                                        const radios = card.querySelectorAll('input[type="radio"]');
                                        if (radios.length !== 2) throw new Error('Expected 2 radio candidates');
                                        radios[1].checked = true;
                                        radios[1].dispatchEvent(new Event('change', { bubbles: true }));
                                    }
                                })()"#
                                    .into(),
                            );
                        }
                        if ctx.step_flag && !ctx.pending_eval_sent && ctx.phase_entered.elapsed() > Duration::from_millis(550) {
                            // Verify all 5 are now Ready, then click Save CTA in Summary!
                            let all_ready = {
                                let ws = state.ws.lock().unwrap();
                                ws.entries.iter().all(|e| e.readiness() == retag::model::ReadinessKind::Ready)
                            };
                            if all_ready {
                                ctx.pending_eval_sent = true;
                                eval("$('sumFoot').querySelector('button.primary').click()".into());
                                ctx.enter(Phase::Audit03Verify5ResolvedSavedAndReopen);
                            }
                        }
                    }

                    Phase::Audit03Verify5ResolvedSavedAndReopen => {
                        let done = !state.summary_open
                            && !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(450)
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty();
                        if done {
                            // Verify on disk ALL 5 files now contain candidate #1 (2nd variant) + TALB="Album"!
                            for (name, path, _, _) in &ctx.audit03_files {
                                let cur = fs::read(path).unwrap();
                                assert!(cur.ends_with(&ctx.audit03_audio), "Audio tail mismatch on {name}!");
                                let frs = read_raw_v24_frames(path);
                                assert_eq!(frs.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03Album");
                                match name.as_str() {
                                    "sync" => {
                                        let sylt = &frs.iter().find(|f| f.0 == "SYLT").unwrap().2;
                                        assert!(sylt.ends_with(&2500u32.to_be_bytes()), "sync must write 2nd variant (2500ms), got {sylt:?}");
                                    }
                                    "people" => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "TIPL").unwrap().2, b"\x03producer\x00Bob");
                                    }
                                    "music" => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "TMCL").unwrap().2, b"\x03guitar\x00Bob");
                                    }
                                    "title" => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "TIT2").unwrap().2, b"\x03A\x00B");
                                    }
                                    "count" => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "PCNT").unwrap().2, b"\x00\x00\x00\x09");
                                    }
                                    _ => {}
                                }
                            }
                            eprintln!("[e2e] Task 03 5 conflicting files saved with 2nd variant verified on disk! Reopening...");
                            // Remove all & reopen the 5 files to verify clean reopen!
                            let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.ws.lock().unwrap().remove_entries(&all_ids);
                            state.selected_ids.clear();
                            let paths5: Vec<PathBuf> = ctx
                                .audit03_files
                                .iter()
                                .filter(|(n, _, _, _)| matches!(n.as_str(), "sync" | "people" | "music" | "title" | "count"))
                                .map(|(_, p, _, _)| p.clone())
                                .collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths: paths5, position: None });
                            ctx.enter(Phase::Audit03VerifyReopened5);
                        }
                    }

                    Phase::Audit03VerifyReopened5 => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 5
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready {
                            {
                                let ws = state.ws.lock().unwrap();
                                for e in &ws.entries {
                                    assert_eq!(e.readiness(), retag::model::ReadinessKind::Ready, "Reopened {} must be Ready!", e.file_name);
                                    let an = e.analysis.as_ref().unwrap();
                                    assert_eq!(an.album.as_deref(), Some("Album"));
                                    assert!(an.conflicts.is_empty(), "Reopened {} must have 0 conflicts!", e.file_name);
                                    if e.file_name == "title.mp3" {
                                        let raw_frs = read_raw_v24_frames(&e.path);
                                        assert_eq!(raw_frs.iter().find(|f| f.0 == "TIT2").unwrap().2, b"\x03A\x00B");
                                    }
                                }
                            }
                            eprintln!("[e2e] Task 03 5 resolved files reopened cleanly with candidate #1 intact!");

                            // Clear workspace and drop the Full T9 Typical 100-file group!
                            let all_ids: Vec<u64> = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.ws.lock().unwrap().remove_entries(&all_ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.t9_typical_paths.clone(),
                                position: None,
                            });
                            ctx.enter(Phase::T9TypicalLoad100);
                        }
                    }

                    // =====================================================================
                    // Task 03: Full T9 Typical 100-File Group (spec lines 1060-1083)
                    // Saved in <= 2 clicks through a SINGLE Summary!
                    // =====================================================================
                    Phase::T9TypicalLoad100 => {
                        let ready = {
                            let ws = state.ws.lock().unwrap();
                            ws.entries.len() == 100
                                && !state.busy_importing
                                && ws.entries.iter().all(|e| e.snapshot.is_some() && !e.loading_snapshot)
                        };
                        if ready && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            {
                                let ws = state.ws.lock().unwrap();
                                for e in &ws.entries {
                                    assert_eq!(
                                        e.readiness(),
                                        retag::model::ReadinessKind::Ready,
                                        "T9 Typical file {} MUST be Ready, got {:?} (issues: {:?})",
                                        e.file_name,
                                        e.readiness(),
                                        e.analysis.as_ref().map(|a| (&a.conflicts, &a.pending_encodings, &a.decisions))
                                    );
                                }
                            }
                            // Select all 100, batch-edit Album, Click 1: #btnSave!
                            eval(
                                r#"(() => {
                                    selectAllRows();
                                    setTimeout(() => {
                                        const alb = $('bf_album');
                                        alb.value = 'T9 Typical 100';
                                        alb.dispatchEvent(new Event('input'));
                                        $('btnSave').click();
                                    }, 160);
                                })()"#
                                    .into(),
                            );
                            ctx.enter(Phase::T9TypicalSave100TwoClicks);
                        }
                    }

                    Phase::T9TypicalSave100TwoClicks => {
                        if state.summary_open && !ctx.step_flag && ctx.phase_entered.elapsed() > Duration::from_millis(250) {
                            ctx.step_flag = true;
                            // Verify SINGLE Summary shows 100/100 ready, 0 blocking decisions, then Click 2!
                            eval(send_report_js(
                                "t9TypicalSum",
                                r#"(() => {
                                    const readyN = summaryData?.savePlan?.readyToWriteIds?.length ?? -1;
                                    const notReadyN = summaryData?.savePlan?.notReadyIds?.length ?? -1;
                                    const unconfEnc = (summaryData?.encodingItems || []).filter(x => !x.item.confirmed).length;
                                    const unresConf = (summaryData?.conflicts || []).filter(x => x.conflict.chosenIndex == null).length;
                                    const btn = $('sumFoot').querySelector('button.primary');
                                    const btnText = btn ? btn.textContent : '';
                                    btn.click();
                                    return { readyN, notReadyN, unconfEnc, unresConf, btnText };
                                })()"#,
                            ));
                        }
                        if let Some(rep) = ctx.take_report("t9TypicalSum") {
                            assert_eq!(rep["readyN"].as_u64(), Some(100), "All 100 typical T9 files must be Ready in 1 Summary!");
                            assert_eq!(rep["notReadyN"].as_u64(), Some(0));
                            assert_eq!(rep["unconfEnc"].as_u64(), Some(0), "Typical T9 group must require 0 encoding clicks!");
                            assert_eq!(rep["unresConf"].as_u64(), Some(0), "Typical T9 group must require 0 conflict clicks!");
                        }
                        if ctx.step_flag
                            && !state.summary_open
                            && !state.busy_saving
                            && ctx.phase_entered.elapsed() > Duration::from_millis(700)
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty()
                        {
                            // Independently inspect representative files from all 10 categories on disk!
                            for &idx in &[0usize, 10, 20, 21, 30, 40, 41, 50, 60, 70, 80, 81, 90] {
                                let p = &ctx.t9_typical_paths[idx];
                                let raw = fs::read(p).unwrap();
                                assert!(raw.ends_with(&ctx.t9_typical_audio), "T9 typical audio altered on idx={idx}!");
                                let mut f = File::open(p).unwrap();
                                let sc = scan_mp3_file(&mut f).unwrap();
                                assert!(sc.id3v1.is_none(), "ID3v1 must be removed after P4 save on idx={idx}!");
                                assert_eq!(sc.id3v2_blocks.len(), 1);
                                assert_eq!(sc.id3v2_blocks[0].version, retag::tags::id3v2::Id3v2Version::V2_4);
                                let frs = read_raw_v24_frames(p);
                                assert_eq!(frs.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03T9 Typical 100");
                                match idx {
                                    10 => assert_eq!(frs.iter().find(|f| f.0 == "TRCK").unwrap().2, b"\x033/12"),
                                    20 | 21 => assert_eq!(frs.iter().find(|f| f.0 == "TDRC").unwrap().2, b"\x032020-02-29"),
                                    30 => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "TIT2").unwrap().2, b"\x03Very Long Descriptive Track Title Exceeding 30 Chars");
                                        assert_eq!(frs.iter().find(|f| f.0 == "TPE1").unwrap().2, b"\x03Padded Artist");
                                    }
                                    40 | 41 => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "TIT2").unwrap().2, "\x03Привет мир".as_bytes());
                                        assert_eq!(frs.iter().find(|f| f.0 == "TPE1").unwrap().2, "\x03Кино".as_bytes());
                                    }
                                    50 => assert!(frs.iter().all(|f| f.0 != "TCON"), "Genre 255 must not write TCON!"),
                                    60 => assert_eq!(frs.iter().find(|f| f.0 == "TPE1").unwrap().2, b"\x03Lennon/McCartney"),
                                    70 => {
                                        for fid in ["TSSE", "TIT1", "TIT3", "TLAN", "TMED", "TOAL", "WOAR", "WPUB"] {
                                            assert!(frs.iter().any(|f| f.0 == fid), "Missing preserved standard frame {fid} on idx=70!");
                                        }
                                    }
                                    80 | 81 => {
                                        let sylt_fr = sc.id3v2_blocks[0].frames.iter().find(|fr| fr.original_id == "SYLT").unwrap();
                                        if let ParsedFrameContent::SyncLyrics { fragments, .. } = &sylt_fr.content {
                                            assert_eq!(fragments.len(), 3);
                                            assert_eq!(fragments[0].timestamp, 1000);
                                            assert_eq!(fragments[1].timestamp, 2000);
                                            assert_eq!(fragments[2].timestamp, 3500);
                                        } else {
                                            panic!("Expected ParsedFrameContent::SyncLyrics on idx={idx}");
                                        }
                                    }
                                    90 => {
                                        assert_eq!(frs.iter().find(|f| f.0 == "TRCK").unwrap().2, b"\x031/10");
                                        assert_eq!(frs.iter().find(|f| f.0 == "MCDI").unwrap().2, &[0x01, 0x02, 0xAA, 0xBB, 0xCC, 0xDD]);
                                    }
                                    _ => {}
                                }
                            }
                            eprintln!("[e2e] Task 03 Full T9 Typical 100-file group saved 100/100 in 2 clicks through 1 Summary + verified on disk!");

                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: vec![ctx.audit04_cases[0].0.clone()],
                                position: None,
                            });
                            ctx.enter(Phase::Audit04LoadSingle);
                        }
                    }

                    Phase::Audit04LoadSingle => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 1 && ws.entries[0].snapshot.is_some() {
                            let id = ws.entries[0].id;
                            if !ctx.step_flag {
                                ctx.step_flag = true;
                                eval(format!("probeSelect([{id}])"));
                            } else if state.selected_ids == [id] {
                                eval(AUDIT04_CMD_S.into());
                                ctx.enter(Phase::Audit04SingleSummary);
                            }
                        }
                    }

                    Phase::Audit04SingleSummary => {
                        if state.summary_open && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(send_report_js("audit04Single", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                blocked: summaryData.savePlan.notReadyIds.length,
                                disabled: $('sumFoot').querySelector('.primary').disabled,
                                exclude: $('sumBody').textContent.includes('Исключить кадр'),
                                editable: !!$('sumBody').querySelector('[id^="ex_"][id$="_TCON"] input'),
                                reason: $('sumBody').textContent.includes('FF'),
                                oneDecision: summaryData.unsupportedItems.length === 1 && summaryData.pictureIssues.length === 0,
                                cases: [1,2,4,5,11,21,22].map(n => [declFiles(n,'dative'),declFiles(n,'genitive')])
                            })"#));
                        }
                        if let Some(rep) = ctx.take_report("audit04Single") {
                            assert_eq!(rep["ready"], 0);
                            assert_eq!(rep["blocked"], 1);
                            for flag in ["disabled", "exclude", "editable", "reason", "oneDecision"] {
                                assert_eq!(rep[flag], true, "{flag}: {rep}");
                            }
                            assert_eq!(rep["cases"], serde_json::json!([
                                ["файлу","файла"], ["файлам","файлов"], ["файлам","файлов"],
                                ["файлам","файлов"], ["файлам","файлов"], ["файлу","файла"],
                                ["файлам","файлов"]
                            ]));
                            let (path, before, mtime) = &ctx.audit04_cases[0];
                            assert_eq!(fs::read(path).unwrap(), *before);
                            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), *mtime);
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            eval("closeSummaryModal()".into());
                            let mut ws = state.ws.lock().unwrap();
                            ws.remove_entries(&state.selected_ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit04_cases[1..].iter().map(|c| c.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit04LoadBatch);
                        }
                    }

                    Phase::Audit04LoadBatch => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            if !ctx.step_flag {
                                ctx.step_flag = true;
                                let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                                eval(format!("probeSelect({ids:?})"));
                            } else if state.selected_ids.len() == 4 {
                                eval(send_report_js("audit04ApplyLabel", "({text:$('btnFinishBatch').textContent, note:document.body.innerText.includes('для 4 файлов')})"));
                                eval(format!(r#"
                                    $('bf_album').value = 'Album';
                                    $('bf_album').dispatchEvent(new Event('input'));
                                    {AUDIT04_CMD_S}
                                "#));
                                ctx.enter(Phase::Audit04BatchSummary);
                            }
                        }
                    }

                    Phase::Audit04BatchSummary => {
                        if state.summary_open && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(send_report_js("audit04Batch", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                blocked: summaryData.savePlan.notReadyIds.length
                            })"#));
                        }
                        if let Some(rep) = ctx.take_report("audit04Batch") {
                            assert_eq!(rep["ready"], 3);
                            assert_eq!(rep["blocked"], 1);
                            let label = ctx.take_report("audit04ApplyLabel").unwrap();
                            assert_eq!(label["text"], "Готово");
                            assert_eq!(label["note"], true);
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                            ctx.enter(Phase::Audit04BatchSaved);
                        }
                    }

                    Phase::Audit04BatchSaved => {
                        if ctx.step_flag && !state.busy_saving {
                            let (path, before, mtime) = &ctx.audit04_cases[1];
                            assert_eq!(fs::read(path).unwrap(), *before);
                            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), *mtime);
                            for (idx, wanted) in [
                                (2, vec![("TIT2", b"\x03A\0\0B".as_slice()), ("TPE1", b"\x03A\0\0B"), ("TCON", b"\x03Ambient\0Jazz\0Ambient")]),
                                (3, vec![("TCON", b"\x03((Live))")]),
                                (4, vec![("TDRC", b"\x032020\02021")]),
                            ] {
                                let path = &ctx.audit04_cases[idx].0;
                                let raw = fs::read(path).unwrap();
                                let frames = read_raw_v24_frames(path);
                                assert!(raw.ends_with(&sample_mp3_audio()));
                                assert_eq!(frames.len(), wanted.len() + 1);
                                assert_eq!(&frames.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03Album");
                                for (id, value) in wanted {
                                    assert_eq!(frames.iter().filter(|f| f.0 == id).count(), 1);
                                    assert_eq!(frames.iter().find(|f| f.0 == id).unwrap().2, value);
                                }
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let broken = ws.entries.iter().find(|e| &e.path == path).unwrap();
                            assert_eq!(ws.unsaved_ids_in(None), vec![broken.id]);
                            assert_eq!(broken.edits.album, FieldEdit::Set("Album".into()));
                            let good_ids: Vec<_> = ws.entries.iter().filter(|e| &e.path != path).map(|e| e.id).collect();
                            ws.remove_entries(&good_ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit04_cases[2..].iter().map(|c| c.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit04Reopen);
                        }
                    }

                    Phase::Audit04Reopen => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            let broken = ws.entries.iter().find(|e| e.file_name == "BrokenGenre.mp3").unwrap();
                            assert_eq!(ws.unsaved_ids_in(None), vec![broken.id]);
                            for good in ws.entries.iter().filter(|e| e.id != broken.id) {
                                assert_eq!(good.readiness(), retag::model::ReadinessKind::Ready);
                                assert!(!good.needs_write());
                            }
                            if !ctx.step_flag {
                                ctx.step_flag = true;
                                eval(format!("probeSelect([{}])", broken.id));
                            } else if state.selected_ids == [broken.id] {
                                eval(AUDIT04_CMD_S.into());
                                ctx.enter(Phase::Audit04Repair);
                            }
                        }
                    }

                    Phase::Audit04Repair => {
                        if state.summary_open && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(r#"(() => {
                                const input = $('sumBody').querySelector('[id^="ex_"][id$="_TCON"] input');
                                input.value = 'Jazz';
                                input.dispatchEvent(new Event('input'));
                                input.dispatchEvent(new Event('change'));
                            })()"#.into());
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent
                            && state.ws.lock().unwrap().entries.iter().all(|e| e.readiness() == retag::model::ReadinessKind::Ready)
                        {
                            ctx.pending_eval_sent = true;
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                        }
                        if ctx.pending_eval_sent && !state.summary_open && !state.busy_saving
                            && state.ws.lock().unwrap().unsaved_ids_in(None).is_empty()
                        {
                            let path = &ctx.audit04_cases[1].0;
                            let frames = read_raw_v24_frames(path);
                            assert_eq!(frames.iter().find(|f| f.0 == "TCON").unwrap().2, b"\x03Jazz");
                            assert_eq!(frames.iter().find(|f| f.0 == "TALB").unwrap().2, b"\x03Album");
                            assert!(fs::read(path).unwrap().ends_with(&sample_mp3_audio()));
                            eprintln!("[e2e] Task 04: Cmd+S blocked, 3 saved/1 skipped, one draft, reopen and genre repair verified");
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit05_cases.iter().map(|case| case.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit05Load);
                        }
                    }

                    Phase::Audit05Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 3 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            if !ctx.step_flag {
                                ctx.step_flag = true;
                                let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                                eval(format!("probeSelect({ids:?})"));
                            } else if state.selected_ids.len() == 3 {
                                eval(format!(r#"
                                    $('bf_album').value = 'Album';
                                    $('bf_album').dispatchEvent(new Event('input'));
                                    {AUDIT04_CMD_S}
                                "#));
                                ctx.enter(Phase::Audit05Encoding);
                            }
                        }
                    }

                    Phase::Audit05Encoding => {
                        if state.summary_open && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(send_report_js("audit05Before", r#"(() => {
                                const card = [...document.querySelectorAll('.enc-card')].find(x => x.textContent.includes('Split.mp3'));
                                const choice = [...card.querySelectorAll('.radio-opt')].find(x => x.textContent.includes('Windows-1251'));
                                choice.querySelector('input').click();
                                return {
                                    blocked: summaryData.savePlan.notReadyIds.length,
                                    words: [0,1,2,4,5,11,21,22].map(n => [
                                        countForm(n,'запись','записи','записей'),
                                        countForm(n,'решение','решения','решений'),
                                        countForm(n,'вариант','варианта','вариантов')
                                    ])
                                };
                            })()"#));
                        }
                        if let Some(report) = ctx.take_report("audit05Before") {
                            assert_eq!(report["blocked"], 3);
                            assert_eq!(report["words"], serde_json::json!([
                                ["записей","решений","вариантов"], ["запись","решение","вариант"],
                                ["записи","решения","варианта"], ["записи","решения","варианта"],
                                ["записей","решений","вариантов"], ["записей","решений","вариантов"],
                                ["запись","решение","вариант"], ["записи","решения","варианта"]
                            ]));
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.pending_eval_sent && state.ws.lock().unwrap().entries.iter()
                            .any(|e| e.file_name == "Split.mp3" && e.readiness() == retag::model::ReadinessKind::Ready)
                        {
                            eval(r#"[...$('sumBody').querySelectorAll('button')]
                                .find(button => button.textContent.startsWith('Подтвердить предложенные варианты')).click()"#.into());
                            ctx.enter(Phase::Audit05KeysBlocked);
                        }
                    }

                    Phase::Audit05KeysBlocked => {
                        let ws = state.ws.lock().unwrap();
                        let keys = ws.entries.iter().find(|e| e.file_name == "Keys.mp3").unwrap();
                        if state.summary_open && !ctx.step_flag && keys.analysis.as_ref().unwrap().conflicts.iter()
                            .any(|c| c.blocking && c.frame_id == "TXXX" && c.chosen_index.is_none())
                        {
                            ctx.step_flag = true;
                            eval(send_report_js("audit05Keys", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                blocked: summaryData.savePlan.notReadyIds.length,
                                choices: [...document.querySelectorAll('.conf-card .radio-opt')].map(x => x.textContent),
                                rawUrl: $('sumBody').textContent.includes('ненулевые данные после терминатора URL')
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit05Keys") {
                            assert_eq!(report["ready"], 1);
                            assert_eq!(report["blocked"], 2);
                            assert_eq!(report["rawUrl"], true);
                            let choices = report["choices"].as_array().unwrap();
                            assert_eq!(choices.len(), 2);
                            assert!(choices[0].as_str().unwrap().contains("One"));
                            assert!(choices[1].as_str().unwrap().contains("Two"));
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                            ctx.enter(Phase::Audit05Partial);
                        }
                    }

                    Phase::Audit05Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            let frames = read_raw_v24_frames(&ctx.audit05_cases[0].0);
                            let split: Vec<_> = frames.iter().filter(|f| f.0 == "TXXX").collect();
                            assert_eq!(split.len(), 2);
                            assert!(split.iter().any(|f| f.2 == "\x03Тест\0One".as_bytes()));
                            assert!(split.iter().any(|f| f.2 == "\x03Òåñò\0One".as_bytes()));
                            for (path, orig, mtime) in &ctx.audit05_cases[1..] {
                                assert_eq!(fs::read(path).unwrap(), *orig);
                                assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), *mtime);
                            }
                            let ws = state.ws.lock().unwrap();
                            let pending = ws.unsaved_ids_in(None);
                            assert_eq!(pending.len(), 2);
                            assert!(pending.iter().all(|&id| ws.entry(id).unwrap().edits.album == FieldEdit::Set("Album".into())));
                            eval(format!("probeSelect({pending:?})"));
                            ctx.enter(Phase::Audit05Resolve);
                        }
                    }

                    Phase::Audit05Resolve => {
                        if state.selected_ids.len() == 2 && !state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if state.summary_open && !ctx.step_flag && !state.busy_saving {
                            if !ctx.pending_eval_sent {
                                eval("closeSummaryModal()".into());
                            } else {
                                eval(r#"(() => {
                                    const choices = [...document.querySelectorAll('.conf-card .radio-opt')];
                                    const second = choices.find(x => x.textContent.includes('Two'));
                                    if (second) second.querySelector('input:not(:checked)')?.click();
                                    const exclude = [...$('sumBody').querySelectorAll('label')].find(x => x.textContent.includes('Исключить кадр'));
                                    if (exclude) exclude.querySelector('input:not(:checked)')?.click();
                                })()"#.into());
                                if state.ws.lock().unwrap().entries.iter().all(|e| e.readiness() == retag::model::ReadinessKind::Ready) {
                                    eval("$('sumFoot').querySelector('.primary').click()".into());
                                }
                            }
                        }
                        if ctx.step_flag && !state.busy_saving {
                            let key_frames = read_raw_v24_frames(&ctx.audit05_cases[1].0);
                            let values: Vec<_> = key_frames.iter().filter(|f| f.0 == "TXXX").map(|f| f.2.as_slice()).collect();
                            assert_eq!(values, ["\x03Тест\0Two".as_bytes()]);
                            let link_frames = read_raw_v24_frames(&ctx.audit05_cases[2].0);
                            assert!(link_frames.iter().all(|f| f.0 != "WOAR"));
                            assert!(link_frames.iter().any(|f| f.0 == "TIT2" && f.2 == b"\x03Links"));
                            for (path, _, _) in &ctx.audit05_cases {
                                assert!(fs::read(path).unwrap().ends_with(&sample_mp3_audio()));
                            }
                            let mut ws = state.ws.lock().unwrap();
                            assert!(ws.unsaved_ids_in(None).is_empty());
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit05_cases.iter().map(|case| case.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit05Reopen);
                        }
                    }

                    Phase::Audit05Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 3 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            for entry in &ws.entries {
                                assert_eq!(entry.readiness(), retag::model::ReadinessKind::Ready);
                                assert!(!entry.needs_write());
                                assert!(entry.analysis.as_ref().unwrap().conflicts.is_empty());
                            }
                            eprintln!("[e2e] Task 05: Split kept both fields, Keys blocked until explicit choice, Links skipped until explicit exclusion, all reopened");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit06_cases[..3].iter().map(|case| case.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit06LoadTracks);
                        }
                    }

                    Phase::Audit06LoadTracks => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 3 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            if !ctx.step_flag {
                                ctx.step_flag = true;
                                let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                                eval(format!("probeSelect({ids:?})"));
                            } else if state.selected_ids.len() == 3 {
                                eval("openAutonumberModal()".into());
                                ctx.enter(Phase::Audit06Preview);
                            }
                        }
                    }

                    Phase::Audit06Preview => {
                        if !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(r#"(async () => {
                                function waitFor(ready) {
                                    let frames = 0;
                                    return new Promise((resolve, reject) => {
                                        const tick = () => {
                                            if (ready()) resolve();
                                            else if (++frames < 180) requestAnimationFrame(tick);
                                            else reject('autonumber preview did not arrive');
                                        };
                                        tick();
                                    });
                                }
                                const post = result => window.ipc.postMessage(JSON.stringify({__e2e:'audit06Preview', ...result}));
                                const change = (id, value) => {
                                    const el = $(id);
                                    if (typeof value === 'boolean') el.checked = value; else el.value = value;
                                    updateAutonumPreview();
                                };
                                const invalid = [];
                                for (const [id, value] of [['anStart','0'],['anStart','2.5'],['anStart',''],['anStart','99999999999999999999'],['anDigits','7']]) {
                                    $('anStart').value = '1'; $('anDigits').value = '1';
                                    change(id, value);
                                    applyAutonumber();
                                    invalid.push($('anApply').disabled && $('autonumModal').classList.contains('on') &&
                                        $('anError').textContent.length > 0 && $(id).value === value);
                                }
                                try {
                                    $('anDigits').value = '1';
                                    change('anStart','4294967295');
                                    await waitFor(() => $('anError').textContent.includes('слишком велик'));
                                    const overflow = $('anApply').disabled && $('anStart').value === '4294967295';
                                    $('anStart').value = '1';
                                    $('anResetDisc').checked = true;
                                    change('anSetTotal',true);
                                    await waitFor(() => autonumberPreview?.result);
                                    const grouped = [...$('anPreview').querySelectorAll('tbody tr')].map(row => row.cells[2].textContent);
                                    change('anSetTotal',false);
                                    await waitFor(() => autonumberPreview?.result);
                                    const kept = [...$('anPreview').querySelectorAll('tbody tr')].map(row => row.cells[2].textContent);
                                    const reason = $('anPreview').textContent.includes('разное общее количество');
                                    post({invalid, overflow, grouped, kept, reason});
                                    $('anApply').click();
                                } catch(error) { post({error:String(error)}); }
                            })()"#.into());
                        }
                        if let Some(report) = ctx.take_report("audit06Preview") {
                            assert_eq!(report["invalid"], serde_json::json!([true, true, true, true, true]), "{report}");
                            assert_eq!(report["overflow"], true);
                            assert_eq!(report["grouped"], serde_json::json!(["01/2", "2/2", "01/1"]));
                            assert_eq!(report["kept"], serde_json::json!(["01/012", "–", "01/012"]));
                            assert_eq!(report["reason"], true);
                            ctx.enter(Phase::Audit06Draft);
                        }
                    }

                    Phase::Audit06Draft => {
                        let ws = state.ws.lock().unwrap();
                        let conflict = ws.entries.iter().find(|e| e.file_name == "B-Conflict.mp3").unwrap();
                        if let Some(auto) = conflict.edits.auto_track {
                            assert_eq!(auto.number, 2);
                            assert_eq!(conflict.readiness(), retag::model::ReadinessKind::NeedsDecision);
                            for entry in ws.entries.iter().filter(|e| e.id != conflict.id) {
                                assert_eq!(entry.edits.track, FieldEdit::Set("01/012".into()));
                            }
                            eval(AUDIT04_CMD_S.into());
                            ctx.enter(Phase::Audit06Partial);
                        }
                    }

                    Phase::Audit06Partial => {
                        if state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit06Batch", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                blocked: summaryData.savePlan.notReadyIds.length,
                                reasons: $('sumBody').querySelector('summary').textContent.trim(),
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit06Batch") {
                            assert_eq!(report["ready"], 2);
                            assert_eq!(report["blocked"], 1);
                            assert_eq!(report["reasons"], "Нерешённые вопросы 1");
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                        }
                        if ctx.step_flag && !state.busy_saving {
                            for index in [0, 2] {
                                verify_audit06_frame(&ctx.audit06_cases[index].0, "TRCK", [0, 0], b"\x0301/012");
                            }
                            let (path, before, mtime) = &ctx.audit06_cases[1];
                            assert_eq!(fs::read(path).unwrap(), *before);
                            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), *mtime);
                            let ids = state.ws.lock().unwrap().unsaved_ids_in(None);
                            assert_eq!(ids.len(), 1);
                            eval(format!("probeSelect({ids:?})"));
                            ctx.enter(Phase::Audit06ChooseTotal);
                        }
                    }

                    Phase::Audit06ChooseTotal => {
                        if state.selected_ids.len() == 1 && !state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if ctx.pending_eval_sent && state.summary_open && !ctx.step_flag {
                            let ws = state.ws.lock().unwrap();
                            let entry = ws.entry(state.selected_ids[0]).unwrap();
                            if entry.analysis.as_ref().unwrap().track_display.as_deref() == Some("2/13") {
                                eval("$('sumFoot').querySelector('.primary:not(:disabled)')?.click()".into());
                            } else {
                                eval(r#"[...$('sumBody').querySelectorAll('.conf-card label')].find(label =>
                                    label.textContent.includes('3/13')).querySelector('input:not(:checked)')?.click()"#.into());
                            }
                        }
                        if ctx.step_flag && !state.busy_saving {
                            verify_audit06_frame(&ctx.audit06_cases[1].0, "TRCK", [0, 0], b"\x032/13");
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit06_cases[3..].iter().map(|case| case.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit06LoadProtection);
                        }
                    }

                    Phase::Audit06LoadProtection => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 6 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let id = ws.entries.iter().find(|e| e.file_name == "Flags.mp3").unwrap().id;
                            if !ctx.step_flag {
                                ctx.step_flag = true;
                                eval(format!("probeSelect([{id}])"));
                            } else if state.selected_ids == [id] {
                                eval(format!(r#"
                                    $('fTitle').value = 'Changed';
                                    $('fTitle').dispatchEvent(new Event('input'));
                                    $('fAlbum').value = 'Album';
                                    $('fAlbum').dispatchEvent(new Event('input'));
                                    {AUDIT04_CMD_S}
                                "#));
                                ctx.enter(Phase::Audit06RevertTitle);
                            }
                        }
                    }

                    Phase::Audit06RevertTitle => {
                        if state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit06Flags", r#"(() => {
                                const actions = [...$('sumBody').querySelectorAll('button')].filter(button => button.textContent === 'Оставить исходное значение');
                                const report = {
                                    actions: actions.length,
                                    exclusions: summaryData.unsupportedItems.length,
                                    other: summaryData.pictureIssues.length,
                                    reasons: $('sumBody').querySelector('summary').textContent.trim()
                                };
                                actions[0].click();
                                return report;
                            })()"#));
                        }
                        if let Some(report) = ctx.take_report("audit06Flags") {
                            assert_eq!(report["actions"], 1);
                            assert_eq!(report["exclusions"], 1);
                            assert_eq!(report["other"], 0);
                            assert_eq!(report["reasons"], "Нерешённые вопросы 1");
                        }
                        if ctx.pending_eval_sent && state.summary_open && !ctx.step_flag {
                            let ws = state.ws.lock().unwrap();
                            let entry = ws.entry(state.selected_ids[0]).unwrap();
                            if entry.readiness() == retag::model::ReadinessKind::Ready {
                                assert_eq!(entry.analysis.as_ref().unwrap().title.as_deref(), Some("Test"));
                                eval("$('sumFoot').querySelector('.primary:not(:disabled)')?.click()".into());
                            }
                        }
                        if ctx.step_flag && !state.busy_saving {
                            verify_audit06_frame(&ctx.audit06_cases[5].0, "TIT2", [0x10, 0], b"\x03Test");
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().filter(|e| e.file_name.starts_with("Credit"))
                                .map(|e| e.id).collect();
                            eval(format!("probeSelect({ids:?})"));
                            ctx.enter(Phase::Audit06SelectComposers);
                        }
                    }

                    Phase::Audit06SelectComposers => {
                        if state.selected_ids.len() == 2 {
                            eval(format!(r#"
                                $('bf_album').value = 'Album';
                                $('bf_album').dispatchEvent(new Event('input'));
                                {AUDIT04_CMD_S}
                            "#));
                            ctx.enter(Phase::Audit06ChooseComposers);
                        }
                    }

                    Phase::Audit06ChooseComposers => {
                        if state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"(() => {
                                const card = [...$('sumBody').querySelectorAll('.conf-card')].find(el => el.textContent.includes('CreditA.mp3'));
                                const pick = (card, letter) => [...card.querySelectorAll('label')].find(label =>
                                    label.textContent.trim().endsWith(': ' + letter)).querySelector('input');
                                pick(card,'B').click();
                            })()"#.into());
                        }
                        if ctx.pending_eval_sent && state.summary_open && !ctx.step_flag {
                            let ws = state.ws.lock().unwrap();
                            let composer = |name: &str| {
                                let entry = ws.entries.iter().find(|e| e.file_name == name).unwrap();
                                entry.analysis.as_ref().unwrap().extras.iter().find(|item| item.logical_key == "TCOM").unwrap()
                            };
                            let a = composer("CreditA.mp3");
                            let b = composer("CreditB.mp3");
                            // Wait for the first selection to arrive before switching it back.
                            if a.result_value == "B" && a.read_only {
                                eval(r#"(() => {
                                    const find = name => [...$('sumBody').querySelectorAll('.conf-card')].find(el => el.textContent.includes(name));
                                    const pick = (name, letter) => [...find(name).querySelectorAll('label')].find(label =>
                                        label.textContent.trim().endsWith(': ' + letter)).querySelector('input:not(:checked)')?.click();
                                    pick('CreditA.mp3', 'A'); pick('CreditB.mp3', 'B');
                                })()"#.into());
                            } else if a.result_value == "A" && !a.read_only && b.result_value == "B" && b.read_only
                                && ws.entries.iter().filter(|entry| entry.file_name.starts_with("Credit"))
                                    .all(|entry| entry.readiness() == retag::model::ReadinessKind::Ready)
                            {
                                eval("$('sumFoot').querySelector('.primary:not(:disabled)')?.click()".into());
                            }
                        }
                        if ctx.step_flag && !state.busy_saving {
                            verify_audit06_frame(&ctx.audit06_cases[3].0, "TCOM", [0, 0], b"\x03A");
                            verify_audit06_frame(&ctx.audit06_cases[4].0, "TCOM", [0x10, 0], b"\x03B");
                            let mut ws = state.ws.lock().unwrap();
                            assert!(ws.unsaved_ids_in(None).is_empty());
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit06_cases.iter().map(|case| case.0.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit06Reopen);
                        }
                    }

                    Phase::Audit06Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 6 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for entry in &ws.entries {
                                assert_eq!(entry.readiness(), retag::model::ReadinessKind::Ready);
                                assert!(!entry.needs_write());
                            }
                            eprintln!("[e2e] Task 06: grouped preview, invalid input, saved 2 of 3 before choosing 2/13, readonly restore and both composer choices, all reopened");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit07_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit07Load);
                        }
                    }

                    Phase::Audit07Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let a = ws.entries.iter().find(|e| e.file_name == "A-Extension.mp3").unwrap();
                            eval(format!("probeSelect([{}])", a.id));
                            ctx.enter(Phase::Audit07Single);
                        }
                    }

                    Phase::Audit07Single => {
                        if state.selected_ids.len() == 1 && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit07Single", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                blocked: summaryData.savePlan.notReadyIds.length,
                                issues: $('sumBody').querySelector('summary').textContent.trim(),
                                remove: [...$('sumBody').querySelectorAll('label')].filter(x => x.textContent.trim() === 'Удалить блок').length,
                                disabled: $('sumFoot').querySelector('.primary').disabled
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit07Single") {
                            assert_eq!(report["ready"], 0);
                            assert_eq!(report["blocked"], 1);
                            assert_eq!(report["issues"], "Нерешённые вопросы 1");
                            assert_eq!(report["remove"], 1);
                            assert_eq!(report["disabled"], true);
                            ctx.audit07_cases[0].assert_intact();
                            eval("closeSummaryModal()".into());
                            ctx.enter(Phase::Audit07Inspect);
                        }
                    }

                    Phase::Audit07Inspect => {
                        if !state.summary_open && !ctx.step_flag {
                            ctx.step_flag = true;
                            let _ = proxy.send_event(UserEvent::Menu("meta.inspect".into()));
                        }
                        if state.active_inspect_file_id.is_some() && !ctx.pending_eval_sent
                            && ctx.phase_entered.elapsed() >= Duration::from_millis(240)
                        {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit07Inspect", r#"({
                                open: $('inspectModal').classList.contains('on'),
                                body: $('inspModalBody').textContent
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit07Inspect") {
                            assert_eq!(report["open"], true);
                            let body = report["body"].as_str().unwrap();
                            assert!(body.contains("смещ. 0") && body.contains("21 Б"), "{body}");
                            assert!(body.contains("Неизвестные флаги") && body.contains("44 41 54 41"), "{body}");
                            let ws = state.ws.lock().unwrap();
                            let c = ws.entries.iter().find(|e| e.file_name == "C-Ape.mp3").unwrap();
                            eval(format!("closeDiskInspector(); probeSelect([{}]);", c.id));
                            ctx.enter(Phase::Audit07EditBlocked);
                        }
                    }

                    Phase::Audit07EditBlocked => {
                        let ws = state.ws.lock().unwrap();
                        let c = ws.entries.iter().find(|e| e.file_name == "C-Ape.mp3").unwrap();
                        if state.selected_ids == [c.id] && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"(() => {
                                const album = $('fAlbum');
                                album.focus();
                                album.value = 'Сохранить черновик';
                                album.dispatchEvent(new Event('input', {bubbles:true}));
                                album.blur();
                            })()"#.into());
                        }
                        if c.edits.album == FieldEdit::Set("Сохранить черновик".into()) {
                            assert_eq!(c.readiness(), retag::model::ReadinessKind::Unsupported);
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            eval(format!("probeSelect({ids:?})"));
                            ctx.enter(Phase::Audit07GroupSelect);
                        }
                    }

                    Phase::Audit07GroupSelect => {
                        if state.selected_ids.len() == 4 {
                            eval(AUDIT04_CMD_S.into());
                            ctx.enter(Phase::Audit07Group);
                        }
                    }

                    Phase::Audit07Group => {
                        if state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit07Group", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                blocked: summaryData.savePlan.notReadyIds.length,
                                issues: $('sumBody').querySelector('summary').textContent.trim(),
                                cRows: summaryData.unsupportedItems.filter(x => x.fileName === 'C-Ape.mp3').length,
                                cReasons: summaryData.pictureIssues.filter(x => x.fileName === 'C-Ape.mp3')
                                    .map(x => [x.decision.reason, x.excludeExtraId])
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit07Group") {
                            assert_eq!(report["ready"], 1);
                            assert_eq!(report["blocked"], 3);
                            assert_eq!(report["issues"], "Нерешённые вопросы 3");
                            assert_eq!(report["cRows"], 0);
                            let reasons = report["cReasons"].as_array().unwrap();
                            assert_eq!(reasons.len(), 1);
                            let reason = reasons[0][0].as_str().unwrap();
                            assert!(reason.contains("32 Б") && reason.contains("449 Б"));
                            assert!(reasons[0][1].is_null());
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                        }
                        if ctx.step_flag && !state.busy_saving {
                            for case in &ctx.audit07_cases[..3] {
                                case.assert_intact();
                            }
                            assert_eq!(fs::read(&ctx.audit07_cases[3].path).unwrap(), sample_mp3_audio());
                            let ws = state.ws.lock().unwrap();
                            let c = ws.entries.iter().find(|e| e.file_name == "C-Ape.mp3").unwrap();
                            assert_eq!(c.edits.album, FieldEdit::Set("Сохранить черновик".into()));
                            let a = ws.entries.iter().find(|e| e.file_name == "A-Extension.mp3").unwrap();
                            eval(format!("closeModal('reportModal'); probeSelect([{}]);", a.id));
                            ctx.enter(Phase::Audit07Exclude);
                        }
                    }

                    Phase::Audit07Exclude => {
                        if state.selected_ids.len() == 1 && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"[...$('sumBody').querySelectorAll('label')]
                                .find(x => x.textContent.trim() === 'Удалить блок').querySelector('input').click()"#.into());
                        }
                        if ctx.pending_eval_sent && state.summary_open {
                            let plan = state.ws.lock().unwrap().build_save_plan(&state.selected_ids, &Default::default());
                            if plan.full_clear_ids == state.selected_ids {
                                eval("$('sumFoot').querySelector('.primary').click()".into());
                                ctx.enter(Phase::Audit07CancelClear);
                            }
                        }
                    }

                    Phase::Audit07CancelClear => {
                        if let Some(pending) = &state.pending_full_clear
                            && !ctx.step_flag
                        {
                            assert_eq!(pending.frozen.plan.full_clear_ids, state.selected_ids);
                            ctx.step_flag = true;
                            eval(r#"document.querySelector('#fullClearModal button[onclick="cancelFullClear()"]').click()"#.into());
                        }
                        if ctx.step_flag && state.pending_full_clear.is_none() {
                            ctx.audit07_cases[0].assert_intact();
                            let ws = state.ws.lock().unwrap();
                            let a = ws.entry(state.selected_ids[0]).unwrap();
                            assert!(a.has_unsaved_changes());
                            assert!(a.analysis.as_ref().unwrap().extras.iter().any(|x| x.explicitly_excluded));
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                            ctx.enter(Phase::Audit07ConfirmClear);
                        }
                    }

                    Phase::Audit07ConfirmClear => {
                        if state.pending_full_clear.is_some() && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"document.querySelector('#fullClearModal button[onclick="proceedFullClear()"]').click()"#.into());
                        }
                        if ctx.step_flag && !state.busy_saving {
                            assert_eq!(fs::read(&ctx.audit07_cases[0].path).unwrap(), sample_mp3_audio());
                            ctx.audit07_cases[1].assert_intact();
                            ctx.audit07_cases[2].assert_intact();
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit07_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit07Reopen);
                        }
                    }

                    Phase::Audit07Reopen => {
                        use retag::model::ReadinessKind;
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for entry in &ws.entries {
                                match entry.file_name.as_str() {
                                    "A-Extension.mp3" | "D-Empty.mp3" => {
                                        assert_eq!(entry.readiness(), ReadinessKind::Ready);
                                        assert!(!entry.needs_write());
                                    }
                                    "B-CRC.mp3" => assert_eq!(entry.readiness(), ReadinessKind::NeedsDecision),
                                    "C-Ape.mp3" => assert_eq!(entry.readiness(), ReadinessKind::Unsupported),
                                    name => panic!("Unexpected probe: {name}"),
                                }
                            }
                            eprintln!("[e2e] Task 07: raw damaged ID3, one issue per cause, only the empty tag saved, skipped draft intact, P0 cancelled then confirmed, all reopened");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit08_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit08Load);
                        }
                    }

                    Phase::Audit08Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 6 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let a = ws.entries.iter().find(|e| e.file_name == "A-Inside.mp3").unwrap();
                            eval(format!("probeSelect([{}])", a.id));
                            ctx.enter(Phase::Audit08Single);
                        }
                    }

                    Phase::Audit08Single => {
                        if state.selected_ids.len() == 1 && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit08Single", r#"({
                                issues: $('sumBody').querySelector('summary').textContent.trim(),
                                rows: summaryData.unsupportedItems.map(x => [x.isId3v1Field, x.reason]),
                                actions: [...$('sumBody').querySelectorAll('label')].filter(x => x.textContent.trim() === 'Исключить исходное поле').length,
                                disabled: $('sumFoot').querySelector('.primary').disabled,
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit08Single") {
                            assert_eq!(report["issues"], "Нерешённые вопросы 1");
                            assert_eq!(report["actions"], 1);
                            assert_eq!(report["disabled"], true);
                            let rows = report["rows"].as_array().unwrap();
                            assert_eq!(rows.len(), 1);
                            assert_eq!(rows[0][0], true);
                            assert!(rows[0][1].as_str().unwrap().contains("исходное поле «Название» целиком"));
                            ctx.audit08_cases[0].assert_intact();
                            eval("closeSummaryModal()".into());
                            ctx.enter(Phase::Audit08Inspect);
                        }
                    }

                    Phase::Audit08Inspect => {
                        if !state.summary_open && !ctx.step_flag {
                            ctx.step_flag = true;
                            let _ = proxy.send_event(UserEvent::Menu("meta.inspect".into()));
                        }
                        if state.active_inspect_file_id.is_some() && !ctx.pending_eval_sent
                            && ctx.phase_entered.elapsed() >= Duration::from_millis(240)
                        {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit08Inspect", r#"({
                                open: $('inspectModal').classList.contains('on'),
                                body: $('inspModalBody').textContent
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit08Inspect") {
                            assert_eq!(report["open"], true);
                            let body = report["body"].as_str().unwrap();
                            assert!(body.contains("ID3v1") && body.contains("128 Б"), "{body}");
                            assert!(body.contains("внутреннего 0x00") && body.contains("00 48 69") && body.contains("Hidden title"), "{body}");
                            eval("closeDiskInspector(); selectAllRows();".into());
                            ctx.enter(Phase::Audit08BareGroup);
                        }
                    }

                    Phase::Audit08BareGroup => {
                        if state.selected_ids.len() == 6 && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(send_report_js("audit08BareGroup", r#"({
                                ready: summaryData.savePlan.readyToWriteIds.length,
                                questions: $('sumBody').querySelector('summary').textContent.trim(),
                                enc: summaryData.encodingItems.map(x => x.fileName),
                                rows: summaryData.unsupportedItems.map(x => [x.fileName, x.isId3v1Field, x.isApeRemainder, x.isLyrics3])
                            })"#));
                        }
                        if let Some(report) = ctx.take_report("audit08BareGroup") {
                            assert_eq!(report["ready"], 1);
                            assert_eq!(report["questions"], "Нерешённые вопросы 5");
                            assert_eq!(report["enc"], serde_json::json!(["F-Encoding.mp3"]));
                            assert_eq!(report["rows"], serde_json::json!([
                                ["A-Inside.mp3", true, false, false],
                                ["B-Artist.mp3", true, false, false],
                                ["D-Ape.mp3", false, true, false],
                                ["E-Lyrics.mp3", false, false, true],
                            ]));
                            let ws = state.ws.lock().unwrap();
                            let b = ws.entries.iter().find(|e| e.file_name == "B-Artist.mp3").unwrap();
                            eval(format!("closeSummaryModal(); probeSelect([{}]);", b.id));
                            ctx.enter(Phase::Audit08Draft);
                        }
                    }

                    Phase::Audit08Draft => {
                        let ws = state.ws.lock().unwrap();
                        let b = ws.entries.iter().find(|e| e.file_name == "B-Artist.mp3").unwrap();
                        if state.selected_ids == [b.id] && !state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"(() => {
                                const album = $('fAlbum');
                                album.focus();
                                album.value = 'Черновик альбома';
                                album.dispatchEvent(new Event('input', {bubbles:true}));
                                album.blur();
                            })()"#.into());
                        }
                        if b.edits.album == FieldEdit::Set("Черновик альбома".into()) {
                            eval("selectAllRows()".into());
                            ctx.enter(Phase::Audit08Group);
                        }
                    }

                    Phase::Audit08Group => {
                        if state.selected_ids.len() == 6 {
                            eval(AUDIT04_CMD_S.into());
                            ctx.enter(Phase::Audit08Encoding);
                        }
                    }

                    Phase::Audit08Encoding => {
                        if state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"[...$('sumBody').querySelectorAll('button')]
                                .find(x => x.textContent.startsWith('Подтвердить предложенные варианты')).click()"#.into());
                        }
                        if ctx.pending_eval_sent && !ctx.step_flag {
                            let ws = state.ws.lock().unwrap();
                            let plan = ws.build_save_plan(&state.selected_ids, &Default::default());
                            if plan.ready_to_write_ids.len() == 2 {
                                ctx.step_flag = true;
                                eval(send_report_js("audit08Confirmed", r#"({
                                    ready: summaryData.savePlan.readyToWriteIds.length,
                                    remaining: $('sumBody').querySelector('summary').textContent.trim(),
                                    removed: summaryData.unsupportedItems.filter(x => x.explicitlyExcluded).length
                                })"#));
                            }
                        }
                        if let Some(report) = ctx.take_report("audit08Confirmed") {
                            assert_eq!(report["ready"], 2);
                            assert_eq!(report["remaining"], "Нерешённые вопросы 4");
                            assert_eq!(report["removed"], 0);
                            eval("$('sumFoot').querySelector('.primary').click()".into());
                            ctx.enter(Phase::Audit08Partial);
                        }
                    }

                    Phase::Audit08Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            for index in [0, 1, 3, 4] {
                                ctx.audit08_cases[index].assert_intact();
                            }
                            for (index, title) in [(2, audit08_tail_title()), (5, "Тестовая запись".into())] {
                                let expected = [
                                    make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &text_utf8(&title))]),
                                    sample_mp3_audio(),
                                ].concat();
                                assert_eq!(fs::read(&ctx.audit08_cases[index].path).unwrap(), expected);
                            }
                            let ws = state.ws.lock().unwrap();
                            let b = ws.entries.iter().find(|e| e.file_name == "B-Artist.mp3").unwrap();
                            assert_eq!(b.edits.album, FieldEdit::Set("Черновик альбома".into()));
                            let a = ws.entries.iter().find(|e| e.file_name == "A-Inside.mp3").unwrap();
                            eval(format!("closeModal('reportModal'); probeSelect([{}]);", a.id));
                            ctx.enter(Phase::Audit08Exclude);
                        }
                    }

                    Phase::Audit08Exclude | Phase::Audit08FreshExclusion => {
                        if state.selected_ids.len() == 1 && !ctx.step_flag {
                            ctx.step_flag = true;
                            eval(AUDIT04_CMD_S.into());
                        }
                        if ctx.step_flag && state.summary_open && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"[...$('sumBody').querySelectorAll('label')]
                                .find(x => x.textContent.trim() === 'Исключить исходное поле').querySelector('input').click()"#.into());
                        }
                        if ctx.pending_eval_sent && state.summary_open {
                            let ws = state.ws.lock().unwrap();
                            let plan = ws.build_save_plan(&state.selected_ids, &Default::default());
                            if plan.full_clear_ids == state.selected_ids {
                                let a = ws.entry(state.selected_ids[0]).unwrap();
                                let exclusion = a.analysis.as_ref().unwrap().extras.iter()
                                    .find(|x| x.explicitly_excluded).unwrap();
                                let next = if ctx.phase == Phase::Audit08Exclude {
                                    ctx.audit08_old_exclusion = exclusion.id.clone();
                                    ctx.audit08_old_token = a.extra_review_token(exclusion);
                                    Phase::Audit08Cancel
                                } else {
                                    assert_ne!(exclusion.id, ctx.audit08_old_exclusion);
                                    Phase::Audit08ConfirmClear
                                };
                                eval("$('sumFoot').querySelector('.primary').click()".into());
                                ctx.enter(next);
                            }
                        }
                    }

                    Phase::Audit08Cancel => {
                        if let Some(pending) = &state.pending_full_clear
                            && !ctx.step_flag
                        {
                            assert_eq!(pending.frozen.plan.full_clear_ids, state.selected_ids);
                            ctx.step_flag = true;
                            eval(r#"document.querySelector('#fullClearModal button[onclick="cancelFullClear()"]').click()"#.into());
                        }
                        if ctx.step_flag && state.pending_full_clear.is_none() {
                            let case = &ctx.audit08_cases[0];
                            case.assert_intact();
                            let id = state.selected_ids[0];
                            let ws = state.ws.lock().unwrap();
                            assert!(ws.entry(id).unwrap().has_unsaved_changes());
                            let mut replacement = case.original.clone();
                            let start = sample_mp3_audio().len() + 4;
                            assert_eq!(&replacement[start..start + 6], b"Hidden");
                            replacement[start..start + 6].copy_from_slice(b"Modern");
                            fs::write(&case.path, &replacement).unwrap();
                            eval(format!("closeSummaryModal(); reloadFiles([{id}], true);"));
                            ctx.enter(Phase::Audit08Reload);
                        }
                    }

                    Phase::Audit08Reload => {
                        let ws = state.ws.lock().unwrap();
                        let a = ws.entry(state.selected_ids[0]).unwrap();
                        if a.readiness() == retag::model::ReadinessKind::NeedsDecision && !state.summary_open {
                            let entries = &a.analysis.as_ref().unwrap().extras;
                            assert_eq!(entries.len(), 1);
                            assert!(!entries[0].explicitly_excluded);
                            assert_ne!(entries[0].id, ctx.audit08_old_exclusion);
                            eval(format!("send({})", serde_json::json!({
                                "cmd": "setExtraIncluded", "fileId": a.id,
                                "extraId": ctx.audit08_old_exclusion, "included": false,
                                "reviewToken": ctx.audit08_old_token,
                            })));
                            ctx.enter(Phase::Audit08FreshExclusion);
                        }
                    }

                    Phase::Audit08ConfirmClear => {
                        if state.pending_full_clear.is_some() && !ctx.pending_eval_sent {
                            ctx.pending_eval_sent = true;
                            eval(r#"document.querySelector('#fullClearModal button[onclick="proceedFullClear()"]').click()"#.into());
                        }
                        if ctx.step_flag && !state.busy_saving {
                            assert_eq!(fs::read(&ctx.audit08_cases[0].path).unwrap(), sample_mp3_audio());
                            for index in [1, 3, 4] {
                                ctx.audit08_cases[index].assert_intact();
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit08_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit08Reopen);
                        }
                    }

                    Phase::Audit08Reopen => {
                        use retag::model::ReadinessKind;
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 6 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for entry in &ws.entries {
                                match entry.file_name.as_str() {
                                    "A-Inside.mp3" | "C-Title.mp3" | "F-Encoding.mp3" => {
                                        assert_eq!(entry.readiness(), ReadinessKind::Ready);
                                        assert!(!entry.needs_write());
                                    }
                                    "B-Artist.mp3" | "D-Ape.mp3" | "E-Lyrics.mp3" => assert_eq!(entry.readiness(), ReadinessKind::NeedsDecision),
                                    name => panic!("Unexpected probe: {name}"),
                                }
                            }
                            eprintln!("[e2e] Task 08: damaged ID3v1 visible, tail migrated whole, real CP1251 saved, APE/Lyrics and draft preserved, stale exclusion reset, clear cancelled and confirmed");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit09_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit09Load);
                        }
                    }

                    Phase::Audit09Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let ids: Vec<_> = ctx.audit09_cases.iter()
                                .map(|case| ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id)
                                .collect();
                            eval(format!("{AUDIT09_REVIEW}\nvoid audit09Review({ids:?});"));
                            ctx.enter(Phase::Audit09Review);
                        }
                    }

                    Phase::Audit09Review => {
                        if let Some(report) = ctx.take_report("audit09GroupReady") {
                            let ws = state.ws.lock().unwrap();
                            let id = |index: usize| ws.entries.iter()
                                .find(|entry| entry.path == ctx.audit09_cases[index].path).unwrap().id;
                            assert_eq!(report["ready"], serde_json::json!([id(2)]));
                            assert_eq!(report["blocked"].as_array().unwrap().len(), 2);
                            assert!(report["blocked"].as_array().unwrap().contains(&serde_json::json!(id(0))));
                            assert!(report["blocked"].as_array().unwrap().contains(&serde_json::json!(id(1))));
                            assert_eq!(report["questions"], "Нерешённые вопросы 2");
                            assert_eq!(report["unresolved"], 2);
                            eval("audit09.save()".into());
                            ctx.enter(Phase::Audit09Partial);
                        }
                    }

                    Phase::Audit09Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            for index in [0, 1, 3] {
                                ctx.audit09_cases[index].assert_intact();
                            }
                            verify_audit06_frame(&ctx.audit09_cases[2].path, "TIT2", [0, 0], b"\x03Changed");
                            let ws = state.ws.lock().unwrap();
                            let b = ws.entries.iter().find(|entry| entry.path == ctx.audit09_cases[1].path).unwrap();
                            assert_eq!(b.edits.album, FieldEdit::Set("Черновик".into()));
                            eval(r#"void (async () => {
                                const {a,b,open,row,toggle,wait,ready,save} = audit09;
                                closeModal('reportModal');
                                await open(4);
                                for (const id of [a,b]) {
                                    if (row(id)?.explicitlyExcluded || !row(id)?.sourceLabel.includes('Beta')) {
                                        throw new Error('Audit09: Beta was not offered after reopening');
                                    }
                                    toggle(id);
                                    await wait(() => ready(id), 'explicitly excluded Beta');
                                }
                                save();
                            })()"#.into());
                            ctx.enter(Phase::Audit09Resolved);
                        }
                    }

                    Phase::Audit09Resolved => {
                        if ctx.step_flag && !state.busy_saving {
                            for (index, album) in [(0, "Keep"), (1, "Черновик")] {
                                let expected = [make_v24_tag(&[make_v24_frame("TALB", [0, 0], &text_utf8(album))]),
                                    sample_mp3_audio()].concat();
                                assert_eq!(fs::read(&ctx.audit09_cases[index].path).unwrap(), expected);
                            }
                            eval(r#"void (async () => {
                                const {d,pick,open,row,set,wait,ready,save} = audit09;
                                closeModal('reportModal');
                                await pick(d);
                                set('fTitle', 'Blocked change');
                                set('fAlbum', 'After restore');
                                await open(1, d);
                                if (!row(d)?.isReadOnly || !row(d)?.sourceLabel.includes('Protected') || ready(d)) {
                                    throw new Error('Audit09: missing read-only protection');
                                }
                                [...$('sumBody').querySelectorAll('button')]
                                    .find(button => button.textContent === 'Оставить исходное значение').click();
                                await wait(() => ready(d), 'restored protected title');
                                save();
                            })()"#.into());
                            ctx.enter(Phase::Audit09Protected);
                        }
                    }

                    Phase::Audit09Protected => {
                        if ctx.step_flag && !state.busy_saving {
                            verify_audit06_frame(&ctx.audit09_cases[3].path, "TIT2", [0x10, 0], b"\x03Protected");
                            verify_audit06_frame(&ctx.audit09_cases[3].path, "TALB", [0, 0], b"\x03After restore");
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit09_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit09Reopen);
                        }
                    }

                    Phase::Audit09Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for entry in &ws.entries {
                                assert_eq!(entry.readiness(), retag::model::ReadinessKind::Ready);
                                assert!(!entry.needs_write());
                            }
                            eprintln!("[e2e] Task 09: Alpha exclusion never applied to Beta, stale action rejected, ordinary edit saved, genuine read-only restored, all reopened");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit10_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit10Load);
                        }
                    }

                    Phase::Audit10Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 9 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let ids: Vec<_> = ctx.audit10_cases.iter().map(|case| {
                                ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id
                            }).collect();
                            eval(format!("{AUDIT10_REVIEW}\nvoid audit10Review({ids:?});"));
                            ctx.enter(Phase::Audit10Review);
                        }
                    }

                    Phase::Audit10Review => {
                        if let Some(report) = ctx.take_report("audit10GroupReady") {
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ctx.audit10_cases.iter().map(|case| {
                                ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id
                            }).collect();
                            assert_eq!(report["ready"], serde_json::json!(&ids[4..7]));
                            assert_eq!(report["blocked"], serde_json::json!(&ids[..4]));
                            assert_eq!(report["questions"], 4);
                            assert_eq!(report["options"], serde_json::json!([28, 28, 28]));
                            let time = report["inputMs"].as_f64().unwrap();
                            eprintln!("[e2e] Task 10: 84 legacy frames, album input to paint {time:.1} ms");
                            assert!(time <= 200.0, "Retag input acknowledgement exceeded 200 ms: {time:.1} ms");
                            assert_eq!(ws.entry(ids[7]).unwrap().edits.album, FieldEdit::Set("Draft from ordinary input".into()));
                            eval("audit10.save()".into());
                            ctx.enter(Phase::Audit10Partial);
                        }
                    }

                    Phase::Audit10Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            for index in [0, 1, 2, 3, 7, 8] {
                                ctx.audit10_cases[index].assert_intact();
                            }
                            verify_audit06_frame(&ctx.audit10_cases[4].path, "TPE1", [0, 0], b"\x03Alpha\0Beta");
                            verify_audit06_frame(&ctx.audit10_cases[5].path, "TCOM", [0, 0], b"\x03Alpha\0Beta");
                            verify_audit06_frame(&ctx.audit10_cases[6].path, "TDRC", [0, 0], b"\x032020-03-02");
                            eval(r#"void (async () => {
                                const {a,b,open,row,toggle,wait,ready,save} = audit10;
                                probeSelect([a,b]);
                                await wait(() => state.selectedIds.length === 2, 'selected A and B');
                                await open(2);
                                for (const id of [a,b]) {
                                    if (row(id)?.explicitlyExcluded || summaryData.conflicts.find(x => x.fileId === id)?.conflict.chosenIndex !== 1) {
                                        throw new Error('Audit10: reopened second date');
                                    }
                                    toggle(id);
                                    await wait(() => ready(id), 'fresh date exclusion');
                                }
                                save();
                            })()"#.into());
                            ctx.enter(Phase::Audit10Resolved);
                        }
                    }

                    Phase::Audit10Resolved => {
                        if ctx.step_flag && !state.busy_saving {
                            let expected = [
                                make_v24_tag(&[make_v24_frame("TALB", [0, 0], b"\x03Keep")]),
                                sample_mp3_audio(),
                            ].concat();
                            for index in [0, 1] {
                                assert_eq!(fs::read(&ctx.audit10_cases[index].path).unwrap(), expected);
                            }
                            eval(r#"void (async () => {
                                const {i,pick,open,toggle,wait,ready,save} = audit10;
                                await pick(i);
                                await open(1, i);
                                toggle(i);
                                await wait(() => ready(i) && summaryData.files[0].isFullClear, 'date-only clear planned');
                                save();
                            })()"#.into());
                            ctx.enter(Phase::Audit10ClearCancel);
                        }
                    }

                    Phase::Audit10ClearCancel => {
                        if let Some(pending) = &state.pending_full_clear
                            && !ctx.step_flag
                        {
                            let ws = state.ws.lock().unwrap();
                            let only_date = ws.entries.iter().find(|entry| entry.path == ctx.audit10_cases[8].path).unwrap();
                            assert_eq!(pending.frozen.plan.full_clear_ids, [only_date.id]);
                            ctx.step_flag = true;
                            eval(r#"document.querySelector('#fullClearModal button[onclick="cancelFullClear()"]').click()"#.into());
                        }
                        if ctx.step_flag && state.pending_full_clear.is_none() {
                            ctx.audit10_cases[8].assert_intact();
                            let ws = state.ws.lock().unwrap();
                            let only_date = ws.entry(state.selected_ids[0]).unwrap();
                            assert!(only_date.has_unsaved_changes());
                            eval("audit10.save()".into());
                            ctx.enter(Phase::Audit10ClearConfirm);
                        }
                    }

                    Phase::Audit10ClearConfirm => {
                        if let Some(pending) = &state.pending_full_clear
                            && !ctx.pending_eval_sent
                        {
                            assert_eq!(pending.frozen.plan.full_clear_ids, state.selected_ids);
                            ctx.pending_eval_sent = true;
                            eval(r#"document.querySelector('#fullClearModal button[onclick="proceedFullClear()"]').click()"#.into());
                        }
                        if ctx.step_flag && !state.busy_saving {
                            assert_eq!(fs::read(&ctx.audit10_cases[8].path).unwrap(), sample_mp3_audio());
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit10_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit10Reopen);
                        }
                    }

                    Phase::Audit10Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 9 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for (index, case) in ctx.audit10_cases.iter().enumerate() {
                                let entry = ws.entries.iter().find(|entry| entry.path == case.path).unwrap();
                                if [2, 3, 7].contains(&index) {
                                    assert_eq!(entry.readiness(), retag::model::ReadinessKind::NeedsDecision);
                                    case.assert_intact();
                                } else {
                                    assert_eq!(entry.readiness(), retag::model::ReadinessKind::Ready);
                                    assert!(!entry.needs_write());
                                }
                            }
                            eprintln!("[e2e] Task 10: per-date exclusion, protected duplicates, explicit split, two selective saves, exact P0 confirmation and reimport");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit11_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit11Load);
                        }
                    }

                    Phase::Audit11Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 8 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let ids: Vec<_> = ctx.audit11_cases.iter().map(|case| {
                                ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id
                            }).collect();
                            eval(format!("{AUDIT11_REVIEW}\nvoid audit11Review({ids:?});"));
                            ctx.enter(Phase::Audit11Review);
                        }
                    }

                    Phase::Audit11Review => {
                        if let Some(report) = ctx.take_report("audit11GroupReady") {
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ctx.audit11_cases.iter().map(|case| {
                                ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id
                            }).collect();
                            assert_eq!(report["ready"], serde_json::json!([ids[3], ids[4], ids[5], ids[7]]));
                            assert_eq!(report["blocked"], serde_json::json!([ids[0], ids[1], ids[2], ids[6]]));
                            eval("audit11.save()".into());
                            ctx.enter(Phase::Audit11Partial);
                        }
                    }

                    Phase::Audit11Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            for index in [0, 1, 2, 6] {
                                ctx.audit11_cases[index].assert_intact();
                            }
                            for (index, frame, value) in [
                                (3, "TDRC", b"\x032024-03-02T12:34".as_slice()),
                                (4, "TDRC", b"\x032021-03-04"),
                                (5, "TDRC", b"\x032022-04-03"),
                                (7, "TPE1", b"\x03One\0Two"),
                            ] {
                                verify_audit06_frame(&ctx.audit11_cases[index].path, frame, [0, 0], value);
                                verify_audit06_frame(&ctx.audit11_cases[index].path, "TALB", [0, 0], b"\x03Keep");
                            }
                            eval(r#"void (async () => {
                                const {a,b,c,g,ids,pick,open,toggle,wait,ready,set,save} = audit11;
                                if ($('reportModal').classList.contains('on')) {
                                    document.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true, cancelable:true}));
                                    await wait(() => !$('reportModal').classList.contains('on'), 'partial report dismissed');
                                }
                                await pick(g);
                                if ($('fYear').value !== '2024-05-06' || !$('fYear').classList.contains('invalid')) {
                                    throw new Error('Audit11: skipped draft changed');
                                }
                                set('fYear', '2024');
                                await wait(() => formTextTest('year') === '2024' && !state.inspector.single.inputErrors.length, 'G corrected');
                                probeSelect(ids);
                                await wait(() => state.selectedIds.length === 8, 'selected for second save');
                                await open(8);
                                for (const id of [a,b,c]) {
                                    toggle(id);
                                    await wait(() => ready(id), 'explicit exclusion');
                                }
                                save();
                            })()"#.into());
                            ctx.enter(Phase::Audit11Resolved);
                        }
                    }

                    Phase::Audit11Resolved => {
                        if ctx.step_flag && !state.busy_saving {
                            let album_only = [
                                make_v24_tag(&[make_v24_frame("TALB", [0, 0], b"\x03Keep")]), sample_mp3_audio(),
                            ].concat();
                            for index in [0, 1, 2] {
                                assert_eq!(fs::read(&ctx.audit11_cases[index].path).unwrap(), album_only);
                            }
                            verify_audit06_frame(&ctx.audit11_cases[6].path, "TDRC", [0, 0], b"\x032024");
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit11_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit11Reopen);
                        }
                    }

                    Phase::Audit11Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 8 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for entry in &ws.entries {
                                assert_eq!(entry.readiness(), retag::model::ReadinessKind::Ready);
                                assert!(!entry.needs_write());
                            }
                            eprintln!("[e2e] Task 11: restricted splits blocked, manual year retained, one repair choice, ID3v2 priority, two selective saves and reimport");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit12_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit12Load);
                        }
                    }

                    Phase::Audit12Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 10 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let ids: Vec<_> = ctx.audit12_cases.iter().map(|case| {
                                ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id
                            }).collect();
                            eval(format!("{AUDIT12_REVIEW}\nvoid audit12Review({ids:?});"));
                            ctx.enter(Phase::Audit12Review);
                        }
                    }

                    Phase::Audit12Review => {
                        if let Some(report) = ctx.take_report("audit12GroupReady") {
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ctx.audit12_cases.iter().map(|case| {
                                ws.entries.iter().find(|entry| entry.path == case.path).unwrap().id
                            }).collect();
                            assert_eq!(report["ready"], serde_json::json!([ids[2], ids[4], ids[5], ids[9]]));
                            assert_eq!(report["blocked"], serde_json::json!([ids[0], ids[1], ids[3], ids[6], ids[7], ids[8]]));
                            eval("audit12.save()".into());
                            ctx.enter(Phase::Audit12Partial);
                        }
                    }

                    Phase::Audit12Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            for index in [0, 1, 3, 6, 7, 8] {
                                ctx.audit12_cases[index].assert_intact();
                            }
                            for (index, flags, value) in [
                                (2, [0x20,0], b"\x032024-03-02T12:34".as_slice()),
                                (4, [0,0], b"\x032024-02-29T13:45"),
                                (5, [0,0], b"\x032024-02-29T13:45"),
                                (9, [0,0], b"\x032024-03-02T12:34"),
                            ] {
                                verify_audit06_frame(&ctx.audit12_cases[index].path, "TDRC", flags, value);
                                verify_audit06_frame(&ctx.audit12_cases[index].path, "TALB", [0, 0], b"\x03Keep");
                            }
                            eval(r#"void (async () => {
                                const {ids,a,b,d,g,h,i,pick,open,toggle,wait,ready,save} = audit12;
                                if ($('reportModal').classList.contains('on')) {
                                    document.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true, cancelable:true}));
                                }
                                await pick(a);
                                if ($('fYear').value !== '2024' || state.inspector.single.restrictedSourceDate !== '2020-03-02T12:34') {
                                    throw new Error('Audit12: skipped draft or source date was lost');
                                }
                                probeSelect(ids);
                                await wait(() => state.selectedIds.length === 10, 'group selected again');
                                await open(10);
                                for (const id of [a,b,d]) {
                                    toggle(id);
                                    await wait(() => ready(id), 'date exclusion');
                                }
                                for (const id of [g,h,i]) {
                                    const item = summaryData.encodingItems.find(x => x.fileId === id).item;
                                    const radios = document.getElementsByName('enc_' + id + '_' + item.id);
                                    radios[item.analysis.options.findIndex(o => o.encoding === 'windows1251')].click();
                                    await wait(() => summaryData.conflicts.some(row => row.fileId === id && row.conflict.candidates.length === 2), 'decoded conflict');
                                    if (ready(id)) throw new Error('Audit12: encoding alone must not pick the source');
                                    const conflict = summaryData.conflicts.find(row => row.fileId === id).conflict;
                                    const index = conflict.candidates.findIndex(o => o.valuePreview === 'Тест');
                                    if (index < 0 || !conflict.candidates.some(o => o.valuePreview === 'Òåñò')) {
                                        throw new Error('Audit12: both readings must be available');
                                    }
                                    await audit12.choose(id, index);
                                    await wait(() => ready(id), 'decoded variant chosen');
                                }
                                save();
                            })()"#.into());
                            ctx.enter(Phase::Audit12Resolved);
                        }
                    }

                    Phase::Audit12Resolved => {
                        if ctx.step_flag && !state.busy_saving {
                            let album_only = [
                                make_v24_tag(&[make_v24_frame("TALB", [0, 0], b"\x03Keep")]), sample_mp3_audio(),
                            ].concat();
                            for index in [0, 1, 3] {
                                assert_eq!(fs::read(&ctx.audit12_cases[index].path).unwrap(), album_only);
                            }
                            for (index, frame) in [(6,"TIT2"), (7,"TPE1"), (8,"TIT2")] {
                                verify_audit06_frame(&ctx.audit12_cases[index].path, frame, [0, 0], &text_utf8("Тест"));
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit12_cases.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit12Reopen);
                        }
                    }

                    Phase::Audit12Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 10 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            for entry in &ws.entries {
                                assert_eq!(entry.readiness(), retag::model::ReadinessKind::Ready);
                                assert!(!entry.needs_write());
                            }
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            state.selected_ids.clear();
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ctx.audit12_return.iter().map(|case| case.path.clone()).collect(),
                                position: None,
                            });
                            ctx.enter(Phase::Audit12ReturnLoad);
                        }
                    }

                    Phase::Audit12ReturnLoad => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 3 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            eval(format!(r#"void (async () => {{
                                const ids = {ids:?};
                                const {{wait,pick,set,open,report}} = auditReviewHelpers('Audit12 return');
                                if ($('reportModal').classList.contains('on')) {{
                                    document.dispatchEvent(new KeyboardEvent('keydown', {{key:'Escape', bubbles:true, cancelable:true}}));
                                }}
                                for (const id of ids) {{
                                    await pick(id);
                                    set('fYear', '2024');
                                    await wait(() => formTextTest('year') === '2024', 'new year shown');
                                    set('fYear', '2020');
                                    await wait(() => formTextTest('year') === '2020', 'original year shown');
                                }}
                                probeSelect(ids);
                                await wait(() => state.selectedIds.length === 3, 'return group selected');
                                await open(3);
                                report('audit12Return', {{plan:summaryData.savePlan}});
                            }})()"#));
                            ctx.enter(Phase::Audit12Return);
                        }
                    }

                    Phase::Audit12Return => {
                        if let Some(report) = ctx.take_report("audit12Return") {
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            assert_eq!(report["plan"]["readyToWriteIds"], serde_json::json!([]));
                            assert_eq!(report["plan"]["unchangedIds"], serde_json::json!([ids[2]]));
                            assert_eq!(report["plan"]["notReadyIds"], serde_json::json!(&ids[..2]));
                            for case in &ctx.audit12_return {
                                case.assert_intact();
                            }
                            eprintln!("[e2e] Task 12: date restrictions kept, leap dates repaired, Windows-1251 choices, two selective saves, reimport and unchanged return to 2020");
                            drop(ws);
                            eval("closeModal('reportModal'); closeSummaryModal()".into());
                            ctx.enter(Phase::Audit13DropPrepare);
                        }
                    }

                    Phase::Audit13DropPrepare => {
                        if !state.summary_open {
                            let first = ctx.temp_root.join("First");
                            let second = ctx.temp_root.join("Second");
                            fs::create_dir_all(first.join("Sub")).unwrap();
                            fs::create_dir(&second).unwrap();
                            for path in [first.join("A.mp3"), first.join("Sub/Child.mp3"), second.join("B.mp3")] {
                                fs::write(path, sample_mp3_audio()).unwrap();
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            ws.remove_entries(&ids);
                            drop(ws);
                            push_sync(&mut state, &eval, None);
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths: vec![first], position: Some((120,120)) });
                            ctx.enter(Phase::Audit13DropPending);
                        }
                    }

                    Phase::Audit13DropPending => {
                        if let Some(pending) = &state.pending_drop {
                            eval(format!(r#"void (async () => {{
                                const {{wait,report}} = auditReviewHelpers('Audit13 drop');
                                await wait(() => dropSubfolderRequestId === {}, 'first folder question');
                                if (state.totalFiles !== 0 || !$('dropFolderModal').classList.contains('on') || $('chkDropSubfolders').checked) {{
                                  throw new Error('Audit13: first folder default');
                                }}
                                window.audit13FirstDrop = dropSubfolderRequestId;
                                $('chkDropSubfolders').click();
                                report('audit13FirstDrop', {{}});
                            }})()"#, pending.request_id));
                            ctx.enter(Phase::Audit13DropRejected);
                        }
                    }

                    Phase::Audit13DropRejected => {
                        if ctx.take_report("audit13FirstDrop").is_some() {
                            let second = ctx.temp_root.join("Second");
                            let file = second.join("B.mp3");
                            for paths in [vec![second.clone()], vec![file.clone()], vec![second, file]] {
                                let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: Some((120,120)) });
                            }
                            eval(r#"void (async () => {
                              const {wait} = auditReviewHelpers('Audit13 drop');
                              await wait(() => $('toasts').textContent.includes('для предыдущего перетаскивания'), 'rejection toast');
                              if (dropSubfolderRequestId !== audit13FirstDrop || !$('chkDropSubfolders').checked || state.totalFiles !== 0) {
                                throw new Error('Audit13: second drop altered first dialog');
                              }
                              confirmDropSubfolders();
                            })()"#.into());
                            ctx.enter(Phase::Audit13DropImported);
                        }
                    }

                    Phase::Audit13DropImported => {
                        let ws = state.ws.lock().unwrap();
                        if !state.busy_importing && ws.entries.len() == 2 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            let mut names: Vec<_> = ws.entries.iter().map(|e| e.file_name.as_str()).collect();
                            names.sort_unstable();
                            assert_eq!(names, ["A.mp3", "Child.mp3"]);
                            eval(format!(r#"void (async () => {{
                              const {{pick,set,wait}} = auditReviewHelpers('Audit13 drop');
                              await pick({});
                              set('fTitle','Сохранённый черновик');
                              await wait(() => formTextTest('title') === 'Сохранённый черновик','ordinary input after import');
                              send({{cmd:'dropPaths',paths:[{}]}});
                            }})()"#, ws.entries[0].id, serde_json::json!(ctx.temp_root.join("Second"))));
                            ctx.enter(Phase::Audit13DropCancel);
                        }
                    }

                    Phase::Audit13DropCancel => {
                        if let Some(pending) = &state.pending_drop {
                            if !ctx.pending_eval_sent {
                                eval(format!(r#"void (async () => {{
                                  const {{wait,report}} = auditReviewHelpers('Audit13 drop');
                                  await wait(() => dropSubfolderRequestId === {}, 'new question over file list');
                                  if ($('chkDropSubfolders').checked || dropSubfolderRequestId === audit13FirstDrop || state.totalFiles !== 2) {{
                                    throw new Error('Audit13: new folder question was not reset');
                                  }}
                                  send({{cmd:'confirmDropSubfolders',requestId:audit13FirstDrop,includeSubfolders:true}});
                                  send({{cmd:'cancelDropSubfolders',requestId:audit13FirstDrop}});
                                  report('audit13StaleDrop', {{}});
                                }})()"#, pending.request_id));
                                ctx.pending_eval_sent = true;
                            } else if ctx.take_report("audit13StaleDrop").is_some() {
                                assert!(!state.busy_importing);
                                ctx.audit13_drop_cancelled = Some(pending.request_id);
                                eval(format!(r#"handleGlobalEscape(); send({{cmd:'dropPaths',paths:[{}]}})"#,
                                    serde_json::json!(ctx.temp_root.join("Second"))));
                                ctx.enter(Phase::Audit13DropRepeat);
                            }
                        }
                    }

                    Phase::Audit13DropRepeat => {
                        if let Some(pending) = &state.pending_drop {
                            if !ctx.pending_eval_sent && Some(pending.request_id) != ctx.audit13_drop_cancelled {
                                eval(format!(r#"void (async () => {{
                                  const {{wait}} = auditReviewHelpers('Audit13 drop');
                                  await wait(() => dropSubfolderRequestId === {}, 'second reset of question');
                                  if ($('chkDropSubfolders').checked) throw new Error('Audit13: default after cancel');
                                  confirmDropSubfolders();
                                }})()"#, pending.request_id));
                                ctx.pending_eval_sent = true;
                            }
                        } else if ctx.pending_eval_sent && !state.busy_importing {
                            let mut ws = state.ws.lock().unwrap();
                            assert_eq!(ws.entries.len(), 3);
                            assert!(ws.entries.iter().any(|e| e.file_name == "B.mp3"));
                            assert!(ws.entries.iter().any(|e| e.edits.title == FieldEdit::Set("Сохранённый черновик".into())));
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            ws.remove_entries(&ids);
                            let paths = ctx.audit13_cases[..8].iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit13Load);
                        }
                    }

                    Phase::Audit13Load | Phase::Audit13ReloadLoad => {
                        let main = ctx.phase == Phase::Audit13Load;
                        let cases = if main { &ctx.audit13_cases[..8] } else { &ctx.audit13_cases[8..] };
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            let ids: Vec<_> = cases.iter().map(|case| ws.entries.iter().find(|e| e.path == case.path).unwrap().id).collect();
                            if main {
                                eval(format!("{AUDIT13_REVIEW}\nvoid audit13Main({ids:?})"));
                                ctx.enter(Phase::Audit13Partial);
                            } else {
                                eval(format!("void audit13Drafts({ids:?})"));
                                ctx.enter(Phase::Audit13Drafts);
                            }
                        }
                    }

                    Phase::Audit13Partial => {
                        if ctx.step_flag && !state.busy_saving {
                            for case in &ctx.audit13_cases[..4] {
                                case.assert_intact();
                            }
                            for case in &ctx.audit13_cases[4..8] {
                                verify_audit06_frame(&case.path, "TDRC", [0, 0], b"\x032024-03-02");
                            }
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ctx.audit13_cases[..4].iter().map(|case| ws.entries.iter().find(|e| e.path == case.path).unwrap().id).collect();
                            eval(format!("void audit13People({ids:?})"));
                            ctx.enter(Phase::Audit13Resolved);
                        }
                    }

                    Phase::Audit13Resolved => {
                        if ctx.step_flag && !state.busy_saving {
                            for (index, case) in ctx.audit13_cases[..4].iter().enumerate() {
                                let id = if index == 1 { "TMCL" } else { "TIPL" };
                                verify_audit06_frame(&case.path, id, [0, 0], &text_utf8("Mix\0Тест\0Guitar\0Sam"));
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            ws.remove_entries(&ids);
                            let paths = ctx.audit13_cases[..8].iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit13Reopen);
                        }
                    }

                    Phase::Audit13Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 8 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            assert!(ws.entries.iter().all(|e| !e.needs_write() && e.readiness() == retag::model::ReadinessKind::Ready));
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            ws.remove_entries(&ids);
                            let paths = ctx.audit13_cases[8..].iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit13ReloadLoad);
                        }
                    }

                    Phase::Audit13Drafts => {
                        if ctx.take_report("audit13Drafts").is_some() {
                            let ws = state.ws.lock().unwrap();
                            assert!(ws.entries.iter().all(|e| e.decisions.slash_splits.len() == 1 && e.edits.title == FieldEdit::Set("User".into())));
                            for (case, id) in ctx.audit13_cases[8..].iter_mut().zip(["TPE1","TCOM"]) {
                                case.assert_intact();
                                *case = StructureCase::write(case.path.clone(), audit13_reload_tag("New Album", id));
                            }
                            eval("triggerMenuSave()".into());
                            ctx.enter(Phase::Audit13Skipped);
                        }
                    }

                    Phase::Audit13Skipped => {
                        if state.summary_open && state.summary_for_save && !ctx.pending_eval_sent {
                            eval(r#"void (async () => {
                              const {wait,save} = audit13;
                              await wait(() => summaryData?.forSave, 'review for external-change save');
                              if ($('sumFoot').querySelector('.primary').disabled) throw new Error('Audit13: drafts must be eligible before disk check');
                              save();
                            })()"#.into());
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.step_flag && !state.busy_saving {
                            for case in &ctx.audit13_cases[8..] { case.assert_intact(); }
                            let ws = state.ws.lock().unwrap();
                            assert!(ws.entries.iter().all(|e| e.externally_modified && e.decisions.slash_splits.len() == 1));
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            eval(format!("void audit13Reload({ids:?})"));
                            ctx.enter(Phase::Audit13Reapplied);
                        }
                    }

                    Phase::Audit13Reapplied => {
                        if ctx.take_report("audit13Reloaded").is_some() {
                            let ws = state.ws.lock().unwrap();
                            assert!(ws.entries.iter().all(|e| e.decisions.slash_splits.len() == 1 && e.reload_mismatches.is_empty()));
                            eval("triggerMenuSave()".into());
                            ctx.enter(Phase::Audit13ReloadSaved);
                        }
                    }

                    Phase::Audit13ReloadSaved => {
                        if state.summary_open && state.summary_for_save && !ctx.pending_eval_sent {
                            eval(r#"void (async () => {
                              const {wait,save} = audit13;
                              await wait(() => summaryData?.forSave, 'review for reapplied save');
                              if (summaryData.slashItems.length || $('sumFoot').querySelector('.primary').disabled) {
                                throw new Error('Audit13: both rebound splits must be ready');
                              }
                              save();
                            })()"#.into());
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.step_flag && !state.busy_saving {
                            for (case, id) in ctx.audit13_cases[8..].iter().zip(["TPE1","TCOM"]) {
                                verify_audit06_frame(&case.path, "TIT2", [0, 0], b"\x03User");
                                verify_audit06_frame(&case.path, "TALB", [0, 0], b"\x03New Album");
                                verify_audit06_frame(&case.path, id, [0, 0], b"\x03One\0Two");
                                assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|e| e.id).collect();
                            ws.remove_entries(&ids);
                            let paths = ctx.audit13_cases[8..].iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit13ReloadReopen);
                        }
                    }

                    Phase::Audit13ReloadReopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 2 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            assert!(ws.entries.iter().all(|e| !e.needs_write() && e.readiness() == retag::model::ReadinessKind::Ready));
                            eprintln!("[e2e] Task 13: A–J, two folder drops and stale answers, inflection, external change skipped, drafts reapplied and reopened");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            let paths = ctx.audit14.files.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit14Load);
                        }
                    }

                    Phase::Audit14Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 6 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            let ids: Vec<_> = ctx.audit14.files.iter().map(|case| ws.entries.iter()
                                .find(|entry| entry.path == case.path).unwrap().id).collect();
                            ctx.audit14_drafts = [ws.entry(ids[4]).unwrap().draft_version, ws.entry(ids[5]).unwrap().draft_version];
                            eval(format!("{AUDIT14_REVIEW}\nvoid audit14Compare({ids:?})"));
                            ctx.enter(Phase::Audit14Compare);
                        }
                    }

                    Phase::Audit14Compare => {
                        if let Some(report) = ctx.take_report("audit14Compared") {
                            let red = sha256_hex(&ctx.audit14.red);
                            let blue = sha256_hex(&ctx.audit14.blue);
                            let responses = preview_responses.lock().unwrap();
                            for (field, hashes) in [("original", [&red, &blue]), ("reversed", [&blue, &red])] {
                                let urls = report[field].as_array().unwrap();
                                for (url, hash) in urls.iter().zip(hashes) {
                                    assert_eq!(responses[url.as_str().unwrap()].as_ref(), Some(hash));
                                }
                            }
                            assert_eq!(responses[report["unavailable"].as_str().unwrap()], None);
                            assert_eq!(handle_retagimg_request(&state.ws, report["original"][0].as_str().unwrap()).status(), 404);
                            let event = audit14_cover_loaded(&state, &state.selected_ids, &ctx.audit14.invalid);
                            let _ = proxy.send_event(event);
                            eval(r#"void (async () => {
                              const {wait,report} = audit14;
                              await wait(() => $('toasts').textContent.includes('PNG повреждён'), 'single invalid cover rejected');
                              report('audit14SingleRejected', {});
                            })()"#.into());
                            ctx.enter(Phase::Audit14InvalidSingle);
                        }
                    }

                    Phase::Audit14InvalidSingle => {
                        if ctx.take_report("audit14SingleRejected").is_some() {
                            let ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ctx.audit14.files[4..].iter().map(|case| ws.entries.iter()
                                .find(|entry| entry.path == case.path).unwrap().id).collect();
                            assert_eq!(state.selected_ids, ids[..1]);
                            let entry = ws.entry(ids[0]).unwrap();
                            assert_eq!(entry.draft_version, ctx.audit14_drafts[0]);
                            assert_eq!(entry.analysis.as_ref().unwrap().front_cover.as_ref().unwrap().sha256, sha256_hex(&ctx.audit14.red));
                            eval(format!(r#"void (async () => {{
                              const {{wait,report}} = audit14;
                              $('toasts').replaceChildren();
                              probeSelect({ids:?});
                              await wait(() => state.selectedIds.length === 2, 'batch cover selection');
                              report('audit14BatchSelected', {{}});
                            }})()"#));
                            ctx.enter(Phase::Audit14InvalidBatch);
                        }
                    }

                    Phase::Audit14InvalidBatch => {
                        if ctx.take_report("audit14BatchSelected").is_some() {
                            let event = audit14_cover_loaded(&state, &state.selected_ids, &ctx.audit14.invalid);
                            let _ = proxy.send_event(event);
                            eval(r#"void (async () => {
                              const {wait,report} = audit14;
                              await wait(() => $('toasts').textContent.includes('PNG повреждён'), 'batch invalid cover rejected');
                              report('audit14BatchRejected', {});
                            })()"#.into());
                        }
                        if ctx.take_report("audit14BatchRejected").is_some() {
                            {
                                let ws = state.ws.lock().unwrap();
                                assert_eq!(state.selected_ids.len(), 2);
                                for (entry, draft) in state.selected_ids.iter().map(|id| ws.entry(*id).unwrap()).zip(ctx.audit14_drafts) {
                                    assert_eq!(entry.draft_version, draft);
                                    assert_eq!(entry.edits.front_cover, FieldEdit::Unchanged);
                                    assert_eq!(entry.analysis.as_ref().unwrap().front_cover.as_ref().unwrap().sha256, sha256_hex(&ctx.audit14.red));
                                }
                            }
                            ctx.audit14_pending = Some(audit14_cover_loaded(&state, &state.selected_ids, &ctx.audit14.replacement));
                            let ws = state.ws.lock().unwrap();
                            let a = ws.entries.iter().find(|entry| entry.path == ctx.audit14.files[0].path).unwrap().id;
                            eval(format!("probeSelect([{a}])"));
                            ctx.enter(Phase::Audit14CoverPending);
                        }
                    }

                    Phase::Audit14CoverPending => {
                        if state.selected_ids.len() == 1 {
                            let _ = proxy.send_event(ctx.audit14_pending.take().unwrap());
                            ctx.enter(Phase::Audit14CoverApplied);
                        }
                    }

                    Phase::Audit14CoverApplied => {
                        let ws = state.ws.lock().unwrap();
                        let ids: Vec<_> = [0,1,4,5].iter().map(|&index| ws.entries.iter()
                            .find(|entry| entry.path == ctx.audit14.files[index].path).unwrap().id).collect();
                        if ids[2..].iter().all(|&id| ws.entry(id).unwrap().edits.front_cover.is_changed()) {
                            assert_eq!(state.selected_ids, ids[..1]);
                            assert_eq!(ws.entry(ids[0]).unwrap().edits.front_cover, FieldEdit::Unchanged);
                            eval(format!("void audit14Save({ids:?})"));
                            ctx.enter(Phase::Audit14Save);
                        }
                    }

                    Phase::Audit14Save => {
                        if ctx.step_flag && !state.busy_saving {
                            for (index, desc, data) in [
                                (0, "Front", &ctx.audit14.blue), (1, "Front", &ctx.audit14.blue),
                                (4, "Front cover (2)", &ctx.audit14.green), (5, "Front cover", &ctx.audit14.green),
                            ] {
                                let case = &ctx.audit14.files[index];
                                let frames = read_raw_v24_frames(&case.path);
                                let front = [b"\x03image/png\0\x03".as_slice(), desc.as_bytes(), b"\0", data].concat();
                                assert!(frames.contains(&("APIC".into(), [0, 0], front)));
                                let covers = frames.iter().filter(|(id, ..)| id == "APIC").count();
                                assert_eq!(covers, if index == 4 { 2 } else { 1 });
                                if index == 4 {
                                    let back = [b"\x03image/png\0\x04Front cover\0".as_slice(), &ctx.audit14.blue].concat();
                                    assert!(frames.contains(&("APIC".into(), [0, 0], back)));
                                }
                                assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
                            }
                            for case in &ctx.audit14.files[2..4] {
                                case.assert_intact();
                            }
                            let mut ws = state.ws.lock().unwrap();
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            let paths = [0,1,4,5].iter().map(|&index| ctx.audit14.files[index].path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit14Reopen);
                        }
                    }

                    Phase::Audit14Reopen => {
                        let mut ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 4 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            assert!(ws.entries.iter().all(|entry| !entry.needs_write() && entry.readiness() == retag::model::ReadinessKind::Ready));
                            eprintln!("[e2e] Task 14: correct lazy thumbnails, stale preview refused, invalid single and batch covers unchanged, replacement recalculated and reopened");
                            let ids: Vec<_> = ws.entries.iter().map(|entry| entry.id).collect();
                            ws.remove_entries(&ids);
                            ctx.audit15_cases = make_audit15_cases(&ctx.temp_root.join("audit15"), &ctx.audit14);
                            let paths = ctx.audit15_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit15Load);
                        }
                    }

                    Phase::Audit15Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == 14 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            ctx.audit15_ids = ctx.audit15_cases.iter().map(|case| ws.entries.iter()
                                .find(|entry| entry.path == case.path).unwrap().id).collect();
                            eval(format!("{AUDIT15_REVIEW}\nvoid audit15Cover([{}])", ctx.audit15_ids[0]));
                            ctx.enter(Phase::Audit15CoverSelect(0));
                        }
                    }
                    Phase::Audit15CoverSelect(index) => {
                        if ctx.take_report("audit15Cover").is_some() {
                            let ids = state.selected_ids.clone();
                            let ws = state.ws.lock().unwrap();
                            ctx.audit15_cover_drafts = ids.iter().map(|id| ws.entry(*id).unwrap().draft_version).collect();
                            drop(ws);
                            let extension = if index == 5 { "jpg" } else { "png" };
                            let path = ctx.temp_root.join("audit15").join(format!("{index}.{extension}"));
                            let event = audit14_cover_loaded(&state, &ids, &path);
                            let _ = proxy.send_event(event);
                            if !matches!(index, 4 | 5) {
                                eval("void audit15CoverError()".into());
                            }
                            ctx.enter(Phase::Audit15CoverResult(index));
                        }
                    }
                    Phase::Audit15CoverResult(index) => {
                        let valid = matches!(index, 4 | 5);
                        let ws = state.ws.lock().unwrap();
                        let current: Vec<_> = state.selected_ids.iter().map(|id| ws.entry(*id).unwrap().draft_version).collect();
                        let observed = if valid { current != ctx.audit15_cover_drafts } else { ctx.take_report("audit15CoverError").is_some() };
                        if observed {
                            if !valid {
                                assert_eq!(current, ctx.audit15_cover_drafts);
                            }
                            if index == 7 {
                                eval(format!("void audit15CoverSave({:?})", &ctx.audit15_ids[4..6]));
                                ctx.enter(Phase::Audit15CoverSave);
                            } else {
                                let next = index + 1;
                                let ids = if next == 7 { &ctx.audit15_ids[6..8] } else {
                                    let first = next.min(5);
                                    &ctx.audit15_ids[first..=first]
                                };
                                eval(format!("void audit15Cover({ids:?})"));
                                ctx.enter(Phase::Audit15CoverSelect(next));
                            }
                        }
                    }
                    Phase::Audit15CoverSave => {
                        if ctx.step_flag && !state.busy_saving {
                            for (index, case) in ctx.audit15_cases[..8].iter().enumerate() {
                                if !matches!(index,4 | 5) {
                                    case.assert_intact();
                                    continue;
                                }
                                let frames = read_raw_v24_frames(&case.path);
                                let back = [b"\x03image/png\0\x04Back\0".as_slice(), &ctx.audit14.blue].concat();
                                assert!(frames.contains(&("APIC".into(), [0, 0], back)));
                                let expected = if index == 4 { audit15_images::INDEXOK } else { audit15_images::GRAY };
                                assert!(frames.iter().any(|(id, _, payload)| id == "APIC" && payload.ends_with(expected)));
                                assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
                            }
                            eval(format!("void audit15Lyrics({:?})", &ctx.audit15_ids[8..]));
                            ctx.enter(Phase::Audit15LyricsFirst);
                        }
                    }
                    Phase::Audit15LyricsFirst => {
                        if ctx.step_flag && !state.busy_saving {
                            for index in [8,9,11,12] {
                                ctx.audit15_cases[index].assert_intact();
                                let ws = state.ws.lock().unwrap();
                                assert_eq!(ws.entry(ctx.audit15_ids[index]).unwrap().edits.album, FieldEdit::Set("Changed".into()));
                            }
                            let plain = read_raw_v24_frames(&ctx.audit15_cases[10].path);
                            assert!(plain.contains(&("SYLT".into(), [0, 0], audit15_lyrics(b"eng", 2, 1))));
                            assert!(plain.contains(&("TALB".into(), [0, 0], b"\x03Changed".to_vec())));
                            let ids = [8,9,11,12].map(|index| ctx.audit15_ids[index]);
                            eval(format!("void audit15Resolve({ids:?})"));
                            ctx.enter(Phase::Audit15LyricsResolved);
                        }
                    }
                    Phase::Audit15LyricsResolved => {
                        if ctx.step_flag && !state.busy_saving {
                            for (index, case) in ctx.audit15_cases.iter().enumerate().skip(8).take(5) {
                                let frames = read_raw_v24_frames(&case.path);
                                let lyrics: Vec<_> = frames.iter().filter(|(id, _, _)| id == "SYLT").collect();
                                match index {
                                    9 => assert_eq!(lyrics[0].2, audit15_lyrics(b"und", 2, 1)),
                                    10 => assert_eq!(lyrics[0].2, audit15_lyrics(b"eng", 2, 1)),
                                    _ => assert!(lyrics.is_empty()),
                                }
                                assert_eq!(lyrics.len(), usize::from(matches!(index, 9 | 10)));
                                assert!(frames.contains(&("TALB".into(), [0, 0], b"\x03Changed".to_vec())));
                                assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
                            }
                            let mut ws = state.ws.lock().unwrap();
                            ws.remove_entries(&ctx.audit15_ids);
                            let paths = ctx.audit15_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit15Reopen);
                        }
                    }
                    Phase::Audit15Reopen => {
                        let ws = state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len() == 14 && ws.entries.iter().all(|entry| entry.snapshot.is_some()) {
                            assert!(ws.entries.iter().all(|entry| !entry.needs_write() && entry.readiness() == retag::model::ReadinessKind::Ready));
                            let [j,k] = [9,10].map(|index| ws.entries.iter().find(|entry| entry.path == ctx.audit15_cases[index].path).unwrap().id);
                            eval(format!("void audit15Reopened({j}, {k})"));
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.take_report("audit15Reopened").is_some() {
                            eprintln!("[e2e] Task 15: A–M, exact cover bytes, PNG rejection, SYLT first and resolved saves, raw data, long pages and reimport");
                            drop(ws);
                            let mut ws = state.ws.lock().unwrap();
                            let ids = ws.entries.iter().map(|e| e.id).collect::<Vec<_>>();
                            ws.remove_entries(&ids);
                            ctx.audit16_cases = audit16::prepare(&ctx.temp_root.join("audit16"));
                            let paths = ctx.audit16_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit16Load);
                        }
                    }
                    Phase::Audit16Load | Phase::Audit16Reopen => {
                        let ws = state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len() == 10 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit16_ids = ctx.audit16_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).unwrap().id).collect();
                            let reopen = ctx.phase == Phase::Audit16Reopen;
                            if !reopen { eval(include_str!("support/audit16.js").into()); }
                            eval(format!("void langs16({:?}, {reopen})", ctx.audit16_ids));
                            if !reopen { ctx.enter(Phase::Audit16First); }
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.take_report("reader16Ready").is_some() {
                            let reader = &ctx.audit16_cases[8];
                            reader.assert_intact();
                            let replacement = reader.path.with_extension("new");
                            fs::write(&replacement, audit16::reader(true)).unwrap();
                            fs::rename(replacement, &reader.path).unwrap();
                            eval(format!("void readerChanged16({})", ctx.audit16_ids[9]));
                            ctx.enter(Phase::Audit16Reader);
                        }
                    }
                    Phase::Audit16First if ctx.step_flag => {
                        audit16::check(&ctx.audit16_cases, false);
                        let ws = state.ws.lock().unwrap();
                        for &id in &ctx.audit16_ids[..5] {
                            assert_eq!(ws.entry(id).unwrap().edits.album, FieldEdit::Set("Changed".into()));
                        }
                        eval(format!("void resolve16({:?})", ctx.audit16_ids));
                        ctx.enter(Phase::Audit16Resolved);
                    }
                    Phase::Audit16Resolved if ctx.step_flag => {
                        audit16::check(&ctx.audit16_cases, true);
                        let mut ws = state.ws.lock().unwrap();
                        ws.remove_entries(&ctx.audit16_ids);
                        let paths = ctx.audit16_cases.iter().map(|case| case.path.clone()).collect();
                        let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                        ctx.enter(Phase::Audit16Reopen);
                    }
                    Phase::Audit16First | Phase::Audit16Resolved => {}
                    Phase::Audit16Reader => {
                        if ctx.take_report("pages16Ready").is_some() {
                            assert_eq!(fs::read(&ctx.audit16_cases[8].path).unwrap(), audit16::reader(true));
                            ctx.enter(Phase::Audit16Delayed);
                            eval("void late16()".into());
                        }
                    }
                    Phase::Audit16Delayed => {
                        if ctx.take_report("pages16Done").is_some() {
                            assert!(ctx.step_flag);
                            assert_eq!(fs::read(&ctx.audit16_cases[9].path).unwrap(), audit16::pages(b'Y'));
                            eprintln!("[e2e] Task 16: A–H group save 3 + 5, exact output and reimport, Reader SYLT, both stale modes, PRIV, unsync last byte, delayed page with restored mtime");
                            let mut ws = state.ws.lock().unwrap();
                            ws.remove_entries(&ctx.audit16_ids);
                            ctx.audit17_cases = audit17::prepare(&ctx.temp_root.join("audit17"));
                            let paths = ctx.audit17_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit17Load);
                        }
                    }
                    Phase::Audit17Load | Phase::Audit17Reopen => {
                        let ws = state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len() == 12 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit17_ids = ctx.audit17_cases.iter().map(|c| ws.entries.iter().find(|e| e.path==c.path).unwrap().id).collect();
                            if ctx.phase==Phase::Audit17Load {
                                eval(include_str!("support/audit17.js").into());
                                eval(format!("void noops17({:?})", ctx.audit17_ids));
                                ctx.enter(Phase::Audit17Noops);
                            } else {
                                eval(format!("void reopened17({:?})", ctx.audit17_ids));
                            }
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.take_report("reopened17").is_some() {
                            eprintln!("[e2e] Task 17: A–F external skip, two partial saves, G–K no-op and actual edits, new multiline records, NFC, exact disk and reimport");
                            drop(ws);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit17_ids);
                            ctx.audit18_cases = audit18::prepare(&ctx.temp_root.join("audit18"));
                            let paths = ctx.audit18_cases.iter().map(|c| c.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit18Load);
                        }
                    }

                    Phase::Audit17Noops => {
                        if ctx.take_report("noop17").is_some() {
                            let ws = state.ws.lock().unwrap();
                            assert!(ws.entries.iter().all(|e| !e.needs_write()));
                            audit17::verify(&ctx.temp_root, &ctx.audit17_cases, 6..12, 0);
                            eval(format!("void edits17({:?})", ctx.audit17_ids));
                            ctx.enter(Phase::Audit17TextSaved);
                        }
                    }
                    Phase::Audit17TextSaved if ctx.step_flag => {
                        audit17::verify(&ctx.temp_root, &ctx.audit17_cases, 6..12, 1);
                        eval(format!("void drafts17({:?})", ctx.audit17_ids));
                        ctx.enter(Phase::Audit17Drafts);
                    }
                    Phase::Audit17Drafts => {
                        if ctx.take_report("drafts17").is_some() {
                            for (i,c) in ctx.audit17_cases[..6].iter_mut().enumerate() {
                                c.assert_intact();
                                let new = c.path.with_extension("new");
                                fs::write(&new, audit17::file(i,1)).unwrap();
                                fs::rename(&new, &c.path).unwrap();
                                let meta = fs::metadata(&c.path).unwrap();
                                c.original = fs::read(&c.path).unwrap();
                                c.inode = meta.ino();
                                c.mtime = meta.modified().unwrap();
                            }
                            eval("void saveGroup17()".into());
                            ctx.enter(Phase::Audit17External);
                        }
                    }
                    Phase::Audit17External if ctx.step_flag => {
                        for c in &ctx.audit17_cases[..6] { c.assert_intact(); }
                        eval("void reload17()".into());
                        ctx.enter(Phase::Audit17Partial);
                    }
                    Phase::Audit17Partial if ctx.step_flag => {
                        audit17::verify(&ctx.temp_root,&ctx.audit17_cases,0..6,2);
                        eval(format!("void resolve17({:?})", ctx.audit17_ids));
                        ctx.enter(Phase::Audit17Resolved);
                    }
                    Phase::Audit17Resolved if ctx.step_flag => {
                        audit17::verify(&ctx.temp_root,&ctx.audit17_cases,0..6,3);
                        state.ws.lock().unwrap().remove_entries(&ctx.audit17_ids);
                        let paths = ctx.audit17_cases.iter().map(|c| c.path.clone()).collect();
                        let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                        ctx.enter(Phase::Audit17Reopen);
                    }
                    Phase::Audit17TextSaved | Phase::Audit17External | Phase::Audit17Partial | Phase::Audit17Resolved => {}
                    Phase::Audit18Load | Phase::Audit18Reopen => {
                        let ws=state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len()==4 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit18_ids=ctx.audit18_cases.iter().map(|c| ws.entries.iter().find(|e| e.path==c.path).unwrap().id).collect();
                            if ctx.phase==Phase::Audit18Load {
                                eval(include_str!("support/audit18.js").into());
                                eval(format!("void lists18({:?})",ctx.audit18_ids));
                                ctx.enter(Phase::Audit18Noops);
                            } else { eval(format!("void reopen18({:?})",ctx.audit18_ids)); }
                            ctx.pending_eval_sent=true;
                        }
                        if ctx.take_report("reopened18").is_some() {
                            eprintln!("[e2e] Task 18: blank controls, single-row edits, exact frames, flags, audio and reimport");
                            drop(ws);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit18_ids);
                            ctx.audit19_cases = audit19::prepare(&ctx.temp_root.join("audit19"));
                            let paths = ctx.audit19_cases.iter().map(|c| c.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit19Load);
                        }
                    }
                    Phase::Audit18Noops => {
                        if ctx.take_report("noop18").is_some() {
                            assert!(state.ws.lock().unwrap().entries.iter().all(|e| !e.edits.has_any()));
                            for c in &ctx.audit18_cases { c.assert_intact(); }
                            eval(format!("void edits18({:?})",ctx.audit18_ids));
                            ctx.enter(Phase::Audit18Saved);
                        }
                    }
                    Phase::Audit18Saved => {
                        if ctx.step_flag {
                            audit18::verify(&ctx.temp_root,&ctx.audit18_cases);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit18_ids);
                            let paths = ctx.audit18_cases.iter().map(|c| c.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit18Reopen);
                        }
                    }
                    Phase::Audit19Load | Phase::Audit19Reopen => {
                        let ws=state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len()==5 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit19_ids=ctx.audit19_cases.iter().map(|c| ws.entries.iter().find(|e| e.path==c.path).unwrap().id).collect();
                            if ctx.phase==Phase::Audit19Load {
                                eval(include_str!("support/audit19.js").into());
                                eval(format!("void drafts19({:?})",ctx.audit19_ids));
                                ctx.enter(Phase::Audit19Drafts);
                            } else { eval(format!("void reopened19({:?})",ctx.audit19_ids)); }
                            ctx.pending_eval_sent=true;
                        }
                        if ctx.take_report("reopened19").is_some() {
                            eprintln!("[e2e] Task 19: split row edits, reading re-confirmation, ordered recovery, external skip, four saved and reimported");
                            drop(ws);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit19_ids);
                            ctx.audit20_cases = audit20::prepare(&ctx.temp_root.join("audit20"));
                            let paths = ctx.audit20_cases.iter().map(|c| c.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit20Load);
                        }
                    }
                    Phase::Audit19Drafts => {
                        if ctx.take_report("drafts19").is_some() {
                            audit19::replace(&mut ctx.audit19_cases);
                            eval("void saveGroup17()".into());
                            ctx.enter(Phase::Audit19External);
                        }
                    }
                    Phase::Audit19External => {
                        if ctx.step_flag {
                            for case in &ctx.audit19_cases { case.assert_intact(); }
                            eval(format!("void afterReload19({:?})",ctx.audit19_ids));
                            ctx.enter(Phase::Audit19Saved);
                        }
                    }
                    Phase::Audit19Saved => {
                        if ctx.step_flag {
                            audit19::verify(&ctx.temp_root,&ctx.audit19_cases);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit19_ids);
                            let paths = ctx.audit19_cases.iter().map(|c| c.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit19Reopen);
                        }
                    }
                    Phase::Audit20Load | Phase::Audit20Reopen => {
                        let ws = state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len() == 9 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit20_ids = ctx.audit20_cases.iter().map(|c| ws.entries.iter().find(|e| e.path == c.path).unwrap().id).collect();
                            if ctx.phase == Phase::Audit20Load {
                                eval(include_str!("support/audit20.js").into());
                                eval(include_str!("support/batch21.js").into());
                                eval(format!("void drafts20({:?})", ctx.audit20_ids));
                                ctx.enter(Phase::Audit20Drafts);
                            } else {
                                eval(format!("void reopened20({:?})", ctx.audit20_ids));
                            }
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.take_report("reopened20").is_some() {
                            assert!(ws.entries.iter().all(|entry| !entry.has_unsaved_changes()));
                            eprintln!("[e2e] Task 20: key discard, row locks, stale answer, delayed input, exact frames and reimport");
                            drop(ws);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit20_ids);
                            ctx.audit21_cases = audit21::prepare(&ctx.temp_root.join("batch21"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit21BatchLoad);
                        }
                    }
                    Phase::Audit20Drafts => {
                        if ctx.take_report("drafts20").is_some() {
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None).len(), 9);
                            audit20::replace(&mut ctx.audit20_cases);
                            eval("void saveGroup17()".into());
                            ctx.enter(Phase::Audit20External);
                        }
                    }
                    Phase::Audit20External => {
                        if ctx.step_flag {
                            audit20::verify(&ctx.audit20_cases, 1);
                            eval(format!("void first20({:?})", ctx.audit20_ids));
                            ctx.enter(Phase::Audit20BeforeWrite);
                        }
                    }
                    Phase::Audit20BeforeWrite => {
                        if ctx.take_report("beforeWrite20").is_some() {
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None).len(), 4);
                            audit20::verify(&ctx.audit20_cases, 1);
                            eval("h20.save()".into());
                            ctx.enter(Phase::Audit20FirstSave);
                        }
                    }
                    Phase::Audit20FirstSave => {
                        if ctx.step_flag {
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None).len(), 3);
                            audit20::verify(&ctx.audit20_cases, 2);
                            eval(format!("void last20({:?})", ctx.audit20_ids));
                            ctx.enter(Phase::Audit20Resolved);
                        }
                    }
                    Phase::Audit20Resolved => {
                        if ctx.step_flag {
                            audit20::verify(&ctx.audit20_cases, 3);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit20_ids);
                            let paths = ctx.audit20_cases.iter().map(|c| c.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit20Reopen);
                        }
                    }
                    Phase::Audit21BatchLoad => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == ctx.audit21_cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).expect("batch fixture was imported").id).collect();
                            eval(format!("void checkBatch21({:?}).then(checks => h20.report('batch21', {{checks}}))",ctx.audit21_ids));
                            ctx.enter(Phase::Audit21BatchCheck);
                        }
                    }
                    Phase::Audit21BatchCheck => {
                        if let Some(report) = ctx.take_report("batch21") {
                            let checks = report["checks"].as_array().expect("batch form check results");
                            for check in checks { eprintln!("[audit21] {check}"); }
                            let failed = checks.iter().filter(|check| check["ok"] != true).count();
                            assert_eq!(checks.len(), 16);
                            assert_eq!(failed, 0, "Audit 21 batch form emitted unintended operations");
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            for (index, case) in ctx.audit21_cases.iter().enumerate() {
                                if [8,9].contains(&index) {
                                    let frames = read_raw_v24_frames(&case.path);
                                    assert!(frames.iter().any(|(key,_,value)| key == "TALB" && *value == text_utf8("Edited")));
                                    assert!(frames.iter().any(|(key,_,value)| key == "TPE1" && *value == text_utf8("Alpha\0Beta\0New")));
                                } else {
                                    case.assert_intact();
                                }
                            }
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            ctx.audit21_cases = audit21::prepare(&ctx.temp_root.join("audit21"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit21Load);
                        }
                    }
                    Phase::Audit21Load | Phase::Audit21Reopen => {
                        let ws = state.ws.lock().unwrap();
                        if !ctx.pending_eval_sent && ws.entries.len() == audit21::NAMES.len()
                            && ws.entries.iter().all(|e| e.snapshot.is_some())
                        {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).unwrap().id).collect();
                            if ctx.phase == Phase::Audit21Load {
                                eval(include_str!("support/audit21.js").into());
                                eval(format!("void stageDrafts21({:?})", ctx.audit21_ids));
                                ctx.enter(Phase::Audit21Drafts);
                            } else {
                                eval(format!("void reopened21({:?})", ctx.audit21_ids));
                            }
                            ctx.pending_eval_sent = true;
                        }
                        if ctx.take_report("reopened21").is_some() {
                            assert!(ws.unsaved_ids_in(None).is_empty());
                            eprintln!("[e2e] Task 21: temporary rows, scalar restoration, removal after saving, full frames and reimport");
                            drop(ws);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            ctx.audit21_cases = audit22::prepare(&ctx.temp_root.join("audit22"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit22Load);
                        }
                    }
                    Phase::Audit22Load => {
                        let ws=state.ws.lock().unwrap();
                        if ws.entries.len()==audit22::DATA.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).unwrap().id).collect();
                            eval(include_str!("support/audit22.js").into());
                            eval(format!("void probe22({:?})",ctx.audit21_ids));
                            ctx.enter(Phase::Audit22Edits);
                        }
                    }
                    Phase::Audit22Edits => {
                        if let Some(r)=ctx.take_report("ready22"){
                            let checks=r["checks"].as_array().unwrap();
                            assert_eq!(checks.len(),19);
                            for c in checks {eprintln!("[ui22] {c}");}
                            ctx.failures22 += checks.iter().filter(|c| c["ok"]!=true).count();
                            ctx.enter(Phase::Audit22Save);
                            eval("key18('s')".into());
                        }
                    }
                    Phase::Audit22Save => {
                        if ctx.step_flag {
                            ctx.failures22 += audit22::check(&ctx.audit21_cases);
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            for case in ctx.audit21_cases.iter_mut().take(2) {
                                let meta=fs::metadata(&case.path).unwrap();
                                case.original=fs::read(&case.path).unwrap();
                                case.inode=meta.ino();
                                case.mtime=meta.modified().unwrap();
                            }
                            ctx.enter(Phase::Audit22Quick);
                            eval(format!("void choose22({:?})",ctx.audit21_ids));
                        }
                    }
                    Phase::Audit22Quick => {
                        if ctx.step_flag {
                            let ids=&ctx.audit21_ids;
                            let pending=state.ws.lock().unwrap().unsaved_ids_in(None);
                            eprintln!("[quick22] A={} B={} selected={:?} pending={pending:?}",ids[0],ids[1],state.selected_ids);
                            let mut correct=state.selected_ids==[ids[1]] && pending==[ids[0]];
                            for (i,case) in ctx.audit21_cases.iter().take(2).enumerate(){
                                let got=read_raw_v24_frames(&case.path);
                                let title=got.iter().find(|f|f.0=="TIT2");
                                let bytes=fs::read(&case.path).unwrap();
                                let m=fs::metadata(&case.path).unwrap();
                                let stable=bytes==case.original && m.ino()==case.inode && m.modified().unwrap()==case.mtime;
                                eprintln!("[quick22] {} stable={stable} title={title:?}",audit22::DATA[i].0);
                                correct &= bytes.ends_with(&sample_mp3_audio()) && if i==0 {stable}
                                    else {title.is_some_and(|f| f.2==text_utf8("Draft-B"))};
                            }
                            if !correct {ctx.failures22+=1;}
                            eprintln!("[audit22] failures={} quick_selection_ok={correct}",ctx.failures22);
                            assert_eq!(ctx.failures22,0,"Check [ui22], [disk22] and [quick22]");
                            state.ws.lock().unwrap().remove_entries(ids);
                            let paths=ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _=proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit22Reopen);
                        }
                    }
                    Phase::Audit22Reopen => {
                        let ws=state.ws.lock().unwrap();
                        if ws.entries.len()==19 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids=ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path==case.path).unwrap().id).collect();
                            eval(format!("void reload22({:?})",ctx.audit21_ids));
                            ctx.enter(Phase::Audit22ReloadEdit);
                        }
                    }
                    Phase::Audit22ReloadEdit => {
                        if ctx.take_report("reloaded22").is_some() {
                            ctx.audit21_cases[0].assert_intact();
                            ctx.audit21_cases[13].assert_intact();
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            ctx.audit21_cases=audit22::selection_cases(&ctx.temp_root.join("audit22-selection"));
                            let paths=ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _=proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit22SelectionLoad);
                        }
                    }
                    Phase::Audit22SelectionLoad => {
                        let ws=state.ws.lock().unwrap();
                        if ws.entries.len()==3 && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids=ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path==case.path).unwrap().id).collect();
                            eval(format!("void scope22({:?})",ctx.audit21_ids));
                            ctx.enter(Phase::Audit22SelectionScope);
                        }
                    }
                    Phase::Audit22SelectionScope => {
                        if ctx.take_report("scope22").is_some() {
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None),ctx.audit21_ids[..2]);
                            eval(format!("void all22({:?})",&ctx.audit21_ids[..2]));
                            ctx.enter(Phase::Audit22SelectAll);
                        }
                    }
                    Phase::Audit22SelectAll => {
                        if ctx.step_flag {
                            audit22::check_title(&ctx.audit21_cases[0],"Draft-A");
                            audit22::check_title(&ctx.audit21_cases[1],"Draft-B");
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            let case=&mut ctx.audit21_cases[1];
                            let meta=fs::metadata(&case.path).unwrap();
                            case.original=fs::read(&case.path).unwrap();
                            case.inode=meta.ino();
                            case.mtime=meta.modified().unwrap();
                            eval(format!("void newer22({:?})",&ctx.audit21_ids[..2]));
                            ctx.enter(Phase::Audit22Newer);
                        }
                    }
                    Phase::Audit22Newer => {
                        if ctx.step_flag && ctx.take_report("newer22").is_some() {
                            audit22::check_title(&ctx.audit21_cases[0],"Later-A");
                            ctx.audit21_cases[1].assert_intact();
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None),ctx.audit21_ids[1..2]);
                            eprintln!("[audit22] reimport, empty selection, fixed summary, inspector, removal, select all and newer draft verified");
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            ctx.audit21_cases = audit23::prepare(&ctx.temp_root.join("audit23"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit23Load);
                        }
                    }
                    Phase::Audit23Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len()==audit23::DATA.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).unwrap().id).collect();
                            eval(include_str!("support/audit23.js").into());
                            eval(format!("void probe23({:?})",ctx.audit21_ids));
                            ctx.enter(Phase::Audit23Edits);
                        }
                    }
                    Phase::Audit23Edits => {
                        if let Some(r)=ctx.take_report("ready23") {
                            let checks=r["checks"].as_array().unwrap();
                            assert_eq!(checks.len(),19);
                            for c in checks {eprintln!("[ui23] {c}");}
                            ctx.failures23 += checks.iter().filter(|c| c["ok"]!=true).count();
                            ctx.enter(Phase::Audit23Save);
                            eval("key18('s')".into());
                        }
                    }
                    Phase::Audit23Save => {
                        if ctx.step_flag {
                            ctx.failures23 += audit23::check(&ctx.audit21_cases);
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            eprintln!("[audit23] failures={}",ctx.failures23);
                            assert_eq!(ctx.failures23,0,"Check [ui23], [save23] and [disk23]");
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            ctx.audit21_cases = audit23::prepare_editor(&ctx.temp_root.join("audit23-editor"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            window.set_inner_size(LogicalSize::new(900.0, 600.0));
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit23EditorLoad);
                        }
                    }
                    Phase::Audit23EditorLoad => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == ctx.audit21_cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).unwrap().id).collect();
                            eval(format!("void review23({:?})",ctx.audit21_ids));
                            ctx.enter(Phase::Audit23Editor);
                        }
                    }
                    Phase::Audit23Editor => {
                        if ctx.take_report("reviewPrepared23").is_some() {
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None),ctx.audit21_ids[2..3]);
                            eval(format!("void reviewWrite23({:?})",ctx.audit21_ids));
                            ctx.enter(Phase::Audit23EditorSave);
                        }
                    }
                    Phase::Audit23EditorSave => {
                        if ctx.step_flag {
                            audit23::check_review_write(&ctx.audit21_cases[2]);
                            for (index, case) in ctx.audit21_cases.iter().enumerate() {
                                if index != 2 { case.assert_intact(); }
                            }
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            let paths = vec![ctx.audit21_cases[2].path.clone()];
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit23EditorReload);
                        }
                    }
                    Phase::Audit23EditorReload => {
                        let ws=state.ws.lock().unwrap();
                        if ws.entries.len()==1 && ws.entries[0].snapshot.is_some() {
                            eval(format!("void reviewReopen23({})",ws.entries[0].id));
                            ctx.enter(Phase::Audit23EditorReopened);
                        }
                    }
                    Phase::Audit23EditorReopened => {
                        if ctx.take_report("reviewReopened23").is_some() {
                            eprintln!("[audit23] single entry, no Cmd+M, addressed reading, guarded cancellation, small window, group exclusion and reimport verified");
                            let ids = state.ws.lock().unwrap().entries.iter().map(|e| e.id).collect::<Vec<_>>();
                            state.ws.lock().unwrap().remove_entries(&ids);
                            ctx.audit21_cases = audit24::prepare(&ctx.temp_root.join("audit24"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            window.set_inner_size(LogicalSize::new(1080.0, 860.0));
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit24Load);
                        }
                    }
                    Phase::Audit24Load | Phase::Audit24Risk => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len()==ctx.audit21_cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).unwrap().id).collect();
                            if ctx.phase == Phase::Audit24Load {
                                eval(include_str!("support/audit24.js").into());
                                eval(format!("void probe24({:?})",ctx.audit21_ids));
                                ctx.enter(Phase::Audit24Edits);
                            } else {
                                eval(format!("void stageDrafts21({:?})",ctx.audit21_ids));
                                ctx.enter(Phase::Audit24Drafts);
                            }
                        }
                    }
                    Phase::Audit24Edits => {
                        if let Some(r)=ctx.take_report("ready24") {
                            let checks=r["checks"].as_array().unwrap();
                            assert_eq!(checks.len(),28);
                            for c in checks {eprintln!("[ui24] {c}");}
                            ctx.failures24 += checks.iter().filter(|c| c["ok"]!=true).count();
                            ctx.enter(Phase::Audit24Save);
                            eval("key18('s')".into());
                        }
                    }
                    Phase::Audit24Save => {
                        if ctx.step_flag {
                            ctx.failures24 += audit24::check(&ctx.audit21_cases);
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            ctx.audit21_cases = audit24::risk(&ctx.temp_root.join("audit24-risk"));
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit24Risk);
                        }
                    }
                    Phase::Audit24Drafts => {
                        if ctx.take_report("drafts21").is_some() {
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None).len(),2);
                            audit21::replace(&mut ctx.audit21_cases);
                            eval("void saveGroup17()".into());
                            ctx.enter(Phase::Audit24External);
                        }
                    }
                    Phase::Audit24External => {
                        if ctx.step_flag {
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            eval(format!("void risk24({:?})", ctx.audit21_ids));
                            ctx.enter(Phase::Audit24Check);
                        }
                    }
                    Phase::Audit24Check => {
                        if let Some(r)=ctx.take_report("risk24") {
                            let scope = ctx.take_report("scope24").expect("Immediate and delayed selection checks");
                            assert_eq!(scope["passes"], 4);
                            eprintln!("[audit24] rapid and delayed selection before Cmd+S and Cmd+E passed");
                            let checks=r["checks"].as_array().unwrap();
                            assert_eq!(checks.len(),8);
                            for c in checks {eprintln!("[risk24] {c}");}
                            ctx.failures24 += checks.iter().filter(|c| c["ok"]!=true).count();
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            let drafts=state.ws.lock().unwrap().unsaved_ids_in(None);
                            eprintln!("[audit24] failures={}, drafts={drafts:?}",ctx.failures24);
                            assert_eq!(ctx.failures24,0,"Check [ui24], [save24], [disk24] and [risk24]");
                            assert_eq!(drafts,ctx.audit21_ids[6..8]);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            let dir = ctx.temp_root.join("audit26");
                            fs::create_dir(&dir).expect("Audit26 directory");
                            ctx.audit21_cases = ["A","B","C","D","E","F"].into_iter().enumerate().map(|(i, name)| {
                                let frame = |id, text| make_v24_frame(id, [0,0], &text_utf8(text));
                                let mut frames = vec![frame("TIT2", name), frame("TALB", "Album"),
                                    frame("TPOS", if i == 1 { "2" } else { "1" }), frame("TPE1", "Alpha")];
                                if i == 4 {
                                    frames.push(frame("TPE1", "Beta"));
                                }
                                StructureCase::write(dir.join(format!("{name}-Form.mp3")), [make_v24_tag(&frames), sample_mp3_audio()].concat())
                            }).collect();
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit26Load);
                        }
                    }
                    Phase::Audit26Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == ctx.audit21_cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).expect("Audit26 fixture was imported").id).collect();
                            eval(include_str!("support/audit26.js").into());
                            eval(format!("window.captureForm26 = {}", form_shots.is_some()));
                            eval(format!("void audit26({:?})", ctx.audit21_ids));
                            ctx.enter(Phase::Audit26);
                        }
                    }
                    Phase::Audit26 => {
                        if let Some(report) = ctx.take_report("audit26") {
                            assert_eq!(report["checks"], 5);
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            let ws = state.ws.lock().unwrap();
                            for (index, draft) in [(0,"Only A"),(2,"New"),(3,"New")] {
                                let id = ctx.audit21_ids[index];
                                assert_eq!(ws.entry(id).expect("Audit26 fixture").edits.album, FieldEdit::Set(draft.into()));
                            }
                            assert_eq!(ws.unsaved_ids_in(None), [ctx.audit21_ids[0], ctx.audit21_ids[2], ctx.audit21_ids[3]]);
                            let e_artist_frames = read_raw_v24_frames(&ctx.audit21_cases[4].path).into_iter()
                                .filter(|(id,_,_)| id == "TPE1").count();
                            assert_eq!(e_artist_frames,2);
                            eprintln!("[audit26] 5 checks passed; all six physical copies retained bytes, inode and mtime");
                            drop(ws);
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            let dir = ctx.temp_root.join("audit27");
                            fs::create_dir(&dir).expect("Audit27 directory");
                            ctx.audit21_cases = ["A", "B", "C", "D"].into_iter().enumerate().map(|(i, name)| {
                                let mut frames = vec![
                                    make_v24_frame("TIT2", [0, 0], &text_utf8(name)),
                                    make_v24_frame("TALB", [0, 0], &text_utf8("Album")),
                                    make_v24_frame("TPOS", [0, 0], &text_utf8("1/3")),
                                ];
                                if i >= 2 {
                                    let key = if i == 2 { "TPE1" } else { "TCOM" };
                                    frames.push(make_v24_frame(key, [0, 0], &text_utf8("  Café  \0\0Old")));
                                }
                                StructureCase::write(dir.join(format!("{name}-Audit27.mp3")), [make_v24_tag(&frames), sample_mp3_audio()].concat())
                            }).collect();
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit27Load);
                        }
                    }
                    Phase::Audit27Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == ctx.audit21_cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).expect("Audit27 fixture was imported").id).collect();
                            eval(include_str!("support/audit27.js").into());
                            eval(format!("window.captureForm26 = {}", reset_shots.is_some()));
                            eval(format!("void audit27({:?})", ctx.audit21_ids));
                            ctx.enter(Phase::Audit27);
                        }
                    }
                    Phase::Audit27 => {
                        if let Some(report) = ctx.take_report("audit27") {
                            assert_eq!(report["checks"], 3);
                            for case in &ctx.audit21_cases[..2] { case.assert_intact(); }
                            for (case, key) in ctx.audit21_cases[2..].iter().zip(["TPE1", "TCOM"]) {
                                verify_audit06_frame(&case.path, key, [0, 0], &text_utf8("  Café  "));
                            }
                            assert!(state.ws.lock().unwrap().unsaved_ids_in(None).is_empty());
                            eprintln!("[audit27] 3 checks passed; 2 copies unchanged, 2 list edits saved and reread");
                            state.ws.lock().unwrap().remove_entries(&ctx.audit21_ids);
                            let dir = ctx.temp_root.join("audit28");
                            fs::create_dir(&dir).unwrap();
                            ctx.audit21_cases = (0..3).map(|index| {
                                let frames: Vec<_> = audit28_frames(index, &ctx.audit14, false).into_iter()
                                    .map(|(key, flags, payload)| make_v24_frame(&key, flags, &payload))
                                    .collect();
                                let bytes = [make_v24_tag(&frames), sample_mp3_audio()].concat();
                                StructureCase::write(dir.join(format!("Audit28-{index}.mp3")), bytes)
                            }).collect();
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position: None });
                            ctx.enter(Phase::Audit28Load);
                        }
                    }
                    Phase::Audit28Load => {
                        let ws = state.ws.lock().unwrap();
                        if ws.entries.len() == ctx.audit21_cases.len() && ws.entries.iter().all(|e| e.snapshot.is_some()) {
                            ctx.audit21_ids = ctx.audit21_cases.iter().map(|case| ws.entries.iter()
                                .find(|e| e.path == case.path).expect("Audit28 fixture was imported").id).collect();
                            eval(include_str!("support/audit28.js").into());
                            eval(format!("void audit28({:?})", ctx.audit21_ids));
                            ctx.enter(Phase::Audit28);
                        }
                    }
                    Phase::Audit28 => {
                        if let Some(report) = ctx.take_report("audit28") {
                            assert_eq!(report["saved"], 3);
                            let ws = state.ws.lock().unwrap();
                            assert!(ws.unsaved_ids_in(None).is_empty());
                            for (index, case) in ctx.audit21_cases.iter().enumerate() {
                                let mut expected = audit28_frames(index, &ctx.audit14, true);
                                let mut actual = read_raw_v24_frames(&case.path);
                                expected.sort();
                                actual.sort();
                                assert_eq!(actual, expected, "{}", case.path.display());
                                assert!(fs::read(&case.path).unwrap().ends_with(&sample_mp3_audio()));
                                let entry = ws.entry(ctx.audit21_ids[index]).unwrap();
                                assert!(matches!(entry.last_op, LastOperation::Saved));
                            }
                            drop(ws);
                            eprintln!("[audit28] saved and reread all three copies; year reduced, front covers removed, all other frames and audio preserved");
                            let _ = fs::remove_dir_all(&ctx.temp_root);
                            ctx.enter(Phase::Done);
                            eprintln!("[e2e] AUTONOMOUS REAL WKWEBVIEW RUN PASSED");
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                    Phase::Audit21Drafts => {
                        if ctx.take_report("drafts21").is_some() {
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None).len(),2);
                            audit21::replace(&mut ctx.audit21_cases);
                            eval("void saveGroup17()".into());
                            ctx.enter(Phase::Audit21External);
                        }
                    }
                    Phase::Audit21External => {
                        if ctx.step_flag {
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            eval(format!("void edit21({:?})", ctx.audit21_ids));
                            ctx.enter(Phase::Audit21Edits);
                        }
                    }
                    Phase::Audit21Edits => {
                        if ctx.take_report("firstPlan21").is_some() {
                            for case in &ctx.audit21_cases { case.assert_intact(); }
                            eval("h21.save()".into());
                            ctx.enter(Phase::Audit21FirstSave);
                        }
                    }
                    Phase::Audit21FirstSave => {
                        if ctx.step_flag {
                            audit21::verify(&ctx.audit21_cases, 2);
                            assert_eq!(state.ws.lock().unwrap().unsaved_ids_in(None).len(), 2);
                            eval(format!("void resolve21({:?})", ctx.audit21_ids));
                            ctx.enter(Phase::Audit21Resolved);
                        }
                    }
                    Phase::Audit21Resolved => {
                        if ctx.step_flag {
                            audit21::verify(&ctx.audit21_cases, 3);
                            let mut ws = state.ws.lock().unwrap();
                            assert_eq!(ws.entries.len(), 12, "save before removal must finish the requested action");
                            assert!(ws.unsaved_ids_in(None).is_empty());
                            ws.remove_entries(&ctx.audit21_ids);
                            drop(ws);
                            let paths = ctx.audit21_cases.iter().map(|case| case.path.clone()).collect();
                            let _ = proxy.send_event(UserEvent::NativeDrop { paths, position:None });
                            ctx.enter(Phase::Audit21Reopen);
                        }
                    }
                    Phase::Done => {
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            _ => {}
        }
    });
}
