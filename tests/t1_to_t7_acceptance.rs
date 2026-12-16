//! Comprehensive T1–T7 & T9 acceptance tests covering encodings, conflicts,
//! dates, numbers, genres, slash splitting, pictures, opaque frames, unsync/DLI,
//! SEEK/ASPI/SIGN, APEv2, Lyrics3, P0/P4 profiles, and preserved-region integrity.

mod common;

use common::*;
use retag::encoding::{LegacyEncoding, sha256_hex};
use retag::model::*;
use retag::tags::apev2::build_apev2_tag;
use retag::tags::id3v2::{ParsedFrameContent, apply_unsync, encode_synchsafe};
use retag::tags::lyrics3::build_lyrics3v2;
use retag::tags::scan_mp3_file;
use retag::workspace::*;
use std::collections::HashSet;
use std::io::Cursor;

#[test]
fn t9_id3v1_cp1251_blocks_until_confirmed_then_writes_utf8() {
    let dir = TempTestDir::new("v1-cp1251");
    let mut data = sample_mp3_audio();
    data.extend_from_slice(&make_id3v1(
        &cp1251_bytes("Группа крови"),
        &cp1251_bytes("Кино"),
        &cp1251_bytes("Группа крови"),
        b"1988",
        &cp1251_bytes("Классика"),
        Some(1),
        17, // Rock
        0x00,
    ));

    let (p, mut ws, id) = write_and_add_one(&dir, "kino.mp3", &data);
    let e = ws.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::NeedsDecision);
    assert!(e.needs_summary());
    assert!(!e.analysis.as_ref().unwrap().pending_encodings.is_empty());

    // Cannot save before confirming encoding!
    let plan_before = ws.build_save_plan(&[id], &HashSet::new());
    assert!(plan_before.requires_summary);
    assert_eq!(plan_before.ready_to_write_ids.len(), 0);
    assert_eq!(plan_before.not_ready_ids.len(), 1);

    // Group confirm suggested encodings -> heuristic suggests Windows-1251!
    let confirmed = ws.confirm_suggested_encodings(&[id]);
    assert!(confirmed >= 3);
    let e = ws.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::Ready);
    assert_eq!(e.analysis.as_ref().unwrap().title.as_deref(), Some("Группа крови"));
    assert_eq!(e.analysis.as_ref().unwrap().artists, vec!["Кино"]);

    save_and_verify_ok(&mut ws, id);
    let saved_bytes = read_file_bytes(&p);
    let scanned = scan_mp3_file(&mut Cursor::new(&saved_bytes)).unwrap();
    assert!(scanned.id3v1.is_none());
    assert_eq!(scanned.id3v2_blocks.len(), 1);
    let e_after = ws.entry(id).unwrap();
    assert_eq!(e_after.analysis.as_ref().unwrap().title.as_deref(), Some("Группа крови"));
    assert!(e_after.analysis.as_ref().unwrap().is_already_compliant_unchanged);
}

#[test]
fn t9_v24_v23_v22_conflict_and_two_same_version_blocks_offset_priority() {
    let dir = TempTestDir::new("multi-v2");
    // Stack v2.2, v2.3, v2.4 with different titles
    let mut data = Vec::new();
    data.extend_from_slice(&make_v22_tag(&[make_v22_frame("TT2", &text_payload_latin1(b"Title 2.2"))], false));
    data.extend_from_slice(&make_v23_tag(&[make_v23_frame("TIT2", [0, 0], &text_payload_latin1(b"Title 2.3"))], false, false, 0));
    data.extend_from_slice(&make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Title 2.4"))], false, false, false, 0));
    data.extend_from_slice(&sample_mp3_audio());

    let (_, mut ws, id) = write_and_add_one(&dir, "stacked.mp3", &data);
    let e = ws.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::NeedsDecision);
    let an = e.analysis.as_ref().unwrap();
    assert_eq!(an.title.as_deref(), Some("Title 2.4"));
    let conf = an.conflicts.iter().find(|c| c.frame_id == "TIT2").unwrap();
    assert!(conf.blocking);
    assert_eq!(conf.candidates.len(), 3);
    assert_eq!(conf.candidates[0].value_preview, "Title 2.4");

    // Group accept proposed priority
    assert_eq!(ws.accept_proposed_priority_for_conflicts(&[id]), 1);
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);

    // Two same-version blocks: smaller offset proposed, second not hidden
    let mut data2 = Vec::new();
    data2.extend_from_slice(&make_v23_tag(&[make_v23_frame("TIT2", [0, 0], &text_payload_latin1(b"First Offset"))], false, false, 0));
    data2.extend_from_slice(&make_v23_tag(&[make_v23_frame("TIT2", [0, 0], &text_payload_latin1(b"Second Offset"))], false, false, 0));
    data2.extend_from_slice(&sample_mp3_audio());
    let (_, ws2, id2) = write_and_add_one(&dir, "same_ver.mp3", &data2);
    let an2 = ws2.entry(id2).unwrap().analysis.as_ref().unwrap();
    let conf2 = an2.conflicts.iter().find(|c| c.frame_id == "TIT2").unwrap();
    assert!(conf2.blocking);
    assert_eq!(conf2.candidates[0].value_preview, "First Offset");
    assert_eq!(conf2.candidates[1].value_preview, "Second Offset");
}

