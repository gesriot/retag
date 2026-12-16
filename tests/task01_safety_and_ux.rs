//! Comprehensive integration tests for Task 01 (retag-01.md):
//! - T8 FinderInfo + ResourceFork + ACL + crtime + live Finder-tag-only update + post-replace rollback
//! - Late symlink / hardlink rejection + non-materializing cover reader checks
//! - Generation & draft-version races, frozen-plan invalidation, edits blocked during Saving
//! - Untouched multi-value TIT2/TALB preservation, date edge cases, autonumber overflow
//! - Paginated raw inspector (>2 MiB + unsync RawDiskBytes vs LogicalPayload)
//! - Unified Finder drop / mixed add pipeline (folder + file inside, 990+11 vs 990+10+dups)
//! - Mandatory T9 scenarios (100 typical, 95 ready + 5 not-ready, 0 ready needing decision,
//!   13/12 autonumber error, full-clear cancel, partial save + close blocked, Unchanged -> close/remove)

mod common;

use common::*;
use retag::fs_macos::*;
use retag::model::*;
use retag::tags::writer::{OutputFrame, serialize_id3v24, verify_written_temp_file_full};
use retag::workspace::*;
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[cfg(target_os = "macos")]
fn set_xattr_checked(p: &std::path::Path, name: &str, val: &[u8]) {
    let cname = std::ffi::CString::new(name).unwrap();
    let cpath = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    let rc = unsafe {
        libc::setxattr(
            cpath.as_ptr(),
            cname.as_ptr(),
            val.as_ptr() as *const libc::c_void,
            val.len(),
            0,
            0,
        )
    };
    assert_eq!(
        rc,
        0,
        "setxattr({name}) failed: {}",
        std::io::Error::last_os_error()
    );
}

