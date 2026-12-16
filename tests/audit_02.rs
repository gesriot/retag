//! Проверки второго аудита. Используются только синтетические файлы.
//! В проекте этот файл предназначен для tests/audit_02.rs.
mod common;
use common::*;
use retag::model::{ExtraEditValue, FieldEdit, ReadinessKind};
use retag::workspace::{BatchEditRequest, BatchFieldAction, Workspace};
use std::{fs, sync::atomic::AtomicBool};

fn frame(id: &str, text: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(text))
}
fn comm(text: &str) -> Vec<u8> {
    make_v24_frame("COMM", [0, 0], &comm_payload_utf8("eng", "", text))
}
fn song(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}

#[test]
fn reload_must_not_drop_newer_draft() {
    let dir = TempTestDir::new("audit02-late-draft");
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[frame("TIT2", "One")]));
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("Discard me".into()));
    // GUI перечитывает файл в фоновом потоке. Пока результат не пришёл,
    // пользователь добавил новую правку после решения отбросить старую.
    let read = Workspace::read_file_for_reload(&path);
    ws.edit_single_field(id, |e| e.title = FieldEdit::Set("Newer".into()));
    let _ = ws.commit_reload_result(id, false, read);
    assert_eq!(
        ws.entry(id).unwrap().edits.title,
        FieldEdit::Set("Newer".into())
    );
}

#[test]
fn slow_reload_does_not_undo_newer_reload() {
    let dir = TempTestDir::new("audit02-reload");
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[frame("TIT2", "One")]));
    let old = Workspace::read_file_for_reload(&path);
    fs::write(&path, song(&[frame("TIT2", "Two")])).unwrap();
    ws.reload_discard_edits(id).unwrap();
    let _ = ws.commit_reload_result(id, false, old);
    let e = ws.entry(id).unwrap();
    assert_eq!(e.analysis.as_ref().unwrap().title.as_deref(), Some("Two"));
    assert_eq!(
        e.snapshot.as_ref().unwrap().full_sha256,
        retag::encoding::sha256_hex(&fs::read(&path).unwrap())
    );
}