#[test]
fn t9_id3v1_supplements_missing_v2_and_does_not_block_when_v2_present() {
    let dir = TempTestDir::new("v1-v2-mix");
    let mut data = make_v23_tag(
        &[make_v23_frame("TIT2", [0, 0], &text_payload_utf16_le("Кириллица Юникод"))],
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());
    // ID3v1 has CP1251 garbage for Title (should NOT block or request encoding!) + ASCII Artist (supplements!)
    data.extend_from_slice(&make_id3v1(
        &cp1251_bytes("Обрезанное название в CP1251"),
        b"Supplemented Artist",
        b"",
        b"",
        b"",
        None,
        255,
        0x20,
    ));

    let (_, ws, id) = write_and_add_one(&dir, "mix.mp3", &data);
    let e = ws.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::Ready); // No encoding prompt for unselected ID3v1 title!
    let an = e.analysis.as_ref().unwrap();
    assert_eq!(an.title.as_deref(), Some("Кириллица Юникод"));
    assert!(!an.title_from_id3v1);
    assert_eq!(an.artists, vec!["Supplemented Artist"]);
    assert!(an.artists_from_id3v1);
    assert!(an.pending_encodings.is_empty());
    // Unselected ID3v1 title is still accessible as non-blocking conflict!
    let conf = an.conflicts.iter().find(|c| c.frame_id == "TIT2").unwrap();
    assert!(!conf.blocking);
    assert_eq!(conf.candidates.len(), 2);
}

#[test]
fn t9_manual_edit_and_clear_priority_over_old_tags_and_encoding_changes() {
    let dir = TempTestDir::new("manual-prio");
    let mut data = make_v23_tag(
        &[
            make_v23_frame("TIT2", [0, 0], &text_payload_latin1(&cp1251_bytes("Старое"))),
            make_v23_frame("TALB", [0, 0], &text_payload_latin1(b"Old Album")),
        ],
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());
    data.extend_from_slice(&make_id3v1(
        b"V1 Title",
        b"",
        b"V1 Album",
        b"",
        b"",
        None,
        255,
        0x00,
    ));

    let (p, mut ws, id) = write_and_add_one(&dir, "prio.mp3", &data);
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::NeedsDecision);

    // Manually set Title & manually clear Album -> resolves Title's encoding issue and Album never returns!
    ws.edit_single_field(id, |ed| {
        ed.title = FieldEdit::Set("Новое название".into());
        ed.album = FieldEdit::Clear;
    });
    let e = ws.entry(id).unwrap();
    assert_eq!(e.readiness(), ReadinessKind::Ready);
    assert_eq!(e.analysis.as_ref().unwrap().title.as_deref(), Some("Новое название"));
    assert_eq!(e.analysis.as_ref().unwrap().album, None);

    save_and_verify_ok(&mut ws, id);
    let e2 = ws.entry(id).unwrap();
    assert_eq!(e2.analysis.as_ref().unwrap().title.as_deref(), Some("Новое название"));
    assert_eq!(e2.analysis.as_ref().unwrap().album, None);
    let scanned = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p))).unwrap();
    assert!(scanned.id3v1.is_none());
}

