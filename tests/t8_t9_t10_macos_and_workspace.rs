//! Integration tests for T8 (real macOS APFS attributes, ACLs, birth time, symlinks,
//! hardlinks, external modification & reload), T9 (workspace UI/list/batch/100-file group),
//! and T10 (3-axis state machine & unified save plan).

mod common;

use common::*;
use retag::model::*;
use retag::workspace::*;
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
#[cfg(target_os = "macos")]
fn t8_macos_apfs_safe_replace_preserves_crtime_mode_acl_finder_tags_xattrs_and_updates_mtime() {
    let dir = TempTestDir::new("macos-apfs-meta");
    let mut data = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Before"))],
        false,
        false,
        false,
        256, // T9: even with large padding, NEVER in-place write — always temp + safe replace!
    );
    data.extend_from_slice(&sample_mp3_audio());
    let p = dir.write_file("meta_test.mp3", &data);

    // 1. Set POSIX permissions to 0o640
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();

    // 2. Set custom birth time (crtime) AND older mtime using macOS `touch -t` (2020-01-15 10:00)
    let st = Command::new("/usr/bin/touch")
        .args(["-t", "202001151000", p.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(st.success());
    let orig_crtime = retag::fs_macos::get_crtime(&p).unwrap();
    let orig_mtime = std::fs::metadata(&p).unwrap().modified().unwrap();

    // 3. Set Finder tags, Spotlight comment, FinderInfo, quarantine, and custom user xattr
    let set_xattr = |name: &str, val: &[u8]| {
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
        assert_eq!(rc, 0, "failed to set xattr {name}: {}", std::io::Error::last_os_error());
    };
    let finder_tag_plist = b"bplist00\xa1\x01_\x10\x05Green\x08\x0a\x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x12";
    set_xattr("com.apple.metadata:_kMDItemUserTags", finder_tag_plist);
    set_xattr("com.apple.metadata:kMDItemFinderComment", b"Test comment");
    set_xattr("com.apple.quarantine", b"0081;60000000;Safari;");
    set_xattr("user.retag.custom", b"custom-value-42");

    // 4. Add a real macOS ACL entry via `/bin/chmod +a` (non-blocking read ACL to verify ACL preservation!)
    let acl_status = Command::new("/bin/chmod")
        .args(["+a", "everyone allow read,readattr", p.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(acl_status.success(), "chmod +a failed");

    // Open in workspace, edit Title, save!
    let mut ws = Workspace::new();
    let rep = ws.add_files(&[p.clone()]);
    let id = rep.added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();

    // T8: Even if Finder tags / xattr change externally AFTER snapshot while MP3 bytes stay identical,
    // LIVE attributes must be preserved!
    set_xattr("user.retag.live_update", b"added-after-open");

    ws.edit_single_field(id, |ed| ed.title = FieldEdit::Set("After".into()));
    save_and_verify_ok(&mut ws, id);

    // Verify ALL attributes survived!
    let new_meta = std::fs::metadata(&p).unwrap();
    assert_eq!(new_meta.permissions().mode() & 0o777, 0o640);
    let new_crtime = retag::fs_macos::get_crtime(&p).unwrap();
    assert_eq!(new_crtime.tv_sec, orig_crtime.tv_sec, "creation time must be preserved");
    assert!(new_meta.modified().unwrap() > orig_mtime, "mtime must update after real write");

    let get_xattr = |name: &str| -> Vec<u8> {
        let cname = std::ffi::CString::new(name).unwrap();
        let cpath = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        let len = unsafe { libc::getxattr(cpath.as_ptr(), cname.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
        assert!(len >= 0, "missing xattr {name} after replace!");
        let mut buf = vec![0u8; len as usize];
        let r = unsafe { libc::getxattr(cpath.as_ptr(), cname.as_ptr(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0, 0) };
        assert_eq!(r, len);
        buf
    };
    assert_eq!(get_xattr("com.apple.metadata:_kMDItemUserTags"), finder_tag_plist);
    assert_eq!(get_xattr("com.apple.metadata:kMDItemFinderComment"), b"Test comment");
    assert_eq!(get_xattr("com.apple.quarantine"), b"0081;60000000;Safari;");
    assert_eq!(get_xattr("user.retag.custom"), b"custom-value-42");
    assert_eq!(get_xattr("user.retag.live_update"), b"added-after-open");

    // Verify ACL survived via `ls -le`
    let ls_out = Command::new("/bin/ls")
        .args(["-le", p.to_str().unwrap()])
        .output()
        .unwrap();
    let ls_txt = String::from_utf8_lossy(&ls_out.stdout);
    assert!(ls_txt.contains("everyone allow read,readattr"), "ACL lost after replace: {ls_txt}");

    // 5. Verify replacement failure (e.g. `everyone deny delete` ACL) leaves original & metadata completely intact!
    let deny_status = Command::new("/bin/chmod")
        .args(["+a", "everyone deny delete", p.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(deny_status.success());
    let bytes_before_fail = read_file_bytes(&p);
    ws.edit_single_field(id, |ed| ed.title = FieldEdit::Set("Should Fail".into()));
    let fail_plan = ws.build_save_plan(&[id], &HashSet::new());
    let fail_rep = ws.execute_save_plan(&fail_plan, None);
    assert_eq!(fail_rep.errors.len(), 1);
    assert!(fail_rep.saved.is_empty());
    assert_eq!(read_file_bytes(&p), bytes_before_fail, "original must remain intact on replace error");
    // T10: WriteError does NOT become InputError, draft is preserved!
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    assert_eq!(ws.entry(id).unwrap().status_badge().text, "Ошибка записи");
    assert_eq!(ws.entry(id).unwrap().analysis.as_ref().unwrap().title.as_deref(), Some("Should Fail"));

    // Task 02 §1.5: NO hidden .retag-tmp-* / .retag-bak-* files left behind after deny-delete failure,
    // AND original file still keeps its exact permissions & deny-delete ACL untouched!
    let leftover: Vec<String> = std::fs::read_dir(&dir.path)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".retag-"))
        .collect();
    assert!(
        leftover.is_empty(),
        "leftover staging/temp files after deny-delete failure: {leftover:?}"
    );
    let ls_fail = Command::new("/bin/ls")
        .args(["-le", p.to_str().unwrap()])
        .output()
        .unwrap();
    let ls_fail_txt = String::from_utf8_lossy(&ls_fail.stdout);
    assert!(
        ls_fail_txt.contains("everyone deny delete"),
        "original deny-delete ACL must remain untouched: {ls_fail_txt}"
    );
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o640);

    // Remove ACL so TempTestDir Drop cleans up cleanly
    let _ = Command::new("/bin/chmod")
        .args(["-N", p.to_str().unwrap()])
        .status();
}

#[test]
fn t8_unchanged_p4_does_not_rewrite_or_change_mtime() {
    let dir = TempTestDir::new("unchanged-mtime");
    let mut data = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Clean P4"))],
        false,
        false,
        false,
        128,
    );
    data.extend_from_slice(&sample_mp3_audio());
    let p = dir.write_file("clean.mp3", &data);
    let _ = Command::new("/usr/bin/touch")
        .args(["-t", "202105011200", p.to_str().unwrap()])
        .status();
    let mtime_before = std::fs::metadata(&p).unwrap().modified().unwrap();

    let mut ws = Workspace::new();
    let id = ws.add_files(&[p.clone()]).added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();

    let plan = ws.build_save_plan(&[id], &HashSet::new());
    assert!(!plan.requires_summary);
    assert!(plan.ready_to_write_ids.is_empty());
    assert_eq!(plan.unchanged_ids, vec![id]);

    let rep = ws.execute_save_plan(&plan, None);
    assert_eq!(rep.unchanged.len(), 1);
    assert!(rep.saved.is_empty());
    assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), mtime_before);
}

#[test]
fn t8_symlink_and_hardlink_rejected_including_late_hardlink_before_save() {
    let dir = TempTestDir::new("links");
    let mut data = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Target"))],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());
    let target = dir.write_file("real.mp3", &data);
    let sym = dir.path.join("link.mp3");
    std::os::unix::fs::symlink(&target, &sym).unwrap();

    // 1. Symlink rejected as Unsupported, target untouched
    let mut ws = Workspace::new();
    let rep = ws.add_files(&[sym.clone()]);
    assert_eq!(rep.added_ids.len(), 1);
    let sym_id = rep.added_ids[0];
    assert_eq!(ws.entry(sym_id).unwrap().readiness(), ReadinessKind::Unsupported);

    // 2. Hardlink created AFTER open and BEFORE save -> rejected at save time without breaking link!
    let h1 = dir.write_file("hard1.mp3", &data);
    let mut ws2 = Workspace::new();
    let h1_id = ws2.add_files(&[h1.clone()]).added_ids[0];
    ws2.build_snapshot_for_entry(h1_id, None).unwrap();
    ws2.edit_single_field(h1_id, |ed| ed.title = FieldEdit::Set("Changed".into()));

    let h2 = dir.path.join("hard2.mp3");
    std::fs::hard_link(&h1, &h2).unwrap();

    let plan = ws2.build_save_plan(&[h1_id], &HashSet::new());
    let srep = ws2.execute_save_plan(&plan, None);
    assert_eq!(srep.unsupported.len(), 1);
    assert_eq!(ws2.entry(h1_id).unwrap().readiness(), ReadinessKind::Unsupported);
    // Original content untouched & hardlink intact!
    assert_eq!(read_file_bytes(&h1), data);
    assert_eq!(read_file_bytes(&h2), data);
}

#[test]
fn t8_t9_external_modification_and_both_reload_modes() {
    let dir = TempTestDir::new("ext-mod");
    let mut orig = make_v24_tag(
        &[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Orig Title")),
            make_v24_frame("TALB", [0, 0], &text_payload_utf8("Orig Album")),
        ],
        false,
        false,
        false,
        0,
    );
    orig.extend_from_slice(&sample_mp3_audio());
    let (p, mut ws, id) = write_and_add_one(&dir, "ext.mp3", &orig);

    // User edits Title and runs autonumbering (sets track to "05")
    ws.edit_single_field(id, |ed| {
        ed.title = FieldEdit::Set("My Edited Title".into());
    });
    ws.apply_autonumber(
        &[id],
        &AutonumberOptions {
            start: 5,
            reset_per_disc: false,
            set_total: false,
            keep_leading_zeros: true,
            min_digits: 2,
        },
    )
    .unwrap();

    // External program modifies Album & Artist on disk!
    let mut ext = make_v24_tag(
        &[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("External Title")),
            make_v24_frame("TALB", [0, 0], &text_payload_utf8("External Album")),
            make_v24_frame("TPE1", [0, 0], &text_payload_utf8("External Artist")),
        ],
        false,
        false,
        false,
        0,
    );
    ext.extend_from_slice(&sample_mp3_audio());
    std::fs::write(&p, &ext).unwrap();

    // Attempt save -> ExternallyModified, skipped, external file NOT overwritten!
    let plan = ws.build_save_plan(&[id], &HashSet::new());
    let rep = ws.execute_save_plan(&plan, None);
    assert_eq!(rep.skipped.len(), 1);
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::ExternallyModified);
    assert_eq!(read_file_bytes(&p), ext);

    // Mode 1: "Перечитать и применить мои правки"
    ws.reload_reapply_edits(id).unwrap();
    let e = ws.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::Ready);
    let an = e.analysis.as_ref().unwrap();
    assert_eq!(an.title.as_deref(), Some("My Edited Title")); // Manual edit wins!
    assert_eq!(an.track_display.as_deref(), Some("05")); // Calculated track kept!
    assert_eq!(an.album.as_deref(), Some("External Album")); // Untouched field from new file!
    assert_eq!(an.artists, vec!["External Artist"]); // Untouched field from new file!
    save_and_verify_ok(&mut ws, id);

    // Mode 2: "Перечитать и отбросить мои правки"
    ws.edit_single_field(id, |ed| ed.album = FieldEdit::Set("Temp Draft".into()));
    ws.reload_discard_edits(id).unwrap();
    assert_eq!(ws.entry(id).unwrap().analysis.as_ref().unwrap().album.as_deref(), Some("External Album"));
    assert!(!ws.entry(id).unwrap().has_unsaved_changes());
}

