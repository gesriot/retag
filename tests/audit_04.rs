//! Отдельный набор для четвёртой проверки Retag. Только синтетические MP3.
mod common;
use common::*;
use retag::fs_macos::ReplaceError;
use retag::model::{ExtraEditValue, FieldEdit, ReadinessKind};
use retag::tags::writer::OutputFrame;
use retag::workspace::Workspace;
use std::fs;

fn tag(fs: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(fs, false, false, false, 0)
}
fn song(fs: &[Vec<u8>]) -> Vec<u8> {
    [tag(fs), sample_mp3_audio()].concat()
}
fn text(id: &str, v: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(v))
}
fn album(w: &mut Workspace, id: u64) {
    w.edit_single_field(id, |e| e.album = FieldEdit::Set("Album".into()));
}
fn has(b: &[u8], f: &[u8]) -> bool {
    b.windows(f.len()).any(|v| v == f)
}

fn keep_or_explain(frame: Vec<u8>) {
    let dir = TempTestDir::new("audit04-keep");
    let orig = song(std::slice::from_ref(&frame));
    let (p, mut w, id) = write_and_add_one(&dir, "sample.mp3", &orig);
    album(&mut w, id);
    let status = w.entry(id).unwrap().readiness();
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let after = fs::read(p).unwrap();
    if matches!(
        status,
        ReadinessKind::NeedsDecision | ReadinessKind::Unsupported
    ) {
        assert_eq!(orig, after);
        assert!(rep.saved.is_empty());
        return;
    }
    assert_eq!(rep.saved.len(), 1, "status={status:?}, {rep:?}");
    assert!(after.ends_with(&sample_mp3_audio()));
    assert!(
        has(&after, &frame),
        "saved but changed {:?} -> {:?}",
        String::from_utf8_lossy(&frame),
        String::from_utf8_lossy(&after[..after.len() - sample_mp3_audio().len()])
    );
}

#[test]
fn genre_preserves_whitespace_on_unrelated_edit() {
    keep_or_explain(text("TCON", "  Field recordings  "));
}
#[test]
fn genre_keeps_repeated_values() {
    keep_or_explain(text("TCON", "Ambient\0Jazz\0Ambient"));
}
#[test]
fn genre_preserves_v24_literal_parenthesis() {
    keep_or_explain(text("TCON", "((Live))"));
}
#[test]
fn title_keeps_internal_empty_value() {
    keep_or_explain(text("TIT2", "A\0\0B"));
}
#[test]
fn artists_keep_internal_empty_value() {
    keep_or_explain(text("TPE1", "A\0\0B"));
}
#[test]
fn generic_text_keeps_internal_empty_value() {
    keep_or_explain(text("TIT3", "A\0\0B"));
}
#[test]
fn genre_must_not_silently_drop_invalid_utf8() {
    let dir = TempTestDir::new("audit04-invalid");
    let bad = make_v24_frame("TCON", [0, 0], b"\x03\xff");
    let orig = song(&[bad]);
    let (p, mut w, id) = write_and_add_one(&dir, "bad.mp3", &orig);
    album(&mut w, id);
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    assert!(
        fs::read(p).unwrap() == orig && rep.saved.is_empty(),
        "{rep:?}"
    );
}

fn multi_dates(extra_tag: bool) {
    let dir = TempTestDir::new("audit04-date");
    let tdrc = text("TDRC", "2020\x002021");
    let mut orig = song(std::slice::from_ref(&tdrc));
    if extra_tag {
        orig = [tag(std::slice::from_ref(&tdrc)), orig].concat();
    } else {
        orig.extend(make_id3v1(b"X", b"", b"", b"2020", b"", None, 255, 0));
    }
    let (p, mut w, id) = write_and_add_one(&dir, "dates.mp3", &orig);
    album(&mut w, id);
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    assert_eq!(rep.saved.len(), 1, "{rep:?}");
    let b = fs::read(p).unwrap();
    assert!(has(&b, &tdrc));
}
#[test]
fn duplicate_multidate_blocks_save() {
    multi_dates(true);
}
#[test]
fn multi_date_plus_v1_year_saves() {
    multi_dates(false);
}

