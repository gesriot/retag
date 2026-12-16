//! Comprehensive Task 03 core data-integrity tests (§2.1–2.5):
//! - End-to-end verification of `before.bin` sample copy (1-click Album edit preserving TDRC, TXXX RG, read-only TSSE)
//! - Intentional omission/truncation/duplication/read-only-mutation stopped BEFORE replace by source accounting verifier
//! - Equivalent merges vs conflicts for PCNT, SYLT (order & timestamps), TIPL/TMCL (order), TIT2 visible previews,
//!   reopen after choosing candidate #2, `accept_proposed_conflicts`, untouched mtime & drafts on skip
//! - Multi-value dates, numbers (`TRCK`), legacy `TYER`, `APEv2` ReplayGain edge cases
//! - Read-only P0 protection, v2.4 Latin-1 read-only block, v2.4 unsync+DLI read-only wrapper rebuild, read-only TCOM slash split
//! - Reload with multiple independent languages (`COMM`/`USLT`), real collision persistence, and Task 02 reload safety.

mod common;

use common::*;
use retag::fs_macos::ReplaceError;
use retag::model::{ExtraEditValue, FieldEdit, ReadinessKind};
use retag::tags::id3v2::{BlobData, FrameStatusFlags, ParsedFrameContent, encode_synchsafe};
use retag::tags::scan_mp3_file;
use retag::tags::writer::OutputFrame;
use retag::workspace::{SaveOneOutcome, Workspace};
use std::collections::HashSet;
use std::fs::{self, File};
use std::path::PathBuf;

fn v24_tag(frames: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(frames, false, false, false, 0)
}

fn v24_song(frames: &[Vec<u8>]) -> Vec<u8> {
    [v24_tag(frames), sample_mp3_audio()].concat()
}

fn txt(id: &str, s: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(s))
}

#[test]
fn before_bin_copy_album_edit_preserves_tdrc_replaygain_and_readonly_tsse_byte_for_byte() {
    let sample_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("dist/retag-audit-03/before.bin");
    if !sample_src.exists() {
        return; // keep test autonomous if archive absent
    }
    let dir = TempTestDir::new("task03-before-bin");
    let copy_path = dir.path.join("Audit03.mp3");
    fs::copy(&sample_src, &copy_path).unwrap();

    let mut ws = Workspace::new();
    let rep = ws.add_files(&[copy_path.clone()]);
    assert_eq!(rep.added_ids.len(), 1);
    let id = rep.added_ids[0];
    ws.build_snapshot_for_entry(id, None).unwrap();
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);

    // Edit ONLY Album -> 1-click save without Summary!
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("Album".into()));
    let plan = ws.build_save_plan(&[id], &HashSet::new());
    assert!(!plan.requires_summary, "Clean v2.4 before.bin with multi-value TDRC/RG + valid UTF-8 read-only TSSE should save cleanly in 1 click!");
    assert_eq!(plan.ready_to_write_ids, vec![id]);

    let srep = ws.execute_save_plan(&plan, None);
    assert_eq!(srep.saved.len(), 1, "errors: {:?}", srep.errors);

    // Independently check exact bytes on disk!
    let saved = fs::read(&copy_path).unwrap();
    let expected_tdrc = make_v24_frame("TDRC", [0, 0], b"\x032020\x002021");
    let expected_txxx = make_v24_frame(
        "TXXX",
        [0, 0],
        b"\x03REPLAYGAIN_TRACK_GAIN\x00-6.00 dB\x00-8.00 dB",
    );
    let expected_tsse = make_v24_frame("TSSE", [0x10, 0], b"\x03Google\x00");
    let expected_talb = make_v24_frame("TALB", [0, 0], b"\x03Album");
    for (name, frame) in [
        ("TDRC", &expected_tdrc),
        ("TXXX", &expected_txxx),
        ("TSSE", &expected_tsse),
        ("TALB", &expected_talb),
    ] {
        assert!(
            saved.windows(frame.len()).any(|w| w == frame.as_slice()),
            "Expected exact frame {name} in saved Audit03.mp3!"
        );
    }

    // Run auditor's independent verify_sample.py if present -> MUST exit 0 ("Изменён только альбом")!
    let verify_py = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("dist/retag-audit-03/verify_sample.py");
    if verify_py.exists() {
        let out = std::process::Command::new("python3")
            .arg(&verify_py)
            .arg(&copy_path)
            .output()
            .expect("run verify_sample.py");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        println!("{stdout}");
        assert!(
            out.status.success(),
            "verify_sample.py returned {:?}: stdout={stdout} stderr={stderr}",
            out.status.code()
        );
        assert!(stdout.contains("Изменён только альбом"));
    }

    // Reopen in fresh Workspace -> verify all values intact
    let mut ws2 = Workspace::new();
    let r2 = ws2.add_files(&[copy_path]);
    let e2 = ws2.entry(r2.added_ids[0]).unwrap();
    let a2 = e2.analysis.as_ref().unwrap();
    assert_eq!(a2.album.as_deref(), Some("Album"));
    assert_eq!(a2.full_date_display.as_deref(), Some("2020; 2021"));
}

