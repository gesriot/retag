mod common;

use common::*;
use retag::{
    encoding::LegacyEncoding,
    model::{FieldEdit, ReadinessKind},
    workspace::{AutonumberOptions, Workspace},
};
use std::{fs, os::unix::fs::MetadataExt, path::Path, sync::atomic::AtomicBool};

fn text(id: &str, flags: u8, value: &str) -> Vec<u8> {
    make_v24_frame(id, [flags, 0], &text_payload_utf8(value))
}

fn tag(frames: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(frames, false, false, false, 0)
}

fn sources(first: &[Vec<u8>], second: &[Vec<u8>]) -> Vec<u8> {
    [tag(first), tag(second), sample_mp3_audio()].concat()
}

fn stamp(path: &Path) -> (u64, i64, i64) {
    let m = fs::metadata(path).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}

fn choose(w: &mut Workspace, id: u64, key: &str, index: usize) {
    let conflict = format!("conflict:{key}");
    let entry = w.entry(id).unwrap();
    let item = entry
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| c.id == conflict)
        .unwrap();
    let token = entry.conflict_review_token(item);
    assert!(w.resolve_reviewed_conflict(id, &conflict, &token, index));
}

fn exclusion(w: &Workspace, id: u64) -> (String, String) {
    let entry = w.entry(id).unwrap();
    let analysis = entry.analysis.as_ref().unwrap();
    let items: Vec<_> = analysis
        .extras
        .iter()
        .filter(|item| item.requires_explicit_exclusion)
        .collect();
    assert_eq!(items.len(), 1, "{:?}", analysis.decisions);
    (items[0].id.clone(), entry.extra_review_token(items[0]))
}

#[test]
fn stale_exclusion_cannot_authorize_beta_or_its_p0_plan() {
    let original = sources(
        &[text("TIT2", 0x40, "Alpha")],
        &[text("TIT2", 0x40, "Beta")],
    );
    let dir = TempTestDir::new("audit09-source-bound-p0");
    let (path, mut w, id) = write_and_add_one(&dir, "choice.mp3", &original);
    let before = stamp(&path);
    choose(&mut w, id, "TIT2", 0);
    let (issue, alpha) = exclusion(&w, id);
    assert!(w.set_reviewed_extra_included(id, &issue, &alpha, false));
    let plan_alpha = w.build_save_plan(&[id], &Default::default());
    assert_eq!(plan_alpha.full_clear_ids, [id]);

    choose(&mut w, id, "TIT2", 1);
    let (_, beta) = exclusion(&w, id);
    assert_ne!(alpha, beta);
    assert!(!w.set_reviewed_extra_included(id, &issue, &alpha, false));
    assert!(w.execute_save_plan(&plan_alpha, None).saved.is_empty());
    assert_eq!(stamp(&path), before);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );

    choose(&mut w, id, "TIT2", 0);
    assert_eq!(exclusion(&w, id).1, alpha);
    assert_eq!(w.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    choose(&mut w, id, "TIT2", 1);
    assert!(w.set_reviewed_extra_included(id, &issue, &beta, false));
    let plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.full_clear_ids, [id]);
    assert!(
        w.execute_save_plan(&plan, Some(&AtomicBool::new(true)))
            .saved
            .is_empty()
    );
    assert_eq!(stamp(&path), before);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
    assert_eq!(fs::read(path).unwrap(), sample_mp3_audio());
}

#[test]
fn new_ordinary_source_is_written_after_excluding_a_protected_alternative() {
    let a = text("TIT2", 0x40, "Alpha");
    let b = text("TIT2", 0, "Beta");
    let album = text("TALB", 0, "Keep");
    let dir = TempTestDir::new("audit09-ordinary-after-exclusion");
    let (path, mut w, id) = write_and_add_one(
        &dir,
        "ordinary.mp3",
        &sources(&[a, album.clone()], &[b.clone()]),
    );
    choose(&mut w, id, "TIT2", 0);
    let (issue, token) = exclusion(&w, id);
    assert!(w.set_reviewed_extra_included(id, &issue, &token, false));
    choose(&mut w, id, "TIT2", 1);
    assert!(!w.set_reviewed_extra_included(id, &issue, &token, false));
    assert_eq!(
        w.entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .title
            .as_deref(),
        Some("Beta")
    );
    save_and_verify_ok(&mut w, id);
    assert_eq!(
        fs::read(path).unwrap(),
        [tag(&[b, album]), sample_mp3_audio()].concat()
    );
}