fn unexpected_omission(orig: Vec<u8>, fid: &str, edit: impl FnOnce(&mut Workspace, u64)) {
    let dir = TempTestDir::new("audit04-accounting");
    let (p, mut w, id) = write_and_add_one(&dir, "omit.mp3", &orig);
    album(&mut w, id);
    edit(&mut w, id);
    let good = w.prepare_save_job(id, None).unwrap();
    let mut j = good.clone();
    let mtime = modified(&p);
    let n = j.out_frames.len();
    j.out_frames
        .retain(|f| !matches!(f,OutputFrame::Text{id,..} if id==fid));
    assert_eq!(n, j.out_frames.len() + 1, "wrong fixture {fid}");
    let result = Workspace::execute_prepared_save_job(j).result;
    let replaced = fs::read(&p).unwrap() != orig;
    assert!(
        !replaced && matches!(result, Err(ReplaceError::VerificationFailed(_))),
        "removed {fid}: accepted={}, replaced={replaced}",
        result.is_ok()
    );
    assert_eq!(modified(&p), mtime);
    assert_eq!(fs::read(&p).unwrap(), orig);
    assert!(Workspace::execute_prepared_save_job(good).result.is_ok());
    assert_ne!(fs::read(&p).unwrap(), orig);
}
#[test]
fn accounting_protects_source_genre() {
    unexpected_omission(song(&[text("TCON", "Jazz")]), "TCON", |_, _| {});
}
#[test]
fn accounting_protects_manually_entered_track() {
    unexpected_omission(song(&[text("TIT2", "Name")]), "TRCK", |w, id| {
        w.edit_single_field(id, |e| e.track = FieldEdit::Set("03/12".into()));
    });
}
#[test]
fn accounting_protects_id3v1_title() {
    unexpected_omission(
        [
            sample_mp3_audio(),
            make_id3v1(b"V1 Name", b"Artist", b"", b"", b"", None, 255, 0),
        ]
        .concat(),
        "TIT2",
        |_, _| {},
    );
}
#[test]
fn accounting_protects_selected_title() {
    unexpected_omission(
        [tag(&[text("TIT2", "One")]), song(&[text("TIT2", "Two")])].concat(),
        "TIT2",
        |w, id| {
            w.resolve_conflict(id, "conflict:TIT2", 1);
        },
    );
}
#[test]
fn accounting_protects_unedited_title_control() {
    unexpected_omission(song(&[text("TIT2", "Name")]), "TIT2", |_, _| {});
}

