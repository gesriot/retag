mod common;

use common::*;
use retag::{
    model::{ExtraEditValue, FieldEdit},
    workspace::Workspace,
};
use std::fs;

fn comment(language: &str, description: &str, value: &str) -> Vec<u8> {
    let payload = text_payload_utf8(&format!("{language}{description}\0{value}"));
    make_v24_frame("COMM", [0, 0], &payload)
}

fn file(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}

fn edit_comment(ws: &mut Workspace, id: u64, value: &str) {
    ws.edit_extra_item(
        id,
        "COMM:und:",
        FieldEdit::Set(ExtraEditValue::CommentText(value.into())),
    );
}

#[test]
fn restoration_matches_current_snapshot_and_only_the_edited_key() {
    let dir = TempTestDir::new("audit22-new-snapshot");
    let named = comment("und", "detail", "Named");
    let english = comment("eng", "", "Original");
    let old = file(&[
        comment("und", "", "Original"),
        named.clone(),
        english.clone(),
    ]);
    let (path, mut ws, id) = write_and_add_one(&dir, "comments.mp3", &old);
    edit_comment(&mut ws, id, "Draft");
    let external = file(&[
        comment("und", "", "External"),
        named.clone(),
        english.clone(),
    ]);
    fs::write(&path, &external).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().edits.extra_edits.get("COMM:und:"),
        Some(&FieldEdit::Set(ExtraEditValue::CommentText("Draft".into())))
    );

    edit_comment(&mut ws, id, "Original");
    assert!(ws.entry(id).unwrap().reload_mismatches.is_empty());
    assert_eq!(ws.unsaved_ids_in(None), [id]);
    save_and_verify_ok(&mut ws, id);
    let after = fs::read(&path).unwrap();
    for frame in [comment("und", "", "Original"), named, english] {
        assert!(after.windows(frame.len()).any(|bytes| bytes == frame));
    }
    assert!(after.ends_with(&sample_mp3_audio()));
}

#[test]
fn real_list_edit_keeps_newlines_and_preserves_adjacent_values() {
    let dir = TempTestDir::new("audit22-list-lines");
    let source = make_v24_frame("TPE1", [0, 0], &text_payload_utf8("One\r\nTwo\0\0Old\0Old"));
    let (path, mut ws, id) = write_and_add_one(&dir, "list.mp3", &file(&[source]));
    let row = ws
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .list_row_ids("TPE1")[0]
        .clone();
    ws.edit_list_row(id, "TPE1", &row, Some("One\r\nCafe\u{301}".into()));
    save_and_verify_ok(&mut ws, id);

    let after = fs::read(&path).unwrap();
    let expected = make_v24_frame(
        "TPE1",
        [0, 0],
        &text_payload_utf8("One\r\nCafé\0\0Old\0Old"),
    );
    assert!(after.windows(expected.len()).any(|bytes| bytes == expected));
    assert!(after.ends_with(&sample_mp3_audio()));
}
