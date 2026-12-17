//! Аудит 07. Только синтетические MP3 в отдельном временном каталоге.
mod common;
use common::form::{FormField, FormTestExt};
use common::*;
use retag::{
    model::ReadinessKind,
    tags::{apev2::build_apev2_tag, id3v2::encode_synchsafe, scan_mp3_file},
    workspace::{AutonumberOptions, Workspace},
};
use std::{fs, io::Cursor};
fn text(id: &str, s: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(s))
}
fn tag(f: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(f, false, false, false, 0)
}
fn song(f: &[Vec<u8>]) -> Vec<u8> {
    [tag(f), sample_mp3_audio()].concat()
}
fn has(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|p| p == s)
}
fn extended(ver: u8, unsync: bool, body: &[u8]) -> Vec<u8> {
    [
        b"ID3".as_slice(),
        &[ver, 0, if unsync { 0xc0 } else { 0x40 }],
        &encode_synchsafe(body.len() as u32),
        body,
    ]
    .concat()
}
fn protect(orig: Vec<u8>, edit: bool, ambiguous: bool) {
    let d = TempTestDir::new("audit07-structure");
    let scanned = scan_mp3_file(&mut Cursor::new(&orig)).unwrap();
    let (p, mut w, n) = write_and_add_one(&d, "test.mp3", &orig);
    let mtime = fs::metadata(&p).unwrap().modified().unwrap();
    if edit {
        w.type_field(n, FormField::Album, "Album");
    }
    let state = w.entry(n).unwrap().readiness();
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        b == orig
            && rep.saved.is_empty()
            && !scanned.has_only_reliably_empty_blocks()
            && matches!(
                state,
                ReadinessKind::NeedsDecision | ReadinessKind::Unsupported
            ),
        "edit={edit}, state={state:?}, empty={}, saved={}, size {} -> {}, audio_equal={}, P0_guard={:?}, reasons={:?}",
        scanned.has_only_reliably_empty_blocks(),
        rep.saved.len(),
        orig.len(),
        b.len(),
        b.ends_with(&sample_mp3_audio()),
        plan.full_clear_ids,
        plan.not_ready_reasons
    );
    assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), mtime);
    if ambiguous {
        assert!(
            !scanned.ambiguous_boundaries.is_empty() || state == ReadinessKind::Unsupported,
            "conflicting sizes must not permit deletion"
        );
    }
}
fn leading(t: Vec<u8>) -> Vec<u8> {
    [t, sample_mp3_audio()].concat()
}
fn trailing(t: Vec<u8>) -> Vec<u8> {
    [sample_mp3_audio(), t].concat()
}
fn controlled_empty(t: Vec<u8>) {
    let d = TempTestDir::new("audit07-clean");
    let (p, mut w, n) = write_and_add_one(&d, "empty.mp3", &leading(t));
    let plan = w.build_save_plan(&[n], &Default::default());
    assert!(plan.full_clear_ids.is_empty());
    assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
    assert_eq!(fs::read(p).unwrap(), sample_mp3_audio());
}
#[test]
fn proved_empty_control() {
    controlled_empty(tag(&[]));
    controlled_empty(build_apev2_tag(&[], true));
}
#[test]
fn v24_reserved_extension_data_is_not_padding() {
    protect(
        leading(extended(4, false, b"\0\0\0\x0b\x01\x01\x04DATA")),
        false,
        false,
    );
}
#[test]
fn v24_unknown_extension_with_title_album_edit() {
    let body = [
        b"\0\0\0\x0b\x01\x01\x04DATA".as_slice(),
        &text("TIT2", "Test"),
    ]
    .concat();
    protect(leading(extended(4, false, &body)), true, false)
}
#[test]
fn v24_crc_length_is_truncated() {
    protect(
        leading(extended(4, false, b"\0\0\0\x08\x01\x20\x05\x01")),
        false,
        false,
    )
}
#[test]
fn v24_extensions_must_account_for_all_bytes() {
    protect(
        leading(extended(4, false, b"\0\0\0\x0a\x01\0DATA")),
        false,
        false,
    )
}
#[test]
fn v23_unsupported_extended_flags() {
    protect(
        leading(extended(3, false, b"\0\0\0\x06\0\x01\0\0\0\0")),
        false,
        false,
    )
}
#[test]
fn v23_unsync_crc_flag_without_crc() {
    protect(
        leading(extended(3, true, b"\0\0\0\x06\x80\0\0\0\0\0")),
        false,
        false,
    )
}
#[test]
fn v23_nonzero_bytes_in_declared_padding() {
    let f = make_v23_frame("TIT2", [0, 0], b"\0Title");
    let body = [b"\0\0\0\x06\0\0\0\0\0".as_slice(), &[f.len() as u8], &f].concat();
    protect(leading(extended(3, false, &body)), true, false);
}
#[test]
fn supported_extensions_control() {
    for v in [3, 4] {
        let dir = TempTestDir::new("audit07-ext");
        let prefix = if v == 3 {
            make_v23_tag(
                &[make_v23_frame("TIT2", [0, 0], b"\0Title")],
                false,
                true,
                3,
            )
        } else {
            make_v24_tag(&[text("TIT2", "Title")], false, true, false, 3)
        };
        let (p, mut w, n) = write_and_add_one(&dir, "valid.mp3", &leading(prefix));
        save_and_verify_ok(&mut w, n);
        let b = fs::read(&p).unwrap();
        assert!(has(&b, &text("TIT2", "Title")) && b.ends_with(&sample_mp3_audio()));
    }
}
fn conflict_ape() -> Vec<u8> {
    let mut t = build_apev2_tag(&[], true);
    t[44..48].copy_from_slice(&449u32.to_le_bytes());
    t
}
#[test]
fn leading_ape_contradictory_sizes() {
    protect(leading(conflict_ape()), false, true)
}
#[test]
fn leading_ape_contradictory_counts() {
    let mut a = build_apev2_tag(&[], true);
    a[48] = 1;
    protect(leading(a), false, false)
}
#[test]
fn leading_ape_second_header_instead_of_footer() {
    let mut a = build_apev2_tag(&[], true);
    a[55] |= 0x20;
    protect(leading(a), false, false)
}
#[test]
fn trailing_ape_size_mismatch_control() {
    protect(trailing(conflict_ape()), false, true)
}
#[test]
fn trailing_ape_conflicting_footer_presence() {
    let mut a = build_apev2_tag(&[], true);
    a[23] |= 0x40;
    protect(trailing(a), false, false)
}
#[test]
fn trailing_ape_pretends_no_footer() {
    let mut a = build_apev2_tag(&[], false);
    a[23] |= 0x40;
    protect(trailing(a), false, false)
}
#[test]
fn leading_ape_bad_size_with_replaygain() {
    let mut a = build_apev2_tag(&[("REPLAYGAIN_TRACK_GAIN", b"-4.25 dB", false)], true);
    let footer = a.len() - 32;
    a[footer + 12..footer + 16].copy_from_slice(&32u32.to_le_bytes());
    protect(leading(a), true, true)
}
fn repeated_opts(start: u32) -> AutonumberOptions {
    AutonumberOptions {
        start,
        ..Default::default()
    }
}
#[test]
fn pending_then_repeat_and_resolve_control() {
    let dir = TempTestDir::new("audit07-pending");
    let original = [
        tag(&[text("TRCK", "03/012")]),
        song(&[text("TRCK", "03/013")]),
    ]
    .concat();
    let (p, mut w, n) = write_and_add_one(&dir, "numbers.mp3", &original);
    for start in [7, 8] {
        w.apply_autonumber(&[n], &repeated_opts(start)).unwrap();
        assert_eq!(
            w.entry(n).unwrap().readiness(),
            ReadinessKind::NeedsDecision
        );
        assert_eq!(w.entry(n).unwrap().edits.auto_track.unwrap().number, start);
        assert_eq!(fs::read(&p).unwrap(), original);
    }
    w.resolve_conflict(n, "conflict:TRCK", 1);
    assert_eq!(
        w.entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .track_display
            .as_deref(),
        Some("08/013")
    );
    fs::write(&p, song(&[text("TRCK", "9/99"), text("TIT2", "New")])).unwrap();
    w.reload_reapply_edits(n).unwrap();
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(has(&b, &text("TRCK", "08/013")) && has(&b, &text("TIT2", "New")));
}
#[test]
fn pending_then_changed_source_control() {
    let dir = TempTestDir::new("audit07-pending");
    let original = [tag(&[text("TRCK", "3/12")]), song(&[text("TRCK", "3/13")])].concat();
    let (p, mut w, n) = write_and_add_one(&dir, "numbers.mp3", &original);
    w.apply_autonumber(&[n], &repeated_opts(7)).unwrap();
    fs::write(&p, song(&[text("TRCK", "9/99")])).unwrap();
    w.reload_reapply_edits(n).unwrap();
    save_and_verify_ok(&mut w, n);
    assert!(has(&fs::read(p).unwrap(), &text("TRCK", "7/99")));
}

