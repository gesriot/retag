//! Аудит 13. Все пробы создают собственные временные файлы через tests/common.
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

use retag::encoding::LegacyEncoding;

fn must_wait(w: &mut Workspace, n: u64, p: &Path, src: &[u8]) {
    let before = stamp(p);
    let state = ready(w, n);
    let issues = blockers(w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let disk = fs::read(p).unwrap();
    assert!(
        state == ReadinessKind::NeedsDecision
            && !issues.is_empty()
            && plan.ready_to_write_ids.is_empty()
            && rep.saved.is_empty()
            && rep.errors.is_empty()
            && disk == src
            && stamp(p) == before,
        "state={state:?} issues={issues:?} written={} same_bytes={} same_stamp={} literal={}",
        rep.saved.len(),
        disk == src,
        stamp(p) == before,
        has(&disk, "Òåñò".as_bytes())
    );
}

fn people(k: &str, reverse: bool, role: bool, legacy: bool, other_pair: bool) -> Vec<u8> {
    let clear = if role {
        "Òåñò\0Alex"
    } else {
        "Mix\0Òåñò"
    };
    let suffix = if other_pair { "\0Guitar\0Sam" } else { "" };
    let literal = new(k, &format!("{clear}{suffix}"));
    let mut raw = if role {
        b"\0\xd2\xe5\xf1\xf2\0Alex".to_vec()
    } else {
        b"\0Mix\0\xd2\xe5\xf1\xf2".to_vec()
    };
    raw.extend_from_slice(suffix.as_bytes());
    if legacy {
        return [
            make_v24_tag(&[new("TALB", "Keep"), literal], false, false, false, 0),
            make_v23_tag(&[make_v23_frame("IPLS", [0, 0], &raw)], false, false, 0),
            sample_mp3_audio(),
        ]
        .concat();
    }
    let undecided = make_v24_frame(k, [0, 0], &raw);
    let mut f = vec![new("TALB", "Keep")];
    if reverse {
        f.extend([undecided, literal])
    } else {
        f.extend([literal, undecided])
    }
    single24(f)
}

fn pending(k: &str, reverse: bool, role: bool, legacy: bool) {
    let d = TempTestDir::new("a13-people");
    let src = people(k, reverse, role, legacy, false);
    let (p, mut w, n) = write_and_add_one(&d, "people.mp3", &src);
    assert_eq!(w.accept_proposed_priority_for_conflicts(&[n]), 0);
    must_wait(&mut w, n, &p, &src);
    let items = &w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .pending_encodings;
    assert_eq!(items.len(), 1);
    assert!(
        items[0].confirmed.is_none()
            && items[0]
                .analysis
                .options
                .iter()
                .any(|x| x.encoding == LegacyEncoding::Windows1251 && x.decoded == "Тест")
    );
}
#[test]
fn tipl_name() {
    pending("TIPL", false, false, false)
}
#[test]
fn tmcl_name() {
    pending("TMCL", false, false, false)
}
#[test]
fn tipl_role() {
    pending("TIPL", false, true, false)
}
#[test]
fn tmcl_role() {
    pending("TMCL", false, true, false)
}
#[test]
fn tipl_and_ipls_name() {
    pending("TIPL", false, false, true)
}
#[test]
fn tipl_reverse_control() {
    pending("TIPL", true, false, false)
}
#[test]
fn tmcl_reverse_control() {
    pending("TMCL", true, false, false)
}

fn read_pairs(k: &str, reverse: bool, cp: bool, role: bool) {
    let d = TempTestDir::new("a13-pairs");
    let src = people(k, reverse, role, false, true);
    let (p, mut w, n) = write_and_add_one(&d, "pairs.mp3", &src);
    let items = &w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .pending_encodings;
    assert_eq!(items.len(), 1);
    let item = items[0].id.clone();
    w.set_encoding_for_file(
        n,
        Some(&item),
        if cp {
            LegacyEncoding::Windows1251
        } else {
            LegacyEncoding::Latin1
        },
    );
    let value = if cp {
        must_wait(&mut w, n, &p, &src);
        let e = w.entry(n).unwrap();
        let c = e
            .analysis
            .as_ref()
            .unwrap()
            .conflicts
            .iter()
            .find(|c| c.frame_id == k && c.blocking)
            .unwrap();
        assert_eq!(c.candidates.len(), 2);
        let idx = c
            .candidates
            .iter()
            .find(|v| v.value_preview.contains("Тест"))
            .unwrap()
            .index;
        let id = c.id.clone();
        let token = e.conflict_review_token(c);
        assert!(w.resolve_reviewed_conflict(n, &id, &token, idx));
        "Тест"
    } else {
        "Òåñò"
    };
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    let head = if role {
        format!("{value}\0Alex")
    } else {
        format!("Mix\0{value}")
    };
    assert!(
        has(&b, &new(k, &format!("{head}\0Guitar\0Sam")))
            && has(&b, &new("TALB", "Keep"))
            && b.ends_with(&sample_mp3_audio())
    );
    assert_eq!(b.windows(4).filter(|s| *s == k.as_bytes()).count(), 1);
}
#[test]
fn tipl_resolve_two_pairs() {
    read_pairs("TIPL", false, true, false)
}
#[test]
fn tmcl_resolve_role_two_pairs() {
    read_pairs("TMCL", false, true, true)
}
#[test]
fn tipl_confirm_matching_latin1() {
    read_pairs("TIPL", false, false, false)
}
#[test]
fn tipl_reverse_choose_cp_control() {
    read_pairs("TIPL", true, true, false)
}
#[test]
fn tmcl_reverse_confirm_latin1_control() {
    read_pairs("TMCL", true, false, false)
}
#[test]
fn tipl_true_unicode_copies_control() {
    let d = TempTestDir::new("a13-nfc");
    let src = single24(vec![
        new("TIPL", "Mix\0Café"),
        new("TIPL", "Mix\0Cafe\u{301}"),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "nfc.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    assert!(
        w.entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .conflicts
            .is_empty()
    );
    // Exercise the writer deliberately. NFC equivalence alone need not rewrite an unchanged P4 file.
    w.edit_single_field(n, |edits| edits.album = FieldEdit::Set("Updated".into()));
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(has(&b, &new("TALB", "Updated")));
    assert!(has(&b, &new("TIPL", "Mix\0Café")));
    assert_eq!(b.windows(4).filter(|s| *s == b"TIPL").count(), 1);
}

fn dayblock(y: &str, tm: bool, flag: u8) -> Vec<u8> {
    let mut f = vec![old("TYER", y, flag), old("TDAT", "0203", 0)];
    if tm {
        f.push(old("TIME", "2145", 0))
    }
    make_v23_tag(&f, false, false, 0)
}
fn dates(reverse: bool, protected: u8) -> Vec<u8> {
    let a = dayblock("2020", false, 0);
    let b = dayblock("2021", protected == 0, protected);
    if reverse {
        [b, a, v23(vec![])].concat()
    } else {
        [a, b, v23(vec![])].concat()
    }
}
fn date_choice(src: Vec<u8>, index: usize, batch: bool, with_time: bool) {
    let d = TempTestDir::new("a13-date");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    choose(&mut w, n, "conflict:TDRC", index);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    let before = if with_time {
        "2021-03-02T21:45"
    } else {
        "2020-03-02"
    };
    assert_eq!(
        w.entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .full_date_display
            .as_deref(),
        Some(before)
    );
    if batch {
        w.apply_batch_edit(
            &[n],
            &BatchEditRequest {
                year: BatchFieldAction::Replace("2024".into()),
                ..Default::default()
            },
        );
    } else {
        year(&mut w, n, "2024")
    }
    let after = if with_time {
        "2024-03-02T21:45"
    } else {
        "2024-03-02"
    };
    check_date(&mut w, n, &p, after);
    assert_eq!(
        w.entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .full_date_display
            .as_deref(),
        Some(after)
    );
}
#[test]
fn chosen_day_no_time() {
    date_choice(dates(false, 0), 0, false, false)
}
#[test]
fn chosen_day_reversed() {
    date_choice(dates(true, 0), 1, false, false)
}
#[test]
fn chosen_day_batch() {
    date_choice(dates(false, 0), 0, true, false)
}
#[test]
fn chosen_day_unselected_readonly() {
    date_choice(dates(false, 0x20), 0, false, false)
}
#[test]
fn chosen_day_unselected_tag_alter() {
    date_choice(dates(true, 0x80), 1, false, false)
}
#[test]
fn chosen_day_unselected_file_alter() {
    date_choice(dates(true, 0x40), 1, true, false)
}
#[test]
fn chosen_day_unselected_readonly_same_block() {
    let src = v23(vec![
        old("TYER", "2020", 0),
        old("TYER", "2021", 0x20),
        old("TDAT", "0203", 0),
    ]);
    date_choice(src, 0, false, false)
}
#[test]
fn chosen_with_time_control() {
    date_choice(dates(false, 0), 1, false, true)
}
#[test]
fn chosen_with_time_reverse_batch_control() {
    date_choice(dates(true, 0), 0, true, true)
}
#[test]
fn chosen_day_modern_control() {
    let src = single24(vec![
        new("TDRC", "2020-03-02"),
        new("TDRC", "2021-03-02T21:45"),
        new("TALB", "Keep"),
    ]);
    date_choice(src, 0, false, false)
}
#[test]
fn no_prior_choice_keep_precise_source_control() {
    let d = TempTestDir::new("a13-detail");
    let (p, mut w, n) = write_and_add_one(&d, "auto.mp3", &dates(false, 0));
    year(&mut w, n, "2024");
    check_date(&mut w, n, &p, "2024-03-02T21:45")
}
#[test]
fn selected_protected_still_protected_control() {
    let d = TempTestDir::new("a13-ro");
    let src = dates(false, 0x20);
    let (p, mut w, n) = write_and_add_one(&d, "ro.mp3", &src);
    choose(&mut w, n, "conflict:TDRC", 1);
    year(&mut w, n, "2024");
    must_wait(&mut w, n, &p, &src)
}
#[test]
fn equivalent_source_restriction_not_bypassed_control() {
    let d = TempTestDir::new("a13-equivalent");
    let src = v23(vec![
        old("TYER", "2020", 0),
        old("TYER", "2020", 0x20),
        old("TDAT", "0203", 0),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "ro.mp3", &src);
    year(&mut w, n, "2024");
    must_wait(&mut w, n, &p, &src)
}

fn outside(album: &str, k: &str, flag: u8) -> Vec<u8> {
    [
        make_v23_tag(
            &[old("TALB", album, 0), old(k, "One / Two", flag)],
            false,
            false,
            0,
        ),
        sample_mp3_audio(),
    ]
    .concat()
}
fn reload(k: &str, discard: bool, twice: bool, flag: u8) {
    let d = TempTestDir::new("a13-reload");
    let (p, mut w, n) = write_and_add_one(&d, "reload.mp3", &outside("Keep", k, 0));
    w.edit_single_field(n, |e| e.title = FieldEdit::Set("User".into()));
    let token = w.entry(n).unwrap().slash_split_review_token(k).unwrap();
    w.apply_reviewed_slash_split(n, k, &token).unwrap();
    let external = outside("New Album", k, flag);
    fs::write(&p, &external).unwrap();
    let st = stamp(&p);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert!(w.execute_save_plan(&plan, None).saved.is_empty());
    assert!(w.entry(n).unwrap().externally_modified);
    assert_eq!(stamp(&p), st);
    assert_eq!(fs::read(&p).unwrap(), external);
    if discard {
        w.reload_discard_edits(n).unwrap()
    } else {
        w.reload_reapply_edits(n).unwrap()
    }
    assert!(w.apply_reviewed_slash_split(n, k, &token).is_err());
    if flag != 0 {
        must_wait(&mut w, n, &p, &external);
        return;
    }
    let album = if twice {
        fs::write(&p, outside("Another", k, 0)).unwrap();
        w.reload_reapply_edits(n).unwrap();
        "Another"
    } else {
        "New Album"
    };
    save_and_verify_ok(&mut w, n);
    let b = fs::read(&p).unwrap();
    assert!(b.ends_with(&sample_mp3_audio()) && has(&b, &new("TALB", album)));
    assert_eq!(has(&b, &new("TIT2", "User")), !discard);
    assert!(
        has(&b, &new(k, if discard { "One / Two" } else { "One\0Two" })),
        "key={k} literal={} title_present={} album={album}",
        has(&b, &new(k, "One / Two")),
        has(&b, &new("TIT2", "User"))
    );
}
#[test]
fn artist_split_reapplied() {
    reload("TPE1", false, false, 0)
}
#[test]
fn composer_split_reapplied() {
    reload("TCOM", false, false, 0)
}
#[test]
fn artist_split_reapplied_twice() {
    reload("TPE1", false, true, 0)
}
#[test]
fn composer_split_reapplied_twice() {
    reload("TCOM", false, true, 0)
}
#[test]
fn artist_split_discarded_control() {
    reload("TPE1", true, false, 0)
}
#[test]
fn composer_split_discarded_control() {
    reload("TCOM", true, false, 0)
}
#[test]
fn new_artist_readonly_control() {
    reload("TPE1", false, false, 0x20)
}
#[test]
fn new_composer_tag_alter_control() {
    reload("TCOM", false, false, 0x80)
}

#[test]
fn pair_reading_tracks_each_position_and_invalidates_old_choice() {
    let d = TempTestDir::new("a13-positions");
    let src = single24(vec![
        new("TIPL", "Mix\0Alex\0Òåñò\0Òåñò"),
        make_v24_frame("TIPL", [0, 0], b"\0Mix\0Alex\0\xd2\xe5\xf1\xf2\0\xd2\xe5\xf1\xf2"),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "pairs.mp3", &src);
    let entry = w.entry(n).unwrap();
    let items = &entry.analysis.as_ref().unwrap().pending_encodings;
    assert!(items[0].field_label.ends_with("пара 2 · роль"));
    assert!(items[1].field_label.ends_with("пара 2 · имя"));
    let id = "extra:TIPL";
    let token = entry.extra_review_token(&entry.analysis.as_ref().unwrap().extras[0]);
    assert!(w.set_reviewed_extra_included(n, id, &token, false));
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    assert!(w.set_reviewed_extra_included(n, id, &token, true));
    must_wait(&mut w, n, &p, &src);

    assert_eq!(w.confirm_suggested_encodings(&[n]), 2);
    let e = w.entry(n).unwrap();
    let a = e.analysis.as_ref().unwrap();
    let conflict = a.conflicts.iter().find(|item| item.frame_id == "TIPL").unwrap();
    let slot = conflict.candidates.iter().find(|v| v.value_preview.contains("Тест: Тест")).unwrap().index;
    let stale = e.conflict_review_token(conflict);
    assert!(w.resolve_reviewed_conflict(n, "conflict:TIPL", &stale, slot));
    let name = w.entry(n).unwrap().analysis.as_ref().unwrap().pending_encodings[1].id.clone();
    w.set_encoding_for_file(n, Some(&name), LegacyEncoding::Latin1);
    assert!(!w.resolve_reviewed_conflict(n, "conflict:TIPL", &stale, slot));
    must_wait(&mut w, n, &p, &src);
    choose(&mut w, n, "conflict:TIPL", slot);
    save_and_verify_ok(&mut w, n);
    assert!(has(&fs::read(p).unwrap(), &new("TIPL", "Mix\0Alex\0Тест\0Òåñò")));
}

#[test]
fn dropping_a_pair_from_the_prepared_output_does_not_replace_the_file() {
    use retag::{fs_macos::ReplaceError, tags::writer::OutputFrame};
    let d = TempTestDir::new("a13-plan");
    let src = people("TIPL", false, false, false, true);
    let (p, mut w, n) = write_and_add_one(&d, "pairs.mp3", &src);
    w.edit_single_field(n, |e| e.title = FieldEdit::Set("Draft".into()));
    w.set_encoding_for_file(n, None, LegacyEncoding::Latin1);
    let before = stamp(&p);
    let mut job = w.prepare_save_job(n, None).unwrap();
    let pairs = job.out_frames.iter_mut().find_map(|frame| match frame {
        OutputFrame::InvolvedPeople { pairs, .. } => Some(pairs),
        _ => None,
    }).unwrap();
    assert_eq!(pairs.len(), 2);
    pairs.pop();
    let execution = Workspace::execute_prepared_save_job(job);
    assert!(matches!(execution.result, Err(ReplaceError::VerificationFailed(_))));
    w.commit_save_result(execution);
    assert_eq!(fs::read(&p).unwrap(), src);
    assert_eq!(stamp(&p), before);
    assert_eq!(w.entry(n).unwrap().edits.title, FieldEdit::Set("Draft".into()));
    save_and_verify_ok(&mut w, n);
}

#[test]
fn explicit_leap_date_can_be_reselected_after_an_invalid_year_and_edited_back() {
    let d = TempTestDir::new("a13-date-reselect");
    let src = [
        make_v23_tag(&[old("TALB", "Keep", 0), old("TYER", "2020", 0), old("TDAT", "2902", 0)], false, false, 0),
        dayblock("2021", true, 0), sample_mp3_audio(),
    ].concat();
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    choose(&mut w, n, "conflict:TDRC", 0);
    year(&mut w, n, "2023");
    let analysis = w.entry(n).unwrap().analysis.as_ref().unwrap();
    assert_eq!(analysis.full_date_display.as_deref(), Some("2020-02-29"));
    assert!(analysis.input_errors.iter().any(|error| error.field == "year"));
    choose(&mut w, n, "conflict:TDRC", 1);
    assert_eq!(w.entry(n).unwrap().analysis.as_ref().unwrap().full_date_display.as_deref(), Some("2023-03-02T21:45"));
    choose(&mut w, n, "conflict:TDRC", 0);
    year(&mut w, n, "2020");
    check_date(&mut w, n, &p, "2020-02-29");
}

#[test]
fn proposed_date_priority_alone_cannot_discard_the_guarded_legacy_source() {
    let d = TempTestDir::new("a13-priority");
    let src = [dayblock("2020", false, 0), dayblock("2021", true, 0x20), sample_mp3_audio()].concat();
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    assert_eq!(w.accept_proposed_priority_for_conflicts(&[n]), 1);
    year(&mut w, n, "2024");
    must_wait(&mut w, n, &p, &src);
}

#[test]
fn ambiguous_split_stays_in_review_until_a_fresh_decision() {
    let d = TempTestDir::new("a13-split-review");
    let (p, mut w, n) = write_and_add_one(&d, "split.mp3", &outside("Keep", "TPE1", 0));
    w.apply_slash_split(n, "TPE1").unwrap();
    let external = v23(vec![old("TPE1", "One / Two", 0), old("TPE1", "One / Two", 0)]);
    fs::write(&p, &external).unwrap();
    w.reload_reapply_edits(n).unwrap();
    let unchanged_stamp = stamp(&p);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(plan.not_ready_ids, [n]);
    assert!(w.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(stamp(&p), unchanged_stamp);
    assert_eq!(fs::read(&p).unwrap(), external);
    let stale = w.entry(n).unwrap().reload_split_review_token("TPE1").unwrap();
    w.reload_reapply_edits(n).unwrap();
    assert!(!w.discard_reviewed_reload_split(n, "TPE1", &stale));
    w.apply_slash_split(n, "TPE1").unwrap();
    assert!(w.entry(n).unwrap().reload_mismatches.is_empty());
    save_and_verify_ok(&mut w, n);
    assert!(has(&fs::read(p).unwrap(), &new("TPE1", "One\0Two")));
}

#[test]
fn unchanged_confirmed_legacy_reading_rebinds_across_frame_positions() {
    let d = TempTestDir::new("a13-split-encoding");
    let source = make_v23_frame("TCOM", [0, 0], b"\0\xd2\xe5\xf1\xf2 / Two");
    let (p, mut w, n) = write_and_add_one(&d, "split.mp3", &v23(vec![source.clone()]));
    w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    w.apply_slash_split(n, "TCOM").unwrap();
    fs::write(&p, v23(vec![old("TIT2", "An external title", 0), source])).unwrap();
    w.reload_reapply_edits(n).unwrap();
    save_and_verify_ok(&mut w, n);
    let bytes = fs::read(p).unwrap();
    assert!(has(&bytes, &new("TCOM", "Тест\0Two")));
    assert!(has(&bytes, &new("TIT2", "An external title")));
}
