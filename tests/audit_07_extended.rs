mod common;

use common::*;
use retag::model::{FieldEdit, ReadinessKind};
use retag::tags::{
    apev2::build_apev2_tag,
    id3v2::{apply_unsync, encode_synchsafe},
    scan_mp3_file,
};
use retag::workspace::Workspace;
use std::{fs, io::Cursor, os::unix::fs::MetadataExt, sync::atomic::AtomicBool};

fn extended(version: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let body = if version == 3 && flags & 0x80 != 0 {
        apply_unsync(body)
    } else {
        body.to_vec()
    };
    let descriptor = [
        &[version, 0, flags | 0x40],
        encode_synchsafe(body.len() as u32).as_slice(),
    ]
    .concat();
    let mut bytes = [b"ID3".as_slice(), &descriptor, &body].concat();
    if flags & 0x10 != 0 {
        bytes.extend_from_slice(b"3DI");
        bytes.extend_from_slice(&descriptor);
    }
    bytes
}

fn block_exclusion(ws: &Workspace, id: u64) -> String {
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    let items: Vec<_> = analysis
        .extras
        .iter()
        .filter(|item| item.requires_explicit_exclusion && !item.explicitly_excluded)
        .collect();
    assert_eq!(items.len(), 1);
    assert_eq!(
        analysis
            .decisions
            .iter()
            .filter(|row| row.id == items[0].id)
            .count(),
        1
    );
    items[0].id.clone()
}

#[test]
fn valid_crc_and_padding_normalize_in_both_v23_paths() {
    let frame = make_v23_frame("TIT2", [0, 0], b"\0Title 64");
    let body = [
        b"\0\0\0\x0a\x80\0\0\0\0\x03\x62\x84\xff\xf5".as_slice(),
        &frame,
        b"\0\0\0",
    ]
    .concat();
    let audio = sample_mp3_audio();
    let expected = make_v24_frame("TIT2", [0, 0], b"\x03Title 64");
    let dir = TempTestDir::new("audit07-v23-crc");
    for flags in [0, 0x80] {
        let original = [extended(3, flags, &body), audio.clone()].concat();
        let scan = scan_mp3_file(&mut Cursor::new(&original)).unwrap();
        assert_eq!(scan.id3v2_blocks[0].padding_len, 3);
        assert_eq!(scan.id3v2_blocks[0].frames.len(), 1);
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{flags}.mp3"), &original);
        assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
        assert!(
            ws.entry(id)
                .unwrap()
                .analysis
                .as_ref()
                .unwrap()
                .decisions
                .is_empty()
        );
        save_and_verify_ok(&mut ws, id);
        let output = fs::read(path).unwrap();
        assert!(
            output
                .windows(expected.len())
                .any(|bytes| bytes == expected)
        );
        assert!(output.ends_with(&audio));
    }
}

#[test]
fn v23_false_padding_declarations_block_streaming_and_unsynced_input() {
    let audio = sample_mp3_audio();
    let dir = TempTestDir::new("audit07-v23-padding");
    for flags in [0, 0x80] {
        for (index, body) in [
            b"\0\0\0\x06\0\0\0\0\0\x02\0".as_slice(),
            b"\0\0\0\x06\0\0\0\0\0\x01\0\0",
            b"\0\0\0\x06\0\0\0\0\0\x02\xff\xe0",
        ]
        .into_iter()
        .enumerate()
        {
            let original = [extended(3, flags, body), audio.clone()].concat();
            let (path, mut ws, id) =
                write_and_add_one(&dir, &format!("{flags}-{index}.mp3"), &original);
            assert_eq!(
                ws.entry(id).unwrap().readiness(),
                ReadinessKind::NeedsDecision
            );
            let plan = ws.build_save_plan(&[id], &Default::default());
            assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
            assert_eq!(fs::read(path).unwrap(), original);
            assert!(block_exclusion(&ws, id).starts_with("id3_block:"));
        }
    }
}

