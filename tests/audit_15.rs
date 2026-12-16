#[path = "common/audit15_images.rs"]
mod images;
use images::*;

mod common;
use common::*;
use retag::{
    model::{FieldEdit, ReadinessKind},
    workspace::{BatchEditRequest, BatchFieldAction, Workspace},
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};
fn new(k: &str, v: &str) -> Vec<u8> {
    make_v24_frame(k, [0, 0], &text_payload_utf8(v))
}
fn stamp(p: &Path) -> (u64, i64, i64) {
    let s = fs::metadata(p).unwrap();
    (s.ino(), s.mtime(), s.mtime_nsec())
}
fn has(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|w| w == s)
}
fn ready(w: &Workspace, n: u64) -> ReadinessKind {
    w.entry(n).unwrap().readiness()
}
fn blockers(w: &Workspace, n: u64) -> Vec<String> {
    w.entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .decisions
        .iter()
        .map(|x| x.id.clone())
        .collect()
}
fn single24(f: Vec<Vec<u8>>) -> Vec<u8> {
    [make_v24_tag(&f, false, false, false, 0), sample_mp3_audio()].concat()
}

use retag::workspace::make_new_picture;
fn pic(kind: u8, label: &str, blob: &[u8], flag: u8) -> Vec<u8> {
    make_v24_frame(
        "APIC",
        [flag, 0],
        &apic_payload_utf8("image/png", kind, label, blob),
    )
}
const RED: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 211, 73, 68, 65, 84, 120, 1, 1, 200, 0, 55, 255, 0, 224, 48,
    48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 110,
    153, 80, 1, 32, 94, 165, 78, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const BLUE: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 211, 73, 68, 65, 84, 120, 1, 1, 200, 0, 55, 255, 0, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48,
    112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48,
    112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48,
    112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238,
    0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48,
    112, 238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 177, 130, 99, 129, 207, 51, 116,
    177, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const GREEN: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 211, 73, 68, 65, 84, 120, 1, 1, 200, 0, 55, 255, 0, 36, 167,
    93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 220,
    44, 74, 1, 86, 232, 200, 174, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const INDEXBADONE: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 3, 0,
    0, 0, 243, 209, 78, 185, 0, 0, 0, 6, 80, 76, 84, 69, 200, 80, 190, 255, 160, 35, 47, 154, 42,
    2, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 96, 100, 0, 67, 54, 6, 202, 24, 0, 10, 240, 0,
    81, 147, 123, 89, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const WRONGCOLORS: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 3, 0,
    0, 0, 243, 209, 78, 185, 0, 0, 0, 5, 80, 76, 84, 69, 4, 5, 1, 8, 9, 16, 255, 218, 104, 0, 0, 0,
    14, 73, 68, 65, 84, 120, 156, 99, 96, 132, 2, 6, 202, 24, 0, 9, 72, 0, 65, 85, 20, 150, 249, 0,
    0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const CUT1: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 191, 148, 1, 43, 194,
    46, 58, 104, 37, 0, 70, 239, 105, 124, 160, 250, 70, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];
const BADADLER: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 18, 73, 68, 65, 84, 120, 156, 99, 248, 191, 148, 1, 43, 194,
    46, 58, 104, 37, 0, 70, 239, 105, 4, 74, 172, 111, 203, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
    96, 130,
];
const VALID: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 18, 73, 68, 65, 84, 120, 156, 99, 248, 191, 148, 1, 43, 194,
    46, 58, 104, 37, 0, 70, 239, 105, 1, 58, 198, 155, 68, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];
fn origin(flag: u8) -> Vec<u8> {
    single24(vec![
        new("TALB", "Keep"),
        pic(3, "Old", RED, 0),
        pic(4, "Front cover", BLUE, flag),
    ])
}

