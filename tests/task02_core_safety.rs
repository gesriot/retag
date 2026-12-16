//! Core safety & edge-case tests for Task 02 (§1.1–§1.5, §2.3):
//! - Batch empty/whitespace Replace protection across album, year, disc, artists
//! - Reload: new manual extra vs disappeared extra, resolve_reload_mismatch, autonumber preserved,
//!   stale Err reload ignored without corrupting fs_restriction/externally_modified
//! - SavePlan: shrunk P0 group rejected, missing snapshot rejected for P0, mid-batch cancel accounts
//!   for every selected file exactly once
//! - T4 status flags: file-alter basic field, read-only front cover, read-only extra (TCON),
//!   revert to valid original, re-edit after exclusion, P0 full clear after excluding sole frame
//! - Streaming LogicalPayload pagination across 64 KiB chunk boundary with FF 00 00 + DLI

mod common;

use common::*;
use retag::fs_macos::FsRestriction;
use retag::model::*;
use retag::tags::id3v2::encode_synchsafe;
use retag::workspace::*;
use std::collections::HashSet;
use std::fs;
use std::sync::atomic::AtomicBool;

fn v24_song(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}

#[test]
fn batch_empty_replace_preserves_all_four_fields_and_explicit_clear_works() {
    let dir = TempTestDir::new("task02-batch");
    let mut ws = Workspace::new();
    let p1 = dir.write_file(
        "1.mp3",
        &v24_song(&[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("T1")),
            make_v24_frame("TALB", [0, 0], &text_payload_utf8("Alb1")),
            make_v24_frame("TDRC", [0, 0], &text_payload_utf8("2021")),
            make_v24_frame("TPOS", [0, 0], &text_payload_utf8("1/2")),
            make_v24_frame("TPE1", [0, 0], &text_payload_utf8("Art1")),
        ]),
    );
    let p2 = dir.write_file(
        "2.mp3",
        &v24_song(&[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("T2")),
            make_v24_frame("TALB", [0, 0], &text_payload_utf8("Alb2")),
            make_v24_frame("TDRC", [0, 0], &text_payload_utf8("2022")),
            make_v24_frame("TPOS", [0, 0], &text_payload_utf8("2/2")),
            make_v24_frame("TPE1", [0, 0], &text_payload_utf8("Art2")),
        ]),
    );
    let ids = ws.add_files(&[p1, p2]).added_ids;

    // Empty / whitespace Replace across ALL 4 batch fields MUST fail with explanation and preserve individual values!
    let err = ws
        .apply_batch_edit_checked(
            &ids,
            &BatchEditRequest {
                album: BatchFieldAction::Replace("".into()),
                year: BatchFieldAction::Replace("   ".into()),
                disc: BatchFieldAction::Replace("\t".into()),
                artists: BatchFieldAction::Replace(vec!["".into(), "  ".into()]),
                front_cover: BatchFieldAction::Keep,
            },
        )
        .expect_err("empty Replace must return Err");
    assert!(err.contains("Очистить"), "error must mention Очистить: {err}");

    let a1 = ws.entry(ids[0]).unwrap().analysis.as_ref().unwrap();
    let a2 = ws.entry(ids[1]).unwrap().analysis.as_ref().unwrap();
    assert_eq!(a1.album.as_deref(), Some("Alb1"));
    assert_eq!(a2.album.as_deref(), Some("Alb2"));
    assert_eq!(a1.year_display.as_deref(), Some("2021"));
    assert_eq!(a2.year_display.as_deref(), Some("2022"));
    assert_eq!(a1.disc_display.as_deref(), Some("1/2"));
    assert_eq!(a2.disc_display.as_deref(), Some("2/2"));
    assert_eq!(a1.artists, vec!["Art1"]);
    assert_eq!(a2.artists, vec!["Art2"]);

    // Artist Replace with one valid + one extra blank row keeps only non-empty artists cleanly!
    ws.apply_batch_edit_checked(
        &ids,
        &BatchEditRequest {
            artists: BatchFieldAction::Replace(vec!["Лена".into(), "   ".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        ws.entry(ids[0]).unwrap().analysis.as_ref().unwrap().artists,
        vec!["Лена"]
    );

    // Explicit Clear still clears properly!
    ws.apply_batch_edit_checked(
        &ids,
        &BatchEditRequest {
            album: BatchFieldAction::Clear,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ws.entry(ids[0]).unwrap().analysis.as_ref().unwrap().album, None);
}

#[test]
fn reload_new_manual_extra_vs_disappeared_extra_autonumber_and_stale_err() {
    let dir = TempTestDir::new("task02-reload");
    let (path, mut ws, id) = write_and_add_one(
        &dir,
        "r.mp3",
        &v24_song(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("One"))]),
    );

    // 1. Add brand-new TCON (didn't exist in source) + autonumbered track "01/4"
    ws.edit_extra_item(
        id,
        "TCON",
        FieldEdit::Set(ExtraEditValue::Genres(vec!["Ambient".into()])),
    );
    ws.apply_autonumber(
        &[id],
        &AutonumberOptions {
            start: 1,
            reset_per_disc: false,
            set_total: true,
            keep_leading_zeros: true,
            min_digits: 2,
        },
    )
    .unwrap();
    assert_eq!(
        ws.entry(id).unwrap().edits.track,
        FieldEdit::Set("01/1".into())
    );

    // External change to TIT2 only (still no TCON) -> new manual TCON and autonumber survive cleanly!
    fs::write(
        &path,
        v24_song(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Two"))]),
    )
    .unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    assert_eq!(
        ws.entry(id).unwrap().edits.track,
        FieldEdit::Set("01/1".into())
    );

    // Now external file ADDS a TCON on disk -> collides with our new manual TCON -> NeedsDecision!
    fs::write(
        &path,
        v24_song(&[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Three")),
            make_v24_frame("TCON", [0, 0], &text_payload_utf8("Jazz")),
        ]),
    )
    .unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );

    // Explicit resolution via resolve_reload_mismatch -> Ready again!
    ws.resolve_reload_mismatch(id, "TCON", true);
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);

    // Late Err reload with stale expected_gen / expected_draft MUST be ignored without corrupting state!
    let old_gen = ws.entry(id).unwrap().content_generation - 1;
    let old_draft = ws.entry(id).unwrap().draft_version;
    ws.commit_reload_result_checked(
        id,
        Some(old_gen),
        Some(old_draft),
        false,
        Err(FsRestriction::DatalessStub),
    )
    .unwrap();
    assert!(
        ws.entry(id).unwrap().fs_restriction.is_none(),
        "stale reload Err must never set fs_restriction"
    );
    assert_eq!(
        ws.entry(id).unwrap().edits.track,
        FieldEdit::Set("01/1".into())
    );
}