#[test]
fn t9_dates_tyer_tdat_time_leap_year_and_keep_year_only() {
    let dir = TempTestDir::new("dates");
    let mut data = make_v23_tag(
        &[
            make_v23_frame("TYER", [0, 0], &text_payload_latin1(b"2020")),
            make_v23_frame("TDAT", [0, 0], &text_payload_latin1(b"2902")),
            make_v23_frame("TIME", [0, 0], &text_payload_latin1(b"1345")),
        ],
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    let (p, mut ws, id) = write_and_add_one(&dir, "leap.mp3", &data);
    let an = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert_eq!(an.year_display.as_deref(), Some("2020"));
    assert_eq!(an.full_date_display.as_deref(), Some("2020-02-29T13:45"));

    // Change year to 2021 -> impossible calendar date (2021-02-29) -> InputError with can_keep_year_only!
    ws.edit_single_field(id, |ed| {
        ed.year = FieldEdit::Set("2021".into());
    });
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::InputError);
    assert!(ws.entry(id).unwrap().analysis.as_ref().unwrap().input_errors[0].can_keep_year_only);

    // Explicit "Оставить только год" -> valid "2021"!
    ws.edit_single_field(id, |ed| {
        ed.year_keep_only = true;
    });
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    assert_eq!(
        ws.entry(id).unwrap().analysis.as_ref().unwrap().effective_date.as_ref().unwrap().raw,
        "2021"
    );

    // Undo year edit -> save unmodified combined 2020-02-29T13:45
    ws.edit_single_field(id, |ed| {
        ed.year = FieldEdit::Unchanged;
        ed.year_keep_only = false;
    });
    save_and_verify_ok(&mut ws, id);
    let scanned = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p))).unwrap();
    let tdrc = scanned.id3v2_blocks[0]
        .frames
        .iter()
        .find(|f| f.original_id == "TDRC")
        .unwrap();
    match &tdrc.content {
        ParsedFrameContent::Text { values, .. } => {
            assert_eq!(values[0].decoded_initial, "2020-02-29T13:45");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn t9_slash_artists_and_composers_literal_by_default_explicit_split() {
    let dir = TempTestDir::new("slash");
    let mut data = make_v23_tag(
        &[
            make_v23_frame("TPE1", [0, 0], &text_payload_latin1(b"AC/DC")),
            make_v23_frame("TCOM", [0, 0], &text_payload_latin1(b"Lennon/McCartney")),
        ],
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    let (_, mut ws, id) = write_and_add_one(&dir, "slash.mp3", &data);
    // Does NOT block saving!
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    assert_eq!(ws.entry(id).unwrap().analysis.as_ref().unwrap().artists, vec!["AC/DC"]);
    assert!(ws.entry(id).unwrap().analysis.as_ref().unwrap().artists_slash_hint);

    // Explicitly split ONLY composer (TCOM), leaving AC/DC untouched!
    ws.apply_slash_split(id, "TCOM").unwrap();
    save_and_verify_ok(&mut ws, id);

    let an = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert_eq!(an.artists, vec!["AC/DC"]);
    let comp = an.extras.iter().find(|x| x.logical_key == "TCOM").unwrap();
    assert_eq!(comp.editable_values.as_ref().unwrap(), &vec!["Lennon".to_string(), "McCartney".to_string()]);
}

#[test]
fn t9_two_uslt_langs_and_ordinary_vs_itunnorm_comm() {
    let dir = TempTestDir::new("comm-uslt");
    let mut data = make_v24_tag(
        &[
            make_v24_frame("USLT", [0, 0], &comm_payload_utf8("eng", "", "English lyrics")),
            make_v24_frame("USLT", [0, 0], &comm_payload_utf8("rus", "", "Русский текст")),
            make_v24_frame("COMM", [0, 0], &comm_payload_utf8("eng", "", "Regular comment")),
            make_v24_frame("COMM", [0, 0], &comm_payload_utf8("eng", "iTunNORM", " 00000123 00000456")),
        ],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    let (_, mut ws, id) = write_and_add_one(&dir, "comm.mp3", &data);
    let an = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert!(an.is_already_compliant_unchanged);

    // Ordinary COMM & both USLTs are editable; iTunNORM is NOT editable!
    let c_ord = an.extras.iter().find(|x| x.logical_key == "COMM:eng:").unwrap();
    let c_itun = an.extras.iter().find(|x| x.logical_key == "COMM:eng:iTunNORM").unwrap();
    assert_eq!(c_ord.editable_kind, Some(ExtraEditableKind::OrdinaryComment));
    assert_eq!(c_itun.editable_kind, None);

    // Edit English USLT only -> Russian USLT & iTunNORM remain untouched!
    ws.edit_extra_item(
        id,
        "USLT:eng:",
        FieldEdit::Set(ExtraEditValue::LyricsText("Updated English".into())),
    );
    save_and_verify_ok(&mut ws, id);

    let an2 = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert_eq!(
        an2.extras.iter().find(|x| x.logical_key == "USLT:eng:").unwrap().result_value,
        "Updated English"
    );
    assert_eq!(
        an2.extras.iter().find(|x| x.logical_key == "USLT:rus:").unwrap().result_value,
        "Русский текст"
    );
    assert_eq!(
        an2.extras.iter().find(|x| x.logical_key == "COMM:eng:iTunNORM").unwrap().result_value,
        " 00000123 00000456"
    );
}

#[test]
fn t9_pictures_back_only_booklet_replace_front_and_constraints() {
    let dir = TempTestDir::new("pics");
    let jpg = sample_jpeg();
    let png = sample_png();

    // Only back cover (type 4) + leaflet (type 5) with description "Front cover"
    let mut data = make_v24_tag(
        &[
            make_v24_frame("APIC", [0, 0], &apic_payload_utf8("image/jpeg", 4, "Back", &jpg)),
            make_v24_frame("APIC", [0, 0], &apic_payload_utf8("image/png", 5, "Front cover", &png)),
        ],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    let (_, mut ws, id) = write_and_add_one(&dir, "pics.mp3", &data);
    let an = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    // Main front cover is empty even though back & booklet exist!
    assert!(an.front_cover.is_none());
    assert_eq!(an.extras.iter().filter(|x| x.category == ExtraCategory::Pictures).count(), 2);

    // Add a new front cover -> since "Front cover" is taken by leaflet, gets "Front cover (2)"!
    let new_pic = make_new_picture(jpg.clone(), Some("cover.jpg".into())).unwrap();
    ws.edit_single_field(id, |ed| ed.front_cover = FieldEdit::Set(new_pic));
    save_and_verify_ok(&mut ws, id);

    let an2 = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert_eq!(an2.front_cover.as_ref().unwrap().description, "Front cover (2)");
    // Leaflet description NOT rewritten, both back and leaflet preserved!
    assert_eq!(an2.extras.iter().filter(|x| x.category == ExtraCategory::Pictures).count(), 2);

    // Two distinct type 1 icons or duplicate descriptions -> blocks!
    let mut bad_pics = make_v24_tag(
        &[
            make_v24_frame("APIC", [0, 0], &apic_payload_utf8("image/png", 1, "Icon A", &png)),
            make_v24_frame("APIC", [0, 0], &apic_payload_utf8("image/png", 1, "Icon B", &jpg)),
        ],
        false,
        false,
        false,
        0,
    );
    bad_pics.extend_from_slice(&sample_mp3_audio());
    let (_, ws_bad, id_bad) = write_and_add_one(&dir, "two_type1.mp3", &bad_pics);
    assert_eq!(ws_bad.entry(id_bad).unwrap().readiness(), ReadinessKind::NeedsDecision);
}

#[test]
fn t9_v24_unsync_single_pass_ff_00_00_and_dli_and_opaque_v23_passthrough() {
    let dir = TempTestDir::new("unsync-dli");

    // 1. v2.4 with BOTH tag-level unsync (0x80) AND frame-level unsync (0x02) + DLI (0x01)
    // Logical opaque payload contains `FF 00` -> unsynced once is `FF 00 00`!
    // Must restore EXACTLY ONCE to `FF 00` (NO double un-unsync to `FF`)!
    let logical_xabc = vec![0x01, 0x02, 0xFF, 0x00, 0xAB, 0xCD];
    let unsynced_xabc = apply_unsync(&logical_xabc);
    assert_eq!(unsynced_xabc, vec![0x01, 0x02, 0xFF, 0x00, 0x00, 0xAB, 0xCD]);
    let mut xabc_payload = encode_synchsafe(logical_xabc.len() as u32).to_vec();
    xabc_payload.extend_from_slice(&unsynced_xabc);

    // Also include a GEOB with DLI without unsync
    let logical_geob = b"\x00application/octet-stream\0file.bin\0MyObj\0\xDE\xAD\xBE\xEF".to_vec();
    let mut geob_payload = encode_synchsafe(logical_geob.len() as u32).to_vec();
    geob_payload.extend_from_slice(&logical_geob);

    let mut data = make_v24_tag(
        &[
            make_v24_frame("XABC", [0x00, 0x03], &xabc_payload), // frame unsync + DLI
            make_v24_frame("GEOB", [0x00, 0x01], &geob_payload), // DLI only (Wait: tag unsync is set so GEOB has no FF 00!)
        ],
        true,  // tag-level unsync!
        true,  // extended header!
        false, // no footer
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    let (p, mut ws, id) = write_and_add_one(&dir, "v24_unsync_dli.mp3", &data);
    let e = ws.entry(id).unwrap();
    // Per T1 & T9: valid v2.4 unsync + DLI + ext header does NOT require summary and is Ready!
    assert_eq!(e.readiness(), ReadinessKind::Ready);
    assert!(!e.needs_summary());
    assert!(e.analysis.as_ref().unwrap().needs_conversion);

    save_and_verify_ok(&mut ws, id);
    let saved = read_file_bytes(&p);
    let scanned = scan_mp3_file(&mut Cursor::new(&saved)).unwrap();
    let blk = &scanned.id3v2_blocks[0];
    assert!(!blk.has_unsync && !blk.has_extended_header && !blk.has_footer);
    let xabc = blk.frames.iter().find(|f| f.original_id == "XABC").unwrap();
    assert!(xabc.format_flags.is_zero());
    match &xabc.content {
        ParsedFrameContent::OpaqueCompatible { raw_payload, .. } => {
            assert_eq!(raw_payload.load_logical_bytes(None).unwrap(), logical_xabc);
        }
        other => panic!("unexpected {other:?}"),
    }

    // 2. Bad DLI in v2.4 -> NeedsDecision (cannot claim restored!)
    let mut bad_dli_payload = encode_synchsafe(999).to_vec();
    bad_dli_payload.extend_from_slice(b"short");
    let mut bad_data = make_v24_tag(
        &[make_v24_frame("XABC", [0x00, 0x01], &bad_dli_payload)],
        false,
        false,
        false,
        0,
    );
    bad_data.extend_from_slice(&sample_mp3_audio());
    let (_, ws_bad, id_bad) = write_and_add_one(&dir, "bad_dli.mp3", &bad_data);
    assert_eq!(ws_bad.entry(id_bad).unwrap().readiness(), ReadinessKind::NeedsDecision);

    // 3. v2.3 with compatible binary frames (GEOB/ETCO/POSS) + tag unsync + TCMP/GRP1/custom T*
    let etco_logical = vec![0x02, 0x01, 0x00, 0x00, 0xFF, 0x00, 0x10];
    let mut v23_data = make_v23_tag(
        &[
            make_v23_frame("ETCO", [0x00, 0x00], &etco_logical),
            make_v23_frame("GEOB", [0x00, 0x00], &logical_geob),
            make_v23_frame("TCMP", [0x00, 0x00], &text_payload_latin1(b"1")),
            make_v23_frame("GRP1", [0x00, 0x00], &text_payload_latin1(b"MyGroup")),
            make_v23_frame("TXXX", [0x00, 0x00], &txxx_payload_utf8("Custom", "Val")),
            make_v23_frame("TSIZ", [0x00, 0x00], &text_payload_latin1(b"12345")), // auto-excluded!
        ],
        true, // v2.3 tag-level unsync
        true, // v2.3 ext header
        16,
    );
    v23_data.extend_from_slice(&sample_mp3_audio());
    let (p23, mut ws23, id23) = write_and_add_one(&dir, "v23_compat.mp3", &v23_data);
    assert_eq!(ws23.entry(id23).unwrap().readiness(), ReadinessKind::Ready);
    assert!(ws23.entry(id23).unwrap().needs_summary()); // non-empty v2.3 opens summary
    save_and_verify_ok(&mut ws23, id23);
    let sc23 = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p23))).unwrap();
    assert!(sc23.id3v2_blocks[0].frames.iter().any(|f| f.original_id == "ETCO"));
    assert!(sc23.id3v2_blocks[0].frames.iter().any(|f| f.original_id == "GEOB"));
    assert!(sc23.id3v2_blocks[0].frames.iter().any(|f| f.original_id == "TCMP"));
    assert!(sc23.id3v2_blocks[0].frames.iter().any(|f| f.original_id == "GRP1"));
    assert!(!sc23.id3v2_blocks[0].frames.iter().any(|f| f.original_id == "TSIZ"));
}

#[test]
fn t9_seek_aspi_sign_untouched_in_unchanged_p4_but_blocked_on_rebuild_and_mcdi_trck() {
    let dir = TempTestDir::new("dep-frames");
    let mut data = make_v24_tag(
        &[
            make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Track")),
            make_v24_frame("TRCK", [0, 0], &text_payload_utf8("1")),
            make_v24_frame("MCDI", [0, 0], &[1, 2, 3, 4, 5, 6, 7, 8]),
            make_v24_frame("ASPI", [0, 0], &[0, 0, 0, 1, 0, 0, 0, 2, 0, 1, 8]),
        ],
        false,
        false,
        false,
        0,
    );
    data.extend_from_slice(&sample_mp3_audio());

    let (_, mut ws, id) = write_and_add_one(&dir, "aspi_mcdi.mp3", &data);
    // T1: Unchanged P4 with ASPI -> Ready, Unchanged, NO rewrite, NO prompt!
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    assert!(ws.entry(id).unwrap().analysis.as_ref().unwrap().is_already_compliant_unchanged);

    // Edit title -> rebuild triggered -> ASPI now requires explicit decision!
    ws.edit_single_field(id, |ed| ed.title = FieldEdit::Set("Edited".into()));
    assert_eq!(ws.entry(id).unwrap().readiness(), ReadinessKind::NeedsDecision);

    // Clear TRCK while MCDI is included -> MCDI dependency violation!
    ws.edit_single_field(id, |ed| ed.track = FieldEdit::Clear);
    let decs = &ws.entry(id).unwrap().analysis.as_ref().unwrap().decisions;
    assert!(decs.iter().any(|d| d.id == "dep:mcdi_trck"));
}

#[test]
fn t9_apev2_replaygain_and_remainder_and_lyrics3_and_trailing_v24() {
    let dir = TempTestDir::new("alt-blocks");
    let audio = sample_mp3_audio();
    let audio_sha = sha256_hex(&audio);

    // 1. APEv2 with ONLY 4 ReplayGain keys -> auto-removed after transfer, Ready without remainder prompt!
    let mut d1 = audio.clone();
    d1.extend_from_slice(&build_apev2_tag(
        &[
            ("REPLAYGAIN_TRACK_GAIN", b"-7.12 dB", false),
            ("REPLAYGAIN_TRACK_PEAK", b"0.950000", false),
            ("REPLAYGAIN_ALBUM_GAIN", b"-6.00 dB", false),
            ("REPLAYGAIN_ALBUM_PEAK", b"0.990000", false),
        ],
        true,
    ));
    let (p1, mut ws1, id1) = write_and_add_one(&dir, "ape_rg_only.mp3", &d1);
    assert_eq!(ws1.entry(id1).unwrap().readiness(), ReadinessKind::Ready);
    assert!(ws1.entry(id1).unwrap().needs_summary());
    save_and_verify_ok(&mut ws1, id1);
    let sc1 = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p1))).unwrap();
    assert!(sc1.apev2_blocks.is_empty());
    assert_eq!(sc1.preserved_len, audio.len() as u64);
    assert_eq!(sha256_hex(&read_file_bytes(&p1)[sc1.preserved_start as usize..]), audio_sha);
    assert_eq!(
        sc1.id3v2_blocks[0].frames.iter().filter(|f| f.original_id == "TXXX").count(),
        4
    );

    // 2. APEv2 with ReplayGain + extra field -> ReplayGain checked, remainder requires explicit deletion!
    let mut d2 = audio.clone();
    d2.extend_from_slice(&build_apev2_tag(
        &[
            ("REPLAYGAIN_TRACK_GAIN", b"-4.00 dB", false),
            ("Comment", b"Extra APE field", false),
        ],
        false,
    ));
    let (p2, mut ws2, id2) = write_and_add_one(&dir, "ape_rem.mp3", &d2);
    assert_eq!(ws2.entry(id2).unwrap().readiness(), ReadinessKind::NeedsDecision);
    // Explicitly remove APEv2 remainder -> MUST NOT uncheck ReplayGain!
    ws2.set_explicit_exclusion_by_prefix(&[id2], "ape_rem:", true);
    assert_eq!(ws2.entry(id2).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws2, id2);
    let sc2 = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p2))).unwrap();
    assert!(sc2.apev2_blocks.is_empty());
    assert_eq!(sc2.id3v2_blocks[0].frames.iter().filter(|f| f.original_id == "TXXX").count(), 1);

    // 3. Lyrics3v2 + trailing ID3v2.4 footer + ID3v1
    let mut d3 = Vec::new();
    // Add unusual prefix bytes + zeros + audio + incomplete trailing MPEG frame!
    let mut preserved = vec![0x00, 0x00, b'I', b'D', b'3', 0xFF, 0x00]; // fake ID3 inside preserved!
    preserved.extend_from_slice(&audio);
    preserved.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00, 0xAA, 0xBB]); // incomplete last MPEG frame
    let pres_sha = sha256_hex(&preserved);
    d3.extend_from_slice(&preserved);
    d3.extend_from_slice(&build_lyrics3v2(b"IND00003110LYR00012[00:01]Verse"));
    d3.extend_from_slice(&make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Trailing Title"))],
        false,
        false,
        true, // trailing footer 3DI!
        0,
    ));
    d3.extend_from_slice(&make_id3v1(b"V1 Old", b"V1 Artist", b"", b"", b"", None, 147, 0));

    let (p3, mut ws3, id3) = write_and_add_one(&dir, "combo_tail.mp3", &d3);
    assert_eq!(ws3.entry(id3).unwrap().readiness(), ReadinessKind::NeedsDecision);
    ws3.set_explicit_exclusion_by_prefix(&[id3], "lyrics3:", true);
    assert_eq!(ws3.entry(id3).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws3, id3);

    let saved3 = read_file_bytes(&p3);
    let sc3 = scan_mp3_file(&mut Cursor::new(&saved3)).unwrap();
    assert!(sc3.id3v1.is_none());
    assert!(sc3.lyrics3_blocks.is_empty());
    assert_eq!(sc3.id3v2_blocks.len(), 1);
    assert_eq!(sc3.id3v2_blocks[0].offset, 0);
    assert_eq!(sha256_hex(&saved3[sc3.preserved_start as usize..]), pres_sha);
    let an3 = ws3.entry(id3).unwrap().analysis.as_ref().unwrap();
    assert_eq!(an3.title.as_deref(), Some("Trailing Title"));
    assert_eq!(an3.artists, vec!["V1 Artist"]);
    assert_eq!(
        an3.extras.iter().find(|x| x.logical_key == "TCON").unwrap().result_value,
        "Synthpop"
    );
}