fn invalid_one(b: &[u8], file: &str) {
    let d = TempTestDir::new("a15-input");
    let src = origin(0);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let s = stamp(&p);
    let result = make_new_picture(b.to_vec(), Some(file.to_string()));
    let accepted = result.is_ok();
    if let Ok(data) = result {
        w.edit_single_field(n, |e| e.front_cover = FieldEdit::Set(data));
    }
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let t = fs::read(&p).unwrap();
    assert!(
        !accepted && rep.saved.is_empty() && src == t && s == stamp(&p),
        "{file}: accepted={accepted} saved={} original={} old_front={} new_bytes={} back={} audio={}",
        rep.saved.len(),
        src == t,
        has(&t, RED),
        has(&t, b),
        has(&t, BLUE),
        t.ends_with(&sample_mp3_audio())
    );
}

#[test]
fn missing_palette() {
    invalid_one(NOPALETTE, "noPalette.png")
}
#[test]
fn invalid_palette_size() {
    invalid_one(WRONGCOLORS, "wrongColors.png")
}
#[test]
fn invalid_palette_index() {
    invalid_one(INDEXBAD, "indexBad.png")
}
#[test]
fn invalid_palette_index_inside_row() {
    invalid_one(INDEXBADONE, "indexBadOne.png")
}
#[test]
fn missing_one_adler_byte() {
    invalid_one(CUT1, "cut1.png")
}
#[test]
fn missing_complete_adler() {
    invalid_one(CUT4, "cut4.png")
}
#[test]
fn decompressed_extra_scanline() {
    invalid_one(EXTRAROW, "extraRow.png")
}
#[test]
fn damaged_present_adler() {
    invalid_one(BADADLER, "badAdler.png")
}
fn apply_picked(ws: &mut Workspace, ids: &[u64], data: &[u8]) {
    if let Ok(picture) = make_new_picture(data.to_vec(), None) {
        let mut r = BatchEditRequest::default();
        r.front_cover = BatchFieldAction::Replace(picture);
        ws.apply_batch_edit(ids, &r);
    }
}
#[test]
fn both_files_unchanged_after_missing_palette() {
    let src = origin(0);
    let d = TempTestDir::new("a15-batch");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let q = d.write_file("q.mp3", &src);
    let m = w.add_files(&[q.clone()]).added_ids[0];
    w.build_snapshot_for_entry(m, None).unwrap();
    let before = [stamp(&p), stamp(&q)];
    apply_picked(&mut w, &[n, m], NOPALETTE);
    let plan = w.build_save_plan(&[n, m], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    assert!(
        rep.errors.is_empty()
            && rep.saved.is_empty()
            && before == [stamp(&p), stamp(&q)]
            && [p, q].iter().all(|s| fs::read(s).unwrap() == src),
        "saved={}",
        rep.saved.len()
    );
}
#[test]
fn invalid_index_does_not_replace_manual_jpeg() {
    let src = origin(0);
    let d = TempTestDir::new("a15-jpeg");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    apply_picked(&mut w, &[n], GRAY);
    let before = w.entry(n).unwrap().draft_version;
    apply_picked(&mut w, &[n], INDEXBAD);
    let after = w.entry(n).unwrap().draft_version;
    save_and_verify_ok(&mut w, n);
    let b = fs::read(&p).unwrap();
    assert!(
        before == after && has(&b, GRAY) && !has(&b, INDEXBAD) && has(&b, BLUE),
        "draft {before} -> {after}, jpeg={}",
        has(&b, GRAY)
    );
}
#[test]
fn valid_truecolor_and_indexed_preserved_without_transcoding() {
    for blob in [VALID, INDEXOK, GREEN] {
        let d = TempTestDir::new("a15-valid");
        let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &origin(0));
        apply_picked(&mut w, &[n], blob);
        save_and_verify_ok(&mut w, n);
        let b = fs::read(p).unwrap();
        assert!(
            has(&b, &pic(3, "Front cover (2)", blob, 0))
                && has(&b, BLUE)
                && !has(&b, RED)
                && b.ends_with(&sample_mp3_audio())
        );
    }
}
#[test]
fn preexisting_bad_cover_not_discarded_on_album_change() {
    let d = TempTestDir::new("a15-legacy");
    let src = single24(vec![
        new("TALB", "Keep"),
        pic(3, "Old", NOPALETTE, 0),
        pic(4, "Back", BLUE, 0),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(has(&b, &pic(3, "Old", NOPALETTE, 0)) && has(&b, BLUE) && has(&b, b"Changed"));
}
fn syncbody(lang: &[u8], unit: u8, kind: u8) -> Vec<u8> {
    let mut body = [b"\x03".as_slice(), lang, &[unit, kind], b"Track\0"].concat();
    for (word, num) in [("Hello", 1250u32), ("World", 3875u32)] {
        body.extend_from_slice(word.as_bytes());
        body.push(0);
        body.extend_from_slice(&num.to_be_bytes());
    }
    body
}
fn sylt(lang: &[u8], unit: u8, kind: u8) -> Vec<u8> {
    make_v24_frame("SYLT", [0, 0], &syncbody(lang, unit, kind))
}

fn song(v: u8, mut body: Vec<u8>) -> Vec<u8> {
    match v {
        2 => {
            body[0] = 0;
            [
                make_v22_tag(&[make_v22_frame("SLT", &body)], false),
                sample_mp3_audio(),
            ]
            .concat()
        }
        3 => {
            body[0] = 0;
            [
                make_v23_tag(&[make_v23_frame("SYLT", [0, 0], &body)], false, false, 0),
                sample_mp3_audio(),
            ]
            .concat()
        }
        4 => single24(vec![
            new("TALB", "Keep"),
            make_v24_frame("SYLT", [0, 0], &body),
        ]),
        _ => unreachable!(),
    }
}
fn must_hold(src: Vec<u8>, change: bool) {
    let d = TempTestDir::new("a15-guard");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let s = stamp(&p);
    if change {
        w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
    }
    let r = ready(&w, n);
    let decisions = blockers(&w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        r == ReadinessKind::NeedsDecision
            && !decisions.is_empty()
            && rep.saved.is_empty()
            && rep.errors.is_empty()
            && s == stamp(&p)
            && b == src,
        "state={r:?} decisions={decisions:?} saved={} errors={} bytes_equal={} und={} SYLT_count={}",
        rep.saved.len(),
        rep.errors.len(),
        b == src,
        has(&b, b"und"),
        b.windows(4).filter(|q| *q == b"SYLT").count()
    );
    if change {
        assert!(w.entry(n).unwrap().edits.album.is_changed());
    }
}
const BADLANG: &[u8] = b"\xff\0a";
#[test]
fn invalid_language_v24() {
    must_hold(song(4, syncbody(BADLANG, 2, 1)), true)
}
#[test]
fn invalid_language_v23_no_manual_change() {
    must_hold(song(3, syncbody(BADLANG, 2, 1)), false)
}
#[test]
fn invalid_language_v22_no_manual_change() {
    must_hold(song(2, syncbody(BADLANG, 2, 1)), false)
}
#[test]
fn unknown_unit() {
    must_hold(song(4, syncbody(b"eng", 255, 1)), true)
}
#[test]
fn unknown_content_type() {
    must_hold(song(4, syncbody(b"eng", 2, 255)), true)
}
#[test]
fn truncated_timestamp_is_blocked() {
    let mut b = syncbody(b"eng", 2, 1);
    b.pop();
    must_hold(song(4, b), true)
}
fn collision(rev: bool) -> Vec<u8> {
    let mut f = vec![sylt(b"und", 2, 1), sylt(BADLANG, 2, 1)];
    if rev {
        f.reverse()
    }
    single24([vec![new("TALB", "Keep")], f].concat())
}
#[test]
fn collision_good_first() {
    must_hold(collision(false), true)
}
#[test]
fn collision_bad_first() {
    must_hold(collision(true), true)
}
#[test]
fn only_explicitly_excluded_record_is_lost() {
    let d = TempTestDir::new("a15-exclude");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &collision(false));
    w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
    let questions = blockers(&w, n);
    assert_eq!(
        questions.len(),
        1,
        "one separate decision for the malformed source"
    );
    w.set_extra_included(n, &questions[0], false);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &sylt(b"und", 2, 1))
            && !has(&b, BADLANG)
            && has(&b, b"Changed")
            && b.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn valid_languages_units_and_kinds() {
    for (lang, unit, kind) in [(b"eng", 1, 0), (b"rus", 2, 1), (b"und", 2, 8)] {
        let d = TempTestDir::new("a15-ok");
        let src = song(4, syncbody(lang, unit, kind));
        let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
        w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
        save_and_verify_ok(&mut w, n);
        let b = fs::read(p).unwrap();
        assert!(
            has(&b, &sylt(lang, unit, kind))
                && has(&b, b"Changed")
                && b.ends_with(&sample_mp3_audio())
        );
    }
}
#[test]
fn inspect_bad_language_not_presented_as_und() {
    let d = TempTestDir::new("a15-show");
    let (_, w, n) = write_and_add_one(&d, "p.mp3", &collision(false));
    let disk = w.inspect_file_from_disk(n).unwrap();
    let f = &disk.blocks[0].frames[2];
    assert!(
        f.is_unsupported
            && !f.value.starts_with("(und)")
            && f.raw_offset.is_some()
            && f.raw_len.is_some(),
        "{f:?}"
    );
}
#[test]
fn inspect_short_text_shows_fragments_and_timestamps() {
    let d = TempTestDir::new("a15-show");
    let (_, w, n) = write_and_add_one(&d, "p.mp3", &song(4, syncbody(b"eng", 2, 1)));
    let disk = w.inspect_file_from_disk(n).unwrap();
    let f = &disk.blocks[0].frames[1];
    assert!(
        ["Hello", "World", "1250", "3875"]
            .iter()
            .all(|s| f.value.contains(s)),
        "inspector only returned {:?}",
        f.value
    );
}

#[test]
fn sylt_output_mutations_cannot_replace_the_original() {
    use retag::{fs_macos::ReplaceError, tags::writer::OutputFrame};
    let dir = TempTestDir::new("a15-plan");
    let original = song(4, syncbody(b"XXX", 2, 1));
    let (path, mut workspace, id) = write_and_add_one(&dir, "forged.mp3", &original);
    workspace.edit_single_field(id, |edit| edit.album = FieldEdit::Set("Changed".into()));
    let before = stamp(&path);
    for mutation in 0..3 {
        let mut job = workspace.prepare_save_job(id, None).unwrap();
        let (language, fragments) = job.out_frames.iter_mut().find_map(|frame| match frame {
            OutputFrame::SyncLyrics { language, fragments, .. } => Some((language, fragments)),
            _ => None,
        }).unwrap();
        match mutation {
            0 => *language = "eng".into(),
            1 => { fragments.pop().unwrap(); }
            2 => fragments[1].1 += 1,
            _ => unreachable!(),
        }
        let execution = Workspace::execute_prepared_save_job(job);
        assert!(matches!(execution.result, Err(ReplaceError::VerificationFailed(_))));
        workspace.commit_save_result(execution);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(stamp(&path), before);
        assert!(workspace.entry(id).unwrap().edits.album.is_changed());
    }
    save_and_verify_ok(&mut workspace, id);
    assert!(has(&fs::read(&path).unwrap(), &syncbody(b"XXX", 2, 1)));
}

#[test]
fn long_disk_sylt_pages_preserve_text_and_follow_disk_identity() {
    use retag::workspace::SyltPageCursor;
    let dir = TempTestDir::new("a15-pages");
    let long = "  строка\n\t".repeat(1500);
    let mut body = b"\x03XXX\x01\x01Track\0".to_vec();
    let mut expected = "Описание – Track\n".to_owned();
    for (text, timestamp) in [(long.as_str(), 5u32), ("\n  last  ", 5), ("\tend  ", 9)] {
        body.extend_from_slice(text.as_bytes());
        body.push(0);
        body.extend_from_slice(&timestamp.to_be_bytes());
        expected.push_str(&format!("[MPEG-кадр {timestamp}] {text}\n"));
    }
    let (path, mut workspace, id) = write_and_add_one(&dir, "long.mp3", &song(4, body));
    workspace.edit_single_field(id, |edit| edit.album = FieldEdit::Set("Changed".into()));
    let disk = workspace.inspect_file_from_disk(id).unwrap();
    let frame = &disk.blocks[0].frames[1];
    assert!(frame.sylt_paginated && frame.value.contains("Фрагменты – 3"));
    assert_eq!(disk.blocks[0].frames[0].value, "Keep");
    let offset = frame.raw_offset.unwrap();
    let first = SyltPageCursor { row: 0, offset: 0 };
    let mut cursor = Some(first);
    let mut assembled = String::new();
    let mut pages = 0;
    while let Some(position) = cursor {
        let page = disk.sylt_page(offset, position).unwrap();
        assert!(!page.text.is_empty() && page.text.len() <= 8192);
        assembled.push_str(&page.text);
        cursor = page.next;
        pages += 1;
    }
    assert!(pages > 2);
    assert_eq!(assembled, expected);
    save_and_verify_ok(&mut workspace, id);
    assert!(disk.sylt_page(offset, first).unwrap_err().contains("Файл изменился"));
    assert!(fs::read(path).unwrap().ends_with(&sample_mp3_audio()));
}

#[test]
fn sylt_counts_are_neutral_in_summary_and_inspector() {
    for count in [1, 2, 5, 11, 21, 22] {
        let dir = TempTestDir::new("a15-count");
        let mut body = b"\x03eng\x02\x01Track\0".to_vec();
        for n in 0..count {
            body.extend_from_slice(b"Text\0");
            body.extend_from_slice(&(n as u32).to_be_bytes());
        }
        let (_, ws, id) = write_and_add_one(&dir, "count.mp3", &song(4, body));
        let disk = ws.inspect_file_from_disk(id).unwrap();
        assert!(disk.blocks[0].frames[1].value.contains(&format!("Фрагменты – {count}")));
        let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
        let item = analysis.extras.iter().find(|row| row.technical_id.starts_with("SYLT")).unwrap();
        assert_eq!(item.result_value, format!("Фрагменты с временными метками – {count}"));
    }
}

fn png_chunk(target: &mut Vec<u8>, kind: &[u8; 4], bytes: &[u8]) {
    target.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    target.extend_from_slice(kind);
    target.extend_from_slice(bytes);
    let mut crc = !0u32;
    for byte in kind.iter().chain(bytes) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    target.extend_from_slice(&(!crc).to_be_bytes());
}

fn zlib(raw: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(raw).unwrap();
    encoder.finish().unwrap()
}

fn indexed_header(width: u32, height: u32, depth: u8, interlace: u8) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let header = [width.to_be_bytes().as_slice(), &height.to_be_bytes(), &[depth, 3, 0, 0, interlace]].concat();
    png_chunk(&mut bytes, b"IHDR", &header);
    png_chunk(&mut bytes, b"PLTE", &[13, 34, 55]);
    png_chunk(&mut bytes, b"tRNS", &[128]);
    bytes
}

