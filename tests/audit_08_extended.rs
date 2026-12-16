mod common;

use common::*;
use retag::model::{FieldEdit, ReadinessKind};
use retag::tags::{apev2::build_apev2_tag, lyrics3::build_lyrics3v2, scan_mp3_file};
use retag::workspace::Workspace;
use std::{fs, io::Cursor, os::unix::fs::MetadataExt, path::Path, sync::atomic::AtomicBool};

fn text_frame(id: &str, value: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(value))
}

fn tag(frames: &[Vec<u8>], footer: bool) -> Vec<u8> {
    make_v24_tag(frames, false, false, footer, 0)
}

fn stamp(path: &Path) -> (u64, i64, i64) {
    let m = fs::metadata(path).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}

fn unresolved_field(ws: &Workspace, id: u64) -> String {
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    let exclusions: Vec<_> = analysis
        .extras
        .iter()
        .filter(|item| item.id.starts_with("id3v1_field:") && !item.explicitly_excluded)
        .collect();
    assert_eq!(exclusions.len(), 1);
    let issue = &exclusions[0].id;
    assert_eq!(
        analysis.decisions.iter().filter(|d| &d.id == issue).count(),
        1
    );
    issue.clone()
}

#[test]
fn field_exclusion_is_bound_to_the_bytes_and_p0_plan() {
    let make = |title: &[u8]| {
        [
            sample_mp3_audio(),
            make_id3v1(title, b"", b"", b"", b"", None, 255, 0),
        ]
        .concat()
    };
    let dir = TempTestDir::new("audit08-field-exclusion");
    let original = make(b"Prefix\0Old");
    let (path, mut ws, id) = write_and_add_one(&dir, "title.mp3", &original);
    let observed = ws.inspect_file_from_disk(id).unwrap();
    let field = &observed.blocks[0].frames[0];
    assert!(field.is_unsupported);
    assert_eq!(field.raw_len, Some(30));
    assert_eq!(field.raw_offset, Some(sample_mp3_audio().len() as u64 + 3));
    assert!(
        field
            .raw_hex_preview
            .as_deref()
            .unwrap()
            .contains("00 4F 6C 64")
    );
    assert_eq!(field.value, "Prefix ␀ Old");

    let choice = unresolved_field(&ws, id);
    ws.set_extra_included(id, &choice, false);
    let old = ws.build_save_plan(&[id], &Default::default());
    assert_eq!(old.full_clear_ids, [id]);
    let before = stamp(&path);
    assert!(
        ws.execute_save_plan(&old, Some(&AtomicBool::new(true)))
            .saved
            .is_empty()
    );
    ws.set_extra_included(id, &choice, true);
    assert!(ws.execute_save_plan(&old, None).saved.is_empty());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(stamp(&path), before);

    ws.set_extra_included(id, &choice, false);
    let old = ws.build_save_plan(&[id], &Default::default());
    let replacement = make(b"Prefix\0New");
    assert_eq!(replacement.len(), original.len());
    fs::write(&path, &replacement).unwrap();
    let after_external_write = stamp(&path);
    assert!(ws.execute_save_plan(&old, None).saved.is_empty());
    ws.reload_reapply_edits(id).unwrap();
    let fresh = unresolved_field(&ws, id);
    assert_ne!(choice, fresh);
    ws.set_extra_included(id, &choice, false);
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    assert_eq!(fs::read(&path).unwrap(), replacement);
    assert_eq!(stamp(&path), after_external_write);
    ws.set_extra_included(id, &fresh, false);
    let current = ws.build_save_plan(&[id], &Default::default());
    assert_eq!(current.full_clear_ids, [id]);
    assert_eq!(ws.execute_save_plan(&current, None).saved.len(), 1);
    assert_eq!(fs::read(path).unwrap(), sample_mp3_audio());
}