#[test]
fn valid_v24_crc_restrictions_and_footer_normalize_at_either_edge() {
    let body = [
        b"\0\0\0\x0e\x01\x30\x05\x0f\x7f\x67\x1f\x30\x01\x80".as_slice(),
        &make_v24_frame("TIT2", [0, 0], b"\x03Tail"),
    ]
    .concat();
    let block = extended(4, 0x10, &body);
    let audio = sample_mp3_audio();
    let dir = TempTestDir::new("audit07-v24-crc");
    for (index, original) in [[block.clone(), audio.clone()], [audio.clone(), block]]
        .into_iter()
        .enumerate()
    {
        let (path, mut ws, id) =
            write_and_add_one(&dir, &format!("{index}.mp3"), &original.concat());
        let entry = ws.entry(id).unwrap();
        assert_eq!(entry.readiness(), ReadinessKind::Ready);
        assert!(!entry.needs_summary());
        save_and_verify_ok(&mut ws, id);
        let output = fs::read(path).unwrap();
        assert!(output.starts_with(b"ID3\x04\0\0") && output.ends_with(&audio));
        assert!(output.windows(b"Tail".len()).any(|bytes| bytes == b"Tail"));
    }
}

#[test]
fn malformed_or_linked_v24_tail_stays_separate_from_a_valid_neighbor() {
    let audio = sample_mp3_audio();
    let title = make_v24_frame("TIT2", [0, 0], b"\x03Neighbor");
    let neighbor = make_v24_tag(&[title], false, false, false, 0);
    let dir = TempTestDir::new("audit07-tail-neighbor");
    for (index, ext) in [
        b"\0\0\0\x07\x01\x40\0".as_slice(),        // linked update
        b"\0\0\0\x0e\x01\x30\x01\0\x05\0\0\0\0\0", // swapped field lengths
        b"\0\0\0\x0c\x01\x20\x05\x10\0\0\0\0",     // CRC larger than 32 bits
        b"\0\0\x80\x06\x01\0",                     // invalid synchsafe length
        b"\0\0\0\x06\x02\0",                       // additional flag byte
    ]
    .into_iter()
    .enumerate()
    {
        let broken = extended(4, 0x10, ext);
        let original = [neighbor.clone(), audio.clone(), broken.clone()].concat();
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{index}.mp3"), &original);
        assert_eq!(
            ws.entry(id).unwrap().readiness(),
            ReadinessKind::NeedsDecision
        );
        let inspect = ws.inspect_file_from_disk(id).unwrap();
        let tail = &inspect.blocks[1];
        assert_eq!(tail.raw_block_offset as usize, neighbor.len() + audio.len());
        assert_eq!(tail.raw_block_len as usize, broken.len());
        assert!(tail.structural_error.is_some() && tail.raw_block_hex_preview.is_some());
        assert!(tail.frames.is_empty());
        let choice = block_exclusion(&ws, id);
        ws.set_extra_included(id, &choice, false);
        let plan = ws.build_save_plan(&[id], &Default::default());
        assert!(plan.full_clear_ids.is_empty());
        assert_eq!(ws.execute_save_plan(&plan, None).saved.len(), 1);
        assert_eq!(
            fs::read(&path).unwrap(),
            [neighbor.clone(), audio.clone()].concat()
        );
        let post = fs::metadata(&path).unwrap();
        let again = ws.build_save_plan(&[id], &Default::default());
        assert_eq!(again.unchanged_ids, vec![id]);
        assert!(ws.execute_save_plan(&again, None).saved.is_empty());
        let after_again = fs::metadata(path).unwrap();
        assert_eq!(post.ino(), after_again.ino());
        assert_eq!(post.modified().unwrap(), after_again.modified().unwrap());
    }
}

