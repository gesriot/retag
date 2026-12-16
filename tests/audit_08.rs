//! Независимый аудит 08. Исходники полностью синтетические.
mod common;
use common::*;
use retag::{
    model::{FieldEdit, ReadinessKind},
    tags::{apev2::build_apev2_tag, lyrics3::build_lyrics3v2},
    workspace::Workspace,
};
use std::{fs, os::unix::fs::MetadataExt};

fn frame(id: &str, value: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(value))
}
fn tag(frames: &[Vec<u8>], footer: bool) -> Vec<u8> {
    make_v24_tag(frames, false, false, footer, 0)
}
fn has(b: &[u8], part: &[u8]) -> bool {
    b.windows(part.len()).any(|p| p == part)
}
fn song(tail: Vec<u8>) -> Vec<u8> {
    [sample_mp3_audio(), tail].concat()
}
fn empty_v1() -> Vec<u8> {
    make_id3v1(b"", b"", b"", b"", b"", None, 255, 0)
}
fn stamp(p: &std::path::Path) -> (u64, i64, i64) {
    let m = fs::metadata(p).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}
fn check_residue(start: usize, content: &[u8], track: bool, edit: bool) {
    let mut v1 = empty_v1();
    v1[start..start + content.len()].copy_from_slice(content);
    if track {
        v1[126] = 7;
    }
    let orig = song(v1);
    let dir = TempTestDir::new("v1-residue");
    let (p, mut w, id) = write_and_add_one(&dir, "suffix.mp3", &orig);
    let before = stamp(&p);
    if edit {
        w.edit_single_field(id, |e| e.album = FieldEdit::Set("New album".into()));
    }
    let e = w.entry(id).unwrap();
    let state = e.readiness();
    let empty = e.scanned.as_ref().unwrap().has_only_reliably_empty_blocks();
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let raw = fs::read(&p).unwrap();
    assert!(
        !empty
            && matches!(
                state,
                ReadinessKind::NeedsDecision | ReadinessKind::Unsupported
            )
            && rep.saved.is_empty()
            && raw == orig
            && stamp(&p) == before,
        "offset={start} state={state:?} empty={empty} saved={} bytes={}->{} clear={:?} audio={} unparsed={}",
        rep.saved.len(),
        orig.len(),
        raw.len(),
        plan.full_clear_ids,
        raw.ends_with(&sample_mp3_audio()),
        has(&raw, content)
    );
}
#[test]
fn title_after_leading_nul() {
    check_residue(3, b"\0Hidden title", false, false);
}
#[test]
fn artist_internal_nul() {
    check_residue(33, b"Alice\0Bob", false, false);
}
#[test]
fn album_after_repeated_nul() {
    check_residue(63, b"\0\0Another", false, false);
}
#[test]
fn year_internal_nul() {
    check_residue(93, b"\0XYZ", false, false);
}
#[test]
fn comment_v10_internal_nul() {
    check_residue(97, b"one\0two", false, false);
}
#[test]
fn comment_v11_before_track() {
    check_residue(97, b"A\0B", true, false);
}
#[test]
fn damaged_title_and_manual_album() {
    check_residue(3, b"Text\0More", false, true);
}
#[test]
fn cp1251_after_nul() {
    check_residue(3, b"\0\xd2\xe5\xf1\xf2", false, false);
}

