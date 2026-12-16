//! Регрессионные проверки по результатам аудита Retag.
//! Используются только синтетические данные из tests/common и временные файлы.

#[path = "../tests/common/mod.rs"]
mod common;
use common::*;
use retag::analyzer::analyze_and_plan;
use retag::fs_macos::compute_file_snapshot;
use retag::model::{DateValue, ExtraEditValue, FieldEdit, ReadinessKind};
use retag::tags::scan_mp3_file;
use retag::tags::writer::{serialize_id3v24, verify_written_temp_file};
use retag::workspace::Workspace;
use std::{fs, io::Cursor};

fn v24(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}
fn text(id: &str, value: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(value))
}

#[test]
fn external_change_between_index_and_first_snapshot_must_survive() {
    let d = TempTestDir::new("audit-snapshot");
    let p = d.write_file("song.mp3", &v24(&[text("TIT2", "Old")]));
    let mut w = Workspace::new();
    let id = w.add_files(std::slice::from_ref(&p)).added_ids[0];
    w.edit_single_field(id, |e| e.album = FieldEdit::Set("Mine".into()));
    let s = w.entry(id).unwrap().scanned.as_ref().unwrap();
    let (start, len) = (s.preserved_start, s.preserved_len);
    let external = v24(&[text("TIT2", "New")]);
    fs::write(&p, &external).unwrap();
    w.apply_background_snapshot(id, compute_file_snapshot(&p, start, len, None));
    let plan = w.build_save_plan(&[id], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    let actual = fs::read(&p).unwrap();
    let sc = scan_mp3_file(&mut Cursor::new(&actual)).unwrap();
    let (a, _) = analyze_and_plan(&sc, &Default::default(), &Default::default());
    assert!(
        actual == external && w.entry(id).unwrap().readiness() == ReadinessKind::ExternallyModified,
        "external title New, disk title {:?}, {:?}, {:?}",
        a.title,
        report,
        w.entry(id).unwrap().readiness()
    );
}

#[test]
fn verification_rejects_different_text_with_same_byte_length() {
    let d = TempTestDir::new("audit-verify-text");
    let expected = make_v24_tag(&[text("TIT2", "One")], false, false, false, 0);
    let p = d.write_file("temp.mp3", &v24(&[text("TIT2", "Two")]));
    let result = verify_written_temp_file(&p, &expected, sample_mp3_audio().len() as u64, &[]);
    assert!(result.is_err(), "different TIT2 accepted: {result:?}");
}

#[test]
fn verification_checks_the_actual_opaque_header_on_disk() {
    let d = TempTestDir::new("audit-verify-header");
    let src = v24(&[make_v24_frame("PRIV", [0, 0], b"org.example\0data")]);
    let sc = scan_mp3_file(&mut Cursor::new(&src)).unwrap();
    let (_, out) = analyze_and_plan(&sc, &Default::default(), &Default::default());
    let ser = serialize_id3v24(&out, None).unwrap();
    assert!(ser.opaque_checks[0].expected_exact_header.is_some());
    let mut changed = ser.bytes.clone();
    assert_eq!(&changed[10..14], b"PRIV");
    changed[18] ^= 0x10;
    let p = d.write_file("temp.mp3", &[changed, sample_mp3_audio()].concat());
    let result = verify_written_temp_file(
        &p,
        &ser.bytes,
        sample_mp3_audio().len() as u64,
        &ser.opaque_checks,
    );
    assert!(
        result.is_err(),
        "different PRIV status accepted: {result:?}"
    );
}

#[test]
fn legacy_tory_becomes_tdor() {
    let src = [
        make_v23_tag(
            &[make_v23_frame(
                "TORY",
                [0, 0],
                &text_payload_latin1(b"1995"),
            )],
            false,
            false,
            0,
        ),
        sample_mp3_audio(),
    ]
    .concat();
    let sc = scan_mp3_file(&mut Cursor::new(&src)).unwrap();
    let (_, out) = analyze_and_plan(&sc, &Default::default(), &Default::default());
    let ser = serialize_id3v24(&out, None).unwrap();
    assert_eq!(&ser.bytes[10..14], b"TDOR");
    assert!(ser.bytes[20..].starts_with(b"\x031995"));
}

#[test]
fn keep_opaque_relative_order_on_unrelated_edit() {
    let d = TempTestDir::new("audit-order");
    let input = [
        make_v24_frame("XABC", [0, 0], b"one"),
        make_v24_frame("PRIV", [0, 0], b"z.example\0two"),
        make_v24_frame("PRIV", [0, 0], b"a.example\0three"),
    ];
    let (path, mut w, id) = write_and_add_one(&d, "order.mp3", &v24(&input));
    w.edit_single_field(id, |e| e.album = FieldEdit::Set("Other".into()));
    save_and_verify_ok(&mut w, id);
    let bytes = fs::read(path).unwrap();
    let offsets: Vec<_> = input
        .iter()
        .map(|f| bytes.windows(f.len()).position(|v| v == f).unwrap())
        .collect();
    assert!(
        offsets.windows(2).all(|p| p[0] < p[1]),
        "offsets XABC, PRIV(z), PRIV(a): {offsets:?}"
    );
}

#[test]
fn readonly_title_edit_requires_a_decision() {
    let d = TempTestDir::new("audit-readonly");
    let (_, mut w, id) = write_and_add_one(
        &d,
        "ro.mp3",
        &v24(&[make_v24_frame("TIT2", [0x10, 0], &text_payload_utf8("Old"))]),
    );
    w.edit_single_field(id, |e| e.title = FieldEdit::Set("New".into()));
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
}

#[test]
fn reload_missing_last_edited_comment_requires_a_decision() {
    let d = TempTestDir::new("audit-reload");
    let (p, mut w, id) = write_and_add_one(
        &d,
        "reload.mp3",
        &v24(&[make_v24_frame(
            "COMM",
            [0, 0],
            &comm_payload_utf8("eng", "", "before"),
        )]),
    );
    w.edit_extra_item(
        id,
        "COMM:eng:",
        FieldEdit::Set(ExtraEditValue::CommentText("draft".into())),
    );
    fs::write(&p, v24(&[text("TIT2", "external")])).unwrap();
    w.reload_reapply_edits(id).unwrap();
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
}

#[test]
fn invalid_unicode_year_input_returns_an_error() {
    assert!(DateValue::parse_iso("202я").is_err());
}

#[test]
fn resolving_conflicting_titles_changes_the_file() {
    let d = TempTestDir::new("audit-choice");
    let (_, mut w, id) = write_and_add_one(
        &d,
        "duplicate.mp3",
        &v24(&[text("TIT2", "One"), text("TIT2", "Two")]),
    );
    let cid = w.entry(id).unwrap().analysis.as_ref().unwrap().conflicts[0]
        .id
        .clone();
    w.resolve_conflict(id, &cid, 1);
    let e = w.entry(id).unwrap();
    assert_eq!(e.analysis.as_ref().unwrap().title.as_deref(), Some("Two"));
    let plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(
        plan.ready_to_write_ids,
        vec![id],
        "chosen title must be saved, plan = {plan:?}"
    );
}

#[test]
fn rechecking_original_transfer_is_clean() {
    let d = TempTestDir::new("audit-recheck");
    let (_, mut w, id) = write_and_add_one(&d, "transfer.mp3", &v24(&[text("TSSE", "Google")]));
    let key = w.entry(id).unwrap().analysis.as_ref().unwrap().extras[0]
        .id
        .clone();
    w.set_extra_included(id, &key, false);
    w.set_extra_included(id, &key, true);
    let plan = w.build_save_plan(&[id], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    assert!(
        report.saved.is_empty() && w.unsaved_ids_in(None).is_empty(),
        "unsaved = {:?}, report = {report:?}",
        w.unsaved_ids_in(None)
    );
}

#[test]
fn selecting_one_of_two_different_back_descriptions_is_independent() {
    let d = TempTestDir::new("audit-back-covers");
    let images = ["A", "B"].map(|desc| {
        make_v24_frame(
            "APIC",
            [0, 0],
            &apic_payload_utf8("image/png", 4, desc, include_bytes!("../assets/icon.png")),
        )
    });
    let (_, mut w, id) = write_and_add_one(&d, "apic.mp3", &v24(&images));
    let key = w.entry(id).unwrap().analysis.as_ref().unwrap().extras[0]
        .id
        .clone();
    w.set_extra_included(id, &key, false);
    let analysis = w.entry(id).unwrap().analysis.as_ref().unwrap();
    let kept: Vec<_> = analysis
        .extras
        .iter()
        .filter(|e| e.included)
        .map(|e| e.description.as_deref().unwrap())
        .collect();
    assert_eq!(kept, vec!["B"]);
}

#[test]
fn a_new_audio_layout_cannot_use_old_tag_boundaries() {
    let d = TempTestDir::new("audit-layout");
    let tag = make_v24_tag(&[text("TIT2", "Old")], false, false, false, 393);
    assert_eq!(tag.len(), 417);
    let p = d.write_file("layout.mp3", &[tag, sample_mp3_audio()].concat());
    let mut w = Workspace::new();
    let id = w.add_files(std::slice::from_ref(&p)).added_ids[0];
    w.edit_single_field(id, |e| e.album = FieldEdit::Set("Mine".into()));
    let s = w.entry(id).unwrap().scanned.as_ref().unwrap();
    let (start, len) = (s.preserved_start, s.preserved_len);
    let external = retag::mpeg::make_valid_mp3_frames(7);
    assert_eq!(external.len() as u64, start + len);
    fs::write(&p, &external).unwrap();
    w.apply_background_snapshot(id, compute_file_snapshot(&p, start, len, None));
    let plan = w.build_save_plan(&[id], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    let actual = fs::read(&p).unwrap();
    let sc = scan_mp3_file(&mut Cursor::new(&actual)).unwrap();
    assert!(
        actual == external && report.saved.is_empty(),
        "expected {} audio bytes, got {}. Start {}, first 6 bytes {:?}, report {:?}",
        external.len(),
        sc.preserved_len,
        sc.preserved_start,
        &actual[sc.preserved_start as usize..][..6],
        report
    );
}

#[test]
fn full_inspection_reaches_the_last_byte_of_a_large_frame() {
    let d = TempTestDir::new("audit-inspect");
    let mut payload = vec![b'A'; 2 * 1024 * 1024 + 1];
    payload.push(b'Z');
    let frame = make_v24_frame("XABC", [0, 0], &payload);
    let (_, w, id) = write_and_add_one(&d, "large.mp3", &v24(&[frame]));
    let disk = w.inspect_file_from_disk(id).unwrap();
    let r = &disk.blocks[0].frames[0];
    let size = r.raw_len.unwrap();
    let txt = disk.raw_page(retag::workspace::RawInspectMode::RawDiskBytes,
        r.raw_offset.unwrap(), size, size.saturating_sub(256), 256, false).unwrap().text;
    assert!(
        txt.ends_with('Z'),
        "last byte Z missing, text length {}",
        txt.len()
    );
}

#[test]
fn manual_genre_can_be_excluded() {
    let d = TempTestDir::new("audit-genre");
    let (_, mut w, id) = write_and_add_one(
        &d,
        "genre.mp3",
        &v24(&[text("TIT2", "One"), text("TCON", "Jazz")]),
    );
    w.edit_extra_item(
        id,
        "TCON",
        FieldEdit::Set(ExtraEditValue::Genres(vec!["Rock".into()])),
    );
    let key = w
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .extras
        .iter()
        .find(|x| x.logical_key == "TCON")
        .unwrap()
        .id
        .clone();
    w.set_extra_included(id, &key, false);
    let e = w.entry(id).unwrap();
    let (_, out) = analyze_and_plan(e.scanned.as_ref().unwrap(), &e.edits, &e.decisions);
    let ser = serialize_id3v24(&out, None).unwrap();
    assert!(
        !ser.bytes.windows(4).any(|b| b == b"TCON"),
        "TCON emitted despite exclusion"
    );
}

#[test]
fn two_legacy_dates_in_one_block_are_not_silently_overwritten() {
    let d = TempTestDir::new("audit-dates");
    let src = [
        make_v23_tag(
            &[
                make_v23_frame("TYER", [0, 0], &text_payload_latin1(b"2020")),
                make_v23_frame("TDAT", [0, 0], &text_payload_latin1(b"0101")),
                make_v23_frame("TDAT", [0, 0], &text_payload_latin1(b"0202")),
            ],
            false,
            false,
            0,
        ),
        sample_mp3_audio(),
    ]
    .concat();
    let (_, w, id) = write_and_add_one(&d, "dates.mp3", &src);
    let e = w.entry(id).unwrap();
    assert_ne!(
        e.readiness(),
        ReadinessKind::Ready,
        "two TDAT, only {:?} retained",
        e.analysis.as_ref().unwrap().full_date_display
    );
}
