//! Genuine batch replacements, as opposed to edits reverted in the GUI.
mod common;
use common::*;
use retag::encoding::LegacyEncoding;
use retag::workspace::{
    BatchArtistRowChange, BatchArtistTarget, BatchEditRequest, BatchFieldAction, Workspace,
};
use std::fs;

fn exact(entered: &[&str], expected: &[&str]) {
    let dir = TempTestDir::new("retag24");
    let album = make_v24_frame("TALB", [0, 0], &text_payload_utf8("Keep"));
    let audio = sample_mp3_audio();
    let mut ws = Workspace::new();
    let files = ["One", "Two"].map(|name| {
        let old = make_v24_frame("TPE1", [0, 0], &text_payload_utf8(name));
        let tag = make_v24_tag(&[album.clone(), old], false, false, false, 149);
        dir.write_file(&format!("{name}.mp3"), &[tag, audio.clone()].concat())
    });
    let ids = ws.add_files(&files).added_ids;
    assert_eq!(ids.len(), 2);
    ws.apply_batch_edit_checked(
        &ids,
        &BatchEditRequest {
            artists: BatchFieldAction::Replace(entered.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        },
    )
    .unwrap();
    let plan = ws.build_save_plan(&ids, &Default::default());
    let report = ws.execute_save_plan(&plan, None);
    assert_eq!(report.saved.len(), 2);
    let frame = make_v24_frame("TPE1", [0, 0], &text_payload_utf8_multi(expected));
    let mut fresh = Workspace::new();
    let reread = fresh.add_files(&files).added_ids;
    assert_eq!(reread.len(), 2);
    for (path, id) in files.iter().zip(reread) {
        let bytes = fs::read(path).unwrap();
        assert!(bytes.ends_with(&audio));
        assert!(bytes.windows(album.len()).any(|w| w == album));
        let tag = &bytes[..bytes.len() - audio.len()];
        assert_eq!(tag.windows(4).filter(|w| *w == b"TPE1").count(), 1);
        assert!(
            tag.windows(frame.len()).any(|w| w == frame),
            "wrong TPE1 {tag:?}, expected {frame:?}"
        );
        assert_eq!(
            fresh.entry(id).unwrap().analysis.as_ref().unwrap().artists,
            expected
        );
    }
}
#[test]
fn spaces() {
    exact(&["  New  "], &["  New  "]);
}
#[test]
fn multi_edges() {
    exact(&[" First", "Last "], &[" First", "Last "]);
}
#[test]
fn crlf() {
    exact(
        &["Alpha", "\r\nNew\n", "Last"],
        &["Alpha", "\r\nNew\n", "Last"],
    );
}
#[test]
fn tabs() {
    exact(&["\tNew\t"], &["\tNew\t"]);
}
#[test]
fn nbsp() {
    exact(&["\u{a0}New\u{a0}"], &["\u{a0}New\u{a0}"]);
}
#[test]
fn normalize_with_spaces() {
    exact(&[" Cafe\u{301} "], &[" Café "]);
}
#[test]
fn ignore_only_empty_addition() {
    exact(&[" New ", "  "], &[" New "]);
}
#[test]
fn plain() {
    exact(&["Alpha", "Beta"], &["Alpha", "Beta"]);
}
#[test]
fn do_not_split() {
    exact(&["AC/DC", "x / y"], &["AC/DC", "x / y"]);
}
#[test]
fn normalize_new() {
    exact(&["Cafe\u{301}"], &["Café"]);
}
#[test]
fn ignore_blank() {
    exact(&["Лена", " \t"], &["Лена"]);
}

fn artist_targets(ws: &Workspace, ids: &[u64]) -> Vec<BatchArtistTarget> {
    ids.iter().map(|&id| BatchArtistTarget {
        id,
        token: ws.entry(id).unwrap().batch_artist_token().unwrap(),
    }).collect()
}

fn mp3(artists: &[&[u8]], flags: [u8; 2]) -> Vec<u8> {
    let mut frames = vec![make_v24_frame("TALB", [0, 0], &text_payload_utf8("Keep"))];
    frames.extend(artists.iter().map(|payload| make_v24_frame("TPE1", flags, payload)));
    [make_v24_tag(&frames, false, false, false, 0), sample_mp3_audio()].concat()
}

#[test]
fn batch_row_edit_keeps_another_rows_pending_reading() {
    let dir = TempTestDir::new("retag24-pending-row");
    let legacy = [0, 0xd2, 0xe5, 0xf1, 0xf2, 0, b'O', b'l', b'd'];
    let regular = text_payload_utf8_multi(&["Òåñò", "Old"]);
    let files = [
        dir.write_file("legacy.mp3", &mp3(&[&legacy], [0, 0])),
        dir.write_file("utf8.mp3", &mp3(&[&regular], [0, 0])),
    ];
    let mut ws = Workspace::new();
    let ids = ws.add_files(&files).added_ids;
    for id in &ids {
        assert_eq!(ws.entry(*id).unwrap().analysis.as_ref().unwrap().artists, ["Òåñò", "Old"]);
    }
    let changes = [BatchArtistRowChange { index: 1, value: Some(" Cafe\u{301} ".into()) }];
    ws.apply_batch_artist_rows(&artist_targets(&ws, &ids), &changes, &[]).unwrap();
    let plan = ws.build_save_plan(&ids, &Default::default());
    assert_eq!(plan.not_ready_ids, [ids[0]]);
    let pending = &ws.entry(ids[0]).unwrap().analysis.as_ref().unwrap().pending_encodings;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].confirmed, None);
    let item_id = pending[0].id.clone();
    ws.set_encoding_for_file(ids[0], Some(&item_id), LegacyEncoding::Windows1251);
    let report = ws.execute_save_plan(&ws.build_save_plan(&ids, &Default::default()), None);
    assert_eq!(report.saved.len(), 2);
    let mut fresh = Workspace::new();
    let reread = fresh.add_files(&files).added_ids;
    for (id, first) in reread.into_iter().zip(["Тест", "Òåñò"]) {
        assert_eq!(fresh.entry(id).unwrap().analysis.as_ref().unwrap().artists, [first, " Café "]);
    }
}