#[test]
fn external_replacement_and_reload_invalidate_block_exclusion_and_clear_plan() {
    let make = |data: &[u8]| {
        let ext = [b"\0\0\0\x0b\x01\x01\x04".as_slice(), data].concat();
        [extended(4, 0, &ext), sample_mp3_audio()].concat()
    };
    let dir = TempTestDir::new("audit07-stale-block");
    let original = make(b"OLD!");
    let (path, mut ws, id) = write_and_add_one(&dir, "stale.mp3", &original);
    let old = block_exclusion(&ws, id);
    ws.set_extra_included(id, &old, false);
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.full_clear_ids, [id]);
    assert!(
        ws.execute_save_plan(&plan, Some(&AtomicBool::new(true)))
            .saved
            .is_empty()
    );
    assert_eq!(fs::read(&path).unwrap(), original);

    let fresh = make(b"NEW!");
    let replacement = dir.write_file("replacement.mp3", &fresh);
    fs::rename(replacement, &path).unwrap();
    let meta = fs::metadata(&path).unwrap();
    assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(&path).unwrap(), fresh);
    ws.edit_single_field(id, |draft| draft.album = FieldEdit::Set("Draft".into()));
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().edits.album,
        FieldEdit::Set("Draft".into())
    );
    let current = block_exclusion(&ws, id);
    assert_ne!(old, current);
    ws.set_extra_included(id, &old, false);
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(meta.ino(), fs::metadata(&path).unwrap().ino());
    assert_eq!(
        meta.modified().unwrap(),
        fs::metadata(&path).unwrap().modified().unwrap()
    );
    ws.set_extra_included(id, &current, false);
    save_and_verify_ok(&mut ws, id);
    assert!(
        fs::read(path)
            .unwrap()
            .windows(5)
            .any(|bytes| bytes == b"Draft")
    );
}

fn ape_header_only(items: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let mut bytes = build_apev2_tag(items, true);
    bytes.truncate(bytes.len() - 32);
    let size = (bytes.len() - 32) as u32;
    bytes[12..16].copy_from_slice(&size.to_le_bytes());
    bytes[23] |= 0x40;
    bytes
}

#[test]
fn ape_header_only_and_footer_only_preserve_supported_replaygain() {
    let gain = [("REPLAYGAIN_TRACK_GAIN", b"-2.50 dB".as_slice(), false)];
    let audio = sample_mp3_audio();
    let dir = TempTestDir::new("audit07-ape-single");
    for (index, original) in [
        [ape_header_only(&gain), audio.clone()],
        [audio.clone(), build_apev2_tag(&gain, false)],
        [ape_header_only(&[]), audio.clone()],
        [audio.clone(), build_apev2_tag(&[], false)],
    ]
    .into_iter()
    .enumerate()
    {
        let (path, mut ws, id) =
            write_and_add_one(&dir, &format!("{index}.mp3"), &original.concat());
        let entry = ws.entry(id).unwrap();
        let source = &entry.scanned.as_ref().unwrap().apev2_blocks[0];
        assert_ne!(source.has_header, source.has_footer);
        assert_eq!(source.is_reliably_empty, index >= 2);
        assert_eq!(source.only_replaygain_and_structural, index < 2);
        save_and_verify_ok(&mut ws, id);
        let out = fs::read(path).unwrap();
        assert!(out.ends_with(&audio));
        assert_eq!(out.windows(8).any(|bytes| bytes == b"-2.50 dB"), index < 2);
        assert!(!out.windows(8).any(|bytes| bytes == b"APETAGEX"));
    }
}

#[test]
fn missing_or_contradictory_ape_partners_forbid_any_write() {
    let audio = sample_mp3_audio();
    let pair = build_apev2_tag(&[], true);
    let mut denies_header = pair.clone();
    denies_header[55] &= !0x80;
    let mut denies_footer = pair.clone();
    denies_footer[23] |= 0x40;
    let mut reserved_footer = pair.clone();
    reserved_footer[56] = 1;
    let dir = TempTestDir::new("audit07-ape-partner");
    for (index, original) in [
        [pair[..32].to_vec(), audio.clone()],
        [audio.clone(), pair[32..].to_vec()],
        [audio.clone(), denies_header],
        [denies_footer, audio.clone()],
        [reserved_footer, audio.clone()],
    ]
    .into_iter()
    .enumerate()
    {
        let original = original.concat();
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{index}.mp3"), &original);
        ws.edit_single_field(id, |draft| draft.album = FieldEdit::Set("Draft".into()));
        let entry = ws.entry(id).unwrap();
        assert_eq!(entry.readiness(), ReadinessKind::Unsupported);
        assert_eq!(
            entry.scanned.as_ref().unwrap().ambiguous_boundaries.len(),
            1
        );
        assert!(entry.analysis.as_ref().unwrap().extras.is_empty());
        let plan = ws.build_save_plan(&[id], &Default::default());
        assert!(plan.full_clear_ids.is_empty());
        assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(
            ws.entry(id).unwrap().edits.album,
            FieldEdit::Set("Draft".into())
        );
    }
}

