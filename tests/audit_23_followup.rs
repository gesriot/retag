mod common;
use common::form::{FormField, FormTestExt};

use common::*;
use retag::model::{ExtraEditValue, FieldEdit};
use std::fs;

fn text(id: &str, value: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(value))
}

fn tagged(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}

#[test]
fn editing_only_edges_preserves_tabs_and_literal_backslashes() {
    let dir = TempTestDir::new("audit23-edges");
    let original = tagged(&[text("TIT2", "Word\\n")]);
    let (path, mut ws, id) = write_and_add_one(&dir, "title.mp3", &original);
    let edited = "\tWord\\n\r\n ";
    ws.type_field(id, FormField::Title, edited);
    save_and_verify_ok(&mut ws, id);
    let after = fs::read(&path).unwrap();
    let exact = text("TIT2", edited);
    assert!(after.windows(exact.len()).any(|bytes| bytes == exact));
    assert!(after.ends_with(&sample_mp3_audio()));
    ws.reload_discard_edits(id).unwrap();
    assert_eq!(
        ws.entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .title
            .as_deref(),
        Some(edited)
    );
}

#[test]
fn erase_only_the_last_unsaved_value_and_remove_a_saved_new_key() {
    let dir = TempTestDir::new("audit23-new-list");
    let keep = text("TIT2", "Keep");
    let original = tagged(std::slice::from_ref(&keep));
    let (path, mut ws, id) = write_and_add_one(&dir, "list.mp3", &original);
    let values = || {
        FieldEdit::Set(ExtraEditValue::Composers(vec![
            "First".into(),
            "Second".into(),
        ]))
    };
    ws.edit_extra_item(id, "TCOM", values());
    let rows = ws
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .list_row_ids("TCOM")
        .to_vec();
    ws.edit_list_row(id, "TCOM", &rows[0], None);
    let view = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert_eq!(view.list_row_ids("TCOM"), &rows[1..]);
    assert_eq!(ws.unsaved_ids_in(None), [id]);
    ws.edit_list_row(id, "TCOM", &rows[1], None);
    assert!(ws.unsaved_ids_in(None).is_empty());
    assert_eq!(
        ws.build_save_plan(&[id], &Default::default()).unchanged_ids,
        [id]
    );

    ws.edit_extra_item(id, "TCOM", values());
    save_and_verify_ok(&mut ws, id);
    ws.remove_entries(&[id]);
    let id = ws.add_files(std::slice::from_ref(&path)).added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();
    assert_eq!(
        ws.entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .list_row_ids("TCOM")
            .len(),
        2
    );
    ws.edit_extra_item(id, "TCOM", FieldEdit::Clear);
    save_and_verify_ok(&mut ws, id);
    let after = fs::read(&path).unwrap();
    assert!(after.windows(keep.len()).any(|bytes| bytes == keep));
    assert!(!after.windows(4).any(|bytes| bytes == b"TCOM"));
    assert!(after.ends_with(&sample_mp3_audio()));
}

#[test]
fn cancel_one_normalized_key_without_overwriting_other_or_external_comments() {
    let dir = TempTestDir::new("audit23-languages");
    let english = text("COMM", "eng\0English");
    let named = text("COMM", "undNote\0Named");
    let original = tagged(&[english.clone(), named.clone()]);
    let (path, mut ws, id) = write_and_add_one(&dir, "comments.mp3", &original);
    let draft = || FieldEdit::Set(ExtraEditValue::CommentText("Draft".into()));
    ws.edit_extra_item(id, "COMM:UND:", draft());
    ws.edit_extra_item(id, "COMM:und:", FieldEdit::Clear);
    assert!(ws.unsaved_ids_in(None).is_empty());

    ws.edit_extra_item(id, "COMM:UND:", draft());
    let external = tagged(&[english, named, text("COMM", "und\0External")]);
    let replacement = dir.write_file("replacement.mp3", &external);
    fs::rename(replacement, &path).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.build_save_plan(&[id], &Default::default()).not_ready_ids,
        [id]
    );
    assert!(ws.resolve_reload_mismatch(id, "COMM:und:", false));
    assert!(ws.unsaved_ids_in(None).is_empty());
    assert_eq!(fs::read(&path).unwrap(), external);
}
