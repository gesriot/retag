//! Проверки третьего аудита Retag, только синтетические MP3 во временных каталогах.
//! Скопировать в tests/audit_03.rs. Команда: cargo test --locked --test audit_03
mod common;
use common::form::{FormField, FormTestExt};
use common::*;
use retag::model::{ExtraEditValue, FieldEdit, ReadinessKind};
use retag::workspace::Workspace;
use std::fs;

fn tag(frames: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(frames, false, false, false, 0)
}
fn song(frames: &[Vec<u8>]) -> Vec<u8> {
    [tag(frames), sample_mp3_audio()].concat()
}
fn text(id: &str, val: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(val))
}
fn album(ws: &mut Workspace, id: u64) {
    ws.type_field(id, FormField::Album, "Album");
}
fn check_conflict(key: &str, a: Vec<u8>, b: Vec<u8>) {
    let dir = TempTestDir::new("audit03-conflict");
    let original = [tag(&[a.clone()]), tag(&[b.clone()]), sample_mp3_audio()].concat();
    let (path, mut ws, id) = write_and_add_one(&dir, "pair.mp3", &original);
    album(&mut ws, id);
    let e = ws.entry(id).unwrap();
    let conflict = e
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| c.blocking && c.frame_id == key)
        .map(|c| c.id.clone());
    let plan = ws.build_save_plan(&[id], &Default::default());
    let rep = ws.execute_save_plan(&plan, None);
    let after = fs::read(&path).unwrap();
    let contains = |f: &[u8]| after.windows(f.len()).any(|v| v == f);
    assert!(
        after == original && rep.saved.is_empty() && conflict.is_some(),
        "{key}: saved={}, first={}, second={}, conflict={conflict:?}",
        rep.saved.len(),
        contains(&a),
        contains(&b)
    );
    ws.resolve_conflict(id, &conflict.unwrap(), 1);
    save_and_verify_ok(&mut ws, id);
    let saved = fs::read(path).unwrap();
    assert!(
        saved.windows(b.len()).any(|v| v == b),
        "expected second candidate"
    );
    assert!(
        !saved.windows(a.len()).any(|v| v == a),
        "first candidate still present"
    );
}
fn sylt(line: &str, ms: u32) -> Vec<u8> {
    let mut body = b"\x03eng\x02\x01\0".to_vec();
    body.extend_from_slice(line.as_bytes());
    body.push(0);
    body.extend_from_slice(&ms.to_be_bytes());
    make_v24_frame("SYLT", [0, 0], &body)
}
#[test]
fn sylt_different_timestamps_require_a_choice() {
    check_conflict("SYLT", sylt("One", 1000), sylt("One", 2500));
}
#[test]
fn tipl_different_people_require_a_choice() {
    check_conflict(
        "TIPL",
        text("TIPL", "producer\0Alice"),
        text("TIPL", "producer\0Bob"),
    );
}
#[test]
fn tmcl_different_people_require_a_choice() {
    check_conflict(
        "TMCL",
        text("TMCL", "guitar\0Alice"),
        text("TMCL", "guitar\0Bob"),
    );
}
#[test]
fn pcnt_different_counts_require_a_choice() {
    check_conflict(
        "PCNT",
        make_v24_frame("PCNT", [0, 0], &[0, 0, 0, 1]),
        make_v24_frame("PCNT", [0, 0], &[0, 0, 0, 9]),
    );
}
#[test]
fn display_separator_is_not_a_value_boundary() {
    check_conflict("TIT2", text("TIT2", "A / B"), text("TIT2", "A\0B"));
}
fn keep_or_block(f: Vec<u8>) {
    let dir = TempTestDir::new("audit03-preserve");
    let original = song(&[f.clone()]);
    let (path, mut ws, id) = write_and_add_one(&dir, "single.mp3", &original);
    album(&mut ws, id);
    let plan = ws.build_save_plan(&[id], &Default::default());
    let rep = ws.execute_save_plan(&plan, None);
    let on_disk = fs::read(path).unwrap();
    if plan.ready_to_write_ids.is_empty() {
        assert!(rep.saved.is_empty() && on_disk == original);
        assert!(matches!(
            ws.entry(id).unwrap().readiness(),
            ReadinessKind::NeedsDecision | ReadinessKind::Unsupported
        ));
    } else {
        assert_eq!(rep.saved.len(), 1, "{rep:?}");
        assert!(
            on_disk.windows(f.len()).any(|v| v == f),
            "lost or modified untouched frame: {f:?}, result tag: {:?}",
            &on_disk[..on_disk.len() - sample_mp3_audio().len()]
        );
    }
}
#[test]
fn multiple_recording_dates_are_not_silently_truncated() {
    keep_or_block(text("TDRC", "2020\x002021"));
}
#[test]
fn replaygain_must_not_truncate_multiple_values() {
    keep_or_block(make_v24_frame(
        "TXXX",
        [0, 0],
        &txxx_payload_utf8("REPLAYGAIN_TRACK_GAIN", "-6.00 dB\0-8.00 dB"),
    ));
}
#[test]
fn readonly_artist_is_not_changed_by_slash_split() {
    let dir = TempTestDir::new("audit03-ro");
    let old = make_v23_tag(
        &[make_v23_frame(
            "TPE1",
            [0x20, 0],
            &text_payload_latin1(b"One/Two"),
        )],
        false,
        false,
        0,
    );
    let (path, mut ws, id) = write_and_add_one(&dir, "ro.mp3", &[old, sample_mp3_audio()].concat());
    let _ = ws.apply_slash_split(id, "TPE1");
    let plan = ws.build_save_plan(&[id], &Default::default());
    let rep = ws.execute_save_plan(&plan, None);
    let after = fs::read(path).unwrap();
    assert!(
        !after.windows(7).any(|v| v == b"One\0Two"),
        "split modified read-only payload: {rep:?}"
    );
}
#[test]
fn new_comment_in_different_language_survives_unrelated_reload() {
    let dir = TempTestDir::new("audit03-new-lang");
    let eng = make_v24_frame("COMM", [0, 0], &comm_payload_utf8("eng", "", "english"));
    let (p, mut ws, id) = write_and_add_one(&dir, "comment.mp3", &song(&[eng.clone()]));
    ws.edit_extra_item(
        id,
        "COMM:und:",
        FieldEdit::Set(ExtraEditValue::CommentText("another".into())),
    );
    fs::write(&p, song(&[eng, text("TIT2", "External")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws, id);
    let b = fs::read(p).unwrap();
    for s in [b"english", b"another"] {
        assert!(b.windows(7).any(|v| v == s));
    }
}

#[test]
fn one_title_with_two_values_keeps_its_value_boundaries() {
    keep_or_block(text("TIT2", "A\0B"));
}
#[test]
fn untouched_readonly_text_payload_must_not_be_normalized() {
    keep_or_block(make_v24_frame("TSSE", [0x10, 0], b"\x03Google\0"));
}
#[test]
fn readonly_legacy_text_cannot_be_silently_transcoded() {
    let dir = TempTestDir::new("audit03-ro-legacy");
    let payload = text_payload_utf16_le("Старая песня");
    let head = make_v23_tag(
        &[make_v23_frame("TIT2", [0x20, 0], &payload)],
        false,
        false,
        0,
    );
    let old = [head, sample_mp3_audio()].concat();
    let (p, mut ws, id) = write_and_add_one(&dir, "legacy.mp3", &old);
    album(&mut ws, id);
    let plan = ws.build_save_plan(&[id], &Default::default());
    let rep = ws.execute_save_plan(&plan, None);
    let after = fs::read(p).unwrap();
    assert!(
        rep.saved.is_empty() && old == after,
        "converted a read-only payload despite T4: {rep:?}, tag: {:?}",
        &after[..after.len() - sample_mp3_audio().len()]
    );
}