#[test]
fn exclude_one_priv_same_owner() {
    let dir = TempTestDir::new("audit04-priv");
    let first = make_v24_frame("PRIV", [0, 0], b"example.org\0First");
    let second = make_v24_frame("PRIV", [0, 0], b"example.org\0Second");
    let orig = song(&[first.clone(), second.clone()]);
    let (p, mut w, id) = write_and_add_one(&dir, "priv.mp3", &orig);
    let key = w
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .extras
        .iter()
        .find(|v| v.logical_key.starts_with("PRIV:") && v.source_order == Some((0, 0)))
        .unwrap()
        .id
        .clone();
    w.set_extra_included(id, &key, false);
    album(&mut w, id);
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    assert_eq!(rep.saved.len(), 1, "{rep:?}");
    let b = fs::read(p).unwrap();
    assert!(has(&b, &second) && !has(&b, &first));
}
#[test]
fn accounting_protects_legacy_full_date() {
    let legacy = make_v23_tag(
        &[
            make_v23_frame("TYER", [0, 0], &text_payload_latin1(b"2020")),
            make_v23_frame("TDAT", [0, 0], &text_payload_latin1(b"2902")),
            make_v23_frame("TIME", [0, 0], &text_payload_latin1(b"1345")),
        ],
        false,
        false,
        0,
    );
    unexpected_omission([legacy, sample_mp3_audio()].concat(), "TDRC", |_, _| {});
}
#[test]
fn accounting_protects_picture_description() {
    let dir = TempTestDir::new("audit04-apic");
    let pic = make_v24_frame(
        "APIC",
        [0, 0],
        &apic_payload_utf8("image/png", 3, "My cover", &sample_png()),
    );
    let orig = song(&[pic]);
    let (p, mut w, id) = write_and_add_one(&dir, "apic.mp3", &orig);
    album(&mut w, id);
    let good = w.prepare_save_job(id, None).unwrap();
    let mut j = good.clone();
    let mtime = modified(&p);
    let mut changed = 0;
    for frame in &mut j.out_frames {
        if let OutputFrame::Picture { description, .. } = frame {
            assert_eq!(description, "My cover");
            *description = "Bad data".to_string();
            changed += 1;
        }
    }
    assert_eq!(changed, 1);
    let result = Workspace::execute_prepared_save_job(j).result;
    let replaced = fs::read(&p).unwrap() != orig;
    assert!(
        !replaced && matches!(result, Err(ReplaceError::VerificationFailed(_))),
        "APIC description changed: accepted={}, replaced={replaced}",
        result.is_ok()
    );
    assert_eq!(modified(&p), mtime);
    assert_eq!(fs::read(&p).unwrap(), orig);
    assert!(Workspace::execute_prepared_save_job(good).result.is_ok());
    assert_ne!(fs::read(&p).unwrap(), orig);
}

#[test]
fn accounting_distinguishes_identical_image_bytes_with_different_descriptions() {
    let dir = TempTestDir::new("audit04-two-pictures");
    let pic = |desc: &str| {
        make_v24_frame(
            "APIC",
            [0, 0],
            &apic_payload_utf8("image/png", 4, desc, &sample_png()),
        )
    };
    let orig = song(&[pic("Back A"), pic("Back B")]);
    let (p, mut w, id) = write_and_add_one(&dir, "same.mp3", &orig);
    album(&mut w, id);
    let good = w.prepare_save_job(id, None).unwrap();
    let mut j = good.clone();
    let mtime = modified(&p);
    assert_eq!(
        j.out_frames
            .iter()
            .filter(|f| matches!(f, OutputFrame::Picture { .. }))
            .count(),
        2
    );
    j.out_frames
        .retain(|v| !matches!(v,OutputFrame::Picture{description,..} if description=="Back B"));
    assert_eq!(
        j.out_frames
            .iter()
            .filter(|f| matches!(f, OutputFrame::Picture { .. }))
            .count(),
        1
    );
    let result = Workspace::execute_prepared_save_job(j).result;
    let replaced = fs::read(&p).unwrap() != orig;
    assert!(
        !replaced && matches!(result, Err(ReplaceError::VerificationFailed(_))),
        "APIC Back B removed: accepted={}, replaced={replaced}",
        result.is_ok()
    );
    assert_eq!(modified(&p), mtime);
    assert_eq!(fs::read(&p).unwrap(), orig);
    assert!(Workspace::execute_prepared_save_job(good).result.is_ok());
    assert_ne!(fs::read(&p).unwrap(), orig);
}