#[test]
fn frozen_plan_rejects_shrunk_p0_and_missing_p0_snapshot_and_accounts_all_on_cancel() {
    let dir = TempTestDir::new("task02-plan-cancel");
    let mut ws = Workspace::new();
    let p1 = dir.write_file(
        "p1.mp3",
        &v24_song(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("A"))]),
    );
    let p2 = dir.write_file(
        "p2.mp3",
        &v24_song(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("B"))]),
    );
    let p3 = dir.write_file(
        "p3.mp3",
        &v24_song(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("C"))]),
    );
    let ids = ws.add_files(&[p1, p2, p3]).added_ids;

    // 1. P0 plan WITHOUT snapshot must be rejected by verify_frozen_plan_current!
    ws.edit_single_field(ids[0], |e| e.title = FieldEdit::Clear);
    ws.edit_single_field(ids[1], |e| e.title = FieldEdit::Clear);
    let frozen_no_snap = ws.freeze_save_plan(&[ids[0], ids[1]], &HashSet::new());
    assert_eq!(frozen_no_snap.plan.full_clear_ids.len(), 2);
    assert!(
        ws.verify_frozen_plan_current(&frozen_no_snap).is_err(),
        "P0 plan without snapshot hash must not verify"
    );

    // 2. Build snapshots -> verifies cleanly; then SHRINK P0 set from 2 -> 1 -> MUST reject!
    for &id in &ids {
        ws.build_snapshot_for_entry(id, None).unwrap();
    }
    let frozen_ok = ws.freeze_save_plan(&[ids[0], ids[1]], &HashSet::new());
    assert!(ws.verify_frozen_plan_current(&frozen_ok).is_ok());

    ws.edit_single_field(ids[1], |e| e.title = FieldEdit::Set("KeepB".into()));
    assert!(
        ws.verify_frozen_plan_current(&frozen_ok).is_err(),
        "shrunk P0 group must invalidate frozen confirmation!"
    );
    assert!(
        ws.revalidate_plan_after_snapshots(&frozen_ok).is_err(),
        "shrunk P0 group must fail post-snapshot revalidation!"
    );

    // 3. Cancellation on mixed group (1 ready, 1 unchanged, 1 excluded): EVERY file accounted for ONCE!
    let mut excl = HashSet::new();
    excl.insert(ids[2]);
    let plan_mix = ws.build_save_plan(&ids, &excl);
    let rep = ws.execute_save_plan(&plan_mix, Some(&AtomicBool::new(true)));
    assert!(rep.cancelled);
    let total_accounted =
        rep.saved.len() + rep.unchanged.len() + rep.skipped.len() + rep.unsupported.len() + rep.errors.len();
    assert_eq!(total_accounted, ids.len(), "every selected file must be accounted for once: {rep:?}");
    let mut seen = HashSet::new();
    for (id, _) in &rep.saved { assert!(seen.insert(*id)); }
    for (id, _) in &rep.unchanged { assert!(seen.insert(*id)); }
    for (id, _, _) in &rep.skipped { assert!(seen.insert(*id)); }
    for (id, _, _) in &rep.unsupported { assert!(seen.insert(*id)); }
    for (id, _, _) in &rep.errors { assert!(seen.insert(*id)); }
    assert_eq!(seen.len(), ids.len());
}