#[test]
fn t9_limit_1000_atomic_and_dedup_and_folder_scan_and_sorting_and_autonumber() {
    let dir = TempTestDir::new("workspace-list");
    let audio = sample_mp3_audio();

    // 1. Folder scan: default non-recursive, recursive skips symlink dir, mixed extensions
    let f1 = dir.write_file("folder/a.mp3", &audio);
    let _f2 = dir.write_file("folder/B.MP3", &audio);
    let _not_mp3 = dir.write_file("folder/readme.txt", b"hello");
    let _zero_mp3 = dir.write_file("folder/empty.mp3", b"");
    let _sub_mp3 = dir.write_file("folder/sub/c.mp3", &audio);
    let ext_dir = dir.path.join("outside");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(ext_dir.join("d.mp3"), &audio).unwrap();
    std::os::unix::fs::symlink(&ext_dir, dir.path.join("folder/symdir")).unwrap();

    let mut ws = Workspace::new();
    let r1 = ws.add_folder(&dir.path.join("folder"), false);
    assert_eq!(r1.added_ids.len(), 2); // a.mp3 and B.MP3 only (not empty.mp3, not sub/c.mp3, not symdir/d.mp3!)
    assert!(r1.skipped.iter().any(|s| s.path.ends_with("empty.mp3")));

    // Adding same physical file again via different path spelling does NOT duplicate!
    let alt_spelling = dir.path.join("folder/./a.mp3");
    let r_dup = ws.add_files(&[alt_spelling, f1.clone()]);
    assert_eq!(r_dup.added_ids.len(), 0);
    assert_eq!(r_dup.duplicates_skipped, 2);

    // Recursive folder scan adds sub/c.mp3, skips duplicates, NEVER follows symdir!
    let r2 = ws.add_folder(&dir.path.join("folder"), true);
    assert_eq!(r2.added_ids.len(), 1);
    assert_eq!(ws.entries.len(), 3);
    assert!(!ws.entries.iter().any(|e| e.file_name == "d.mp3"));

    // 2. Stable numeric sorting (2, 02, 10) + manual Up/Down + autonumber with disc reset!
    let id0 = ws.entries[0].id;
    let id1 = ws.entries[1].id;
    let id2 = ws.entries[2].id;
    ws.edit_single_field(id0, |ed| {
        ed.track = FieldEdit::Set("10".into());
        ed.disc = FieldEdit::Set("2".into());
    });
    ws.edit_single_field(id1, |ed| {
        ed.track = FieldEdit::Set("2".into());
        ed.disc = FieldEdit::Set("1".into());
    });
    ws.edit_single_field(id2, |ed| {
        ed.track = FieldEdit::Set("02".into());
        ed.disc = FieldEdit::Clear;
    });

    ws.sort_by(SortColumn::Track, true);
    // 2 and 02 keep their relative order (id1 then id2), and 10 comes AFTER both!
    let order: Vec<u64> = ws.entries.iter().map(|e| e.id).collect();
    assert_eq!(order, vec![id1, id2, id0]);

    // Move [id2, id0] UP -> becomes [id2, id0, id1], switching to Manual mode!
    ws.move_selected(&[id2, id0], MoveDirection::Up);
    assert_eq!(ws.sort_mode, SortMode::Manual);
    let order2: Vec<u64> = ws.entries.iter().map(|e| e.id).collect();
    assert_eq!(order2, vec![id2, id0, id1]);

    // Autonumber with reset_per_disc + set_total + start=1
    ws.apply_autonumber(
        &order2,
        &AutonumberOptions {
            start: 1,
            reset_per_disc: true,
            set_total: true,
            keep_leading_zeros: false,
            min_digits: 1,
        },
    )
    .unwrap();
    // Each of the 3 files is in a distinct disc group (empty, disc 2, disc 1) -> all get 1/1!
    for id in order2 {
        assert_eq!(ws.entry(id).unwrap().analysis.as_ref().unwrap().track_display.as_deref(), Some("1/1"));
    }

    // Without reset_per_disc -> 1/3, 2/3, 3/3 in current visible order!
    let vis: Vec<u64> = ws.entries.iter().map(|e| e.id).collect();
    ws.apply_autonumber(
        &vis,
        &AutonumberOptions {
            start: 1,
            reset_per_disc: false,
            set_total: true,
            keep_leading_zeros: false,
            min_digits: 1,
        },
    )
    .unwrap();
    assert_eq!(ws.entry(vis[0]).unwrap().analysis.as_ref().unwrap().track_display.as_deref(), Some("1/3"));
    assert_eq!(ws.entry(vis[1]).unwrap().analysis.as_ref().unwrap().track_display.as_deref(), Some("2/3"));
    assert_eq!(ws.entry(vis[2]).unwrap().analysis.as_ref().unwrap().track_display.as_deref(), Some("3/3"));
}