#[test]
fn v24_extended_size_hides_a_title() {
    let f = text("TIT2", "Archived title");
    let body = [
        encode_synchsafe((6 + f.len()) as u32).as_slice(),
        b"\x01\0",
        &f,
    ]
    .concat();
    protect(leading(extended(4, false, &body)), false, false);
}

fn check_exclusion(block: Vec<u8>) {
    for neighbor in [false, true] {
        let mut original = block.clone();
        if neighbor {
            original.extend(tag(&[text("TIT2", "Neighbor")]));
        }
        original.extend(sample_mp3_audio());
        let dir = TempTestDir::new("audit07-exclusion");
        let (p, mut w, n) = write_and_add_one(&dir, "exclude.mp3", &original);
        let choice = |w: &Workspace| {
            let file = w.entry(n).unwrap();
            assert_eq!(file.readiness(), ReadinessKind::NeedsDecision);
            let extras: Vec<_> = file
                .analysis
                .as_ref()
                .unwrap()
                .extras
                .iter()
                .filter(|e| e.requires_explicit_exclusion && !e.explicitly_excluded)
                .collect();
            assert_eq!(extras.len(), 1);
            extras[0].id.clone()
        };
        let id = choice(&w);
        w.set_extra_included(n, &id, false);
        assert_eq!(w.entry(n).unwrap().readiness(), ReadinessKind::Ready);
        let plan = w.build_save_plan(&[n], &Default::default());
        assert_eq!(plan.ready_to_write_ids, vec![n]);
        assert_eq!(plan.full_clear_ids, if neighbor { vec![] } else { vec![n] });
        // Отмена исключения должна сделать план устаревшим.
        w.set_extra_included(n, &id, true);
        assert!(w.execute_save_plan(&plan, None).saved.is_empty());
        assert_eq!(fs::read(&p).unwrap(), original);
        let id = choice(&w);
        w.set_extra_included(n, &id, false);
        let confirmed = w.build_save_plan(&[n], &Default::default());
        assert_eq!(confirmed.full_clear_ids, plan.full_clear_ids);
        assert_eq!(w.execute_save_plan(&confirmed, None).saved.len(), 1);
        let saved = fs::read(&p).unwrap();
        if neighbor {
            assert!(has(&saved, &text("TIT2", "Neighbor")));
            assert!(saved.ends_with(&sample_mp3_audio()));
            assert!(!has(&saved, b"DATA"));
        } else {
            assert_eq!(saved, sample_mp3_audio());
        }
    }
}
#[test]
fn known_unsupported_id3_needs_explicit_exclusion_and_clear_guard() {
    check_exclusion(extended(4, false, b"\0\0\0\x0b\x01\x01\x04DATA"));
}
#[test]
fn known_ape_remainder_exclusion_and_clear_guard_control() {
    check_exclusion(build_apev2_tag(&[("Memo", b"DATA", false)], true));
}