#[cfg(target_os = "macos")]
fn get_xattr_checked(p: &std::path::Path, name: &str) -> Vec<u8> {
    let cname = std::ffi::CString::new(name).unwrap();
    let cpath = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    let len = unsafe { libc::getxattr(cpath.as_ptr(), cname.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
    assert!(len >= 0, "missing xattr {name} on {}", p.display());
    let mut buf = vec![0u8; len as usize];
    let r = unsafe {
        libc::getxattr(
            cpath.as_ptr(),
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
            0,
            0,
        )
    };
    assert_eq!(r, len);
    buf
}

#[test]
#[cfg(target_os = "macos")]
fn t8_finderinfo_resourcefork_live_finder_tag_and_post_replace_rollback() {
    let dir = TempTestDir::new("task01-t8-rollback");
    let mut data = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Original"))],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());
    let p = dir.write_file("t8_full.mp3", &data);

    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(Command::new("/usr/bin/touch")
        .args(["-t", "202103041230", p.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    let orig_crtime = get_crtime(&p).unwrap();

    // Set FinderInfo (32 bytes), ResourceFork, Finder tag, Spotlight comment
    let mut finder_info = [0u8; 32];
    finder_info[0..4].copy_from_slice(b"MPG3");
    finder_info[4..8].copy_from_slice(b"hook");
    finder_info[9] = 0x0C; // green label bit in FinderInfo
    set_xattr_checked(&p, "com.apple.FinderInfo", &finder_info);
    let rfork = b"RESFORK-PAYLOAD-1234567890-RETAG-TEST";
    set_xattr_checked(&p, "com.apple.ResourceFork", rfork);
    set_xattr_checked(&p, "com.apple.metadata:_kMDItemUserTags", b"tag-v1");
    set_xattr_checked(&p, "com.apple.metadata:kMDItemFinderComment", b"comment-v1");
    assert!(Command::new("/bin/chmod")
        .args(["+a", "everyone allow read,readattr", p.to_str().unwrap()])
        .status()
        .unwrap()
        .success());

    // Index & snapshot BEFORE changing ONLY Finder tag
    let mut ws = Workspace::new();
    let id = ws.add_files(&[p.clone()]).added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();

    // Update ONLY Finder tag xattr externally (MP3 bytes & mtime stay identical)
    set_xattr_checked(&p, "com.apple.metadata:_kMDItemUserTags", b"tag-v2-live");

    // Edit and save -> MUST succeed AND preserve live updated Finder tag + FinderInfo + ResourceFork + ACL + crtime!
    ws.edit_single_field(id, |ed| ed.title = FieldEdit::Set("Updated".into()));
    save_and_verify_ok(&mut ws, id);

    assert_eq!(get_xattr_checked(&p, "com.apple.FinderInfo"), finder_info);
    assert_eq!(get_xattr_checked(&p, "com.apple.ResourceFork"), rfork);
    assert_eq!(
        get_xattr_checked(&p, "com.apple.metadata:_kMDItemUserTags"),
        b"tag-v2-live"
    );
    assert_eq!(
        get_xattr_checked(&p, "com.apple.metadata:kMDItemFinderComment"),
        b"comment-v1"
    );
    assert_eq!(get_crtime(&p).unwrap().tv_sec, orig_crtime.tv_sec);
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let ls_out = Command::new("/bin/ls")
        .args(["-le", p.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&ls_out.stdout).contains("everyone allow read,readattr"));

    // Now test POST-REPLACE failure rollback (simulated post-replace re-read failure)!
    let bytes_before_rollback = read_file_bytes(&p);
    let snap_before = ws.entry(id).unwrap().snapshot.clone().unwrap();
    let serialized = serialize_id3v24(
        &[OutputFrame::Text {
            id: "TIT2".into(),
            values: vec!["WillRollback".into()],
            status_flags: Default::default(),
        }],
        None,
    )
    .unwrap();

    let err = safe_replace_file_with_post_hook(
        &p,
        &snap_before,
        &serialized.bytes,
        |tmp, _tag, plen, psha| {
            verify_written_temp_file_full(
                tmp,
                &serialized.bytes,
                plen,
                Some(psha),
                &serialized.opaque_checks,
            )
        },
        |_live_path, _scanned| Err("simulated post-replace read error".into()),
    )
    .expect_err("post-replace hook error must fail save and restore backup");
    let err_msg = format!("{err:?}");
    assert!(
        err_msg.contains("simulated post-replace read error")
            || err_msg.contains("восстановлен"),
        "unexpected err: {err_msg}"
    );

    // Original file bytes, crtime, FinderInfo, ResourceFork, Finder tags, and ACL must be 100% restored!
    assert_eq!(read_file_bytes(&p), bytes_before_rollback);
    assert_eq!(get_xattr_checked(&p, "com.apple.FinderInfo"), finder_info);
    assert_eq!(get_xattr_checked(&p, "com.apple.ResourceFork"), rfork);
    assert_eq!(
        get_xattr_checked(&p, "com.apple.metadata:_kMDItemUserTags"),
        b"tag-v2-live"
    );
    assert_eq!(get_crtime(&p).unwrap().tv_sec, orig_crtime.tv_sec);
    let ls_after = Command::new("/bin/ls")
        .args(["-le", p.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&ls_after.stdout).contains("everyone allow read,readattr"));

    // No stray .retag-bak-* or .retag-tmp-* files left in directory!
    let leftover: Vec<String> = std::fs::read_dir(&dir.path)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".retag-"))
        .collect();
    assert!(
        leftover.is_empty(),
        "leftover temp/backup files: {leftover:?}"
    );
}

#[test]
#[cfg(target_os = "macos")]
fn late_symlink_hardlink_and_cover_no_materialize_guards() {
    let dir = TempTestDir::new("task01-late-links");
    let mut data = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Base"))],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    // 1. Late hardlink added after snapshot -> save MUST refuse and keep file untouched!
    let p_hl = dir.write_file("hl_target.mp3", &data);
    let mut ws = Workspace::new();
    let id_hl = ws.add_files(&[p_hl.clone()]).added_ids[0];
    ws.build_snapshot_for_entry(id_hl, None).unwrap();
    ws.edit_single_field(id_hl, |ed| ed.title = FieldEdit::Set("Changed".into()));
    let alias = dir.path.join("hardlink_alias.mp3");
    std::fs::hard_link(&p_hl, &alias).unwrap();
    let plan_hl = ws.build_save_plan(&[id_hl], &HashSet::new());
    let rep = ws.execute_save_plan(&plan_hl, None);
    assert!(rep.saved.is_empty(), "must not save hardlinked file");
    assert!(!rep.unsupported.is_empty() || !rep.errors.is_empty());
    assert_eq!(read_file_bytes(&p_hl), data);
    std::fs::remove_file(&alias).unwrap();

    // 2. Late symlink replacement after snapshot -> save MUST refuse and keep target untouched!
    let p_sym = dir.write_file("sym_target.mp3", &data);
    let p_real = dir.write_file("real_other.mp3", &data);
    let id_sym = ws.add_files(&[p_sym.clone()]).added_ids[0];
    ws.build_snapshot_for_entry(id_sym, None).unwrap();
    ws.edit_single_field(id_sym, |ed| ed.title = FieldEdit::Set("Changed".into()));
    std::fs::remove_file(&p_sym).unwrap();
    std::os::unix::fs::symlink(&p_real, &p_sym).unwrap();
    let plan_sym = ws.build_save_plan(&[id_sym], &HashSet::new());
    let rep2 = ws.execute_save_plan(&plan_sym, None);
    assert!(rep2.saved.is_empty(), "must not save through late symlink");
    assert!(!rep2.unsupported.is_empty() || !rep2.errors.is_empty());
    assert_eq!(read_file_bytes(&p_real), data);

    // 3. read_file_bytes_no_materialize refuses symlinks cleanly!
    let img_real = dir.write_file(
        "cover.jpg",
        &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F'],
    );
    let img_sym = dir.path.join("cover_link.jpg");
    std::os::unix::fs::symlink(&img_real, &img_sym).unwrap();
    assert!(matches!(
        read_file_bytes_no_materialize(&img_sym, Some(1024 * 1024)),
        Err(FsRestriction::Symlink)
    ));
    assert!(read_file_bytes_no_materialize(&img_real, Some(1024 * 1024)).is_ok());
}

#[test]
#[cfg(target_os = "macos")]
fn generation_races_frozen_plan_invalidation_and_draft_version_safety() {
    let dir = TempTestDir::new("task01-gen-draft");
    let mut data = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Alpha"))],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());
    let p = dir.write_file("race.mp3", &data);

    let mut ws = Workspace::new();
    let id = ws.add_files(&[p.clone()]).added_ids[0];
    let gen1 = ws.entry(id).unwrap().content_generation;
    let sc1 = ws.entry(id).unwrap().scanned.as_ref().unwrap();
    let snap1 = compute_file_snapshot(&p, sc1.preserved_start, sc1.preserved_len, None).unwrap();

    // Reload bumps generation to gen2; stale snapshot for gen1 MUST be ignored!
    ws.reload_discard_edits(id).unwrap();
    let gen2 = ws.entry(id).unwrap().content_generation;
    assert!(gen2 > gen1);
    ws.entry_mut(id).unwrap().snapshot = None;
    ws.apply_background_snapshot_for_gen(id, gen1, Ok(snap1.clone()));
    assert!(
        ws.entry(id).unwrap().snapshot.is_none(),
        "stale generation snapshot must be ignored"
    );

    // Valid generation applies cleanly
    ws.apply_background_snapshot_for_gen(id, gen2, Ok(snap1));
    assert!(ws.entry(id).unwrap().snapshot.is_some());

    // Clear title -> becomes P0 full-clear plan
    ws.edit_single_field(id, |ed| ed.title = FieldEdit::Clear);
    let frozen = ws.freeze_save_plan(&[id], &HashSet::new());
    assert_eq!(frozen.plan.full_clear_ids, vec![id]);
    assert!(ws.verify_frozen_plan_current(&frozen).is_ok());

    // Any edit invalidates the frozen plan (e.g. one-time full-clear confirmation)!
    ws.edit_single_field(id, |ed| ed.album = FieldEdit::Set("Now Not Empty".into()));
    assert!(
        ws.verify_frozen_plan_current(&frozen).is_err(),
        "frozen plan must become invalid after draft edit"
    );

    // Prepare save job, then verify edits are blocked while Saving!
    let frozen2 = ws.freeze_save_plan(&[id], &HashSet::new());
    let job = ws
        .prepare_save_job(id, frozen2.targets.get(&id))
        .expect("prepare_save_job");
    assert!(ws.is_saving(id));
    let draft_before = ws.entry(id).unwrap().draft_version;
    ws.edit_single_field(id, |ed| ed.title = FieldEdit::Set("BlockedDuringSave".into()));
    assert_eq!(
        ws.entry(id).unwrap().draft_version,
        draft_before,
        "edits must be refused while entry is Saving"
    );
    let exec = Workspace::execute_prepared_save_job(job);
    let outcome = ws.commit_save_result(exec);
    assert!(matches!(outcome, SaveOneOutcome::Saved));
    assert!(!ws.is_saving(id));
    assert!(!ws.entry(id).unwrap().has_unsaved_changes());
}

#[test]
#[cfg(target_os = "macos")]
fn untouched_multivalue_count_date_edges_autonumber_overflow_and_paginated_raw() {
    let dir = TempTestDir::new("task01-edges");
    // 1. Multi-value TIT2 and TALB (2 values each) + edit only Artist -> TIT2 & TALB MUST preserve 2 values!
    let mut tit2_payload = vec![0x03];
    tit2_payload.extend_from_slice(b"Part One\0Part Two");
    let mut talb_payload = vec![0x03];
    talb_payload.extend_from_slice(b"Disc A\0Disc B");
    let mut data = make_v24_tag(
        &[
            make_v24_frame("TIT2", [0, 0], &tit2_payload),
            make_v24_frame("TALB", [0, 0], &talb_payload),
        ],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());
    let p_mv = dir.write_file("multivalue.mp3", &data);

    let mut ws = Workspace::new();
    let id = ws.add_files(&[p_mv.clone()]).added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();
    ws.edit_single_field(id, |ed| ed.artists = FieldEdit::Set(vec!["Artist".into()]));
    save_and_verify_ok(&mut ws, id);

    let mut f_mv = std::fs::File::open(&p_mv).unwrap();
    let scanned = retag::tags::scan_mp3_file(&mut f_mv).unwrap();
    let frames = &scanned.id3v2_blocks[0].frames;
    let tit2 = frames.iter().find(|f| f.original_id == "TIT2").unwrap();
    let talb = frames.iter().find(|f| f.original_id == "TALB").unwrap();
    match &tit2.content {
        retag::tags::id3v2::ParsedFrameContent::Text { values, .. } => {
            assert_eq!(values.len(), 2, "untouched TIT2 must keep 2 values");
            assert_eq!(values[0].decoded_initial, "Part One");
            assert_eq!(values[1].decoded_initial, "Part Two");
        }
        other => panic!("unexpected TIT2: {other:?}"),
    }
    match &talb.content {
        retag::tags::id3v2::ParsedFrameContent::Text { values, .. } => {
            assert_eq!(values.len(), 2, "untouched TALB must keep 2 values");
            assert_eq!(values[0].decoded_initial, "Disc A");
            assert_eq!(values[1].decoded_initial, "Disc B");
        }
        other => panic!("unexpected TALB: {other:?}"),
    }

    // 2. Date parsing edge cases (no panic on Cyrillic / partial ISO time)
    assert!(DateValue::parse_iso("202я").is_err());
    assert!(DateValue::parse_iso("2020-01-01T12:").is_err());
    assert!(DateValue::parse_iso("2020-01-01T12:3").is_err());
    assert!(DateValue::parse_iso("2020-01-01T12:34:5").is_err());
    assert!(DateValue::parse_iso("2024-05-06T07:08:09").is_ok());

    // 3. Autonumber u32 overflow check -> graceful Err, never panics!
    let p2 = dir.write_file("ovf2.mp3", &data);
    let id2 = ws.add_files(&[p2]).added_ids[0];
    let ovf_err = ws.apply_autonumber(
        &[id, id2],
        &AutonumberOptions {
            start: u32::MAX,
            reset_per_disc: false,
            set_total: false,
            keep_leading_zeros: true,
            min_digits: 1,
        },
    );
    assert!(ovf_err.is_err(), "u32::MAX + 1 autonumber must return Err");

    // 4. Paginated raw inspector: >2 MiB frame AND unsync frame (RawDiskBytes vs LogicalPayload)
    let mut big_payload = vec![0x00, 0x00, 0x00, 0x00]; // GEOB header (enc=0, empty mime, fname, desc)
    // Add 0xFF 0x00 sequence early so unsync differs from raw!
    big_payload.extend_from_slice(&[0xFF, 0x00, 0xAA, 0xBB]);
    big_payload.resize(2_300_000, b'A');
    *big_payload.last_mut().unwrap() = b'Z';
    let mut raw_unsync_payload = Vec::with_capacity(big_payload.len() + 16);
    for &b in &big_payload {
        if b == 0xFF {
            raw_unsync_payload.push(0xFF);
            raw_unsync_payload.push(0x00);
        } else {
            raw_unsync_payload.push(b);
        }
    }
    let big_frame = make_v24_frame("GEOB", [0x00, 0x02], &raw_unsync_payload);
    let mut big_mp3 = make_v24_tag(&[big_frame], false, false, false, 0);
    big_mp3.extend_from_slice(&sample_mp3_audio());
    let p_big = dir.write_file("big_unsync.mp3", &big_mp3);

    let insp = Workspace::inspect_path_from_disk(&p_big, "big_unsync.mp3", big_mp3.len() as u64)
        .expect("inspect disk");
    let geob_rec = insp.blocks[0]
        .frames
        .iter()
        .find(|f| f.id == "GEOB")
        .expect("GEOB record");
    assert!(geob_rec.payload_unsync);
    let pay_off = geob_rec.payload_offset.expect("payload_offset");
    let pay_raw_len = geob_rec.payload_raw_len.expect("payload_raw_len");
    let pay_log_len = geob_rec.logical_len.expect("logical_len");
    assert_eq!(pay_raw_len, raw_unsync_payload.len());
    assert_eq!(pay_log_len, big_payload.len());
    assert_ne!(pay_raw_len, pay_log_len);

    // Page 0 of RawDiskBytes vs LogicalPayload MUST differ (raw has 0xFF 0x00 0x00, logical has 0xFF 0x00)
    let raw_p0 = Workspace::load_raw_page_from_path(
        &p_big,
        RawInspectMode::RawDiskBytes,
        pay_off,
        pay_raw_len,
        0,
        4096,
        true,
    )
    .unwrap();
    let log_p0 = Workspace::load_raw_page_from_path(
        &p_big,
        RawInspectMode::LogicalPayload,
        pay_off,
        pay_raw_len,
        0,
        4096,
        true,
    )
    .unwrap();
    assert_eq!(raw_p0.total_len, raw_unsync_payload.len());
    assert_eq!(log_p0.total_len, big_payload.len());
    assert_ne!(raw_p0.hex, log_p0.hex);

    // Last page of BOTH modes MUST reach exact last byte 'Z' (0x5A) beyond 2 MiB!
    let last_raw_off = raw_p0.total_len.saturating_sub(64);
    let raw_last = Workspace::load_raw_page_from_path(
        &p_big,
        RawInspectMode::RawDiskBytes,
        pay_off,
        pay_raw_len,
        last_raw_off,
        64,
        true,
    )
    .unwrap();
    assert!(!raw_last.has_next);
    assert_eq!(raw_last.page_offset + raw_last.page_len, raw_last.total_len);
    assert!(raw_last.text.ends_with('Z'));

    let last_log_off = log_p0.total_len.saturating_sub(64);
    let log_last = Workspace::load_raw_page_from_path(
        &p_big,
        RawInspectMode::LogicalPayload,
        pay_off,
        pay_raw_len,
        last_log_off,
        64,
        true,
    )
    .unwrap();
    assert!(!log_last.has_next);
    assert_eq!(log_last.page_offset + log_last.page_len, log_last.total_len);
    assert!(log_last.text.ends_with('Z'));
}

#[test]
#[cfg(target_os = "macos")]
fn mixed_drop_dedup_and_atomic_1000_limit_boundary() {
    let dir = TempTestDir::new("task01-drop-limit");
    let audio = sample_mp3_audio();

    // 1. Mixed drop containing a folder AND a file already inside that folder!
    let sub = dir.path.join("album");
    std::fs::create_dir(&sub).unwrap();
    let f1 = sub.join("01.MP3"); // uppercase extension must be accepted!
    let f2 = sub.join("02.mp3");
    let f3 = sub.join("notes.txt");
    std::fs::write(&f1, &audio).unwrap();
    std::fs::write(&f2, &audio).unwrap();
    std::fs::write(&f3, b"not audio").unwrap();

    let mut ws = Workspace::new();
    let rep = ws.add_mixed_paths(&[sub.clone(), f1.clone()], false);
    assert_eq!(rep.added_ids.len(), 2, "must add 01.MP3 and 02.mp3 once");
    assert_eq!(
        rep.duplicates_skipped, 1,
        "f1 duplicate must be deduplicated by (dev, ino)"
    );
    assert!(!rep.limit_exceeded);

    // 2. Atomic 1,000 limit: 990 + 11 cancels completely; 990 + 10 + duplicates succeeds (1,000)!
    let bulk_dir = dir.path.join("bulk");
    std::fs::create_dir(&bulk_dir).unwrap();
    let mut paths_990 = Vec::with_capacity(990);
    for i in 0..990 {
        let p = bulk_dir.join(format!("t_{i:04}.mp3"));
        std::fs::write(&p, &audio).unwrap();
        paths_990.push(p);
    }
    let mut paths_11 = Vec::with_capacity(11);
    for i in 990..1001 {
        let p = bulk_dir.join(format!("t_{i:04}.mp3"));
        std::fs::write(&p, &audio).unwrap();
        paths_11.push(p);
    }

    let mut ws_lim = Workspace::new();
    let r1 = ws_lim.add_mixed_paths(&paths_990, false);
    assert_eq!(r1.added_ids.len(), 990);
    assert_eq!(ws_lim.entries.len(), 990);

    // 990 + 11 -> MUST cancel atomically (workspace stays 990!)
    let r_over = ws_lim.add_mixed_paths(&paths_11, false);
    assert!(r_over.limit_exceeded, "990 + 11 must exceed 1000 limit");
    assert!(r_over.added_ids.is_empty());
    assert_eq!(ws_lim.entries.len(), 990, "atomic cancel must preserve 990");

    // 990 + 10 new + 5 already-present duplicates -> MUST succeed and become exactly 1,000!
    let mut mixed_10_plus_dups = paths_11[..10].to_vec();
    mixed_10_plus_dups.extend_from_slice(&paths_990[..5]);
    let r_ok = ws_lim.add_mixed_paths(&mixed_10_plus_dups, false);
    assert!(!r_ok.limit_exceeded, "990 + 10 + 5 dups must succeed");
    assert_eq!(r_ok.added_ids.len(), 10);
    assert_eq!(r_ok.duplicates_skipped, 5);
    assert_eq!(ws_lim.entries.len(), 1000);
}

#[test]
#[cfg(target_os = "macos")]
fn t9_mandatory_scenarios() {
    let dir = TempTestDir::new("task01-t9");
    let audio = sample_mp3_audio();

    // Helper: create clean ID3v2.4 UTF-8 MP3
    let make_clean = |name: &str, title: &str| {
        let mut d = make_v24_tag(
            &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8(title))],
            false,
            false,
            false,
            0,
        );
        d.extend_from_slice(&audio);
        dir.write_file(name, &d)
    };

    // Scenario A: 100 typical clean files -> batch album + autonumber -> saved without summary!
    let mut paths_100 = Vec::with_capacity(100);
    for i in 0..100 {
        paths_100.push(make_clean(&format!("s_{i:03}.mp3"), &format!("Song {i}")));
    }
    let mut ws = Workspace::new();
    let ids = ws.add_files(&paths_100).added_ids;
    assert_eq!(ids.len(), 100);
    for &id in &ids {
        ws.build_snapshot_for_entry(id, None).unwrap();
    }
    let mut batch = BatchEditRequest::default();
    batch.album = BatchFieldAction::Replace("Album 100".into());
    ws.apply_batch_edit(&ids, &batch);
    ws.apply_autonumber(
        &ids,
        &AutonumberOptions {
            start: 1,
            reset_per_disc: false,
            set_total: true,
            keep_leading_zeros: true,
            min_digits: 2,
        },
    )
    .unwrap();
    let plan100 = ws.build_save_plan(&ids, &HashSet::new());
    assert!(
        !plan100.requires_summary,
        "100 clean P4 files save in 1 click without summary"
    );
    assert_eq!(plan100.ready_to_write_ids.len(), 100);
    let rep100 = ws.execute_save_plan(&plan100, None);
    assert_eq!(rep100.saved.len(), 100);
    assert!(rep100.errors.is_empty());
    assert!(ws.unsaved_ids_in(None).is_empty());

    // Scenario B1: 95 ready + 5 manual input errors ("202я") -> per T10 spec, manual input errors
    // do NOT open Summary by themselves; saving writes 95, skips 5, keeps 5 drafts, and blocks close!
    let mut b2 = BatchEditRequest::default();
    b2.album = BatchFieldAction::Replace("Album 95".into());
    ws.apply_batch_edit(&ids, &b2);
    for &bad_id in &ids[95..100] {
        ws.edit_single_field(bad_id, |ed| ed.year = FieldEdit::Set("202я".into()));
    }
    let plan95 = ws.build_save_plan(&ids, &HashSet::new());
    assert!(
        !plan95.requires_summary,
        "manual input errors alone do not open Summary per T10"
    );
    assert_eq!(plan95.ready_to_write_ids.len(), 95);
    assert_eq!(plan95.not_ready_ids.len(), 5);

    let rep95 = ws.execute_save_plan(&plan95, None);
    assert_eq!(rep95.saved.len(), 95);
    assert_eq!(rep95.skipped.len(), 5);
    // Partial save -> close MUST remain blocked because 5 files still have unsaved edits!
    let remaining_unsaved = ws.unsaved_ids_in(None);
    assert_eq!(remaining_unsaved.len(), 5);
    for &bad_id in &ids[95..100] {
        assert!(remaining_unsaved.contains(&bad_id));
        assert_eq!(
            ws.entry(bad_id).unwrap().edits.year,
            FieldEdit::Set("202я".into())
        );
    }

    // Scenario B2: 95 ready + 5 needing source decision (ambiguous CP1251/Latin-1) -> DOES require Summary!
    let mut amb_frame = vec![0x00]; // ISO-8859-1 / CP1251 ambiguous Cyrillic
    amb_frame.extend_from_slice(&[0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]); // "Привет" in CP1251
    let mut amb_data = make_v23_tag(&[make_v23_frame("TIT2", [0, 0], &amb_frame)], false, false, 0);
    amb_data.extend_from_slice(&audio);
    let mut amb_ids = Vec::new();
    for j in 0..5 {
        let p_a = dir.write_file(&format!("amb_{j}.mp3"), &amb_data);
        let aid = ws.add_files(&[p_a]).added_ids[0];
        ws.build_snapshot_for_entry(aid, None).unwrap();
        amb_ids.push(aid);
    }
    let mut mix95_5: Vec<u64> = ids[0..95].to_vec();
    mix95_5.extend_from_slice(&amb_ids);
    let mut b3 = BatchEditRequest::default();
    b3.album = BatchFieldAction::Replace("Album Mix".into());
    ws.apply_batch_edit(&ids[0..95], &b3);
    let plan_mix = ws.build_save_plan(&mix95_5, &HashSet::new());
    assert!(
        plan_mix.requires_summary,
        "95 ready + 5 needing source decision requires Summary"
    );
    assert_eq!(plan_mix.ready_to_write_ids.len(), 95);
    assert_eq!(plan_mix.not_ready_ids.len(), 5);
    let rep_mix = ws.execute_save_plan(&plan_mix, None);
    assert_eq!(rep_mix.saved.len(), 95);
    assert_eq!(rep_mix.skipped.len(), 5);

    // Scenario C: Invalid 13/12 track error on 1 file doesn't block saving valid sibling
    ws.edit_single_field(ids[95], |ed| {
        ed.year = FieldEdit::Clear;
        ed.track = FieldEdit::Set("13/12".into());
    });
    assert_eq!(ws.entry(ids[95]).unwrap().readiness(), ReadinessKind::InputError);
    ws.edit_single_field(ids[96], |ed| ed.year = FieldEdit::Set("2025".into()));
    let plan_c = ws.build_save_plan(&[ids[95], ids[96]], &HashSet::new());
    let rep_c = ws.execute_save_plan(&plan_c, None);
    assert_eq!(rep_c.saved.len(), 1);
    assert_eq!(rep_c.saved[0].0, ids[96]);
    assert_eq!(rep_c.skipped.len(), 1);
    assert_eq!(rep_c.skipped[0].0, ids[95]);

    // Scenario D: 0 ready needing decision -> summary required, 0 writes!
    let id_amb = amb_ids[0];
    let plan0 = ws.build_save_plan(&[id_amb], &HashSet::new());
    assert!(
        plan0.requires_summary,
        "0 ready with NeedsDecision still requires summary"
    );
    assert!(plan0.ready_to_write_ids.is_empty());
    assert_eq!(plan0.not_ready_ids, vec![id_amb]);

    // Scenario E: Full-clear cancel preserves drafts!
    let id_fc = ids[0];
    ws.edit_single_field(id_fc, |ed| {
        ed.title = FieldEdit::Clear;
        ed.album = FieldEdit::Clear;
        ed.track = FieldEdit::Clear;
    });
    let frozen_fc = ws.freeze_save_plan(&[id_fc], &HashSet::new());
    assert_eq!(frozen_fc.plan.full_clear_ids, vec![id_fc]);
    // Cancelling full clear (do NOT execute plan) leaves draft intact and writes nothing!
    assert!(ws.entry(id_fc).unwrap().has_unsaved_changes());

    // Scenario F: Unchanged file has 0 unsaved edits -> close/remove can continue!
    let id_unch = ids[1];
    assert!(!ws.entry(id_unch).unwrap().has_unsaved_changes());
    let plan_unch = ws.build_save_plan(&[id_unch], &HashSet::new());
    let rep_unch = ws.execute_save_plan(&plan_unch, None);
    assert_eq!(rep_unch.unchanged.len(), 1);
    assert!(ws.unsaved_ids_in(Some(&[id_unch])).is_empty());
}