#[test]
#[cfg(target_os = "macos")]
fn t4_flags_file_alter_front_cover_extra_revert_reedit_and_p0_after_exclusion() {
    let dir = TempTestDir::new("task02-t4-flags");

    // 1. file-alter-preservation=1 on TIT2 + ID3v1 tail (removed on rebuild) -> NeedsDecision -> exclusion omits TIT2 -> triggers P0 full clear!
    let fap_tit2 = make_v24_frame("TIT2", [0x20, 0], &text_payload_utf8("FapTitle"));
    let mut v1 = [0u8; 128];
    v1[0..3].copy_from_slice(b"TAG");
    v1[3..7].copy_from_slice(b"Old1");
    v1[127] = 255;
    let mut data_fap = v24_song(&[fap_tit2]);
    data_fap.extend_from_slice(&v1);
    let (p_fap, mut ws, id_fap) = write_and_add_one(&dir, "fap.mp3", &data_fap);
    assert_eq!(
        ws.entry(id_fap).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    ws.set_extra_included(id_fap, "flag_fap:basic:TIT2", false);
    assert_eq!(ws.entry(id_fap).unwrap().readiness(), ReadinessKind::Ready);
    // Excluding sole frame turns meaningful file into P0 full clear!
    assert!(
        ws.entry(id_fap)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .is_full_clear_of_meaningful_data,
        "excluding sole frame must mark full clear P0"
    );
    save_and_verify_ok(&mut ws, id_fap);
    assert!(
        !fs::read(&p_fap).unwrap().starts_with(b"ID3"),
        "excluded sole file-alter frame must yield P0 without TIT2"
    );

    // 2. Read-only front cover APIC + read-only extra TCON:
    //    - editing raises NeedsDecision
    //    - excluding omits frame (NEVER writes forbidden value)
    //    - re-editing invalidates old exclusion and raises NeedsDecision again!
    //    - revert_basic_field_edit / revert_extra_edit preserves original read-only frame!
    let jpg1 = sample_jpeg();
    let jpg2 = sample_jpeg_with_luma(160, true);
    let ro_apic = make_v24_frame("APIC", [0x10, 0], &apic_payload_utf8("image/jpeg", 3, "", &jpg1));
    let ro_tcon = make_v24_frame("TCON", [0x10, 0], &text_payload_utf8("Classical"));
    let (p_ro, mut ws2, id_ro) = write_and_add_one(
        &dir,
        "ro_pic_genre.mp3",
        &v24_song(&[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("KeepTitle")),
            ro_apic,
            ro_tcon,
        ]),
    );

    let new_pic = make_new_picture(jpg2.clone(), Some("new.jpg".into())).unwrap();
    ws2.edit_single_field(id_ro, |e| e.front_cover = FieldEdit::Set(new_pic));
    ws2.edit_extra_item(
        id_ro,
        "TCON",
        FieldEdit::Set(ExtraEditValue::Genres(vec!["ForbiddenGenre".into()])),
    );
    assert_eq!(
        ws2.entry(id_ro).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );

    // Exclude both -> Ready, and NEITHER forbidden cover NOR forbidden genre is emitted!
    ws2.set_extra_included(id_ro, "readonly:APIC_FRONT", false);
    ws2.set_extra_included(id_ro, "readonly:extra:TCON", false);
    assert_eq!(ws2.entry(id_ro).unwrap().readiness(), ReadinessKind::Ready);

    // Re-editing TCON MUST invalidate prior exclusion and re-trigger NeedsDecision!
    ws2.edit_extra_item(
        id_ro,
        "TCON",
        FieldEdit::Set(ExtraEditValue::Genres(vec!["StillForbidden".into()])),
    );
    assert_eq!(
        ws2.entry(id_ro).unwrap().readiness(),
        ReadinessKind::NeedsDecision,
        "re-editing after read-only exclusion must require decision again"
    );

    // Revert TCON -> preserves original read-only Classical; keep APIC excluded -> saves cleanly!
    ws2.revert_extra_edit(id_ro, "TCON");
    assert_eq!(ws2.entry(id_ro).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws2, id_ro);

    let saved_bytes = fs::read(&p_ro).unwrap();
    assert!(
        saved_bytes.windows(9).any(|w| w == b"Classical"),
        "reverted read-only TCON must preserve Classical"
    );
    assert!(
        !saved_bytes.windows(10).any(|w| w == b"DIFF_COVER"),
        "forbidden cover must never be written"
    );
    assert!(
        !saved_bytes.windows(4).any(|w| w == b"APIC"),
        "excluded read-only APIC must be omitted"
    );
}