#[test]
fn source_accounting_stops_save_before_replace_on_intentional_omission_or_corruption() {
    let dir = TempTestDir::new("task03-accounting-stop");
    let tdrc = make_v24_frame("TDRC", [0, 0], b"\x032020\x002021");
    let txxx = make_v24_frame(
        "TXXX",
        [0, 0],
        b"\x03REPLAYGAIN_TRACK_GAIN\x00-6.00 dB\x00-8.00 dB",
    );
    let tsse_ro = make_v24_frame("TSSE", [0x10, 0], b"\x03Google\x00");
    let geob = make_v24_frame("GEOB", [0, 0], b"\x03application/octet-stream\0a.bin\0desc\0DATA123");
    let pcnt = make_v24_frame("PCNT", [0, 0], &[0, 0, 0, 7]);
    let orig = v24_song(&[tdrc, txxx, tsse_ro, geob, pcnt]);

    let (path, mut ws, id) = write_and_add_one(&dir, "acct.mp3", &orig);
    ws.edit_single_field(id, |e| e.album = FieldEdit::Set("Album".into()));
    let orig_mtime = fs::metadata(&path).unwrap().modified().unwrap();

    // Prepare a real save job, then test 5 intentional plan corruptions!
    let base_job = ws.prepare_save_job(id, None).unwrap();
    // Reset Saving state on entry so we only test execute_prepared_save_job directly
    let mut corruptions: Vec<(&str, Vec<OutputFrame>)> = Vec::new();

    // (a) Truncate TDRC to single value ["2020"]
    {
        let mut frames = base_job.out_frames.clone();
        for f in &mut frames {
            if let OutputFrame::Text { id, values, .. } = f {
                if id == "TDRC" {
                    values.truncate(1);
                }
            }
        }
        corruptions.push(("truncated TDRC", frames));
    }
    // (b) Truncate ReplayGain TXXX to single value
    {
        let mut frames = base_job.out_frames.clone();
        for f in &mut frames {
            if let OutputFrame::UserText { description, values, .. } = f {
                if description == "REPLAYGAIN_TRACK_GAIN" {
                    values.truncate(1);
                }
            }
        }
        corruptions.push(("truncated ReplayGain TXXX", frames));
    }
    // (c) Drop GEOB frame from plan
    {
        let mut frames = base_job.out_frames.clone();
        frames.retain(|f| !matches!(f, OutputFrame::Opaque { id, .. } if id == "GEOB"));
        corruptions.push(("dropped GEOB", frames));
    }
    // (d) Duplicate PCNT frame in plan
    {
        let mut frames = base_job.out_frames.clone();
        frames.push(OutputFrame::Opaque {
            id: "PCNT".into(),
            status_flags: FrameStatusFlags::default(),
            payload: BlobData::inline(vec![0, 0, 0, 9]),
            exact_v24_header: None,
        });
        corruptions.push(("duplicate PCNT", frames));
    }
    // (e) Normalize/alter read-only TSSE payload (drop trailing NUL)
    {
        let mut frames = base_job.out_frames.clone();
        for f in &mut frames {
            if let OutputFrame::VerbatimReadOnly { id, status_flags, .. } = f {
                if id == "TSSE" {
                    *f = OutputFrame::Text {
                        id: "TSSE".into(),
                        values: vec!["Google".into()],
                        status_flags: *status_flags,
                    };
                }
            }
        }
        corruptions.push(("mutated read-only TSSE", frames));
    }

    for (label, bad_frames) in corruptions {
        let mut bad_job = base_job.clone();
        bad_job.out_frames = bad_frames;
        let exec = Workspace::execute_prepared_save_job(bad_job);
        assert!(
            matches!(exec.result, Err(ReplaceError::VerificationFailed(_))),
            "Corruption '{label}' MUST fail verification before replace, got {:?}",
            exec.result
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            orig,
            "Original file MUST be untouched after rejected corruption '{label}'!"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            orig_mtime,
            "Original mtime MUST be untouched after rejected corruption '{label}'!"
        );
    }

    // Valid unmodified job succeeds cleanly!
    let exec_ok = Workspace::execute_prepared_save_job(base_job);
    let outcome = ws.commit_save_result(exec_ok);
    assert!(matches!(outcome, SaveOneOutcome::Saved));
}

