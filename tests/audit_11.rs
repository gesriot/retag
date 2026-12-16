//! Аудит 11. Ограничения при разделении и выбор даты. Файлы только во временной папке.
mod common;
use common::*;
use retag::{
    model::{FieldEdit, ReadinessKind},
    workspace::{BatchEditRequest, BatchFieldAction, Workspace},
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};
fn old(k: &str, v: &str, flags: u8) -> Vec<u8> {
    make_v23_frame(k, [flags, 0], &text_payload_latin1(v.as_bytes()))
}
fn new(k: &str, v: &str) -> Vec<u8> {
    make_v24_frame(k, [0, 0], &text_payload_utf8(v))
}
fn v23(frames: Vec<Vec<u8>>) -> Vec<u8> {
    let frames = [vec![old("TALB", "Keep", 0)], frames].concat();
    [make_v23_tag(&frames, false, false, 0), sample_mp3_audio()].concat()
}
fn iso(v: &str) -> Vec<u8> {
    [
        make_v24_tag(
            &[new("TALB", "Keep"), new("TDRC", v)],
            false,
            false,
            false,
            0,
        ),
        sample_mp3_audio(),
    ]
    .concat()
}
fn v1(y: &[u8]) -> Vec<u8> {
    make_id3v1(b"", b"", b"", y, b"", None, 255, 0)
}
fn stamp(p: &Path) -> (u64, i64, i64) {
    let s = fs::metadata(p).unwrap();
    (s.ino(), s.mtime(), s.mtime_nsec())
}
fn has(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|w| w == s)
}
fn ready(w: &Workspace, n: u64) -> ReadinessKind {
    w.entry(n).unwrap().readiness()
}
fn blockers(w: &Workspace, n: u64) -> Vec<String> {
    w.entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .decisions
        .iter()
        .map(|x| x.id.clone())
        .collect()
}
fn choose(w: &mut Workspace, n: u64, prefix: &str, index: usize) {
    let e = w.entry(n).unwrap();
    let c = e
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| c.id.starts_with(prefix))
        .unwrap();
    let id = c.id.clone();
    let token = e.conflict_review_token(c);
    assert!(w.resolve_reviewed_conflict(n, &id, &token, index));
}
fn check_date(w: &mut Workspace, n: u64, p: &Path, expected: &str) {
    assert_eq!(ready(w, n), ReadinessKind::Ready, "{:?}", blockers(w, n));
    save_and_verify_ok(w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &new("TDRC", expected))
            && has(&b, &new("TALB", "Keep"))
            && b.ends_with(&sample_mp3_audio())
    );
    assert_eq!(b.windows(4).filter(|s| *s == b"TDRC").count(), 1);
}
fn restricted(k: &str, flags: u8, tail: bool) {
    let mut src = v23(vec![old(k, "One / Two", flags)]);
    if tail {
        src.extend(v1(b""))
    }
    let d = TempTestDir::new("a11-flag");
    let (p, mut w, n) = write_and_add_one(&d, "flag.mp3", &src);
    let before = stamp(&p);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    let q = blockers(&w, n);
    assert_eq!(q.len(), 1);
    let action = w.entry(n).unwrap().slash_split_review_token(k);
    if let Some(t) = action {
        let _ = w.apply_reviewed_slash_split(n, k, &t);
    }
    let state = ready(&w, n);
    let remaining = blockers(&w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    let written_flags = b
        .windows(10)
        .find(|s| s.starts_with(k.as_bytes()))
        .map(|s| s[8]);
    assert!(
        state == ReadinessKind::NeedsDecision
            && remaining.len() == 1
            && plan.ready_to_write_ids.is_empty()
            && r.saved.is_empty()
            && b == src
            && stamp(&p) == before,
        "key={k} flags={flags:#04x} before={q:?} after={remaining:?} state={state:?} saved={} bytes_equal={} flags_on_disk={written_flags:?}",
        r.saved.len(),
        b == src
    );
}
#[test]
fn artist_tag_alter() {
    restricted("TPE1", 0x80, false)
}
#[test]
fn artist_file_alter_deleted_tail() {
    restricted("TPE1", 0x40, true)
}
#[test]
fn artist_both_flags() {
    restricted("TPE1", 0xc0, true)
}
#[test]
fn composer_tag_alter_control() {
    restricted("TCOM", 0x80, false)
}
#[test]
fn composer_file_alter_control() {
    restricted("TCOM", 0x40, true)
}
#[test]
fn artist_read_only_control() {
    restricted("TPE1", 0x20, false)
}
fn allowed(k: &str, flags: u8) {
    let src = v23(vec![old(k, "One / Two", flags)]);
    let d = TempTestDir::new("a11-allowed");
    let (p, mut w, n) = write_and_add_one(&d, "ok.mp3", &src);
    let token = w.entry(n).unwrap().slash_split_review_token(k).unwrap();
    w.apply_reviewed_slash_split(n, k, &token).unwrap();
    assert!(w.apply_reviewed_slash_split(n, k, &token).is_err());
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &make_v24_frame(k, [flags >> 1, 0], b"\x03One\x00Two"))
            && has(&b, &new("TALB", "Keep"))
            && b.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn artist_plain_control() {
    allowed("TPE1", 0)
}
#[test]
fn composer_plain_control() {
    allowed("TCOM", 0)
}
#[test]
fn artist_file_alter_unchanged_outside_control() {
    allowed("TPE1", 0x40)
}
fn multi() -> Vec<u8> {
    v23(vec![
        old("TYER", "2020", 0),
        old("TYER", "2021", 0),
        old("TDAT", "0102", 0),
        old("TDAT", "0203", 0),
        old("TIME", "1234", 0),
    ])
}
fn year(w: &mut Workspace, n: u64, y: &str) {
    w.edit_single_field(n, |e| {
        e.year = FieldEdit::Set(y.into());
        e.year_keep_only = false
    })
}
#[test]
fn manual_year_remains_visible_while_date_is_pending() {
    let d = TempTestDir::new("a11-year");
    let (_, mut w, n) = write_and_add_one(&d, "year.mp3", &multi());
    year(&mut w, n, "2024");
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    let e = w.entry(n).unwrap();
    assert_eq!(e.edits.year, FieldEdit::Set("2024".into()));
    assert_eq!(
        e.analysis.as_ref().unwrap().year_display.as_deref(),
        Some("2024")
    );
}
#[test]
fn invalid_year_checked_before_remaining_components() {
    let d = TempTestDir::new("a11-invalid");
    let (p, mut w, n) = write_and_add_one(&d, "year.mp3", &multi());
    year(&mut w, n, "202x");
    let plan = w.build_save_plan(&[n], &Default::default());
    assert!(plan.ready_to_write_ids.is_empty());
    assert_eq!(fs::read(p).unwrap(), multi());
    assert_eq!(ready(&w, n), ReadinessKind::InputError);
    assert!(
        w.entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .input_errors
            .iter()
            .any(|e| e.field == "year")
    );
}
fn manual_replaces_year(batch: bool) {
    let d = TempTestDir::new("a11-date");
    let (p, mut w, n) = write_and_add_one(&d, "year.mp3", &multi());
    if batch {
        w.apply_batch_edit(
            &[n],
            &BatchEditRequest {
                year: BatchFieldAction::Replace("2024".into()),
                ..Default::default()
            },
        )
    } else {
        year(&mut w, n, "2024")
    }
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    let e = w.entry(n).unwrap();
    let c = e
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| {
            c.candidates
                .iter()
                .any(|o| o.value_preview.contains("0203") || o.value_preview.contains("03-02"))
        })
        .unwrap();
    let id = c.id.clone();
    let t = e.conflict_review_token(c);
    let idx = c
        .candidates
        .iter()
        .position(|o| o.value_preview.contains("0203") || o.value_preview.contains("03-02"))
        .unwrap();
    assert!(w.resolve_reviewed_conflict(n, &id, &t, idx));
    check_date(&mut w, n, &p, "2024-03-02T12:34");
}
#[test]
fn no_redundant_old_year_after_manual_input() {
    manual_replaces_year(false)
}
#[test]
fn no_redundant_old_year_after_batch_replace() {
    manual_replaces_year(true)
}
#[test]
fn no_edits_still_need_both_components_control() {
    let d = TempTestDir::new("a11-both");
    let (p, mut w, n) = write_and_add_one(&d, "year.mp3", &multi());
    assert_eq!(blockers(&w, n).len(), 2);
    choose(&mut w, n, "date-component:TDRC:0:TDAT", 1);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    choose(&mut w, n, "date-component:TDRC:0:TYER", 1);
    check_date(&mut w, n, &p, "2021-03-02T12:34");
}
#[test]
fn clear_all_components_control() {
    let d = TempTestDir::new("a11-clear");
    let (p, mut w, n) = write_and_add_one(&d, "year.mp3", &multi());
    w.edit_single_field(n, |e| e.year = FieldEdit::Clear);
    save_and_verify_ok(&mut w, n);
    assert_eq!(
        fs::read(p).unwrap(),
        [
            make_v24_tag(&[new("TALB", "Keep")], false, false, false, 0),
            sample_mp3_audio()
        ]
        .concat()
    );
}
fn validate_input(src: Vec<u8>, value: &str) {
    let d = TempTestDir::new("a11-input");
    let (p, mut w, n) = write_and_add_one(&d, "year.mp3", &src);
    let before = stamp(&p);
    year(&mut w, n, value);
    let state = ready(&w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    assert!(
        state == ReadinessKind::InputError
            && r.saved.is_empty()
            && stamp(&p) == before
            && fs::read(&p).unwrap() == src,
        "year={value} state={state:?} saved={}",
        r.saved.len()
    );
}
#[test]
fn year_input_rejects_month_without_source() {
    validate_input(v23(vec![]), "2024-05")
}
#[test]
fn year_input_rejects_full_date_without_source() {
    validate_input(v23(vec![]), "2024-05-06")
}
#[test]
fn year_input_rejects_timestamp_without_source() {
    validate_input(v23(vec![]), "2024-05-06T07:08")
}
#[test]
fn year_input_with_source_control() {
    validate_input(iso("2022-03-04"), "2024-05-06")
}
#[test]
fn single_damaged_frame_only_needs_valid_position() {
    let src = iso("2020-01-02\x00bad\x002021-03-04");
    let d = TempTestDir::new("a11-position");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    choose(&mut w, n, "date-parts:TDRC:", 1);
    check_date(&mut w, n, &p, "2021-03-04");
}
#[test]
fn single_damaged_value_no_choice_of_itself() {
    let src = iso("bad");
    let d = TempTestDir::new("a11-damage");
    let (p, w, n) = write_and_add_one(&d, "date.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    assert!(
        w.build_save_plan(&[n], &Default::default())
            .ready_to_write_ids
            .is_empty()
    );
    assert_eq!(fs::read(p).unwrap(), src);
    let q = blockers(&w, n);
    assert_eq!(q.len(), 1, "{q:?}");
    assert_ne!(q[0], "conflict:TDRC");
}
fn preferred(y: &[u8]) {
    let src = [iso("2022-04-03"), v1(y)].concat();
    let d = TempTestDir::new("a11-priority");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    let a = w.entry(n).unwrap().analysis.as_ref().unwrap();
    let c = a
        .conflicts
        .iter()
        .find(|x| x.id == "conflict:TDRC")
        .unwrap();
    assert_eq!(c.candidates.len(), 2);
    assert!(c.candidates.iter().any(|v| v.is_id3v1));
    assert!(!c.blocking, "{:?}", blockers(&w, n));
    check_date(&mut w, n, &p, "2022-04-03")
}
#[test]
fn v2_over_textual_v1_year() {
    preferred(b"n/a")
}
#[test]
fn v2_over_zero_year() {
    preferred(b"0000")
}
#[test]
fn v2_over_valid_older_year_control() {
    preferred(b"2021")
}
#[test]
fn invalid_selected_v1_does_not_save_control() {
    let src = [iso("2022-04-03"), v1(b"n/a")].concat();
    let d = TempTestDir::new("a11-select");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    choose(&mut w, n, "conflict:TDRC", 1);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert!(w.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(p).unwrap(), src);
}

#[test]
fn restricted_split_injected_into_prepared_plan_is_rejected_without_discarding_draft() {
    use retag::tags::{id3v2::FrameStatusFlags, writer::OutputFrame};
    use retag::workspace::SaveOneOutcome;

    for (key, flags, tail) in [
        ("TPE1", 0x80, false),
        ("TPE1", 0x40, true),
        ("TCOM", 0xc0, true),
    ] {
        let mut src = v23(vec![old(key, "One / Two", flags)]);
        if tail {
            src.extend(v1(b""));
        }
        let d = TempTestDir::new("a11-forged-split");
        let (path, mut w, id) = write_and_add_one(&d, "flag.mp3", &src);
        let before = stamp(&path);
        assert!(w.apply_slash_split(id, key).is_err());
        assert!(w.prepare_save_job(id, None).is_err());
        let e = w.entry(id).unwrap();
        let issue = e
            .analysis
            .as_ref()
            .unwrap()
            .extras
            .iter()
            .find(|item| item.requires_explicit_exclusion)
            .unwrap();
        let issue_id = issue.id.clone();
        let review_token = e.extra_review_token(issue);
        assert!(w.set_reviewed_extra_included(id, &issue_id, &review_token, false));
        w.edit_single_field(id, |edits| edits.album = FieldEdit::Set("Draft".into()));
        for strip_flags in [false, true] {
            let mut forged = w.prepare_save_job(id, None).unwrap();
            forged.out_frames.push(OutputFrame::Text {
                id: key.into(),
                values: vec!["One".into(), "Two".into()],
                status_flags: FrameStatusFlags {
                    tag_alter_preservation: !strip_flags && flags & 0x80 != 0,
                    file_alter_preservation: !strip_flags && flags & 0x40 != 0,
                    read_only: false,
                },
            });
            let outcome = w.commit_save_result(Workspace::execute_prepared_save_job(forged));
            assert!(matches!(outcome, SaveOneOutcome::Error(_)));
            assert_eq!(stamp(&path), before);
            assert_eq!(fs::read(&path).unwrap(), src);
            let entry = w.entry(id).unwrap();
            assert_eq!(entry.edits.album, FieldEdit::Set("Draft".into()));
            assert!(entry.decisions.explicit_exclusions.contains_key(&issue_id));
        }
        save_and_verify_ok(&mut w, id);
        assert_eq!(
            fs::read(path).unwrap(),
            [
                make_v24_tag(&[new("TALB", "Draft")], false, false, false, 0),
                sample_mp3_audio(),
            ]
            .concat()
        );
    }
}

#[test]
fn toggling_a_restricted_last_field_leaves_p0_confirmation_and_cancel_in_force() {
    use std::sync::atomic::AtomicBool;

    let src = [
        make_v23_tag(&[old("TPE1", "One / Two", 0x80)], false, false, 0),
        sample_mp3_audio(),
    ]
    .concat();
    let d = TempTestDir::new("a11-last-field");
    let (path, mut w, id) = write_and_add_one(&d, "last.mp3", &src);
    let e = w.entry(id).unwrap();
    let issue = e
        .analysis
        .as_ref()
        .unwrap()
        .extras
        .iter()
        .find(|item| item.requires_explicit_exclusion)
        .unwrap();
    let issue_id = issue.id.clone();
    let token = e.extra_review_token(issue);
    assert!(w.set_reviewed_extra_included(id, &issue_id, &token, false));
    let plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.full_clear_ids, [id]);
    let before = stamp(&path);
    assert!(
        w.execute_save_plan(&plan, Some(&AtomicBool::new(true)))
            .saved
            .is_empty()
    );
    assert_eq!(stamp(&path), before);
    assert_eq!(fs::read(&path).unwrap(), src);
    assert_eq!(
        w.build_save_plan(&[id], &Default::default()).full_clear_ids,
        [id]
    );
    assert!(w.entry(id).unwrap().has_unsaved_changes());
    save_and_verify_ok(&mut w, id);
    assert_eq!(fs::read(path).unwrap(), sample_mp3_audio());
}

