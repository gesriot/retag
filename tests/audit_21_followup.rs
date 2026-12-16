mod common;

use common::{
    TempTestDir, make_v24_frame, make_v24_tag, sample_mp3_audio, save_and_verify_ok,
    text_payload_utf8, write_and_add_one,
};
use retag::{model::FieldEdit, workspace::Workspace};
use std::fs;

fn tagged(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}

fn title(text: &str) -> Vec<u8> {
    make_v24_frame("TIT2", [0, 0], &text_payload_utf8(text))
}

#[test]
fn display_equality_does_not_undo_an_explicit_edit_of_ambiguous_or_unconfirmed_text() {
    let tmp = TempTestDir::new("a21-sources");
    for (i, frames) in [
        vec![title("First"), title("Other")],
        vec![make_v24_frame("TIT2", [0, 0], b"\0\xd2\xe5\xf1\xf2")],
    ]
    .into_iter()
    .enumerate()
    {
        let (_, mut ws, id) = write_and_add_one(&tmp, &format!("{i}.mp3"), &tagged(&frames));
        let visible = ws
            .entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .title
            .clone()
            .unwrap();
        ws.edit_single_field(id, |edits| edits.title = FieldEdit::Set(visible.clone()));
        let entry = ws.entry(id).unwrap();
        assert_eq!(entry.edits.title, FieldEdit::Set(visible));
        assert!(entry.has_unsaved_changes());
    }
}

#[test]
fn reload_uses_the_external_title_after_the_user_restored_the_previous_title() {
    let tmp = TempTestDir::new("a21-reload");
    let (path, mut ws, id) = write_and_add_one(&tmp, "reload.mp3", &tagged(&[title("One\0Two")]));
    for value in ["One / Twox", "One / Two"] {
        ws.edit_single_field(id, |edits| edits.title = FieldEdit::Set(value.into()));
    }
    ws.edit_single_field(id, |edits| edits.album = FieldEdit::Set("Changed".into()));
    let newer = path.with_extension("outside");
    fs::write(&newer, tagged(&[title("External\0Second")])).unwrap();
    fs::rename(newer, &path).unwrap();
    for _ in 0..2 {
        ws.reload_reapply_edits(id).unwrap();
        let entry = ws.entry(id).unwrap();
        assert_eq!(entry.edits.title, FieldEdit::Unchanged);
        assert_eq!(
            entry.analysis.as_ref().unwrap().title.as_deref(),
            Some("External / Second")
        );
    }
    save_and_verify_ok(&mut ws, id);
    let bytes = fs::read(&path).unwrap();
    let expected = title("External\0Second");
    assert!(bytes.windows(expected.len()).any(|frame| frame == expected));
    assert!(bytes.ends_with(&sample_mp3_audio()));
    let mut reopened = Workspace::new();
    let new_id = reopened.add_files(&[path]).added_ids[0];
    reopened.build_snapshot_for_entry(new_id, None).unwrap();
    assert_eq!(
        reopened
            .entry(new_id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .album
            .as_deref(),
        Some("Changed")
    );
}