#[test]
fn t9_limit_990_plus_11_cancels_atomically_and_990_plus_10_plus_dups_succeeds() {
    let dir = TempTestDir::new("limit-1000");
    let audio = sample_mp3_audio();
    let mut paths_990 = Vec::with_capacity(990);
    for i in 0..990 {
        paths_990.push(dir.write_file(&format!("f_{i:04}.mp3"), &audio));
    }
    let mut paths_11 = Vec::with_capacity(11);
    for i in 990..1001 {
        paths_11.push(dir.write_file(&format!("f_{i:04}.mp3"), &audio));
    }

    let mut ws = Workspace::new();
    let r990 = ws.add_files(&paths_990);
    assert_eq!(r990.added_ids.len(), 990);
    // Add draft to first file to verify drafts survive cancelled batch!
    let first_id = r990.added_ids[0];
    ws.edit_single_field(first_id, |ed| ed.title = FieldEdit::Set("Preserved Draft".into()));

    // Try adding 11 new files -> 990 + 11 = 1001 > 1000 -> ENTIRE batch cancelled!
    let r_over = ws.add_files(&paths_11);
    assert!(r_over.limit_exceeded);
    assert!(r_over.added_ids.is_empty());
    assert_eq!(ws.entries.len(), 990);
    assert_eq!(
        ws.entry(first_id).unwrap().analysis.as_ref().unwrap().title.as_deref(),
        Some("Preserved Draft")
    );

    // Add 10 new files + 5 duplicates -> duplicates don't consume limit -> exactly 1,000!
    let mut mix = paths_11[..10].to_vec();
    mix.extend_from_slice(&paths_990[..5]);
    let r_ok = ws.add_files(&mix);
    assert!(!r_ok.limit_exceeded);
    assert_eq!(r_ok.added_ids.len(), 10);
    assert_eq!(r_ok.duplicates_skipped, 5);
    assert_eq!(ws.entries.len(), 1_000);
}

