//! Независимые проверки Retag, аудит 06. Только синтетические файлы.
mod common;
use common::form::{FormField, FormTestExt};
use common::*;
use retag::{
    encoding::LegacyEncoding,
    model::{FieldEdit, ReadinessKind},
    workspace::{AutonumberOptions, Workspace},
};
use std::{fs, path::Path};
fn frame(i: &str, p: &[u8]) -> Vec<u8> {
    make_v24_frame(i, [0, 0], p)
}
fn text(i: &str, s: &str) -> Vec<u8> {
    frame(i, &text_payload_utf8(s))
}
fn tag(f: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(f, false, false, false, 0)
}
fn song(f: &[Vec<u8>]) -> Vec<u8> {
    [tag(f), sample_mp3_audio()].concat()
}
fn has(b: &[u8], p: &[u8]) -> bool {
    b.windows(p.len()).any(|piece| piece == p)
}
fn inspect(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.len().saturating_sub(sample_mp3_audio().len())]).into_owned()
}
fn album(w: &mut Workspace, n: u64) {
    w.type_field(n, FormField::Album, "Album");
}
fn included(p: &Path, expected: &[u8]) {
    let b = fs::read(p).unwrap();
    assert!(b.ends_with(&sample_mp3_audio()));
    assert!(
        has(&b, expected),
        "expected {expected:?}, got {:?}",
        inspect(&b)
    );
}
fn ready(w: &Workspace, n: u64) -> ReadinessKind {
    w.entry(n).unwrap().readiness()
}

fn auto_total(raw: &str, expected: &str, reset: bool) {
    let d = TempTestDir::new("audit06-total");
    let initial = song(&[text("TRCK", raw), text("TPOS", "1/2")]);
    let (p, mut w, n) = write_and_add_one(&d, "total.mp3", &initial);
    let start = ready(&w, n);
    let t = fs::metadata(&p).unwrap().modified().unwrap();
    let opts = AutonumberOptions {
        reset_per_disc: reset,
        ..Default::default()
    };
    let attempt = w.apply_autonumber(&[n], &opts);
    let plan = w.build_save_plan(&[n], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(b.ends_with(&sample_mp3_audio()));
    assert!(
        (!report.saved.is_empty() && has(&b, &text("TRCK", expected)))
            || (raw.starts_with('0')
                && start == ReadinessKind::NeedsDecision
                && fs::metadata(&p).unwrap().modified().unwrap() == t
                && b == initial
                && report.saved.is_empty()
                && ready(&w, n) != ReadinessKind::Ready),
        "source={raw}, initial={start:?}, attempt={attempt:?}, saved={}, after={:?}",
        report.saved.len(),
        inspect(&b)
    );
}
#[test]
fn repair_zero_keeps_total() {
    auto_total("0/12", "1/12", false)
}
#[test]
fn repair_zero_padded_keeps_total_on_disc() {
    auto_total("00/012", "01/012", true)
}
#[test]
fn valid_padded_total_control() {
    auto_total("03/012", "01/012", false)
}
#[test]
fn repair_invalid_number_above_total_control() {
    auto_total("13/12", "01/12", false)
}

fn uncertain_total(raw: &str, other: Option<&str>) {
    let d = TempTestDir::new("audit06-ambiguous");
    let mut original = vec![];
    if let Some(first) = other {
        original.extend(tag(&[text("TRCK", first)]));
    }
    original.extend(song(&[text("TRCK", raw)]));
    let (p, mut w, n) = write_and_add_one(&d, "uncertain.mp3", &original);
    let mtime = fs::metadata(&p).unwrap().modified().unwrap();
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    let _ = w.apply_autonumber(&[n], &Default::default());
    let status = ready(&w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        rep.saved.is_empty()
            && b == original
            && matches!(
                status,
                ReadinessKind::NeedsDecision | ReadinessKind::InputError
            ),
        "raw={raw:?} other={other:?} => {status:?}, saved={}, after={:?}",
        rep.saved.len(),
        inspect(&b)
    );
    assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), mtime);
}
#[test]
fn auto_cannot_choose_between_totals() {
    uncertain_total("3/13", Some("3/12"))
}
#[test]
fn auto_cannot_drop_malformed_total() {
    uncertain_total("3/bad", None)
}
#[test]
fn auto_cannot_drop_multiple_totals() {
    uncertain_total("3/12\x003/13", None)
}
#[test]
fn auto_cannot_drop_overflow_total() {
    uncertain_total("3/4294967296", None)
}