#[test]
fn indexed_adam7_and_split_idat_check_pixels_and_ignore_padding() {
    for depth in [1u8, 2, 4, 8] {
        // 3×3 Adam7: one pixel in passes 1, 4 and 6, two each in pass 5 and 7.
        let row = |pixels: u8| {
            let data = usize::from(pixels * depth);
            let tail = (1u16 << ((8 - data % 8) % 8)) as u8 - 1;
            let mut row = vec![0; 1 + data.div_ceil(8)];
            *row.last_mut().unwrap() = tail;
            row
        };
        let raw = [row(1), row(1), row(2), row(1), row(1), row(3)].concat();
        for invalid in [false, true] {
            let mut bytes = indexed_header(3, 3, depth, 1);
            let mut scanlines = raw.clone();
            if invalid {
                scanlines[1] |= 1 << (8 - depth);
            }
            let compressed = zlib(&scanlines);
            let cut = compressed.len() - 2;
            png_chunk(&mut bytes, b"IDAT", &compressed[..cut]);
            png_chunk(&mut bytes, b"IDAT", &[&compressed[cut..], &[0, 0]].concat());
            png_chunk(&mut bytes, b"IEND", &[]);
            assert_eq!(make_new_picture(bytes, None).is_err(), invalid, "depth {depth}");
        }
    }
}