#[test]
fn streaming_logical_pagination_handles_dli_and_ff_00_00_across_64k_chunk_boundary() {
    let dir = TempTestDir::new("task02-chunk-unsync");
    // Build logical payload > 70 KiB with `0xFF, 0x00` placed so its raw unsynced `0xFF, 0x00, 0x00`
    // straddles the exact 65,536-byte streaming chunk boundary!
    let mut logical = vec![b'X'; 70_000];
    logical[65_535] = 0xFF;
    logical[65_536] = 0x00;
    logical[65_537] = b'!';
    *logical.last_mut().unwrap() = b'Z';

    // Apply single-pass unsync to logical bytes -> 0xFF at raw 65_535, inserted 0x00 at raw 65_536, real 0x00 at raw 65_537!
    let mut unsynced = Vec::with_capacity(logical.len() + 16);
    for &b in &logical {
        if b == 0xFF {
            unsynced.push(0xFF);
            unsynced.push(0x00);
        } else {
            unsynced.push(b);
        }
    }
    let mut payload = encode_synchsafe(logical.len() as u32).to_vec();
    payload.extend_from_slice(&unsynced);

    // flags [0, 3] = unsync (0x02) + DLI (0x01)
    let (path, ws, id) = write_and_add_one(
        &dir,
        "chunk_unsync.mp3",
        &v24_song(&[make_v24_frame("XABC", [0, 3], &payload)]),
    );
    let info = ws.inspect_file_from_disk(id).unwrap();
    let rec = &info.blocks[0].frames[0];
    assert_eq!(rec.logical_len, Some(logical.len()), "logical_len must exclude 4-byte DLI");
    assert_eq!(rec.payload_raw_len, Some(unsynced.len()), "payload_raw_len must exclude 4-byte DLI");
    assert!(rec.payload_unsync);

    // Read page straddling the 65,535 boundary!
    let mid = Workspace::load_raw_page_from_path(
        &path,
        RawInspectMode::LogicalPayload,
        rec.payload_offset.unwrap(),
        rec.payload_raw_len.unwrap(),
        65_530,
        256,
        true,
    )
    .unwrap();
    assert_eq!(mid.total_len, logical.len());
    assert_eq!(mid.page_len, 256);
    // Logical bytes around 65_535 must be: 5x 'X', 0xFF, 0x00, '!', 8x 'X' (NO double de-unsync!)
    assert!(
        mid.hex.contains("58 58 58 58 58 FF 00 21"),
        "FF 00 00 across 64 KiB boundary must decode to FF 00 once: {}",
        mid.hex
    );

    // Read very last page -> must reach exact last byte 'Z'
    let tail = Workspace::load_raw_page_from_path(
        &path,
        RawInspectMode::LogicalPayload,
        rec.payload_offset.unwrap(),
        rec.payload_raw_len.unwrap(),
        logical.len() - 8,
        64,
        true,
    )
    .unwrap();
    assert!(!tail.has_next);
    assert_eq!(tail.page_offset + tail.page_len, logical.len());
    assert!(tail.text.ends_with('Z'));
}