#[test]
fn ape_count_mismatch_with_confirmed_range_exposes_whole_block_and_no_gain() {
    let mut ape = build_apev2_tag(&[("REPLAYGAIN_TRACK_GAIN", b"-2.50 dB", false)], true);
    let footer_count = ape.len() - 16;
    ape[footer_count] = 2;
    let original = [sample_mp3_audio(), ape.clone()].concat();
    let dir = TempTestDir::new("audit07-ape-unparsed");
    let (path, mut ws, id) = write_and_add_one(&dir, "counts.mp3", &original);
    let entry = ws.entry(id).unwrap();
    let scan = entry.scanned.as_ref().unwrap();
    assert!(scan.ambiguous_boundaries.is_empty());
    let block = &scan.apev2_blocks[0];
    assert_eq!(block.len as usize, ape.len());
    assert!(block.items_parse_error.is_some());
    assert!(!block.is_reliably_empty && !block.only_replaygain_and_structural);
    assert!(block.replaygain_items.is_empty());
    let inspect = ws.inspect_file_from_disk(id).unwrap();
    assert!(inspect.blocks[0].raw_block_hex_preview.is_some());
    let exclusion = block_exclusion(&ws, id);
    ws.set_extra_included(id, &exclusion, false);
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.full_clear_ids, [id]);
    assert_eq!(ws.execute_save_plan(&plan, None).saved.len(), 1);
    assert_eq!(fs::read(path).unwrap(), sample_mp3_audio());
}

#[test]
fn valid_ape_replaygain_conflict_survives_removal_of_remainder() {
    let gain = b"REPLAYGAIN_TRACK_GAIN\0-1.00 dB";
    let mut payload = vec![3];
    payload.extend_from_slice(gain);
    let leading = make_v24_tag(
        &[make_v24_frame("TXXX", [0, 0], &payload)],
        false,
        false,
        false,
        0,
    );
    let ape = build_apev2_tag(
        &[
            ("replaygain_track_gain", b"-2.50 dB", false),
            ("Memo", b"Keep distinct from gain", false),
        ],
        true,
    );
    let audio = sample_mp3_audio();
    let original = [leading, audio.clone(), ape].concat();
    let dir = TempTestDir::new("audit07-ape-rg-conflict");
    let (path, mut ws, id) = write_and_add_one(&dir, "gain.mp3", &original);
    let remainder = block_exclusion(&ws, id);
    ws.set_extra_included(id, &remainder, false);
    let entry = ws.entry(id).unwrap();
    assert_eq!(entry.readiness(), ReadinessKind::NeedsDecision);
    let analysis = entry.analysis.as_ref().unwrap();
    let conflict = analysis
        .conflicts
        .iter()
        .find(|item| item.blocking)
        .unwrap();
    let choice = conflict.id.clone();
    assert_eq!(conflict.candidates.len(), 2);
    ws.resolve_conflict(id, &choice, 1);
    save_and_verify_ok(&mut ws, id);
    let out = fs::read(path).unwrap();
    assert!(out.ends_with(&audio));
    assert!(out.windows(8).any(|bytes| bytes == b"-2.50 dB"));
    assert!(
        !out.windows(8)
            .any(|bytes| bytes == b"-1.00 dB" || bytes == b"APETAGEX")
    );
}