#[test]
fn indexed_apng_checks_the_other_frames() {
    for invalid_frame in [None, Some("index"), Some("checksum"), Some("rows")] {
        let mut bytes = indexed_header(2, 2, 2, 0);
        png_chunk(&mut bytes, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
        png_chunk(&mut bytes, b"IDAT", &zlib(&[0, 0x0f, 0, 0x0f]));
        let mut control = vec![0; 26];
        for offset in [7, 11, 15, 19] {
            control[offset] = 1;
        }
        png_chunk(&mut bytes, b"fcTL", &control);
        let raw: &[u8] = match invalid_frame {
            Some("index") => &[0, 0x40],
            Some("rows") => &[0, 0x3f, 0, 0x3f],
            _ => &[0, 0x3f],
        };
        let mut compressed = zlib(raw);
        if invalid_frame == Some("checksum") {
            compressed.pop();
        }
        png_chunk(&mut bytes, b"fdAT", &[b"\0\0\0\x01", compressed.as_slice()].concat());
        png_chunk(&mut bytes, b"IEND", &[]);
        assert_eq!(make_new_picture(bytes, None).is_err(), invalid_frame.is_some(), "{invalid_frame:?}");
    }
}

#[test]
fn legacy_sylt_rechecks_a_provisional_copy_across_id3_blocks() {
    use retag::encoding::LegacyEncoding;
    let dir = TempTestDir::new("a15-legacy-encoding");
    let mut legacy = b"\0rus\x02\x01Words\0\xd2\xe5\xf1\xf2  \0".to_vec();
    legacy.extend_from_slice(&21u32.to_be_bytes());
    let mut modern = "\x03rus\x02\x01Words\0Òåñò  \0".as_bytes().to_vec();
    modern.extend_from_slice(&21u32.to_be_bytes());
    let src = [
        make_v24_tag(&[new("TALB", "Keep"), make_v24_frame("SYLT", [0, 0], &modern)], false, false, false, 0),
        make_v23_tag(&[make_v23_frame("SYLT", [0, 0], &legacy)], false, false, 0),
        sample_mp3_audio(),
    ].concat();
    let (path, mut workspace, id) = write_and_add_one(&dir, "legacy.mp3", &src);
    workspace.edit_single_field(id, |edit| edit.album = FieldEdit::Set("Changed".into()));
    assert_eq!(ready(&workspace, id), ReadinessKind::NeedsDecision);
    workspace.set_encoding_for_file(id, None, LegacyEncoding::Windows1251);
    let key = "conflict:SYLT:rus:Words";
    let analysis = workspace.entry(id).unwrap().analysis.as_ref().unwrap();
    let conflict = analysis.conflicts.iter().find(|conflict| conflict.id == key).unwrap();
    let candidate = conflict.candidates.iter().find(|candidate| candidate.value_preview.contains("Тест  ")).unwrap();
    let candidate_index = candidate.index;
    workspace.resolve_conflict(id, key, candidate_index);
    save_and_verify_ok(&mut workspace, id);
    assert!(has(&fs::read(path).unwrap(), "Тест  \0".as_bytes()));
}

#[test]
fn damaged_only_slt_requires_full_clear_after_exact_exclusion() {
    use std::sync::atomic::AtomicBool;
    let dir = TempTestDir::new("a15-last");
    let source = song(2, syncbody(BADLANG, 2, 1));
    let (path, mut workspace, id) = write_and_add_one(&dir, "last.mp3", &source);
    let issue = |w: &Workspace| {
        let entry = w.entry(id).unwrap();
        let item = entry.analysis.as_ref().unwrap().extras.iter().find(|item| item.requires_explicit_exclusion).unwrap();
        (item.id.clone(), entry.extra_review_token(item))
    };
    let (key, token) = issue(&workspace);
    assert!(workspace.set_reviewed_extra_included(id, &key, &token, false));
    let first = workspace.build_save_plan(&[id], &Default::default());
    assert_eq!(first.full_clear_ids, [id]);
    let initial_stamp = stamp(&path);
    assert!(workspace.execute_save_plan(&first, Some(&AtomicBool::new(true))).saved.is_empty());
    assert_eq!(stamp(&path), initial_stamp);
    let replacement = song(2, syncbody(b"\xff\0b", 2, 1));
    fs::write(&path, &replacement).unwrap();
    workspace.reload_reapply_edits(id).unwrap();
    assert!(!workspace.set_reviewed_extra_included(id, &key, &token, false));
    assert_eq!(ready(&workspace, id), ReadinessKind::NeedsDecision);
    let (key, token) = issue(&workspace);
    assert!(workspace.set_reviewed_extra_included(id, &key, &token, false));
    assert_eq!(workspace.build_save_plan(&[id], &Default::default()).full_clear_ids, [id]);
    save_and_verify_ok(&mut workspace, id);
    assert_eq!(fs::read(path).unwrap(), sample_mp3_audio());
}

#[test]
fn invalid_picture_preserves_a_pending_front_cover_removal() {
    let dir = TempTestDir::new("a15-remove");
    let (path, mut workspace, id) = write_and_add_one(&dir, "cover.mp3", &origin(0));
    workspace.edit_single_field(id, |edit| edit.front_cover = FieldEdit::Clear);
    let version = workspace.entry(id).unwrap().draft_version;
    apply_picked(&mut workspace, &[id], INDEXBAD);
    assert_eq!(workspace.entry(id).unwrap().draft_version, version);
    assert_eq!(workspace.entry(id).unwrap().edits.front_cover, FieldEdit::Clear);
    save_and_verify_ok(&mut workspace, id);
    let bytes = fs::read(path).unwrap();
    assert!(!has(&bytes, RED) && has(&bytes, BLUE));
}

#[test]
fn version_specific_sylt_header_utf8_and_readonly_flags() {
    for (v,kind) in [(2, 6), (3, 7), (4, 9)] {
        must_hold(song(v, syncbody(b"eng", 2, kind)), true);
    }
    let mut invalid = syncbody(b"eng", 2, 1);
    invalid[12] = 0xff;
    must_hold(song(4, invalid), true);
    for (v,kind) in [(2, 5), (3, 6), (4, 8)] {
        let dir = TempTestDir::new("a15-version");
        let (path, mut workspace, id) = write_and_add_one(&dir, "version.mp3", &song(v, syncbody(b"eng", 2, kind)));
        workspace.edit_single_field(id, |edit| edit.album = FieldEdit::Set("Changed".into()));
        save_and_verify_ok(&mut workspace, id);
        assert!(has(&fs::read(path).unwrap(), &sylt(b"eng", 2, kind)));
    }
    let dir = TempTestDir::new("a15-flags");
    let ro = make_v24_frame("SYLT", [0x10, 0], &syncbody(b"XXX", 1, 3));
    let src = single24(vec![new("TALB", "Keep"), sylt(b"xxx", 1, 3), ro.clone()]);
    let (path, mut workspace, id) = write_and_add_one(&dir, "flags.mp3", &src);
    workspace.edit_single_field(id, |edit| edit.album = FieldEdit::Set("Changed".into()));
    save_and_verify_ok(&mut workspace, id);
    assert!(has(&fs::read(path).unwrap(), &ro));
}
