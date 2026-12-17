mod common;
use common::form::{FormField, FormTestExt};

use common::{
    TempTestDir, make_v24_frame, make_v24_tag, sample_mp3_audio, save_and_verify_ok,
    text_payload_utf8, write_and_add_one,
};
use retag::{model::{FieldEdit, ReadinessKind}, workspace::Workspace};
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
fn displayed_title_requires_an_explicit_source_decision() {
    let tmp = TempTestDir::new("a21-sources");
    for (i, frames) in [
        vec![title("First"), title("Other")],
        vec![make_v24_frame("TIT2", [0, 0], b"\0\xd2\xe5\xf1\xf2")],
    ]
    .into_iter()
    .enumerate()
    {
        let original = tagged(&frames);
        let (path, mut ws, id) = write_and_add_one(&tmp, &format!("{i}.mp3"), &original);
        let visible = ws
            .entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .title
            .clone()
            .unwrap();
        ws.type_field(id, FormField::Title, visible.clone());
        let entry = ws.entry(id).unwrap();
        assert_eq!(entry.edits.title, FieldEdit::Unchanged);
        assert_eq!(entry.readiness(), ReadinessKind::NeedsDecision);
        assert_eq!(fs::read(&path).unwrap(), original);

        let analysis = entry.analysis.as_ref().unwrap();
        if let Some(conflict) = analysis.conflicts.iter().find(|c| c.frame_id == "TIT2") {
            let index = conflict.candidates.iter().position(|c| c.value_preview == visible).unwrap();
            let conflict_id = conflict.id.clone();
            let token = entry.conflict_review_token(conflict);
            assert!(ws.resolve_reviewed_conflict(id, &conflict_id, &token, index));
        } else {
            let pending = &analysis.pending_encodings[0];
            let option = pending.analysis.options.iter().find(|o| o.decoded == visible).unwrap();
            let item_id = pending.id.clone();
            let encoding = option.encoding;
            ws.set_encoding_for_file(id, Some(&item_id), encoding);
        }
        assert!(ws.entry(id).unwrap().has_unsaved_changes());
        save_and_verify_ok(&mut ws, id);
        let expected = title(&visible);
        let saved = fs::read(path).unwrap();
        assert!(saved.windows(expected.len()).any(|frame| frame == expected));
    }
}

#[test]
fn reload_uses_the_external_title_after_the_user_restored_the_previous_title() {
    let tmp = TempTestDir::new("a21-reload");
    let (path, mut ws, id) = write_and_add_one(&tmp, "reload.mp3", &tagged(&[title("One\0Two")]));
    for value in ["One / Twox", "One / Two"] {
        ws.type_field(id, FormField::Title, value);
    }
    ws.type_field(id, FormField::Album, "Changed");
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