fn codepage(s: &str) {
    let d = TempTestDir::new("audit06-cp");
    let cp = cp1251_bytes(s);
    let old = song(&[frame("TIT2", &text_payload_latin1(&cp))]);
    let (p, mut w, n) = write_and_add_one(&d, "cp.mp3", &old);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    let shown = w.entry(n).unwrap().analysis.as_ref().unwrap().title.clone();
    save_and_verify_ok(&mut w, n);
    let b = fs::read(&p).unwrap();
    assert!(
        shown.as_deref() == Some(s)
            && has(&b, &text("TIT2", s))
            && b.ends_with(&sample_mp3_audio()),
        "source={cp:x?} expected={s}, shown={shown:?}, written={:?}",
        inspect(&b)
    );
}
#[test]
fn windows1251_no_bom_swapping_le() {
    codepage("яюТест")
}
#[test]
fn windows1251_no_bom_swapping_be() {
    codepage("юяТест")
}
#[test]
fn windows1251_no_bom_swapping_utf8() {
    codepage("п»їТест")
}
#[test]
fn windows1251_control() {
    codepage("Тест")
}

fn composer_choice(reverse: bool, keep_ro: bool) {
    let d = TempTestDir::new("audit06-composer");
    let f = text("TCOM", "A");
    let ro = make_v24_frame("TCOM", [0x10, 0], b"\x03B");
    let (first, second) = if reverse { (&ro, &f) } else { (&f, &ro) };
    let old = [
        tag(std::slice::from_ref(first)),
        song(std::slice::from_ref(second)),
    ]
    .concat();
    let (p, mut w, n) = write_and_add_one(&d, "composer.mp3", &old);
    album(&mut w, n);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    w.resolve_conflict(n, "conflict:TCOM", usize::from(reverse != keep_ro));
    let a = w.entry(n).unwrap().analysis.as_ref().unwrap();
    assert_eq!(
        ready(&w, n),
        ReadinessKind::Ready,
        "chosen={:?}, remaining={:?}",
        a.conflicts,
        a.decisions
    );
    save_and_verify_ok(&mut w, n);
    included(&p, if keep_ro { &ro } else { &f });
    included(&p, &text("TALB", "Album"));
    assert!(!has(&fs::read(p).unwrap(), if keep_ro { &f } else { &ro }));
}

#[test]
fn composer_conflict_keep_unprotected_winner() {
    composer_choice(false, false)
}
#[test]
fn composer_reverse_keep_unprotected_winner() {
    composer_choice(true, false)
}
#[test]
fn composer_keep_protected_control() {
    composer_choice(false, true);
    composer_choice(true, true)
}

#[test]
fn auto_explicit_choice_control() {
    let d = TempTestDir::new("audit06-chosen");
    let input = [tag(&[text("TRCK", "3/12")]), song(&[text("TRCK", "3/13")])].concat();
    let (p, mut w, n) = write_and_add_one(&d, "chosen.mp3", &input);
    w.resolve_conflict(n, "conflict:TRCK", 1);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    w.apply_autonumber(&[n], &Default::default()).unwrap();
    save_and_verify_ok(&mut w, n);
    included(&p, &text("TRCK", "1/13"));
}
#[test]
fn auto_set_total_per_disc_control() {
    let d = TempTestDir::new("audit06-group");
    let mut w = Workspace::new();
    let tracks = [
        ("00/012", "1/2", "01/2"),
        ("3/12", "1/2", "2/2"),
        ("03/012", "2/2", "01/1"),
    ];
    let mut ids = Vec::new();
    let mut paths = Vec::new();
    for (i, (track, disc, _)) in tracks.iter().enumerate() {
        let bytes = song(&[text("TRCK", track), text("TPOS", disc)]);
        let p = d.write_file(&format!("{i}.mp3"), &bytes);
        let n = w.add_files(std::slice::from_ref(&p)).added_ids[0];
        w.build_snapshot_for_entry(n, None).unwrap();
        ids.push(n);
        paths.push(p);
    }
    w.apply_autonumber(
        &ids,
        &AutonumberOptions {
            set_total: true,
            reset_per_disc: true,
            ..Default::default()
        },
    )
    .unwrap();
    for ((n, p), (_, disc, expected)) in ids.into_iter().zip(paths).zip(tracks) {
        save_and_verify_ok(&mut w, n);
        included(&p, &text("TRCK", expected));
        included(&p, &text("TPOS", disc));
    }
}

