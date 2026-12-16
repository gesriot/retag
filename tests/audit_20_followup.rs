mod common;

use common::{
    TempTestDir, make_v24_frame, make_v24_tag, sample_mp3_audio, save_and_verify_ok,
    text_payload_utf8, write_and_add_one,
};
use retag::model::{ExtraEditValue, FieldEdit};
use retag::workspace::Workspace;
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn file(key: &str, values: &str) -> Vec<u8> {
    let frame = make_v24_frame(key, [0, 0], &text_payload_utf8(values));
    [
        make_v24_tag(&[frame], false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}

fn replace(path: &Path, bytes: &[u8]) {
    let temp = path.with_extension("external");
    fs::write(&temp, bytes).unwrap();
    fs::rename(temp, path).unwrap();
}

fn rows(ws: &Workspace, id: u64, key: &str) -> Vec<String> {
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    if key == "TPE1" {
        analysis.artists.clone()
    } else {
        analysis
            .extras
            .iter()
            .find(|item| item.logical_key == key)
            .unwrap()
            .editable_values
            .clone()
            .unwrap()
    }
}

#[test]
fn several_colliding_rows_survive_original_text_removal_and_a_second_reload() {
    for key in ["TPE1", "TCOM", "TCON"] {
        let temp = TempTestDir::new("a20-further-reload");
        let (path, mut ws, id) =
            write_and_add_one(&temp, "list.mp3", &file(key, "Old\0Neighbor\0Old\0Old"));
        let first_ids = ws
            .entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .list_row_ids(key)
            .to_vec();
        ws.edit_list_row(id, key, &first_ids[3], Some("Last draft".into()));
        ws.edit_list_row(id, key, &first_ids[2], Some("Middle draft".into()));
        ws.edit_list_row(id, key, "new-independent", Some("Added".into()));
        replace(&path, &file(key, "Old\0Extra\0Old\0Neighbor\0Old"));
        ws.reload_reapply_edits(id).unwrap();
        let issue = format!("list_rows:{key}");
        let stale = ws
            .entry(id)
            .unwrap()
            .reload_issue_review_token(&issue)
            .unwrap();

        ws.edit_list_row(id, key, &first_ids[2], Some("Old".into()));
        ws.edit_list_row(id, key, &first_ids[3], None);
        assert_eq!(
            ws.entry(id)
                .unwrap()
                .reload_issue_review_token(&issue)
                .as_deref(),
            Some(stale.as_str())
        );
        let outside = file(key, "Old\0Extra\0Old\0Old");
        replace(&path, &outside);
        let original = fs::metadata(&path).unwrap();
        ws.reload_reapply_edits(id).unwrap();
        ws.resolve_list_rows(id, key, false, &stale);
        let plan = ws.build_save_plan(&[id], &Default::default());
        assert_eq!(plan.not_ready_ids, [id]);
        ws.execute_save_plan(&plan, None);
        assert_eq!(fs::read(&path).unwrap(), outside);
        let current = fs::metadata(&path).unwrap();
        assert_eq!(current.ino(), original.ino());
        assert_eq!(current.modified().unwrap(), original.modified().unwrap());
        let token = ws
            .entry(id)
            .unwrap()
            .reload_issue_review_token(&issue)
            .unwrap();
        ws.resolve_list_rows(id, key, true, &token);
        save_and_verify_ok(&mut ws, id);
        let mut reopened = Workspace::new();
        let reopened_id = reopened.add_files(&[path]).added_ids[0];
        reopened
            .build_snapshot_for_entry(reopened_id, None)
            .unwrap();
        assert_eq!(
            rows(&reopened, reopened_id, key),
            [
                "Old",
                "Extra",
                "Old",
                "Old",
                "Added",
                "Middle draft",
                "Last draft"
            ]
        );
        assert!(
            reopened
                .entry(reopened_id)
                .unwrap()
                .reload_issue_review_token(&issue)
                .is_none()
        );
    }
}

#[test]
fn discarding_the_whole_field_after_repeated_reload_leaves_it_available_for_a_new_edit() {
    let temp = TempTestDir::new("a20-edit-after-discard");
    let (path, mut ws, id) = write_and_add_one(&temp, "list.mp3", &file("TCON", "Keep"));
    ws.edit_extra_item(
        id,
        "TCOM",
        FieldEdit::Set(ExtraEditValue::Composers(vec!["First".into()])),
    );
    ws.edit_list_row(id, "TCOM", "new-second", Some("Second".into()));

    let disk = |text| {
        let frames = [
            make_v24_frame("TCON", [0, 0], &text_payload_utf8("Keep")),
            make_v24_frame("TCOM", [0, 0], &text_payload_utf8(text)),
        ];
        [
            make_v24_tag(&frames, false, false, false, 0),
            sample_mp3_audio(),
        ]
        .concat()
    };
    for text in ["Outside", "Latest"] {
        replace(&path, &disk(text));
        ws.reload_reapply_edits(id).unwrap();
        assert_eq!(
            ws.build_save_plan(&[id], &Default::default()).not_ready_ids,
            [id]
        );
    }
    assert!(ws.resolve_reload_mismatch(id, "TCOM", false));
    assert_eq!(rows(&ws, id, "TCOM"), ["Latest"]);
    ws.reload_reapply_edits(id).unwrap();
    assert!(!ws.entry(id).unwrap().has_unsaved_changes());
    let row = ws
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .list_row_ids("TCOM")[0]
        .clone();
    ws.edit_list_row(id, "TCOM", &row, Some("New edit".into()));
    save_and_verify_ok(&mut ws, id);
    let mut reopened = Workspace::new();
    let reopened_id = reopened.add_files(&[path]).added_ids[0];
    reopened
        .build_snapshot_for_entry(reopened_id, None)
        .unwrap();
    assert_eq!(rows(&reopened, reopened_id, "TCOM"), ["New edit"]);
    assert_eq!(rows(&reopened, reopened_id, "TCON"), ["Keep"]);
}