#[test]
fn comment_exclusion_keeps_v11_track_genre_and_an_explicit_replacement() {
    let audio = sample_mp3_audio();
    let v1 = make_id3v1(b"Title", b"", b"", b"", b"One\0Two", Some(8), 0, 0);
    let dir = TempTestDir::new("audit08-comment");
    let (path, mut ws, id) = write_and_add_one(&dir, "comment.mp3", &[audio.clone(), v1].concat());
    let issue = unresolved_field(&ws, id);
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("New Album".into()));
    assert_eq!(unresolved_field(&ws, id), issue);
    ws.set_extra_included(id, &issue, false);
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert!(plan.full_clear_ids.is_empty());
    save_and_verify_ok(&mut ws, id);
    let expected = tag(
        &[
            text_frame("TIT2", "Title"),
            text_frame("TALB", "New Album"),
            text_frame("TRCK", "8"),
            text_frame("TCON", "Blues"),
        ],
        false,
    );
    assert_eq!(fs::read(path).unwrap(), [expected, audio].concat());
}

#[test]
fn ordinary_unselected_v1_text_stays_visible_without_encoding_confirmation() {
    let front = tag(&[text_frame("TIT2", "Preferred")], false);
    let legacy = make_id3v1(&cp1251_bytes("Название"), b"", b"", b"", b"", None, 255, 0);
    let audio = sample_mp3_audio();
    let dir = TempTestDir::new("audit08-v1-priority");
    let original = [front.clone(), audio.clone(), legacy].concat();
    let (path, mut ws, id) = write_and_add_one(&dir, "priority.mp3", &original);
    let entry = ws.entry(id).unwrap();
    let analysis = entry.analysis.as_ref().unwrap();
    assert_eq!(entry.readiness(), ReadinessKind::Ready);
    assert!(analysis.pending_encodings.is_empty());
    assert!(
        analysis
            .conflicts
            .iter()
            .any(|c| !c.blocking && c.candidates.len() == 2)
    );
    save_and_verify_ok(&mut ws, id);
    assert_eq!(fs::read(path).unwrap(), [front, audio].concat());
}

#[test]
fn title_tag_marker_shifted_either_way_preserves_all_other_bytes() {
    let dir = TempTestDir::new("audit08-marker-shifts");
    let region = [
        b"\0PREFIX\0".as_slice(),
        &sample_mp3_audio(),
        b"\0outside-the-tag\xff\xfb",
    ]
    .concat();
    for len in [117, 118, 119] {
        let title = format!("TAG{}", "v".repeat(len - 3));
        let record = text_frame("TIT2", &title);
        let tail = tag(std::slice::from_ref(&record), true);
        let original = [region.clone(), tail].concat();
        let tag_aligned = &original[original.len() - 128..original.len() - 125] == b"TAG";
        assert_eq!(tag_aligned, len == 118);
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{len}.mp3"), &original);
        save_and_verify_ok(&mut ws, id);
        assert_eq!(
            fs::read(path).unwrap(),
            [tag(&[record], false), region.clone()].concat()
        );
    }
}