#[test]
fn autonumber_can_replace_conflicting_numerators_with_one_total() {
    let dir = TempTestDir::new("audit06-numerators");
    let input = [
        tag(&[text("TRCK", "003/012")]),
        song(&[text("TRCK", "6/12")]),
    ]
    .concat();
    let (path, mut ws, id) = write_and_add_one(&dir, "song.mp3", &input);
    let padded = ws.preview_autonumber(&[id], &Default::default()).unwrap();
    assert_eq!(padded.rows[0].number.as_deref(), Some("001/012"));
    let opts = AutonumberOptions {
        keep_leading_zeros: false,
        ..Default::default()
    };
    ws.apply_autonumber(&[id], &opts).unwrap();
    assert_eq!(ready(&ws, id), ReadinessKind::Ready);
    save_and_verify_ok(&mut ws, id);
    included(&path, &text("TRCK", "1/12"));
}

#[test]
fn failed_or_stale_preview_changes_no_drafts() {
    let dir = TempTestDir::new("audit06-atomic");
    let input = song(&[]);
    let (_, mut ws, a) = write_and_add_one(&dir, "A.mp3", &input);
    let b = ws.add_files(&[dir.write_file("B.mp3", &input)]).added_ids[0];
    let ids = [b, a];
    let opts = AutonumberOptions::default();
    let first = ws.preview_autonumber(&ids, &opts).unwrap();
    assert_eq!(first.rows[0].id, a);
    assert_eq!(first.rows[1].number.as_deref(), Some("2"));
    ws.sort_by(retag::workspace::SortColumn::FileName, false);
    assert!(
        ws.apply_autonumber_checked(&ids, &opts, Some(&first.fingerprint))
            .is_err()
    );
    for bad in [
        AutonumberOptions {
            start: u32::MAX,
            ..opts.clone()
        },
        AutonumberOptions {
            min_digits: 7,
            ..opts.clone()
        },
        AutonumberOptions {
            start: 2,
            set_total: true,
            ..opts
        },
    ] {
        assert!(ws.apply_autonumber(&ids, &bad).is_err());
    }
    assert!(ws.unsaved_ids_in(None).is_empty());
}

#[test]
fn explicit_denominator_choice_and_reload_keep_the_original_number_assignment() {
    let dir = TempTestDir::new("audit06-reload");
    let before = [tag(&[text("TRCK", "3/12")]), song(&[text("TRCK", "3/13")])].concat();
    let (path, mut ws, b) = write_and_add_one(&dir, "B.mp3", &before);
    let a = ws
        .add_files(&[dir.write_file("A.mp3", &song(&[]))])
        .added_ids[0];
    ws.sort_by(retag::workspace::SortColumn::FileName, true);
    ws.apply_autonumber(&[a, b], &Default::default()).unwrap();
    assert_eq!(ws.entry(b).unwrap().edits.auto_track.unwrap().number, 2);
    ws.resolve_conflict(b, "conflict:TRCK", 1);
    assert_eq!(
        ws.entry(b)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .track_display
            .as_deref(),
        Some("2/13")
    );
    ws.resolve_conflict(b, "conflict:TRCK", 0);
    assert_eq!(
        ws.entry(b)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .track_display
            .as_deref(),
        Some("2/12")
    );
    ws.resolve_conflict(b, "conflict:TRCK", 1);
    ws.sort_by(retag::workspace::SortColumn::FileName, false);
    fs::write(&path, song(&[text("TRCK", "3/99")])).unwrap();
    ws.reload_reapply_edits(b).unwrap();
    assert_eq!(
        ws.entry(b).unwrap().edits.track,
        FieldEdit::Set("2/13".into())
    );
    assert_eq!(ws.entry(a).unwrap().edits.track, FieldEdit::Set("1".into()));
    save_and_verify_ok(&mut ws, b);
    included(&path, &text("TRCK", "2/13"));
}