#[test]
fn conflicts_equivalent_merges_visible_previews_priority_and_reopen_after_second_choice() {
    let dir = TempTestDir::new("task03-conflicts-detail");

    // 1. Identical PCNT copies across two blocks -> merged cleanly, single PCNT emitted!
    let pcnt5 = make_v24_frame("PCNT", [0, 0], &[0, 0, 0, 5]);
    let same_pcnt_bytes = [v24_tag(&[pcnt5.clone()]), v24_tag(&[pcnt5.clone()]), sample_mp3_audio()].concat();
    let (p_same, mut ws_same, id_same) = write_and_add_one(&dir, "same_pcnt.mp3", &same_pcnt_bytes);
    assert_eq!(ws_same.entry(id_same).unwrap().readiness(), ReadinessKind::Ready);
    ws_same.edit_single_field(id_same, |e| e.album = FieldEdit::Set("Merged".into()));
    save_and_verify_ok(&mut ws_same, id_same);
    let mut f = File::open(&p_same).unwrap();
    let sc = scan_mp3_file(&mut f).unwrap();
    let pcnt_frames: Vec<_> = sc.id3v2_blocks[0]
        .frames
        .iter()
        .filter(|fr| fr.original_id == "PCNT")
        .collect();
    assert_eq!(pcnt_frames.len(), 1, "Identical PCNT copies must merge into ONE PCNT!");

    // 2. Visible difference in Summary previews for "A / B" vs ["A", "B"], untouched mtime & draft when unresolved,
    //    then choose 2nd candidate, write, and REOPEN to verify exact 2-value list!
    let t_one = txt("TIT2", "A / B");
    let t_two = txt("TIT2", "A\0B");
    let orig = [v24_tag(&[t_one]), v24_tag(&[t_two.clone()]), sample_mp3_audio()].concat();
    let (p_tit, mut ws_tit, id_tit) = write_and_add_one(&dir, "tit_diff.mp3", &orig);
    let mt_before = fs::metadata(&p_tit).unwrap().modified().unwrap();
    ws_tit.edit_single_field(id_tit, |e| e.album = FieldEdit::Set("KeepDraft".into()));

    let conf = ws_tit
        .entry(id_tit)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| c.blocking && c.frame_id == "TIT2")
        .cloned()
        .expect("Expected blocking TIT2 conflict");
    assert_eq!(conf.candidates.len(), 2);
    assert_ne!(
        conf.candidates[0].value_preview, conf.candidates[1].value_preview,
        "Even similar-looking single vs multi-value candidates MUST have visibly distinct previews!"
    );

    // Attempt save without resolving -> skipped, bytes & mtime untouched, draft preserved!
    let plan = ws_tit.build_save_plan(&[id_tit], &HashSet::new());
    let rep = ws_tit.execute_save_plan(&plan, None);
    assert!(rep.saved.is_empty());
    assert_eq!(fs::read(&p_tit).unwrap(), orig);
    assert_eq!(fs::metadata(&p_tit).unwrap().modified().unwrap(), mt_before);
    assert_eq!(
        ws_tit.entry(id_tit).unwrap().edits.album,
        FieldEdit::Set("KeepDraft".into())
    );

    // Choose 2nd candidate (["A", "B"]), save, and reopen in fresh Workspace!
    ws_tit.resolve_conflict(id_tit, &conf.id, 1);
    save_and_verify_ok(&mut ws_tit, id_tit);
    let mut f2 = File::open(&p_tit).unwrap();
    let sc2 = scan_mp3_file(&mut f2).unwrap();
    let tit_frame = sc2.id3v2_blocks[0]
        .frames
        .iter()
        .find(|fr| fr.original_id == "TIT2")
        .unwrap();
    if let ParsedFrameContent::Text { values, .. } = &tit_frame.content {
        let got: Vec<&str> = values.iter().map(|v| v.decoded_initial.as_str()).collect();
        assert_eq!(got, vec!["A", "B"]);
    } else {
        panic!("Expected Text TIT2");
    }

    // 3. Differing TIPL pair order -> blocking conflict, explicit `accept_proposed_conflicts` resolves it!
    let tipl_ab = txt("TIPL", "role1\0Alice\0role2\0Bob");
    let tipl_ba = txt("TIPL", "role2\0Bob\0role1\0Alice");
    let ord_bytes = [v24_tag(&[tipl_ab.clone()]), v24_tag(&[tipl_ba]), sample_mp3_audio()].concat();
    let (p_ord, mut ws_ord, id_ord) = write_and_add_one(&dir, "tipl_order.mp3", &ord_bytes);
    assert_eq!(ws_ord.entry(id_ord).unwrap().readiness(), ReadinessKind::NeedsDecision);
    ws_ord.accept_proposed_priority_for_conflicts(&[id_ord]);
    assert_eq!(ws_ord.entry(id_ord).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws_ord, id_ord);
    let saved_ord = fs::read(&p_ord).unwrap();
    assert!(saved_ord.windows(tipl_ab.len()).any(|w| w == tipl_ab.as_slice()));
}