#[test]
fn t9_p0_empty_block_cleanup_vs_meaningful_full_clear_and_genre_200_and_nfd() {
    let dir = TempTestDir::new("p0-nfd-genre");

    // 1. TAG + 125 zero bytes -> reliably empty, P0 without full-clear prompt or Blues!
    let mut d_zero = sample_mp3_audio();
    let mut z = vec![0u8; 128];
    z[0..3].copy_from_slice(b"TAG");
    d_zero.extend_from_slice(&z);
    let (p_z, mut ws_z, id_z) = write_and_add_one(&dir, "tag_125_zeros.mp3", &d_zero);
    let plan_z = ws_z.build_save_plan(&[id_z], &HashSet::new());
    assert!(!plan_z.requires_summary);
    assert!(plan_z.full_clear_ids.is_empty()); // NO full-clear confirmation for reliably empty block!
    assert_eq!(plan_z.ready_to_write_ids.len(), 1);
    save_and_verify_ok(&mut ws_z, id_z);
    assert_eq!(read_file_bytes(&p_z), sample_mp3_audio());

    // 2. Spaces-only ID3v1 with genre 0 -> NOT empty, produces Blues!
    let mut d_sp = sample_mp3_audio();
    d_sp.extend_from_slice(&make_id3v1(b"", b"", b"", b"", b"", None, 0, 0x20));
    let (_, ws_sp, id_sp) = write_and_add_one(&dir, "spaces_blues.mp3", &d_sp);
    let an_sp = ws_sp.entry(id_sp).unwrap().analysis.as_ref().unwrap();
    assert_eq!(an_sp.extras.iter().find(|x| x.logical_key == "TCON").unwrap().result_value, "Blues");

    // 3. Genre 200 -> TCON writes ONLY "200", UI unknown_code flag set!
    let mut d_200 = sample_mp3_audio();
    d_200.extend_from_slice(&make_id3v1(b"Song", b"", b"", b"", b"", None, 200, 0x00));
    let (p_200, mut ws_200, id_200) = write_and_add_one(&dir, "genre200.mp3", &d_200);
    let tcon_item = ws_200.entry(id_200).unwrap().analysis.as_ref().unwrap().extras.iter().find(|x| x.logical_key == "TCON").unwrap();
    assert_eq!(tcon_item.result_value, "200");
    assert_eq!(tcon_item.unknown_genre_codes, vec!["200"]);
    save_and_verify_ok(&mut ws_200, id_200);
    let sc_200 = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p_200))).unwrap();
    let tcon_f = sc_200.id3v2_blocks[0].frames.iter().find(|f| f.original_id == "TCON").unwrap();
    match &tcon_f.content {
        ParsedFrameContent::Text { values, .. } => assert_eq!(values[0].decoded_initial, "200"),
        other => panic!("unexpected {other:?}"),
    }

    // 4. Meaningful tag explicitly cleared -> P0 WITH full_clear_ids = [id]!
    let mut d_clr = make_v24_tag(&[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("ClearMe"))], false, false, false, 0);
    d_clr.extend_from_slice(&sample_mp3_audio());
    let (p_clr, mut ws_clr, id_clr) = write_and_add_one(&dir, "clear_all.mp3", &d_clr);
    ws_clr.edit_single_field(id_clr, |ed| ed.title = FieldEdit::Clear);
    let plan_clr = ws_clr.build_save_plan(&[id_clr], &HashSet::new());
    assert_eq!(plan_clr.full_clear_ids, vec![id_clr]);
    save_and_verify_ok(&mut ws_clr, id_clr);
    assert_eq!(read_file_bytes(&p_clr), sample_mp3_audio());

    // 5. Valid NFD UTF-8 in P4 -> does NOT trigger conversion or rewrite!
    let mut d_nfd = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Cafe\u{0301}"))],
        false,
        false,
        false,
        64,
    );
    d_nfd.extend_from_slice(&sample_mp3_audio());
    let (_, ws_nfd, id_nfd) = write_and_add_one(&dir, "nfd.mp3", &d_nfd);
    let plan_nfd = ws_nfd.build_save_plan(&[id_nfd], &HashSet::new());
    assert_eq!(plan_nfd.unchanged_ids, vec![id_nfd]);
    assert!(plan_nfd.ready_to_write_ids.is_empty());

    // 6. French Latin-1 in v2.4 encoding=0 -> can explicitly confirm Latin-1!
    let french_bytes: Vec<u8> = "Été à Paris".chars().map(|c| c as u8).collect();
    let mut d_fr = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_latin1(&french_bytes))],
        false,
        false,
        false,
        0,
    );
    d_fr.extend_from_slice(&sample_mp3_audio());
    let (_, mut ws_fr, id_fr) = write_and_add_one(&dir, "french.mp3", &d_fr);
    assert_eq!(ws_fr.entry(id_fr).unwrap().readiness(), ReadinessKind::NeedsDecision);
    ws_fr.set_encoding_for_file(id_fr, None, LegacyEncoding::Latin1);
    assert_eq!(ws_fr.entry(id_fr).unwrap().readiness(), ReadinessKind::Ready);
    assert_eq!(ws_fr.entry(id_fr).unwrap().analysis.as_ref().unwrap().title.as_deref(), Some("Été à Paris"));
}