#[test]
fn valid_mixed_end_padding() {
    let dir = TempTestDir::new("good-padding");
    let mut v1 = make_id3v1(b"A  B", b"", b"", b"2024", b"Thanks", Some(8), 255, 0);
    v1[7..12].copy_from_slice(b" \0  \0");
    v1[103..108].copy_from_slice(b"\0  \0 ");
    let (p, mut w, id) = write_and_add_one(&dir, "valid.mp3", &song(v1));
    save_and_verify_ok(&mut w, id);
    let saved = fs::read(&p).unwrap();
    assert!(
        has(&saved, &frame("TIT2", "A  B"))
            && has(&saved, &frame("TRCK", "8"))
            && has(&saved, b"Thanks")
            && saved.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn legitimate_empty_cases() {
    for g in [0, 255] {
        let dir = TempTestDir::new("clean-v1");
        let mut v1 = empty_v1();
        v1[127] = g;
        let (p, mut w, id) = write_and_add_one(&dir, "clean.mp3", &song(v1));
        let plan = w.build_save_plan(&[id], &Default::default());
        assert!(plan.full_clear_ids.is_empty());
        assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
        assert_eq!(fs::read(p).unwrap(), sample_mp3_audio());
    }
}
fn title() -> String {
    let s = format!(
        "TAG{:<30}{:<30}{:<30}2024 - Finale in C major.",
        " First movement in the garden ", "The chamber orchestra", "Live at the hall"
    );
    assert_eq!(s.len(), 118);
    s
}
fn check_tail(tail: Vec<u8>, kind: &str, edit: bool) {
    let orig = song(tail);
    let start = orig.len() - 128;
    assert_eq!(&orig[start..start + 3], b"TAG");
    let dir = TempTestDir::new("v1-overlap");
    let (p, mut w, id) = write_and_add_one(&dir, "overlap.mp3", &orig);
    let before = stamp(&p);
    if edit {
        w.edit_single_field(id, |e| e.album = FieldEdit::Set("Draft".into()));
    }
    let e = w.entry(id).unwrap();
    let scan = e.scanned.as_ref().unwrap();
    let ambiguous = !scan.ambiguous_boundaries.is_empty();
    let actual = (
        scan.id3v1.is_some(),
        scan.id3v2_blocks.len(),
        scan.apev2_blocks.len(),
        scan.lyrics3_blocks.len(),
        scan.preserved_len,
    );
    let state = e.readiness();
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let raw = fs::read(&p).unwrap();
    let untouched = orig == raw && stamp(&p) == before && rep.saved.is_empty();
    if ambiguous {
        assert!(untouched && state == ReadinessKind::Unsupported);
        return;
    }
    let len = sample_mp3_audio().len() as u64;
    let expected = match kind {
        "id3" => (false, 1, 0, 0, len),
        "ape" => (false, 0, 1, 0, len),
        "lyrics" => (false, 0, 0, 1, len),
        _ => unreachable!(),
    };
    assert_eq!(
        actual,
        expected,
        "kind={kind} edit={edit} state={state:?} saved={} size={}->{} kept_title={} untouched={untouched} layout=(v1,v2,ape,lyrics,preserved)",
        rep.saved.len(),
        orig.len(),
        raw.len(),
        has(&raw, title().as_bytes())
    );
    if kind == "id3" {
        assert_eq!(rep.saved.len(), 1);
        assert!(has(&raw, &frame("TIT2", &title())) && raw.ends_with(&sample_mp3_audio()));
        if edit {
            assert!(has(&raw, &frame("TALB", "Draft")));
        }
    } else {
        assert!(untouched && state == ReadinessKind::NeedsDecision);
    }
}
#[test]
fn trailing_v24_title_with_tag_inside() {
    check_tail(tag(&[frame("TIT2", &title())], true), "id3", false);
}
#[test]
fn trailing_v24_title_and_album_edit() {
    check_tail(tag(&[frame("TIT2", &title())], true), "id3", true);
}
#[test]
fn trailing_ape_binary_with_tag_inside() {
    let mut value = vec![0; 96];
    value[..3].copy_from_slice(b"TAG");
    check_tail(
        build_apev2_tag(&[("Artwork", &value, true)], false),
        "ape",
        false,
    );
}
#[test]
fn trailing_ape_pair_with_tag_inside() {
    let mut value = vec![0; 96];
    value[..3].copy_from_slice(b"TAG");
    check_tail(
        build_apev2_tag(&[("Artwork", &value, true)], true),
        "ape",
        true,
    );
}
#[test]
fn trailing_lyrics_with_tag_inside() {
    let body = [b"LYR00113".as_slice(), &title().as_bytes()[..113]].concat();
    check_tail(build_lyrics3v2(&body), "lyrics", false);
}
#[test]
fn true_v1_after_footer_control() {
    let dir = TempTestDir::new("real-pair");
    let original = song(
        [
            tag(&[frame("TIT2", "Title from footer")], true),
            make_id3v1(b"", b"Singer", b"", b"", b"", None, 255, 0),
        ]
        .concat(),
    );
    let (p, mut w, id) = write_and_add_one(&dir, "pair.mp3", &original);
    save_and_verify_ok(&mut w, id);
    let raw = fs::read(p).unwrap();
    assert!(
        has(&raw, &frame("TIT2", "Title from footer"))
            && has(&raw, &frame("TPE1", "Singer"))
            && raw.ends_with(&sample_mp3_audio())
    );
}
fn issue(w: &Workspace, id: u64) -> String {
    let e = w.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::NeedsDecision);
    let xs: Vec<_> = e
        .analysis
        .as_ref()
        .unwrap()
        .extras
        .iter()
        .filter(|x| x.requires_explicit_exclusion && !x.explicitly_excluded)
        .collect();
    assert_eq!(xs.len(), 1);
    xs[0].id.clone()
}
fn swapped_tail(block: fn(&[u8]) -> Vec<u8>) {
    let dir = TempTestDir::new("changed-tail");
    let original = song(block(b"Old data"));
    let (p, mut w, id) = write_and_add_one(&dir, "swap.mp3", &original);
    w.edit_single_field(id, |e| e.album = FieldEdit::Set("Keep".into()));
    let first = issue(&w, id);
    w.set_extra_included(id, &first, false);
    let old = w.build_save_plan(&[id], &Default::default());
    assert_eq!(old.ready_to_write_ids, [id]);
    let fresh = song(block(b"New data"));
    fs::write(&p, &fresh).unwrap();
    let before = stamp(&p);
    w.reload_reapply_edits(id).unwrap();
    let second = issue(&w, id);
    w.set_extra_included(id, &first, false);
    assert!(w.execute_save_plan(&old, None).saved.is_empty());
    assert_eq!(issue(&w, id), second);
    assert_ne!(first, second);
    assert_eq!(fs::read(&p).unwrap(), fresh);
    assert_eq!(stamp(&p), before);
    w.set_extra_included(id, &second, false);
    save_and_verify_ok(&mut w, id);
    let saved = fs::read(&p).unwrap();
    assert!(has(&saved, &frame("TALB", "Keep")) && saved.ends_with(&sample_mp3_audio()));
}
#[test]
fn stale_ape_action_and_plan_control() {
    swapped_tail(|v| build_apev2_tag(&[("Memo", v, false)], true));
}
#[test]
fn stale_lyrics_action_and_plan_control() {
    swapped_tail(|v| build_lyrics3v2(&[b"LYR00008".as_slice(), v].concat()));
}

#[test]
fn same_title_shifted_one_byte_control() {
    let dir = TempTestDir::new("adjacent");
    let s = title() + "!";
    let raw = song(tag(&[frame("TIT2", &s)], true));
    let (p, mut w, id) = write_and_add_one(&dir, "plain.mp3", &raw);
    save_and_verify_ok(&mut w, id);
    let result = fs::read(p).unwrap();
    assert!(has(&result, &frame("TIT2", &s)) && result.ends_with(&sample_mp3_audio()));
}

#[test]
fn real_v1_contains_footer_like_text_control() {
    let dir = TempTestDir::new("plain-comment");
    let comment = b"Ordinary comment here3DIabcdef";
    assert_eq!(comment.len(), 30);
    let v1 = make_id3v1(b"My title", b"", b"", b"", comment, None, 255, 0);
    assert_eq!(&v1[118..121], b"3DI");
    let (p, mut w, id) = write_and_add_one(&dir, "plain.mp3", &song(v1));
    save_and_verify_ok(&mut w, id);
    let raw = fs::read(p).unwrap();
    assert!(
        has(&raw, &frame("TIT2", "My title"))
            && has(&raw, comment)
            && raw.ends_with(&sample_mp3_audio())
    );
}

#[test]
fn genuine_v1_follows_ape_and_lyrics_control() {
    let dir = TempTestDir::new("stacked");
    let tail = [
        build_apev2_tag(&[("REPLAYGAIN_TRACK_GAIN", b"-3.50 dB", false)], true),
        build_lyrics3v2(b"LYR00005Verse"),
        make_id3v1(b"Recorded", b"", b"", b"", b"", None, 255, 0),
    ]
    .concat();
    let (p, mut w, id) = write_and_add_one(&dir, "stacked.mp3", &song(tail));
    let s = w.entry(id).unwrap().scanned.as_ref().unwrap();
    assert!(
        s.id3v1.is_some()
            && s.apev2_blocks.len() == 1
            && s.lyrics3_blocks.len() == 1
            && s.preserved_len == sample_mp3_audio().len() as u64
    );
    let ex = issue(&w, id);
    w.set_extra_included(id, &ex, false);
    save_and_verify_ok(&mut w, id);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &frame("TIT2", "Recorded"))
            && has(&b, b"-3.50 dB")
            && !has(&b, b"LYRICSBEGIN")
            && b.ends_with(&sample_mp3_audio())
    );
}

#[test]
fn choosing_text_encoding_cannot_discard_binary_ape() {
    let mut value = vec![0; 96];
    value[..3].copy_from_slice(b"TAG");
    let original = song(build_apev2_tag(&[("Artwork", &value, true)], false));
    let dir = TempTestDir::new("ape-encoding");
    let (p, mut w, id) = write_and_add_one(&dir, "binary.mp3", &original);
    let before = stamp(&p);
    let decisions = w.confirm_suggested_encodings(&[id]);
    let state = w.entry(id).unwrap().readiness();
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let saved = fs::read(&p).unwrap();
    assert!(
        decisions == 0
            && matches!(
                state,
                ReadinessKind::Unsupported | ReadinessKind::NeedsDecision
            )
            && rep.saved.is_empty()
            && original == saved
            && before == stamp(&p),
        "confirmed={decisions}, state={state:?}, saved={}, size={}->{}, footer_present={}",
        rep.saved.len(),
        original.len(),
        saved.len(),
        has(&saved, b"APETAGEX")
    );
}