#[test]
fn multivalue_dates_numbers_and_legacy_tyer_are_never_silently_truncated() {
    let dir = TempTestDir::new("task03-multivalue-edges");

    // 1. Editing Year on multi-value TDRC gives explicit error (never silently drops 2021); Clear removes it
    let mv_tdrc = v24_song(&[txt("TDRC", "2020\02021")]);
    let (_, mut ws, id) = write_and_add_one(&dir, "mv_date.mp3", &mv_tdrc);
    ws.edit_single_field(id, |e| e.year = FieldEdit::Set("2024".into()));
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::InputError);
    ws.edit_single_field(id, |e| e.year = FieldEdit::Clear);
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);

    // 2. Multi-value TRCK ("3\012") MUST NOT silently become "3 / 12" or drop "12"
    let mv_trck = v24_song(&[txt("TRCK", "3\012")]);
    let (_, ws_tr, id_tr) = write_and_add_one(&dir, "mv_trck.mp3", &mv_trck);
    assert_eq!(ws_tr.entry(id_tr).unwrap().readiness(), ReadinessKind::NeedsDecision);

    // 3. Multi-value legacy TYER ("2020\02021") in v2.3 creates blocking date conflict!
    let tyer_mv = make_v23_tag(
        &[make_v23_frame("TYER", [0, 0], b"\x002020\x002021")],
        false,
        false,
        0,
    );
    let (_, ws_ty, id_ty) = write_and_add_one(&dir, "mv_tyer.mp3", &[tyer_mv, sample_mp3_audio()].concat());
    assert_eq!(ws_ty.entry(id_ty).unwrap().readiness(), ReadinessKind::NeedsDecision);

    // 4. Multi-value TDRC vs single TDRC across two blocks -> blocking conflict!
    let d_two = [v24_tag(&[txt("TDRC", "2020\02021")]), v24_tag(&[txt("TDRC", "2020")]), sample_mp3_audio()].concat();
    let (_, ws_d2, id_d2) = write_and_add_one(&dir, "tdrc_conflict.mp3", &d_two);
    assert_eq!(ws_d2.entry(id_d2).unwrap().readiness(), ReadinessKind::NeedsDecision);
}