#[test]
fn changed_encoding_invalidates_the_reviewed_slash_preview() {
    use retag::encoding::LegacyEncoding;
    let frame = make_v23_frame("TPE1", [0, 0], b"\0\xc0 / Two");
    let d = TempTestDir::new("a11-split-encoding");
    let (path, mut w, id) =
        write_and_add_one(&d, "encoding.mp3", &v23(vec![frame]));
    let e = w.entry(id).unwrap();
    let item = e.analysis.as_ref().unwrap().pending_encodings[0].id.clone();
    w.set_encoding_for_file(id, Some(&item), LegacyEncoding::Latin1);
    let token = w
        .entry(id)
        .unwrap()
        .slash_split_review_token("TPE1")
        .unwrap();
    w.set_encoding_for_file(id, Some(&item), LegacyEncoding::Windows1251);
    assert!(w.apply_reviewed_slash_split(id, "TPE1", &token).is_err());
    w.apply_slash_split(id, "TPE1").unwrap();
    save_and_verify_ok(&mut w, id);
    assert!(has(&fs::read(path).unwrap(), &new("TPE1", "А\0Two")));
}

#[test]
fn one_usable_position_still_requires_explicit_choice_and_ignores_bulk_priority() {
    let src = iso("bad\0bad2\02021-03-04");
    let d = TempTestDir::new("a11-one-position");
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
    let e = w.entry(id).unwrap();
    let a = e.analysis.as_ref().unwrap();
    assert_eq!(a.conflicts.len(), 1);
    assert_eq!(a.conflicts[0].candidates.len(), 1);
    let conflict_id = a.conflicts[0].id.clone();
    let token = e.conflict_review_token(&a.conflicts[0]);
    assert!(!w.accept_reviewed_priority(id, &conflict_id, &token, 0));
    assert_eq!(w.accept_proposed_priority_for_conflicts(&[id]), 0);
    assert_eq!(ready(&w, id), ReadinessKind::NeedsDecision);
    assert!(w.resolve_reviewed_conflict(id, &conflict_id, &token, 0));
    check_date(&mut w, id, &path, "2021-03-04");
}