#[test]
fn extra_status_flag_exclusion_is_scoped_for_keyed_frames() {
    let dir = TempTestDir::new("audit09-keyed-status");
    for flags in [0x20, 0x40] {
        let a = make_v24_frame("TXXX", [flags, 0], b"\x03Key\0Alpha");
        let b = make_v24_frame("TXXX", [flags, 0], b"\x03Key\0Beta");
        let album = text("TALB", 0, "Keep");
        let original = sources(&[a, album.clone()], &[b]);
        let (path, mut w, id) = write_and_add_one(&dir, &format!("{flags}.mp3"), &original);
        choose(&mut w, id, "TXXX:Key", 0);
        let (issue, a_token) = exclusion(&w, id);
        assert!(w.set_reviewed_extra_included(id, &issue, &a_token, false));
        choose(&mut w, id, "TXXX:Key", 1);
        assert!(!w.set_reviewed_extra_included(id, &issue, &a_token, false));
        assert_eq!(
            w.entry(id).unwrap().readiness(),
            ReadinessKind::NeedsDecision
        );
        assert_eq!(
            w.entry(id)
                .unwrap()
                .analysis
                .as_ref()
                .unwrap()
                .decisions
                .len(),
            1
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        let (_, b_token) = exclusion(&w, id);
        assert!(w.set_reviewed_extra_included(id, &issue, &b_token, false));
        save_and_verify_ok(&mut w, id);
        assert_eq!(
            fs::read(path).unwrap(),
            [tag(&[album]), sample_mp3_audio()].concat()
        );
    }
}

#[test]
fn selected_dates_and_track_totals_survive_partial_edits() {
    let first = [text("TDRC", 0x10, "2020-02-01"), text("TRCK", 0x10, "1/12")];
    let second = [text("TDRC", 0, "2021-11-29T05:20"), text("TRCK", 0, "2/17")];
    let dir = TempTestDir::new("audit09-date-and-total");
    let (path, mut w, id) = write_and_add_one(&dir, "parts.mp3", &sources(&first, &second));
    choose(&mut w, id, "TRCK", 1);
    choose(&mut w, id, "TDRC", 1);
    w.edit_single_field(id, |edit| edit.year = FieldEdit::Set("2023".into()));
    w.apply_autonumber(
        &[id],
        &AutonumberOptions {
            start: 6,
            ..Default::default()
        },
    )
    .unwrap();
    let a = w.entry(id).unwrap().analysis.as_ref().unwrap();
    assert_eq!(a.track_display.as_deref(), Some("6/17"));
    assert_eq!(a.full_date_display.as_deref(), Some("2023-11-29T05:20"));
    save_and_verify_ok(&mut w, id);
    let expected = tag(&[text("TRCK", 0, "6/17"), text("TDRC", 0, "2023-11-29T05:20")]);
    assert_eq!(
        fs::read(path).unwrap(),
        [expected, sample_mp3_audio()].concat()
    );
}

#[test]
fn provisional_priority_does_not_grant_permission_to_clear_protected_field() {
    let a = text("TIT2", 0, "Alpha");
    let b = text("TIT2", 0x10, "Beta");
    let album = text("TALB", 0, "Keep");
    let dir = TempTestDir::new("audit09-clear");
    let original = sources(&[a, album.clone()], &[b.clone()]);
    let (path, mut w, id) = write_and_add_one(&dir, "clear.mp3", &original);
    w.edit_single_field(id, |edit| edit.title = FieldEdit::Clear);
    let entry = w.entry(id).unwrap();
    assert_eq!(entry.readiness(), ReadinessKind::NeedsDecision);
    let analysis = entry.analysis.as_ref().unwrap();
    assert_eq!(analysis.decisions.len(), 1);
    assert_eq!(analysis.decisions[0].id, "conflict:TIT2");
    assert!(
        analysis
            .extras
            .iter()
            .all(|item| !item.requires_explicit_exclusion)
    );
    choose(&mut w, id, "TIT2", 1);
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    assert_eq!(exclusion(&w, id).0, "readonly:TIT2");
    w.revert_basic_field_edit(id, "TIT2");
    assert_eq!(
        w.entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .title
            .as_deref(),
        Some("Beta")
    );
    w.edit_single_field(id, |edit| edit.title = FieldEdit::Clear);
    choose(&mut w, id, "TIT2", 0);
    save_and_verify_ok(&mut w, id);
    assert_eq!(
        fs::read(path).unwrap(),
        [tag(&[album]), sample_mp3_audio()].concat()
    );
}

#[test]
fn roundtrip_codec_and_reload_reject_a_review_of_different_bytes() {
    let before = [
        tag(&[
            make_v24_frame(
                "TIT2",
                [0x10, 0],
                &[b"\0".as_slice(), &cp1251_bytes("Тест")].concat(),
            ),
            text("TALB", 0, "Keep"),
        ]),
        sample_mp3_audio(),
    ]
    .concat();
    let dir = TempTestDir::new("audit09-encoding-reload");
    let (path, mut w, id) = write_and_add_one(&dir, "codec.mp3", &before);
    let (issue, initial) = exclusion(&w, id);
    w.set_encoding_for_file(id, None, LegacyEncoding::Windows1251);
    let (_, confirmed) = exclusion(&w, id);
    assert_ne!(initial, confirmed);
    assert!(!w.set_reviewed_extra_included(id, &issue, &initial, false));
    assert!(w.set_reviewed_extra_included(id, &issue, &confirmed, false));
    w.edit_single_field(id, |edit| edit.album = FieldEdit::Set("Draft".into()));
    assert_eq!(w.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    let stale_plan = w.build_save_plan(&[id], &Default::default());

    let mut replacement = before.clone();
    let chr = replacement.iter().position(|&b| b == 0xd2).unwrap();
    replacement[chr] = 0xcc;
    fs::write(&path, &replacement).unwrap();
    let meta = stamp(&path);
    assert!(w.execute_save_plan(&stale_plan, None).saved.is_empty());
    w.reload_reapply_edits(id).unwrap();
    assert_eq!(
        w.entry(id).unwrap().edits.album,
        FieldEdit::Set("Draft".into())
    );
    assert!(!w.set_reviewed_extra_included(id, &issue, &confirmed, false));
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    assert_eq!(fs::read(&path).unwrap(), replacement);
    assert_eq!(stamp(&path), meta);
    let (_, current) = exclusion(&w, id);
    assert!(w.set_reviewed_extra_included(id, &issue, &current, false));
    assert_eq!(w.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, id);
    assert_eq!(
        fs::read(path).unwrap(),
        [tag(&[text("TALB", 0, "Draft")]), sample_mp3_audio(),].concat()
    );
}