#[test]
fn too_large_number_is_a_draft_error_with_the_total_intact() {
    let dir = TempTestDir::new("audit06-over-total");
    let before = song(&[text("TRCK", "3/012")]);
    let (path, mut ws, id) = write_and_add_one(&dir, "track.mp3", &before);
    let opts = AutonumberOptions {
        start: 13,
        ..Default::default()
    };
    let preview = ws.preview_autonumber(&[id], &opts).unwrap();
    assert_eq!(preview.rows[0].number.as_deref(), Some("13/012"));
    assert!(preview.rows[0].problem.is_some());
    ws.apply_autonumber(&[id], &opts).unwrap();
    assert_eq!(ready(&ws, id), ReadinessKind::InputError);
    assert_eq!(
        ws.entry(id).unwrap().edits.track,
        FieldEdit::Set("13/012".into())
    );
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn literal_encoding_matches_previews_for_id3v1_and_both_parts_of_txxx() {
    let dir = TempTestDir::new("audit06-encoding-fields");
    let raw = b"\xef\xbb\xbf\xd2\xe5\xf1\xf2";
    let v1 = [
        sample_mp3_audio(),
        make_id3v1(raw, b"", b"", b"", b"", None, 255, 0),
    ]
    .concat();
    let user_text = [b"\0".as_slice(), raw, b"\0", raw].concat();
    for (n, source, expected) in [
        ("v1", v1, text("TIT2", "п»їТест")),
        (
            "v2",
            song(&[frame("TXXX", &user_text)]),
            text("TXXX", "п»їТест\0п»їТест"),
        ),
    ] {
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{n}.mp3"), &source);
        let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
        assert_eq!(
            analysis.pending_encodings.len(),
            if n == "v2" { 2 } else { 1 }
        );
        for item in &analysis.pending_encodings {
            let selected = item
                .analysis
                .options
                .iter()
                .find(|opt| opt.encoding == LegacyEncoding::Windows1251)
                .unwrap();
            assert_eq!(selected.decoded, "п»їТест");
        }
        ws.set_encoding_for_file(id, None, LegacyEncoding::Windows1251);
        save_and_verify_ok(&mut ws, id);
        included(&path, &expected);
    }
}

#[test]
fn suggested_readings_are_reused_verbatim_and_latin1_keeps_bom_bytes() {
    let dir = TempTestDir::new("audit06-encoding-group");
    let mut ws = Workspace::new();
    let mut cases = vec![];
    for (i, raw) in [b"\xff\xfe\xd2\xe5\xf1\xf2", b"\xfe\xff\xd2\xe5\xf1\xf2"]
        .into_iter()
        .enumerate()
    {
        let initial = song(&[frame("TIT2", &text_payload_latin1(raw))]);
        let path = dir.write_file(&format!("{i}.mp3"), &initial);
        let id = ws.add_files(std::slice::from_ref(&path)).added_ids[0];
        ws.build_snapshot_for_entry(id, None).unwrap();
        let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
        let item = &analysis.pending_encodings[0].analysis;
        let expected = item
            .options
            .iter()
            .find(|opt| opt.encoding == item.suggested)
            .unwrap()
            .decoded
            .clone();
        assert!(!expected.contains('\u{fffd}'));
        cases.push((id, path, expected));
    }
    let ids: Vec<_> = cases.iter().map(|case| case.0).collect();
    assert_eq!(ws.confirm_suggested_encodings(&ids), 2);
    ws.set_encoding_for_file(ids[0], None, LegacyEncoding::Latin1);
    cases[0].2 = "ÿþÒåñò".into();
    for (id, path, expected) in cases {
        save_and_verify_ok(&mut ws, id);
        included(&path, &text("TIT2", &expected));
    }
}