#[test]
fn same_as_preview_resolves_conflict_only_on_explicit_replacement() {
    let dir = TempTestDir::new("retag24-explicit-artist");
    let alpha = text_payload_utf8("Alpha");
    let beta = text_payload_utf8("Beta");
    let files = [
        dir.write_file("conflict.mp3", &mp3(&[&alpha, &beta], [0, 0])),
        dir.write_file("clean.mp3", &mp3(&[&alpha], [0, 0])),
    ];
    let mut ws = Workspace::new();
    let ids = ws.add_files(&files).added_ids;
    assert_eq!(ws.build_save_plan(&ids, &Default::default()).not_ready_ids, [ids[0]]);
    ws.apply_batch_edit_checked(&ids, &BatchEditRequest {
        artists: BatchFieldAction::Replace(vec!["Alpha".into()]),
        ..Default::default()
    }).unwrap();
    let plan = ws.build_save_plan(&ids, &Default::default());
    assert!(plan.not_ready_ids.is_empty());
    assert_eq!(ws.execute_save_plan(&plan, None).saved.len(), 2);
    for path in &files {
        assert_eq!(fs::read(path).unwrap().windows(4).filter(|bytes| *bytes == b"TPE1").count(), 1);
    }
    ws.apply_batch_edit_checked(&ids, &BatchEditRequest {
        artists: BatchFieldAction::Clear,
        ..Default::default()
    }).unwrap();
    let plan = ws.build_save_plan(&ids, &Default::default());
    assert_eq!(ws.execute_save_plan(&plan, None).saved.len(), 2);
    for path in files {
        assert!(!fs::read(&path).unwrap().windows(4).any(|bytes| bytes == b"TPE1"));
    }
}

#[test]
fn stale_group_is_rejected_and_preexisting_draft_rebinds_on_reload() {
    let dir = TempTestDir::new("retag24-rebase");
    let original = mp3(&[&text_payload_utf8_multi(&["Old", "Old", "Keep"])], [0, 0]);
    let files = [dir.write_file("one.mp3", &original), dir.write_file("two.mp3", &original)];
    let mut ws = Workspace::new();
    let ids = ws.add_files(&files).added_ids;
    let edit = [BatchArtistRowChange { index: 1, value: Some("Draft".into()) }];
    ws.apply_batch_artist_rows(&artist_targets(&ws, &ids), &edit, &[]).unwrap();
    let obsolete = artist_targets(&ws, &ids);
    let updated = mp3(&[&text_payload_utf8_multi(&["Old", "Extra", "Old", "Keep"])], [0, 0]);
    fs::write(&files[1], &updated).unwrap();
    ws.reload_reapply_edits(ids[1]).unwrap();
    let before = ws.entry(ids[0]).unwrap().draft_version;
    assert!(ws.apply_batch_artist_rows(&obsolete, &edit, &[]).is_err());
    assert_eq!(ws.entry(ids[0]).unwrap().draft_version, before);
    let reloaded = ws.entry(ids[1]).unwrap();
    assert!(reloaded.analysis.as_ref().unwrap().decisions.iter()
        .any(|item| item.id == "list_rows:TPE1" && item.reason.contains("Draft")));
    assert_eq!(fs::read(&files[1]).unwrap(), updated);
}

#[test]
fn batch_row_edit_keeps_protected_payload_blocked() {
    let dir = TempTestDir::new("retag24-readonly");
    let bytes = mp3(&[&text_payload_utf8_multi(&["Alpha", "Beta"])], [0x40, 0]);
    let file = dir.write_file("protected.mp3", &bytes);
    let mut ws = Workspace::new();
    let ids = ws.add_files(std::slice::from_ref(&file)).added_ids;
    let change = [BatchArtistRowChange { index: 1, value: Some("Edited".into()) }];
    ws.apply_batch_artist_rows(&artist_targets(&ws, &ids), &change, &[]).unwrap();
    let plan = ws.build_save_plan(&ids, &Default::default());
    assert_eq!(plan.not_ready_ids, ids);
    assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(&file).unwrap(), bytes);
}
