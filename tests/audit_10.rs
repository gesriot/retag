//! Аудит 10. Составные даты v2.3, равные копии и разделение выбранной строки.
mod common;
use common::*;
use retag::{
    model::{FieldEdit, ReadinessKind},
    workspace::Workspace,
};
use std::{fs, os::unix::fs::MetadataExt, path::Path, sync::atomic::AtomicBool};
fn old(id: &str, flags: u8, s: &str) -> Vec<u8> {
    make_v23_frame(id, [flags, 0], &text_payload_latin1(s.as_bytes()))
}
fn tag(f: &[Vec<u8>]) -> Vec<u8> {
    make_v23_tag(f, false, false, 0)
}
fn frame(id: &str, s: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8(s))
}
fn keep() -> Vec<u8> {
    old("TALB", 0, "Keep")
}
fn input(f: &[Vec<u8>]) -> Vec<u8> {
    [tag(f), sample_mp3_audio()].concat()
}
fn check_stamp(p: &Path) -> (u64, i64, i64) {
    let m = fs::metadata(p).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}
fn choose(w: &mut Workspace, n: u64, key: &str, index: usize) {
    let id = format!("conflict:{key}");
    let e = w.entry(n).unwrap();
    let c = e
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|x| x.id == id)
        .unwrap();
    let token = e.conflict_review_token(c);
    assert!(w.resolve_reviewed_conflict(n, &id, &token, index));
}
fn issue(w: &Workspace, n: u64) -> (String, String) {
    let e = w.entry(n).unwrap();
    let a = e.analysis.as_ref().unwrap();
    let items: Vec<_> = a
        .extras
        .iter()
        .filter(|x| x.requires_explicit_exclusion)
        .collect();
    assert_eq!(items.len(), 1, "{:?}", a.decisions);
    (items[0].id.clone(), e.extra_review_token(items[0]))
}
fn stale(frames: &[Vec<u8>]) {
    let src = input(frames);
    let d = TempTestDir::new("a10-date");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    let before = check_stamp(&p);
    choose(&mut w, n, "TDRC", 0);
    let (id, t) = issue(&w, n);
    assert!(w.set_reviewed_extra_included(n, &id, &t, false));
    let old_plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(old_plan.ready_to_write_ids, [n]);
    choose(&mut w, n, "TDRC", 1);
    let (id2, t2) = issue(&w, n);
    let state = w.entry(n).unwrap().readiness();
    assert!(w.execute_save_plan(&old_plan, None).saved.is_empty());
    let fresh = w.build_save_plan(&[n], &Default::default());
    let res = w.execute_save_plan(&fresh, None);
    let disk = fs::read(&p).unwrap();
    assert!(
        state == ReadinessKind::NeedsDecision
            && t != t2
            && fresh.ready_to_write_ids.is_empty()
            && res.saved.is_empty()
            && disk == src
            && before == check_stamp(&p),
        "state={state:?} same_token={} saved={} bytes_same={} inode_mtime_same={} album={} audio={}",
        t == t2,
        res.saved.len(),
        src == disk,
        before == check_stamp(&p),
        disk.windows(4).any(|x| x == b"Keep"),
        disk.ends_with(&sample_mp3_audio())
    );
    assert!(!w.set_reviewed_extra_included(n, &id, &t, false));
    assert!(w.set_reviewed_extra_included(n, &id2, &t2, false));
    save_and_verify_ok(&mut w, n);
    assert_eq!(
        fs::read(p).unwrap(),
        [
            make_v24_tag(&[frame("TALB", "Keep")], false, false, false, 0),
            sample_mp3_audio()
        ]
        .concat()
    );
}
fn two_days(flag: u8) -> Vec<Vec<u8>> {
    vec![
        keep(),
        old("TYER", 0, "2020"),
        old("TDAT", flag, "0102"),
        old("TDAT", flag, "0203"),
    ]
}
#[test]
fn switch_day_tag_alter() {
    stale(&two_days(0x80))
}
#[test]
fn switch_day_read_only() {
    stale(&two_days(0x20))
}
#[test]
fn switch_time_tag_alter() {
    stale(&[
        keep(),
        old("TYER", 0, "2020"),
        old("TDAT", 0, "0102"),
        old("TIME", 0x80, "1234"),
        old("TIME", 0x80, "2145"),
    ])
}
#[test]
fn switch_time_shared_protected_year() {
    stale(&[
        keep(),
        old("TYER", 0x20, "2020"),
        old("TDAT", 0, "0102"),
        old("TIME", 0, "1234"),
        old("TIME", 0, "2145"),
    ])
}
#[test]
fn switch_multivalue_year() {
    stale(&[keep(), old("TYER", 0x80, "2020\x002021")])
}
#[test]
fn switch_distinct_year_frames_control() {
    stale(&[keep(), old("TYER", 0x80, "2020"), old("TYER", 0x80, "2021")])
}
#[test]
fn switch_same_year_different_blocks_control() {
    let src = [
        tag(&[keep(), old("TYER", 0, "2020"), old("TDAT", 0x80, "0102")]),
        input(&[old("TYER", 0, "2020"), old("TDAT", 0x80, "0203")]),
    ]
    .concat();
    let d = TempTestDir::new("a10-blocks");
    let (p, mut w, n) = write_and_add_one(&d, "date.mp3", &src);
    choose(&mut w, n, "TDRC", 0);
    let (id, t) = issue(&w, n);
    assert!(w.set_reviewed_extra_included(n, &id, &t, false));
    choose(&mut w, n, "TDRC", 1);
    assert!(!w.set_reviewed_extra_included(n, &id, &t, false));
    assert_eq!(
        w.entry(n).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    choose(&mut w, n, "TDRC", 0);
    assert_eq!(w.entry(n).unwrap().readiness(), ReadinessKind::Ready);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert!(
        w.execute_save_plan(&plan, Some(&AtomicBool::new(true)))
            .saved
            .is_empty()
    );
    assert_eq!(fs::read(p).unwrap(), src);
}
fn dup(key: &str, flags: u8, reverse: bool) {
    let mut frames = vec![keep()];
    for (field, value) in [("TYER", "2020"), ("TDAT", "0102"), ("TIME", "1234")] {
        if field == key {
            for f in if reverse { [flags, 0] } else { [0, flags] } {
                frames.push(old(field, f, value))
            }
        } else {
            frames.push(old(field, 0, value));
        }
    }
    let mut src = input(&frames);
    if flags == 0x40 {
        // Удаление отдельного ID3v1 меняет байты за пределами блока.
        let mut v = vec![0; 128];
        v[..3].copy_from_slice(b"TAG");
        v[127] = 255;
        src.extend(v);
    }
    let d = TempTestDir::new("a10-dup");
    let (p, mut w, n) = write_and_add_one(&d, "dup.mp3", &src);
    let before = check_stamp(&p);
    let state = w.entry(n).unwrap().readiness();
    let plan = w.build_save_plan(&[n], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    let disk = fs::read(&p).unwrap();
    assert!(
        state == ReadinessKind::NeedsDecision
            && plan.ready_to_write_ids.is_empty()
            && r.saved.is_empty()
            && disk == src
            && check_stamp(&p) == before,
        "{key} flags={flags:#04x} reverse={reverse} state={state:?} saved={} bytes_same={} unprotected_TDRC={} audio={}",
        r.saved.len(),
        src == disk,
        disk.windows(10)
            .any(|x| x.starts_with(b"TDRC") && x[8] == 0),
        disk.windows(sample_mp3_audio().len())
            .any(|x| x == sample_mp3_audio())
    );
}
#[test]
fn dup_year_read_only() {
    dup("TYER", 0x20, false)
}
#[test]
fn dup_day_read_only() {
    dup("TDAT", 0x20, false)
}
#[test]
fn dup_time_read_only() {
    dup("TIME", 0x20, false)
}
#[test]
fn dup_day_tag_alter() {
    dup("TDAT", 0x80, false)
}
#[test]
fn dup_time_file_alter() {
    dup("TIME", 0x40, false)
}
#[test]
fn dup_year_reversed_control() {
    dup("TYER", 0x20, true)
}
#[test]
fn dup_day_reversed_control() {
    dup("TDAT", 0x80, true)
}
#[test]
fn dup_time_reversed_control() {
    dup("TIME", 0x40, true)
}
fn slash(key: &str, reverse: bool, protected: bool) {
    let mut f = vec![
        old(key, 0, "Alpha / Beta"),
        old(key, 0x20, "Other / Locked"),
    ];
    if reverse {
        f.reverse();
    }
    let src = [tag(&[f[0].clone(), keep()]), input(&[f[1].clone()])].concat();
    let d = TempTestDir::new("a10-split");
    let (p, mut w, n) = write_and_add_one(&d, "split.mp3", &src);
    choose(&mut w, n, key, usize::from(reverse ^ protected));
    let a = w.entry(n).unwrap().analysis.as_ref().unwrap();
    let preview = if key == "TPE1" {
        a.artists_slash_preview.as_ref()
    } else {
        a.extras
            .iter()
            .find(|e| e.logical_key == key)
            .and_then(|e| e.slash_split_preview.as_ref())
    };
    if protected {
        assert!(preview.is_none());
        assert!(w.apply_slash_split(n, key).is_err());
        assert_eq!(fs::read(p).unwrap(), src);
        return;
    }
    assert_eq!(preview.unwrap(), &["Alpha", "Beta"]);
    w.apply_slash_split(n, key).unwrap();
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    let x = frame(key, "Alpha\x00Beta");
    assert!(
        b.windows(x.len()).any(|v| v == x)
            && b.windows(4).any(|v| v == b"Keep")
            && b.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn artist_split_plain() {
    slash("TPE1", false, false)
}
#[test]
fn composer_split_plain() {
    slash("TCOM", false, false)
}
#[test]
fn artist_split_plain_second() {
    slash("TPE1", true, false)
}
#[test]
fn composer_split_plain_second() {
    slash("TCOM", true, false)
}
#[test]
fn artist_split_locked_control() {
    slash("TPE1", false, true)
}
#[test]
fn composer_split_locked_control() {
    slash("TCOM", true, true)
}
#[test]
fn regular_selected_date_preserves_month_and_day() {
    let d = TempTestDir::new("a10-ok");
    let (p, mut w, n) = write_and_add_one(&d, "ok.mp3", &input(&two_days(0)));
    choose(&mut w, n, "TDRC", 1);
    w.edit_single_field(n, |e| e.year = FieldEdit::Set("2023".into()));
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    let x = frame("TDRC", "2023-03-02");
    assert!(b.windows(x.len()).any(|v| v == x) && b.ends_with(&sample_mp3_audio()));
}

#[test]
fn date_review_describes_all_restricted_parts_and_survives_album_edit() {
    let src = input(&[
        keep(),
        old("TYER", 0, "2020"),
        old("TYER", 0x20, "2020"),
        old("TDAT", 0x80, "0102"),
        old("TIME", 0x40, "1234"),
    ]);
    let d = TempTestDir::new("a10-protected-components");
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
    let row = w
        .entry(id)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .extras
        .iter()
        .find(|item| item.requires_explicit_exclusion)
        .unwrap();
    assert_eq!(row.original_value, "2020-02-01T12:34");
    assert!(row.source_label.contains("TYER") && row.source_label.contains("кадр 3"));
    assert!(row.source_label.contains("TDAT") && row.source_label.contains("tag-alter"));
    assert!(!row.source_label.contains("file-alter"));
    let (reason, token) = issue(&w, id);
    assert!(w.set_reviewed_extra_included(id, &reason, &token, false));
    w.edit_single_field(id, |edits| edits.album = FieldEdit::Set("Edited".into()));
    assert_eq!(issue(&w, id).1, token);
    w.edit_single_field(id, |edits| edits.year = FieldEdit::Set("2021".into()));
    let (_, changed) = issue(&w, id);
    assert_ne!(changed, token);
    assert!(!w.set_reviewed_extra_included(id, &reason, &token, false));
    w.edit_single_field(id, |edits| edits.year_keep_only = true);
    let (_, year_only) = issue(&w, id);
    assert_ne!(year_only, changed);
    w.edit_single_field(id, |edits| {
        edits.year = FieldEdit::Clear;
        edits.year_keep_only = false;
    });
    let (_, clear) = issue(&w, id);
    assert_ne!(clear, year_only);
    assert_eq!(fs::read(&path).unwrap(), src);
}

#[test]
fn date_choice_and_full_clear_reconfirm_after_switch_and_external_reload() {
    let src = input(&two_days(0x80)[1..]);
    let d = TempTestDir::new("a10-date-clear");
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
    assert_eq!(w.accept_proposed_priority_for_conflicts(&[id]), 1);
    let (reason, first) = issue(&w, id);
    assert!(w.set_reviewed_extra_included(id, &reason, &first, false));
    let old_plan = w.build_save_plan(&[id], &Default::default());
    assert_eq!(old_plan.full_clear_ids, [id]);
    choose(&mut w, id, "TDRC", 1);
    let (_, second) = issue(&w, id);
    assert_ne!(first, second);
    assert!(w.execute_save_plan(&old_plan, None).saved.is_empty());
    choose(&mut w, id, "TDRC", 0);
    assert_eq!(issue(&w, id).1, first);
    assert_eq!(w.entry(id).unwrap().readiness(), ReadinessKind::Ready);
    choose(&mut w, id, "TDRC", 1);
    assert!(w.set_reviewed_extra_included(id, &reason, &second, false));
    let fresh = w.build_save_plan(&[id], &Default::default());
    assert_eq!(fresh.full_clear_ids, [id]);
    assert!(
        w.execute_save_plan(&fresh, Some(&AtomicBool::new(true)))
            .saved
            .is_empty()
    );
    assert_eq!(issue(&w, id).1, second);
    assert_eq!(fs::read(&path).unwrap(), src);
    let external = input(&[old("TYER", 0, "2020"), old("TDAT", 0x80, "0405")]);
    let replacement = d.path.join("replacement.mp3");
    fs::write(&replacement, &external).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert!(w.execute_save_plan(&fresh, None).saved.is_empty());
    w.reload_reapply_edits(id).unwrap();
    let (_, reloaded) = issue(&w, id);
    assert_ne!(reloaded, second);
    assert!(!w.set_reviewed_extra_included(id, &reason, &second, false));
    assert_eq!(fs::read(path).unwrap(), external);
}

#[test]
fn accounting_detects_a_lost_copy_flag_and_a_missing_date_component_before_write() {
    use retag::tags::writer::OutputFrame;

    let src = input(&[
        keep(),
        old("TYER", 0, "2020"),
        old("TYER", 0x40, "2020"),
        old("TDAT", 0, "0102"),
        old("TIME", 0, "1234"),
    ]);
    let d = TempTestDir::new("a10-date-account");
    let (path, mut w, id) = write_and_add_one(&d, "date.mp3", &src);
    let stamp = check_stamp(&path);
    let job = w.prepare_save_job(id, None).unwrap();
    for drop_flag in [true, false] {
        let mut corrupted = job.clone();
        let source = corrupted
            .out_frames
            .iter_mut()
            .find_map(|frame| match frame {
                OutputFrame::Text {
                    id,
                    values,
                    status_flags,
                } if id == "TDRC" => Some((values, status_flags)),
                _ => None,
            })
            .unwrap();
        assert_eq!(source.0, &["2020-02-01T12:34"]);
        assert!(source.1.file_alter_preservation);
        if drop_flag {
            source.1.file_alter_preservation = false;
        } else {
            source.0[0] = "2020-02-01".into();
        }
        assert!(
            Workspace::execute_prepared_save_job(corrupted)
                .result
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), src);
        assert_eq!(check_stamp(&path), stamp);
    }
    assert!(Workspace::execute_prepared_save_job(job).result.is_ok());
    assert!(
        fs::read(path)
            .unwrap()
            .windows(10)
            .any(|bytes| bytes.starts_with(b"TDRC") && bytes[8] == 0x20)
    );
}

#[test]
fn selected_legacy_v22_date_keeps_component_boundaries() {
    let parts = [
        ("TYE", "2020"),
        ("TDA", "2902"),
        ("TIM", "0001"),
        ("TDA", "0103"),
    ];
    let frames: Vec<_> = parts
        .iter()
        .map(|(id, value)| make_v22_frame(id, &text_payload_latin1(value.as_bytes())))
        .collect();
    let d = TempTestDir::new("a10-date-v22");
    let (path, mut w, id) = write_and_add_one(
        &d,
        "date.mp3",
        &[make_v22_tag(&frames, false), sample_mp3_audio()].concat(),
    );
    choose(&mut w, id, "TDRC", 1);
    save_and_verify_ok(&mut w, id);
    let expected = frame("TDRC", "2020-03-01T00:01");
    assert!(
        fs::read(path)
            .unwrap()
            .windows(expected.len())
            .any(|bytes| bytes == expected)
    );
}

#[test]
fn reviewed_slash_split_follows_the_shown_source_in_both_directions() {
    use retag::model::ExtraEditValue;

    for key in ["TPE1", "TCOM"] {
        let d = TempTestDir::new("a10-slash-token");
        let src = input(&[
            keep(),
            old(key, 0, "Alpha / Beta"),
            old(key, 0, "Other / Third"),
        ]);
        let (path, mut w, id) = write_and_add_one(&d, "split.mp3", &src);
        assert!(w.apply_slash_split(id, key).is_err());
        choose(&mut w, id, key, 0);
        let alpha = w.entry(id).unwrap().slash_split_review_token(key).unwrap();
        choose(&mut w, id, key, 1);
        let other = w.entry(id).unwrap().slash_split_review_token(key).unwrap();
        assert_ne!(alpha, other);
        assert!(w.apply_reviewed_slash_split(id, key, &alpha).is_err());
        w.apply_reviewed_slash_split(id, key, &other).unwrap();
        assert!(w.apply_reviewed_slash_split(id, key, &other).is_err());
        choose(&mut w, id, key, 0);
        assert_eq!(
            w.entry(id)
                .unwrap()
                .slash_split_review_token(key)
                .as_deref(),
            Some(alpha.as_str())
        );
        let plan = w.build_save_plan(&[id], &Default::default());
        assert!(
            w.execute_save_plan(&plan, Some(&AtomicBool::new(true)))
                .saved
                .is_empty()
        );
        assert_eq!(fs::read(&path).unwrap(), src);
        if key == "TPE1" {
            w.edit_single_field(id, |edits| {
                edits.artists = FieldEdit::Set(vec!["AC/DC".into()])
            });
        } else {
            w.edit_extra_item(
                id,
                key,
                FieldEdit::Set(ExtraEditValue::Composers(vec!["Lennon/McCartney".into()])),
            );
        }
        assert!(w.apply_reviewed_slash_split(id, key, &alpha).is_err());
        save_and_verify_ok(&mut w, id);
        let expected = frame(
            key,
            if key == "TPE1" {
                "AC/DC"
            } else {
                "Lennon/McCartney"
            },
        );
        assert!(
            fs::read(path)
                .unwrap()
                .windows(expected.len())
                .any(|bytes| bytes == expected)
        );
    }
}

#[test]
fn slash_preview_respects_equivalent_protection_and_rejects_empty_parts() {
    for key in ["TPE1", "TCOM"] {
        for values in [
            vec![old(key, 0, "Alpha / Beta"), old(key, 0x20, "Alpha / Beta")],
            vec![old(key, 0, "Alpha / / Beta")],
        ] {
            let d = TempTestDir::new("a10-slash-block");
            let src = input(&values);
            let (path, mut w, id) = write_and_add_one(&d, "split.mp3", &src);
            assert!(w.apply_slash_split(id, key).is_err());
            assert_eq!(fs::read(path).unwrap(), src);
        }
    }
}