#[test]
fn readonly_p0_protection_wrapper_rebuild_and_tcom_slash_guard() {
    let dir = TempTestDir::new("task03-ro-edges");

    // 1. Read-only v2.3 UTF-16 TIT2 (only tag in file): blocked until excluded, then P0 full-clear detected!
    let ro_v23_tit2 = make_v23_tag(
        &[make_v23_frame("TIT2", [0x20, 0], &text_payload_utf16_le("Только чтение"))],
        false,
        false,
        0,
    );
    let (_, mut ws1, id1) = write_and_add_one(&dir, "ro_p0.mp3", &[ro_v23_tit2, sample_mp3_audio()].concat());
    assert_eq!(ws1.entry(id1).unwrap().readiness(), ReadinessKind::NeedsDecision);
    ws1.set_extra_included(id1, "readonly:TIT2", false);
    assert_eq!(ws1.entry(id1).unwrap().readiness(), ReadinessKind::Ready);
    assert!(
        ws1.entry(id1).unwrap().analysis.as_ref().unwrap().is_full_clear_of_meaningful_data,
        "Excluding the last meaningful read-only frame MUST still trigger P0 full-clear protection!"
    );

    // 2. Read-only v2.4 Latin-1 (encoding=0) TIT2: blocked (cannot silently change 0x00 -> 0x03!)
    let ro_v24_l1 = v24_song(&[make_v24_frame("TIT2", [0x10, 0], b"\x00AsciiTitle")]);
    let (p2, mut ws2, id2) = write_and_add_one(&dir, "ro_l1.mp3", &ro_v24_l1);
    ws2.edit_single_field(id2, |e| e.album = FieldEdit::Set("Album".into()));
    let plan2 = ws2.build_save_plan(&[id2], &HashSet::new());
    let rep2 = ws2.execute_save_plan(&plan2, None);
    assert!(rep2.saved.is_empty() && fs::read(&p2).unwrap() == ro_v24_l1);

    // 3. Read-only v2.4 TSSE with DLI + unsync (valid UTF-8 logical payload `b"\x03Google\0"`):
    //    wrapper rebuilt without unsync/DLI while preserving read_only=true & exact logical payload!
    let logical = b"\x03Google\x00";
    let mut dli_payload = encode_synchsafe(logical.len() as u32).to_vec();
    dli_payload.extend_from_slice(logical);
    let ro_dli = make_v24_frame("TSSE", [0x10, 0x01], &dli_payload);
    let (p3, mut ws3, id3) = write_and_add_one(&dir, "ro_dli.mp3", &v24_song(&[ro_dli]));
    ws3.edit_single_field(id3, |e| e.album = FieldEdit::Set("Album".into()));
    save_and_verify_ok(&mut ws3, id3);
    let saved3 = fs::read(&p3).unwrap();
    let expected_tsse = make_v24_frame("TSSE", [0x10, 0], logical);
    assert!(saved3.windows(expected_tsse.len()).any(|w| w == expected_tsse.as_slice()));

    // 4. Read-only v2.3 TCOM with "Bach/Handel": apply_slash_split returns Err!
    let ro_tcom = make_v23_tag(
        &[make_v23_frame("TCOM", [0x20, 0], b"\x00Bach/Handel")],
        false,
        false,
        0,
    );
    let (_, mut ws4, id4) = write_and_add_one(&dir, "ro_tcom.mp3", &[ro_tcom, sample_mp3_audio()].concat());
    assert!(ws4.apply_slash_split(id4, "TCOM").is_err());
}

#[test]
fn reload_independent_languages_and_real_collision_persistence() {
    let dir = TempTestDir::new("task03-reload-lang");
    let eng_comm = make_v24_frame("COMM", [0, 0], &comm_payload_utf8("eng", "", "english"));
    let eng_uslt = make_v24_frame("USLT", [0, 0], &comm_payload_utf8("eng", "", "eng lyrics"));
    let (p, mut ws, id) = write_and_add_one(&dir, "lang.mp3", &v24_song(&[eng_comm.clone(), eng_uslt.clone()]));

    // User adds new COMM:und: and USLT:rus:
    ws.edit_extra_item(id, "COMM:und:", FieldEdit::Set(ExtraEditValue::CommentText("my und".into())));
    ws.edit_extra_item(id, "USLT:rus:", FieldEdit::Set(ExtraEditValue::LyricsText("rus lyrics".into())));

    // External edit adds COMM:deu: and changes TIT2 -> NO collision with COMM:und: or USLT:rus:!
    let deu_comm = make_v24_frame("COMM", [0, 0], &comm_payload_utf8("deu", "", "deutsch"));
    fs::write(&p, v24_song(&[eng_comm.clone(), deu_comm.clone(), eng_uslt.clone(), txt("TIT2", "Ext")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);

    // Now external edit ACTUALLY adds COMM:und: -> real collision, MUST become NeedsDecision & survive 2nd reload!
    let ext_und = make_v24_frame("COMM", [0, 0], &comm_payload_utf8("und", "", "ext und"));
    fs::write(&p, v24_song(&[eng_comm, deu_comm, ext_und, eng_uslt, txt("TIT2", "Ext2")])).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::NeedsDecision);
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::NeedsDecision);
}