#[test]
fn t9_100_file_typical_group_and_clean_group_and_mixed_rules_and_inspector() {
    let dir = TempTestDir::new("groups-100");
    let audio = sample_mp3_audio();

    // 1. Typical group of 100 MP3s: v2.3/v2.4 + optional ID3v1, 3 vs 3/12, 2020 vs 2020-02-29,
    //    CP1251 v1 against Unicode v2, genre 255, Lennon/McCartney, TIT1/TSSE/URL/SYLT/MCDI!
    let mut paths = Vec::new();
    for i in 0..100 {
        let mut frames = vec![
            make_v23_frame("TIT2", [0, 0], &text_payload_utf16_le(&format!("Песня {i}"))),
            make_v23_frame("TPE1", [0, 0], &text_payload_latin1(b"Lennon/McCartney")),
            make_v23_frame("TRCK", [0, 0], &text_payload_latin1(b"3/12")),
            make_v23_frame("TYER", [0, 0], &text_payload_latin1(b"2020")),
            make_v23_frame("TDAT", [0, 0], &text_payload_latin1(b"2902")),
            make_v23_frame("TIT1", [0, 0], &text_payload_latin1(b"Section")),
            make_v23_frame("TSSE", [0, 0], &text_payload_latin1(b"LAME")),
            make_v23_frame("WOAR", [0, 0], b"https://example.com"),
            make_v23_frame("MCDI", [0, 0], &[1, 2, 3, 4]),
        ];
        // Add valid SYLT on every 5th file
        if i % 5 == 0 {
            let mut sylt = vec![0u8];
            sylt.extend_from_slice(b"eng");
            sylt.push(2); // ms
            sylt.push(1); // lyrics
            sylt.push(0); // empty desc
            sylt.extend_from_slice(b"Line one\0");
            sylt.extend_from_slice(&1000u32.to_be_bytes());
            frames.push(make_v23_frame("SYLT", [0, 0], &sylt));
        }
        let mut d = make_v23_tag(&frames, false, false, 0);
        d.extend_from_slice(&audio);
        d.extend_from_slice(&make_id3v1(
            &cp1251_bytes("Обрезанная песня"),
            b"Artist   ",
            b"",
            b"2020",
            b"",
            Some(3),
            255,
            0x20,
        ));
        paths.push(dir.write_file(&format!("typ_{i:03}.mp3"), &d));
    }
    let mut ws = Workspace::new();
    let ids = ws.add_files(&paths).added_ids;
    assert_eq!(ids.len(), 100);
    for &id in &ids {
        ws.build_snapshot_for_entry(id, None).unwrap();
    }
    let plan = ws.build_save_plan(&ids, &HashSet::new());
    // Opens ONE summary, ALL 100 files are Ready immediately (zero conflicts/encoding prompts!) -> 2 clicks!
    assert!(plan.requires_summary);
    assert_eq!(plan.ready_to_write_ids.len(), 100);
    assert!(plan.not_ready_ids.is_empty());

    // 2. Mixed group: 9 clean v2.4 + 1 manual 13/12 -> NO summary, ready=9, skip=1!
    let mut clean_paths = Vec::new();
    for i in 0..10 {
        let mut d = make_v24_tag(
            &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8(&format!("Clean {i}")))],
            false,
            false,
            false,
            0,
        );
        d.extend_from_slice(&audio);
        clean_paths.push(dir.write_file(&format!("clean_{i:02}.mp3"), &d));
    }
    let mut ws_c = Workspace::new();
    let cids = ws_c.add_files(&clean_paths).added_ids;
    for &id in &cids {
        ws_c.build_snapshot_for_entry(id, None).unwrap();
        ws_c.edit_single_field(id, |ed| ed.album = FieldEdit::Set("New Album".into()));
    }
    ws_c.edit_single_field(cids[9], |ed| ed.track = FieldEdit::Set("13/12".into()));
    let cplan = ws_c.build_save_plan(&cids, &HashSet::new());
    assert!(!cplan.requires_summary); // InputError does NOT open summary!
    assert_eq!(cplan.ready_to_write_ids.len(), 9);
    assert_eq!(cplan.not_ready_ids, vec![cids[9]]);

    // 3. Disk inspector ("Все данные файла") shows actual disk data, NOT unsaved draft!
    let insp = ws_c.inspect_file_from_disk(cids[0]).unwrap();
    assert!(insp.blocks[0].frames.iter().all(|f| f.id != "TALB")); // "New Album" draft NOT on disk!
    save_and_verify_ok(&mut ws_c, cids[0]);
    let insp_after = ws_c.inspect_file_from_disk(cids[0]).unwrap();
    assert!(insp_after.blocks[0].frames.iter().any(|f| f.id == "TALB" && f.value == "New Album"));
}