#[test]
fn t9_v22_pic_and_ipls_and_rvad_and_corrupted_boundary() {
    let dir = TempTestDir::new("v22-pic-ipls");

    // v2.2 PIC (JPG) -> valid APIC image/jpeg + valid IPLS -> TIPL
    let mut pic_payload = vec![0u8]; // Latin-1
    pic_payload.extend_from_slice(b"JPG");
    pic_payload.push(3); // front cover
    pic_payload.extend_from_slice(b"Cover\0");
    pic_payload.extend_from_slice(&sample_jpeg());

    let mut ipls_payload = vec![3u8];
    ipls_payload.extend_from_slice(b"producer\0George Martin\0engineer\0Geoff Emerick");

    let mut d1 = make_v22_tag(&[make_v22_frame("PIC", &pic_payload)], false);
    d1.extend_from_slice(&make_v23_tag(&[make_v23_frame("IPLS", [0, 0], &ipls_payload)], false, false, 0));
    d1.extend_from_slice(&sample_mp3_audio());
    let (p1, mut ws1, id1) = write_and_add_one(&dir, "pic_ipls.mp3", &d1);
    assert_eq!(ws1.entry(id1).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws1, id1);
    let sc1 = scan_mp3_file(&mut Cursor::new(read_file_bytes(&p1))).unwrap();
    let apic = sc1.id3v2_blocks[0].frames.iter().find(|f| f.original_id == "APIC").unwrap();
    match &apic.content {
        ParsedFrameContent::Picture { mime_type, picture_type, .. } => {
            assert_eq!(mime_type, "image/jpeg");
            assert_eq!(*picture_type, 3);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(sc1.id3v2_blocks[0].frames.iter().any(|f| f.original_id == "TIPL"));

    // RVAD in v2.3 -> NOT renamed to RVA2, requires explicit exclusion!
    let mut d_rvad = make_v23_tag(&[make_v23_frame("RVAD", [0, 0], &[0, 16, 0, 1, 0, 1])], false, false, 0);
    d_rvad.extend_from_slice(&sample_mp3_audio());
    let (_, mut ws_r, id_r) = write_and_add_one(&dir, "rvad.mp3", &d_rvad);
    assert_eq!(ws_r.entry(id_r).unwrap().readiness(), ReadinessKind::NeedsDecision);
    ws_r.set_explicit_exclusion_by_prefix(&[id_r], "unsup:", true);
    assert_eq!(ws_r.entry(id_r).unwrap().readiness(), ReadinessKind::Ready);

    // Ambiguous/corrupted tag boundary at offset 0 (ID3 header claiming huge size past EOF) -> Unsupported!
    let mut d_bad = b"ID3\x04\x00\x00\x0F\x7F\x7F\x7F".to_vec();
    d_bad.extend_from_slice(&sample_mp3_audio());
    let (_, ws_b, id_b) = write_and_add_one(&dir, "bad_bound.mp3", &d_bad);
    assert_eq!(ws_b.entry(id_b).unwrap().readiness(), ReadinessKind::Unsupported);
}