#[test]
fn invalid_genre_does_not_vanish_on_conversion_without_any_edits() {
    let dir = TempTestDir::new("audit04-unedited");
    let original = song(&[
        text("TIT2", "Test"),
        make_v24_frame("TCON", [0, 0], b"\x03\xff"),
    ]);
    let (p, mut w, id) = write_and_add_one(&dir, "broken.mp3", &original);
    let mtime = fs::metadata(&p).unwrap().modified().unwrap();
    let status = w.entry(id).unwrap().readiness();
    let plan = w.build_save_plan(&[id], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let after = fs::read(&p).unwrap();
    assert!(
        matches!(
            status,
            ReadinessKind::NeedsDecision | ReadinessKind::Unsupported
        ) && after == original
            && rep.saved.is_empty()
            && fs::metadata(p).unwrap().modified().unwrap() == mtime,
        "status={status:?}, saved={}, original_preserved={}, TCON_present={}",
        rep.saved.len(),
        after == original,
        has(&after, b"TCON")
    );
}

fn modified(path: &std::path::Path) -> std::time::SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

#[test]
fn broken_unicode_requires_its_own_decision_with_other_sources() {
    let dir = TempTestDir::new("audit04-invalid-source");
    for id3v1 in [false, true] {
        for field in ["TCON", "TIT2", "TRCK", "TIT3"] {
            let mut orig = song(&[
                text("TCON", "Jazz"),
                text("TIT2", "First"),
                text("TIT2", "Second"),
                make_v24_frame(field, [0, 0], b"\x03\xff"),
            ]);
            if id3v1 {
                orig.extend(make_id3v1(b"Old", b"", b"", b"2020", b"", Some(2), 17, 0));
            }
            let (p, mut w, id) = write_and_add_one(&dir, &format!("{field}-{id3v1}.mp3"), &orig);
            let mtime = modified(&p);
            album(&mut w, id);
            assert_eq!(w.accept_proposed_priority_for_conflicts(&[id]), 1);
            let a = w.entry(id).unwrap().analysis.as_ref().unwrap();
            let source = a
                .extras
                .iter()
                .find(|x| x.technical_id == field && x.requires_explicit_exclusion)
                .unwrap();
            assert!(source.issue_reason.as_ref().unwrap().contains("FF"));
            let key = source.id.clone();
            assert_eq!(
                w.entry(id).unwrap().readiness(),
                ReadinessKind::NeedsDecision
            );
            let plan = w.build_save_plan(&[id], &Default::default());
            assert_eq!(w.execute_save_plan(&plan, None).skipped.len(), 1);
            assert_eq!(fs::read(&p).unwrap(), orig);
            assert_eq!(modified(&p), mtime);
            assert_eq!(w.unsaved_ids_in(None), vec![id]);
            w.set_extra_included(id, &key, false);
            assert_eq!(w.entry(id).unwrap().readiness(), ReadinessKind::Ready);
            let plan = w.build_save_plan(&[id], &Default::default());
            assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
            let result = fs::read(&p).unwrap();
            assert!(has(&result, &text("TCON", "Jazz")));
            assert!(has(&result, &text("TALB", "Album")));
        }
    }
}

#[test]
fn clearing_only_broken_genre_keeps_the_full_clear_guard() {
    let dir = TempTestDir::new("audit04-invalid-p0");
    let orig = song(&[make_v24_frame("TCON", [0, 0], b"\x03\xff")]);
    let (p, mut w, id) = write_and_add_one(&dir, "p0.mp3", &orig);
    let mtime = modified(&p);
    let a = w.entry(id).unwrap().analysis.as_ref().unwrap();
    let key = a
        .extras
        .iter()
        .find(|x| x.technical_id == "TCON")
        .unwrap()
        .id
        .clone();
    w.set_extra_included(id, &key, false);
    let plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.full_clear_ids, [id]);
    w.set_extra_included(id, &key, true);
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    assert_eq!(fs::read(&p).unwrap(), orig);
    assert_eq!(modified(&p), mtime);
    w.edit_extra_item(
        id,
        "TCON",
        FieldEdit::Set(ExtraEditValue::Genres(vec!["Jazz".into()])),
    );
    let plan = w.build_save_plan(&[id], &Default::default());
    assert!(plan.full_clear_ids.is_empty());
    assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
    assert!(has(&fs::read(&p).unwrap(), &text("TCON", "Jazz")));
}