#[test]
fn reapply_missing_genre_requires_decision() {
    let dir = TempTestDir::new("audit02-genre");
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[frame("TCON", "Jazz")]));
    ws.edit_extra_item(
        id,
        "TCON",
        FieldEdit::Set(ExtraEditValue::Genres(vec!["Rock".into()])),
    );
    fs::write(&path, song(&[frame("TIT2", "Two")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
}

#[test]
fn reapply_ambiguous_comment_requires_decision() {
    let dir = TempTestDir::new("audit02-comm");
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[comm("One")]));
    ws.edit_extra_item(
        id,
        "COMM:eng:",
        FieldEdit::Set(ExtraEditValue::CommentText("Draft".into())),
    );
    fs::write(&path, song(&[comm("Two"), comm("Three")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
}

#[test]
fn unresolved_missing_key_survives_another_reload() {
    let dir = TempTestDir::new("audit02-repeated");
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[comm("One")]));
    ws.edit_extra_item(
        id,
        "COMM:eng:",
        FieldEdit::Set(ExtraEditValue::CommentText("Draft".into())),
    );
    fs::write(&path, song(&[frame("TIT2", "Two")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    fs::write(&path, song(&[frame("TIT2", "Three")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
}

#[test]
fn empty_batch_replace_is_not_clear() {
    let dir = TempTestDir::new("audit02-empty");
    let mut ws = Workspace::new();
    let paths = ["A", "B"].map(|name| {
        dir.write_file(
            &format!("{name}.mp3"),
            &song(&[frame("TIT2", "Keep"), frame("TALB", name)]),
        )
    });
    let ids = ws.add_files(&paths).added_ids;
    assert_eq!(ids.len(), 2);
    for &id in &ids {
        ws.build_snapshot_for_entry(id, None).unwrap();
    }
    let req = BatchEditRequest {
        album: BatchFieldAction::Replace("  ".into()),
        ..Default::default()
    };
    ws.apply_batch_edit(&ids, &req);
    for &id in &ids {
        let e = ws.entry(id).unwrap();
        assert!(
            e.readiness() != ReadinessKind::Ready || e.analysis.as_ref().unwrap().album.is_some(),
            "«Заменить» без значения удалит альбом, хотя пользователь не выбирал «Очистить»"
        );
    }
}

#[test]
fn cancelled_operation_accounts_for_every_file() {
    let dir = TempTestDir::new("audit02-stop");
    let (_, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[frame("TIT2", "One")]));
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("Draft".into()));
    let plan = ws.build_save_plan(&[id], &Default::default());
    let r = ws.execute_save_plan(&plan, Some(&AtomicBool::new(true)));
    assert!(r.cancelled && r.saved.is_empty() && ws.entry(id).unwrap().has_unsaved_changes());
    assert_eq!(
        r.skipped.len(),
        1,
        "Unaccounted file after cancellation: {r:?}"
    );
}

#[test]
fn stale_non_destructive_plan_cannot_clear_all_tags() {
    let dir = TempTestDir::new("audit02-plan");
    let initial = song(&[frame("TIT2", "One")]);
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &initial);
    ws.edit_single_field(id, |e| e.title = FieldEdit::Set("Two".into()));
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert!(plan.full_clear_ids.is_empty());
    ws.edit_single_field(id, |e| e.title = FieldEdit::Clear);
    assert_eq!(
        ws.build_save_plan(&[id], &Default::default())
            .full_clear_ids,
        vec![id]
    );
    let r = ws.execute_save_plan(&plan, None);
    assert!(
        r.saved.is_empty() && fs::read(&path).unwrap() == initial,
        "stale plan executed: {r:?}"
    );
}

#[test]
fn excluded_basic_tag_alter_frame_is_not_emitted() {
    let dir = TempTestDir::new("audit02-tagalter");
    let original = make_v24_frame("TIT2", [0x40, 0], &text_payload_utf8("Expires"));
    let (path, mut ws, id) = write_and_add_one(&dir, "a.mp3", &song(&[original]));
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("New".into()));
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    ws.set_extra_included(id, "flag_tap:basic:TIT2", false);
    if ws.entry(id).unwrap().readiness() == ReadinessKind::Ready {
        save_and_verify_ok(&mut ws, id);
        let b = fs::read(path).unwrap();
        assert!(
            !b.windows(4).any(|w| w == b"TIT2"),
            "Source TIT2 flagged tag-alter survived its explicit exclusion"
        );
    }
}

#[test]
fn readonly_source_cannot_be_edited_by_toggling_exclusion() {
    let dir = TempTestDir::new("audit02-readonly");
    let original = make_v24_frame("TIT2", [0x10, 0], &text_payload_utf8("Original"));
    let (path, mut ws, id) =
        write_and_add_one(&dir, "a.mp3", &song(&[original, frame("TALB", "Keep")]));
    ws.edit_single_field(id, |e| e.title = FieldEdit::Set("Forbidden".into()));
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    ws.set_extra_included(id, "readonly:TIT2", false);
    if ws.entry(id).unwrap().readiness() == ReadinessKind::Ready {
        save_and_verify_ok(&mut ws, id);
        let bytes = fs::read(path).unwrap();
        assert!(
            !bytes.windows(9).any(|w| w == b"Forbidden"),
            "Read-only title was replaced"
        );
    }
}

#[test]
fn inspector_logical_bytes_exclude_dli() {
    use retag::{tags::id3v2::encode_synchsafe, workspace::RawInspectMode};
    let dir = TempTestDir::new("audit02-dli");
    let mut payload = encode_synchsafe(5).to_vec();
    payload.extend_from_slice(b"Hello");
    let (path, ws, id) = write_and_add_one(
        &dir,
        "a.mp3",
        &song(&[make_v24_frame("XABC", [0, 1], &payload)]),
    );
    let info = ws.inspect_file_from_disk(id).unwrap();
    let rec = &info.blocks[0].frames[0];
    let page = Workspace::load_raw_page_from_path(
        &path,
        RawInspectMode::LogicalPayload,
        rec.payload_offset.unwrap(),
        rec.payload_raw_len.unwrap(),
        0,
        65536,
        rec.payload_unsync,
    )
    .unwrap();
    assert_eq!(page.text, "Hello");
}
