//! Аудит 12. Частичная правка даты и предварительное чтение похожих кадров.
//! Все данные создаются внутри временных каталогов без обращения к dist.
use retag::encoding::LegacyEncoding;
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
fn year(w: &mut Workspace, n: u64, y: &str) {
    w.edit_single_field(n, |e| {
        e.year = FieldEdit::Set(y.into());
        e.year_keep_only = false
    })
}

fn single24(f: Vec<Vec<u8>>) -> Vec<u8> {
    [make_v24_tag(&f, false, false, false, 0), sample_mp3_audio()].concat()
}
fn flagged(flags: u8, tail: bool) -> Vec<u8> {
    let mut b = single24(vec![
        new("TALB", "Keep"),
        make_v24_frame("TDRC", [flags, 0], b"\x032020-03-02T12:34"),
    ]);
    if tail {
        b.extend(v1(b"2020"));
    }
    b
}
fn batch_year(w: &mut Workspace, n: u64) {
    w.apply_batch_edit(
        &[n],
        &BatchEditRequest {
            year: BatchFieldAction::Replace("2024".into()),
            ..Default::default()
        },
    );
}
fn must_skip(w: &mut Workspace, n: u64, p: &Path, src: &[u8]) {
    let state = ready(w, n);
    let q = blockers(w, n);
    let before = stamp(p);
    let plan = w.build_save_plan(&[n], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    let b = fs::read(p).unwrap();
    assert!(
        state == ReadinessKind::NeedsDecision
            && !q.is_empty()
            && plan.ready_to_write_ids.is_empty()
            && report.saved.is_empty()
            && report.errors.is_empty()
            && b == src
            && stamp(p) == before,
        "state={state:?} questions={q:?} saved={} same_bytes={} same_stamp={} unflagged_2024={} unflagged_2020={} literal_title={}",
        report.saved.len(),
        b == src,
        stamp(p) == before,
        has(&b, &new("TDRC", "2024-03-02T12:34")),
        has(&b, &new("TDRC", "2020-03-02T12:34")),
        has(&b, &new("TIT2", "Òåñò"))
    );
}
fn restricted(flag: u8, tail: bool, batch: bool) {
    let d = TempTestDir::new("a12-flag");
    let src = flagged(flag, tail);
    let (p, mut w, n) = write_and_add_one(&d, "flag.mp3", &src);
    if batch {
        batch_year(&mut w, n)
    } else {
        year(&mut w, n, "2024")
    }
    must_skip(&mut w, n, &p, &src);
    assert_eq!(blockers(&w, n).len(), 1);
}
#[test]
fn partial_year_tag_alter() {
    restricted(0x40, true, false)
}
#[test]
fn partial_year_tag_alter_without_tail() {
    restricted(0x40, false, false)
}
#[test]
fn partial_year_file_alter_removed_tail() {
    restricted(0x20, true, false)
}
#[test]
fn partial_year_file_alter_batch() {
    restricted(0x20, true, true)
}
#[test]
fn partial_year_both_flags_batch() {
    restricted(0x60, true, true)
}
#[test]
fn partial_year_readonly_control() {
    restricted(0x10, false, false)
}
#[test]
fn partial_year_valid_file_alter_keeps_flag() {
    let d = TempTestDir::new("a12-fap");
    let (p, mut w, n) = write_and_add_one(&d, "f.mp3", &flagged(0x20, false));
    year(&mut w, n, "2024");
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(
            &b,
            &make_v24_frame("TDRC", [0x20, 0], b"\x032024-03-02T12:34")
        ) && b.ends_with(&sample_mp3_audio()),
        "unflagged_date={}",
        has(&b, &new("TDRC", "2024-03-02T12:34"))
    );
}
#[test]
fn partial_year_plain_control() {
    let d = TempTestDir::new("a12-ok");
    let (p, mut w, n) = write_and_add_one(&d, "ok.mp3", &iso("2020-03-02T12:34"));
    year(&mut w, n, "2024");
    check_date(&mut w, n, &p, "2024-03-02T12:34");
}
fn repair(src: Vec<u8>, batch: bool, expected: &str) {
    let d = TempTestDir::new("a12-repair");
    let (p, mut w, n) = write_and_add_one(&d, "fix.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    if batch {
        batch_year(&mut w, n)
    } else {
        year(&mut w, n, "2024")
    }
    check_date(&mut w, n, &p, expected);
}
fn leap(y: Option<&str>) -> Vec<u8> {
    let mut f = vec![old("TDAT", "2902", 0), old("TIME", "1345", 0)];
    if let Some(y) = y {
        f.insert(0, old("TYER", y, 0))
    }
    v23(f)
}
#[test]
fn missing_year() {
    repair(leap(None), false, "2024-02-29T13:45")
}
#[test]
fn missing_year_batch() {
    repair(leap(None), true, "2024-02-29T13:45")
}
#[test]
fn replace_non_leap_year() {
    repair(leap(Some("2021")), false, "2024-02-29T13:45")
}
#[test]
fn replace_invalid_ascii_year() {
    repair(leap(Some("XXXX")), false, "2024-02-29T13:45")
}
#[test]
fn repair_v22_missing_year() {
    let frame = |k: &str, s: &str| make_v22_frame(k, &text_payload_latin1(s.as_bytes()));
    let src = [
        make_v22_tag(
            &[
                frame("TAL", "Keep"),
                frame("TDA", "0203"),
                frame("TIM", "1234"),
            ],
            false,
        ),
        sample_mp3_audio(),
    ]
    .concat();
    repair(src, false, "2024-03-02T12:34")
}
fn invalid_after_edit(src: Vec<u8>, y: &str) {
    let d = TempTestDir::new("a12-invalid");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    year(&mut w, n, y);
    let before = stamp(&p);
    let plan = w.build_save_plan(&[n], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    assert!(
        plan.ready_to_write_ids.is_empty()
            && r.saved.is_empty()
            && fs::read(&p).unwrap() == src
            && stamp(&p) == before
    );
}
#[test]
fn still_impossible_on_feb29_control() {
    invalid_after_edit(leap(None), "2023")
}
#[test]
fn missing_day_for_time_control() {
    invalid_after_edit(v23(vec![old("TIME", "1345", 0)]), "2024")
}
#[test]
fn invalid_day_control() {
    invalid_after_edit(v23(vec![old("TDAT", "3104", 0)]), "2024")
}
#[test]
fn protected_day_control() {
    invalid_after_edit(v23(vec![old("TDAT", "2902", 0x80)]), "2024")
}
#[test]
fn valid_day_choice_survives_year_edit() {
    let d = TempTestDir::new("a12-day");
    let src = v23(vec![
        old("TYER", "2020", 0),
        old("TDAT", "0102", 0),
        old("TDAT", "0203", 0),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "day.mp3", &src);
    choose(&mut w, n, "conflict:TDRC", 1);
    year(&mut w, n, "2024");
    check_date(&mut w, n, &p, "2024-03-02");
}

fn reenter_same_year(flag: u8, tail: bool) {
    let d = TempTestDir::new("a12-reenter");
    let src = flagged(flag, tail);
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    w.edit_single_field(n, |e| e.album = FieldEdit::Set("Updated".into()));
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    year(&mut w, n, "2020");
    must_skip(&mut w, n, &p, &src);
}
#[test]
fn tag_alter_after_identical_year_input() {
    reenter_same_year(0x40, false)
}
#[test]
fn file_alter_after_identical_year_input() {
    reenter_same_year(0x20, true)
}
#[test]
fn identical_year_after_batch_input() {
    let d = TempTestDir::new("a12-batch-same");
    let src = flagged(0x40, true);
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    w.apply_batch_edit(
        &[n],
        &BatchEditRequest {
            year: BatchFieldAction::Replace("2020".into()),
            ..Default::default()
        },
    );
    must_skip(&mut w, n, &p, &src);
}

// D2 E5 F1 F2 gives Òåñò in Latin-1 and Тест in Windows-1251.
const CP: &[u8] = b"\0\xd2\xe5\xf1\xf2";
const PREVIEW: &str = "Òåñò";
fn similar(k: &str, reverse: bool, blocks: bool) -> Vec<u8> {
    let literal = new(k, PREVIEW);
    let undecided = make_v24_frame(k, [0, 0], CP);
    if blocks {
        return [
            make_v24_tag(&[new("TALB", "Keep"), literal], false, false, false, 0),
            make_v23_tag(&[make_v23_frame(k, [0, 0], CP)], false, false, 0),
            sample_mp3_audio(),
        ]
        .concat();
    }
    let mut f = if k == "TALB" {
        vec![]
    } else {
        vec![new("TALB", "Keep")]
    };
    if reverse {
        f.extend([undecided, literal])
    } else {
        f.extend([literal, undecided])
    }
    single24(f)
}
fn ambiguous(k: &str, reverse: bool, blocks: bool) {
    let d = TempTestDir::new("a12-text");
    let src = similar(k, reverse, blocks);
    let (p, mut w, n) = write_and_add_one(&d, "text.mp3", &src);
    must_skip(&mut w, n, &p, &src);
    let e = w.entry(n).unwrap();
    let enc = &e.analysis.as_ref().unwrap().pending_encodings;
    assert!(enc.iter().any(|p| {
        p.confirmed.is_none()
            && p.analysis
                .options
                .iter()
                .any(|o| o.encoding == LegacyEncoding::Windows1251 && o.decoded == "Тест")
    }));
}
#[test]
fn provisional_title() {
    ambiguous("TIT2", false, false)
}
#[test]
fn provisional_album() {
    ambiguous("TALB", false, false)
}
#[test]
fn provisional_artist_in_other_block() {
    ambiguous("TPE1", false, true)
}
#[test]
fn provisional_artist_same_block() {
    ambiguous("TPE1", false, false)
}
#[test]
fn provisional_composer() {
    ambiguous("TCOM", false, false)
}
#[test]
fn provisional_genre() {
    ambiguous("TCON", false, false)
}
#[test]
fn provisional_publisher() {
    ambiguous("TPUB", false, false)
}
#[test]
fn provisional_title_reversed_control() {
    ambiguous("TIT2", true, false)
}
fn resolved(k: &str, reverse: bool, cp1251: bool) {
    let d = TempTestDir::new("a12-decoded");
    let src = similar(k, reverse, false);
    let (p, mut w, n) = write_and_add_one(&d, "text.mp3", &src);
    let items = &w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .pending_encodings;
    assert_eq!(items.len(), 1, "missing reading for {k}");
    let item = items[0].id.clone();
    w.set_encoding_for_file(
        n,
        Some(&item),
        if cp1251 {
            LegacyEncoding::Windows1251
        } else {
            LegacyEncoding::Latin1
        },
    );
    if cp1251 {
        must_skip(&mut w, n, &p, &src);
        let e = w.entry(n).unwrap();
        let c = e
            .analysis
            .as_ref()
            .unwrap()
            .conflicts
            .iter()
            .find(|c| c.blocking && c.frame_id == k)
            .unwrap();
        assert_eq!(c.candidates.len(), 2);
        let index = c
            .candidates
            .iter()
            .find(|x| x.value_preview.contains("Тест"))
            .unwrap()
            .index;
        let token = e.conflict_review_token(c);
        let id = c.id.clone();
        assert!(w.resolve_reviewed_conflict(n, &id, &token, index));
    }
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(&p).unwrap();
    let expected = if cp1251 { "Тест" } else { PREVIEW };
    assert!(
        has(&b, &new(k, expected))
            && has(&b, &new("TALB", "Keep"))
            && b.ends_with(&sample_mp3_audio())
    );
    assert_eq!(b.windows(4).filter(|s| *s == k.as_bytes()).count(), 1);
}
#[test]
fn windows_title_then_choose() {
    resolved("TIT2", false, true)
}
#[test]
fn windows_artist_then_choose() {
    resolved("TPE1", false, true)
}
#[test]
fn windows_genre_then_choose() {
    resolved("TCON", false, true)
}
#[test]
fn windows_title_reverse_control() {
    resolved("TIT2", true, true)
}
#[test]
fn confirmed_latin1_permits_merge() {
    resolved("TIT2", false, false)
}
#[test]
fn confirmed_latin1_reverse_control() {
    resolved("TIT2", true, false)
}
#[test]
fn true_unicode_copies_control() {
    let d = TempTestDir::new("a12-nfc");
    let src = single24(vec![new("TIT2", "Café"), new("TIT2", "Cafe\u{301}")]);
    let (p, mut w, n) = write_and_add_one(&d, "nfc.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    assert!(has(&fs::read(p).unwrap(), &new("TIT2", "Café")));
}
#[test]
fn v1_does_not_block_valid_unicode_control() {
    let d = TempTestDir::new("a12-v1");
    let src = [
        single24(vec![new("TIT2", "Тест")]),
        make_id3v1(&CP[1..], b"", b"", b"", b"", None, 255, 0),
    ]
    .concat();
    let (p, mut w, n) = write_and_add_one(&d, "v1.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    assert!(has(&fs::read(p).unwrap(), &new("TIT2", "Тест")));
}
#[test]
fn replaced_title_control() {
    let d = TempTestDir::new("a12-replace");
    let (p, mut w, n) = write_and_add_one(&d, "t.mp3", &similar("TIT2", true, false));
    w.edit_single_field(n, |e| e.title = FieldEdit::Set("Edited".into()));
    save_and_verify_ok(&mut w, n);
    assert!(has(&fs::read(p).unwrap(), &new("TIT2", "Edited")));
}

#[test]
fn same_year_no_other_change_keeps_valid_file_alter() {
    let d = TempTestDir::new("a12-return");
    let src = flagged(0x20, false);
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    year(&mut w, n, "2024");
    year(&mut w, n, "2020");
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(&p).unwrap();
    let diffs: Vec<_> = b
        .iter()
        .zip(&src)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .collect();
    assert!(
        src == b,
        "len {} -> {}, byte differences {:?}",
        src.len(),
        b.len(),
        diffs
    );
}

#[test]
fn date_accounting_rejects_lost_flag_and_reinserted_restricted_date_before_replacement() {
    use retag::tags::{id3v2::FrameStatusFlags, writer::OutputFrame};
    use retag::workspace::SaveOneOutcome;

    for (flag, tail) in [(0x20, false), (0x40, true), (0x20, true), (0x10, false)] {
        let d = TempTestDir::new("a12-forged-date");
        let src = flagged(flag, tail);
        let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
        let before = stamp(&path);
        year(&mut w, id, "2024");
        let restricted = w
            .entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .extras
            .iter()
            .find(|item| item.requires_explicit_exclusion)
            .cloned();
        if let Some(item) = &restricted {
            assert!(w.prepare_save_job(id, None).is_err());
            let token = w.entry(id).unwrap().extra_review_token(item);
            assert!(w.set_reviewed_extra_included(id, &item.id, &token, false));
        }
        let mut job = w.prepare_save_job(id, None).unwrap();
        if restricted.is_some() {
            job.out_frames.push(OutputFrame::Text {
                id: "TDRC".into(),
                values: vec!["2024-03-02T12:34".into()],
                status_flags: Default::default(),
            });
        } else {
            let flags = job
                .out_frames
                .iter_mut()
                .find_map(|frame| match frame {
                    OutputFrame::Text {
                        id, status_flags, ..
                    } if id == "TDRC" => Some(status_flags),
                    _ => None,
                })
                .unwrap();
            assert!(flags.file_alter_preservation);
            *flags = FrameStatusFlags::default();
        }
        let result = w.commit_save_result(Workspace::execute_prepared_save_job(job));
        assert!(matches!(result, SaveOneOutcome::Error(_)));
        assert_eq!(fs::read(&path).unwrap(), src);
        assert_eq!(stamp(&path), before);
        let entry = w.entry(id).unwrap();
        assert_eq!(entry.edits.year, FieldEdit::Set("2024".into()));
        assert_eq!(
            entry.decisions.explicit_exclusions.len(),
            usize::from(restricted.is_some())
        );
        save_and_verify_ok(&mut w, id);
    }
}

#[test]
fn returning_the_year_on_padded_p4_does_not_replace_the_file() {
    let src = [
        make_v24_tag(
            &[make_v24_frame("TDRC", [0x20, 0], b"\x032020-03-02T12:34")],
            false,
            false,
            false,
            777,
        ),
        sample_mp3_audio(),
    ]
    .concat();
    let dir = TempTestDir::new("a12-padded-date");
    let (path, mut w, id) = write_and_add_one(&dir, "date.mp3", &src);
    let before = stamp(&path);
    year(&mut w, id, "2024");
    assert_eq!(
        w.build_save_plan(&[id], &Default::default())
            .ready_to_write_ids,
        [id]
    );
    year(&mut w, id, "2020");
    let plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.unchanged_ids, [id]);
    assert!(w.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(stamp(&path), before);
    assert_eq!(fs::read(path).unwrap(), src);
}

#[test]
fn matched_provisional_component_does_not_drop_a_multivalue_source() {
    let d = TempTestDir::new("a12-multivalue-encoding");
    let src = single24(vec![
        new("TPE1", "Intro\0Òåñò\0End"),
        make_v24_frame("TPE1", [0, 0], b"\0Intro\0\xd2\xe5\xf1\xf2\0End"),
    ]);
    let (path, mut w, id) = write_and_add_one(&d, "artist.mp3", &src);
    must_skip(&mut w, id, &path, &src);
    let encodings = &w
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .pending_encodings;
    assert_eq!(encodings.len(), 1);
    let encoding_id = encodings[0].id.clone();
    assert!(encoding_id.contains(":1:"));
    assert_eq!(w.confirm_suggested_encodings(&[id]), 1);
    must_skip(&mut w, id, &path, &src);
    choose(&mut w, id, "conflict:TPE1", 1);
    save_and_verify_ok(&mut w, id);
    assert!(has(
        &fs::read(path).unwrap(),
        &new("TPE1", "Intro\0Тест\0End")
    ));
}

#[test]
fn reading_change_rejects_stale_conflict_and_split_actions() {
    let d = TempTestDir::new("a12-split-encoding");
    let src = v23(vec![
        make_v23_frame("TPE1", [0, 0], b"\x00\xd2\xe5\xf1\xf2 / Guest"),
        make_v23_frame("TPE1", [0, 0], &text_payload_utf16_le("Òåñò / Guest")),
    ]);
    let (path, mut w, id) = write_and_add_one(&d, "artist.mp3", &src);
    must_skip(&mut w, id, &path, &src);
    let encoding = w
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .pending_encodings[0]
        .id
        .clone();
    w.set_encoding_for_file(id, Some(&encoding), LegacyEncoding::Latin1);
    let slash = w
        .entry(id)
        .unwrap()
        .slash_split_review_token("TPE1")
        .unwrap();
    w.set_encoding_for_file(id, Some(&encoding), LegacyEncoding::Windows1251);
    assert!(w.apply_reviewed_slash_split(id, "TPE1", &slash).is_err());
    let entry = w.entry(id).unwrap();
    let conflict = &entry.analysis.as_ref().unwrap().conflicts[0];
    let conflict_id = conflict.id.clone();
    let token = entry.conflict_review_token(conflict);
    w.set_encoding_for_file(id, Some(&encoding), LegacyEncoding::Latin1);
    assert!(!w.resolve_reviewed_conflict(id, &conflict_id, &token, 0));
    assert_eq!(fs::read(path).unwrap(), src);
}

#[test]
fn matching_tentative_id3v1_is_available_but_does_not_block_unicode() {
    let d = TempTestDir::new("a12-v1-coincidence");
    let src = [
        single24(vec![new("TIT2", PREVIEW)]),
        make_id3v1(&CP[1..], b"", b"", b"", b"", None, 255, 0),
    ]
    .concat();
    let (path, mut w, id) = write_and_add_one(&d, "title.mp3", &src);
    let a = w.entry(id).unwrap().analysis.as_ref().unwrap();
    assert!(a.pending_encodings.is_empty());
    assert!(
        a.conflicts
            .iter()
            .any(|c| !c.blocking && c.candidates.iter().any(|s| s.is_id3v1))
    );
    save_and_verify_ok(&mut w, id);
    assert!(has(&fs::read(path).unwrap(), &new("TIT2", PREVIEW)));
}

#[test]
fn draft_year_does_not_join_date_components_from_separate_blocks() {
    let d = TempTestDir::new("a12-split-blocks");
    let src = [
        make_v23_tag(
            &[old("TALB", "Keep", 0), old("TDAT", "2902", 0)],
            false,
            false,
            0,
        ),
        v23(vec![old("TIME", "1345", 0)]),
    ]
    .concat();
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
    year(&mut w, id, "2024");
    must_skip(&mut w, id, &path, &src);
    choose(&mut w, id, "conflict:TDRC", 0);
    check_date(&mut w, id, &path, "2024-02-29");
}