#[test]
fn day_choice_survives_year_edit_and_reload_keeps_only_the_manual_year() {
    let d = TempTestDir::new("a11-day-choice");
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &multi());
    choose(&mut w, id, "date-component:TDRC:0:TDAT", 1);
    year(&mut w, id, "2024");
    assert_eq!(ready(&w, id), ReadinessKind::Ready);
    let e = w.entry(id).unwrap();
    let conflict = &e.analysis.as_ref().unwrap().conflicts[0];
    let source_id = conflict.id.clone();
    let token = e.conflict_review_token(conflict);
    assert_eq!(conflict.chosen_index, Some(1));
    assert_eq!(
        e.analysis.as_ref().unwrap().full_date_display.as_deref(),
        Some("2024-03-02T12:34")
    );
    w.reload_reapply_edits(id).unwrap();
    assert_eq!(ready(&w, id), ReadinessKind::NeedsDecision);
    assert_eq!(
        w.entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .year_display
            .as_deref(),
        Some("2024")
    );
    assert!(!w.resolve_reviewed_conflict(id, &source_id, &token, 1));
    choose(&mut w, id, &source_id, 1);
    check_date(&mut w, id, &path, "2024-03-02T12:34");
}

#[test]
fn same_remainder_different_blocks_accept_the_edited_year() {
    let head = make_v24_tag(
        &[new("TDRC", "2020-03-02"), new("TALB", "Keep")],
        false,
        false,
        false,
        0,
    );
    let src = [head, iso("2021-03-02T12:34")].concat();
    let d = TempTestDir::new("a11-different-blocks");
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
    assert_eq!(ready(&w, id), ReadinessKind::NeedsDecision);
    year(&mut w, id, "2024");
    check_date(&mut w, id, &path, "2024-03-02T12:34");
}