#[test]
fn utf16_list_with_terminal_empty_component_is_blocked_before_write() {
    let dir = TempTestDir::new("audit04-list-end");
    let orig = song(&[make_v24_frame(
        "TALB",
        [0, 0],
        b"\x01\xff\xfeA\0\0\0\xff\xfe",
    )]);
    let (p, mut w, id) = write_and_add_one(&dir, "terminal.mp3", &orig);
    let plan = w.build_save_plan(&[id], &Default::default());
    assert!(
        plan.not_ready_reasons[0]
            .2
            .contains("Пустое последнее значение")
    );
    assert_eq!(w.execute_save_plan(&plan, None).skipped.len(), 1);
    assert_eq!(fs::read(p).unwrap(), orig);
}

#[test]
fn list_positions_are_compared_and_survive_a_second_write() {
    let dir = TempTestDir::new("audit04-list-positions");
    let frames = [
        text("TPE1", "A\0\0B"),
        text("TCOM", "A\0\0B"),
        text("TIT3", "A\0\0B"),
        text("TALB", "A\0\0B"),
        text("TCON", "Ambient\0Jazz\0Ambient"),
    ];
    // Contiguous blocks give two candidates whose lists differ by a single empty value.
    let orig = [
        tag(&frames),
        tag(&[text("TPE1", "A\0B"), text("TALB", "A\0B")]),
        sample_mp3_audio(),
    ]
    .concat();
    let (p, mut w, id) = write_and_add_one(&dir, "positions.mp3", &orig);
    assert_eq!(
        w.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    w.resolve_conflict(id, "conflict:TPE1", 0);
    w.resolve_conflict(id, "conflict:TALB", 0);
    w.edit_single_field(id, |e| e.title = FieldEdit::Set("First title".into()));
    let plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
    let result = fs::read(&p).unwrap();
    assert!(frames.iter().all(|f| has(&result, f)));

    let mut reopened = Workspace::new();
    let reopened_id = reopened.add_files(std::slice::from_ref(&p)).added_ids[0];
    reopened
        .build_snapshot_for_entry(reopened_id, None)
        .unwrap();
    reopened.edit_single_field(reopened_id, |e| {
        e.title = FieldEdit::Set("Second title".into())
    });
    let plan = reopened.build_save_plan(&[reopened_id], &Default::default());
    assert_eq!(reopened.execute_save_plan(&plan, None).saved.len(), 1);
    let result = fs::read(&p).unwrap();
    assert!(frames.iter().all(|f| has(&result, f)));
}

#[test]
fn each_priv_copy_can_be_excluded_and_restored() {
    let dir = TempTestDir::new("audit04-priv-toggle");
    let a = make_v24_frame("PRIV", [0, 0], b"example.org\0First");
    let b = make_v24_frame("PRIV", [0, 0], b"example.org\0Second");
    for (index, omitted, kept) in [(0, &a, &b), (2, &b, &a)] {
        let orig = song(&[a.clone(), a.clone(), b.clone()]);
        let (p, mut w, id) = write_and_add_one(&dir, &format!("priv-{index}.mp3"), &orig);
        let key = w
            .entry(id)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .extras
            .iter()
            .find(|item| item.source_order == Some((0, index)))
            .unwrap()
            .id
            .clone();
        w.set_extra_included(id, &key, false);
        w.set_extra_included(id, &key, true);
        assert!(w.unsaved_ids_in(None).is_empty());
        w.set_extra_included(id, &key, false);
        let plan = w.build_save_plan(&[id], &Default::default());
        assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
        let result = fs::read(&p).unwrap();
        assert!(has(&result, kept) && !has(&result, omitted));
        let mut reopened = Workspace::new();
        let reopened_id = reopened.add_files(std::slice::from_ref(&p)).added_ids[0];
        reopened
            .build_snapshot_for_entry(reopened_id, None)
            .unwrap();
        let again = reopened.build_save_plan(&[reopened_id], &Default::default());
        assert_eq!(again.unchanged_ids, vec![reopened_id]);
    }
}