#[test]
fn two_verified_tail_layouts_remain_ambiguous_after_edit_or_bulk_confirmation() {
    let inner = tag(&[text_frame("TIT2", "Independent inner layout")], true);
    let mut tail_of_payload = vec![0; 118];
    tail_of_payload[..8].copy_from_slice(b"TAGTitle");
    let outer = tag(
        &[make_v24_frame(
            "XABC",
            [0, 0],
            &[inner, tail_of_payload].concat(),
        )],
        true,
    );
    let original = [sample_mp3_audio(), outer].concat();
    let offset = original.len() - 128;
    assert_eq!(&original[offset..offset + 3], b"TAG");
    assert_eq!(&original[offset - 10..offset - 7], b"3DI");
    let dir = TempTestDir::new("audit08-dual-layout");
    let (path, mut ws, id) = write_and_add_one(&dir, "dual.mp3", &original);
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("Draft".into()));
    assert_eq!(ws.confirm_suggested_encodings(&[id]), 0);
    let entry = ws.entry(id).unwrap();
    assert_eq!(entry.readiness(), ReadinessKind::Unsupported);
    assert!(
        entry
            .status_badge()
            .detail
            .contains("Пересекающиеся разметки хвоста")
    );
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert!(plan.full_clear_ids.is_empty());
    assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn corrupt_sizes_cannot_fall_back_to_an_embedded_tag_marker() {
    let mut id3 = tag(
        &[text_frame("TIT2", &format!("TAG{}", "x".repeat(115)))],
        true,
    );
    let last = id3.len() - 1;
    id3[last] ^= 1;
    let mut artwork = vec![0; 96];
    artwork[..3].copy_from_slice(b"TAG");
    let mut ape = build_apev2_tag(&[("Artwork", &artwork, true)], true);
    let footer_size = ape.len() - 20;
    ape[footer_size] += 1;
    let mut lyrics = build_lyrics3v2(&[b"LYR00113TAG".as_slice(), &vec![b'x'; 110]].concat());
    let size_start = lyrics.len() - 15;
    lyrics[size_start] = b'+';
    let dir = TempTestDir::new("audit08-invalid-anchor");
    for (index, tail) in [id3, ape, lyrics].into_iter().enumerate() {
        let original = [sample_mp3_audio(), tail].concat();
        let start = original.len() - 128;
        assert_eq!(&original[start..start + 3], b"TAG");
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{index}.mp3"), &original);
        let before = stamp(&path);
        ws.edit_single_field(id, |e| e.album = FieldEdit::Set("Draft".into()));
        let entry = ws.entry(id).unwrap();
        assert_eq!(entry.readiness(), ReadinessKind::Unsupported);
        assert!(entry.scanned.as_ref().unwrap().id3v1.is_none());
        let plan = ws.build_save_plan(&[id], &Default::default());
        assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(stamp(&path), before);
    }
}

#[test]
fn proposed_windows_1251_only_admits_the_real_text_file() {
    let audio = sample_mp3_audio();
    let title = "Тестовая запись";
    let legacy = make_id3v1(&cp1251_bytes(title), b"", b"", b"", b"", None, 255, 0);
    let mut image = vec![0; 96];
    image[..3].copy_from_slice(b"TAG");
    let ape = build_apev2_tag(&[("Artwork", &image, true)], false);
    let lyrics = build_lyrics3v2(&[b"LYR00113TAG".as_slice(), &vec![b'x'; 110]].concat());
    let files = [legacy, ape, lyrics].map(|tail| [audio.clone(), tail].concat());
    let dir = TempTestDir::new("audit08-encoding-group");
    let paths: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, data)| dir.write_file(&format!("{index}.mp3"), data))
        .collect();
    let before: Vec<_> = paths.iter().map(|path| stamp(path)).collect();
    let mut ws = Workspace::new();
    let ids = ws.add_files(&paths).added_ids;
    for &id in &ids {
        ws.build_snapshot_for_entry(id, None).unwrap();
    }
    assert_eq!(ws.confirm_suggested_encodings(&ids), 1);
    let plan = ws.build_save_plan(&ids, &Default::default());
    assert_eq!(plan.ready_to_write_ids, [ids[0]]);
    assert_eq!(plan.not_ready_ids, ids[1..]);
    assert_eq!(ws.execute_save_plan(&plan, None).saved.len(), 1);
    let expected = [tag(&[text_frame("TIT2", title)], false), audio].concat();
    assert_eq!(fs::read(&paths[0]).unwrap(), expected);
    for index in 1..paths.len() {
        assert_eq!(fs::read(&paths[index]).unwrap(), files[index]);
        assert_eq!(stamp(&paths[index]), before[index]);
    }
    let scanned = scan_mp3_file(&mut Cursor::new(&files[1])).unwrap();
    assert_eq!(scanned.apev2_blocks[0].other_items[0].key, "Artwork");
}
