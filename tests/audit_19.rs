mod common;
use common::*;
use retag::{model::ReadinessKind, workspace::Workspace};
use std::{fs, os::unix::fs::MetadataExt, path::Path};
fn new(k: &str, v: &str) -> Vec<u8> {
    make_v24_frame(k, [0, 0], &text_payload_utf8(v))
}
fn stamp(p: &Path) -> (u64, i64, i64) {
    let s = fs::metadata(p).unwrap();
    (s.ino(), s.mtime(), s.mtime_nsec())
}
fn single24(f: Vec<Vec<u8>>) -> Vec<u8> {
    [make_v24_tag(&f, false, false, false, 0), sample_mp3_audio()].concat()
}

use retag::encoding::LegacyEncoding;

fn rows(w: &Workspace, n: u64, k: &str) -> Vec<String> {
    let a = w.entry(n).unwrap().analysis.as_ref().unwrap();
    if k == "TPE1" {
        a.artists.clone()
    } else {
        a.extras
            .iter()
            .find(|it| it.logical_key == k)
            .unwrap()
            .editable_values
            .clone()
            .unwrap()
    }
}
fn edit_row(w: &mut Workspace, n: u64, k: &str, at: usize, new_value: &str) {
    let row = w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .list_row_ids(k)[at]
        .clone();
    w.edit_list_row(n, k, &row, Some(new_value.into()));
}
fn save(w: &mut Workspace, n: u64) {
    let plan = w.build_save_plan(&[n], &Default::default());
    w.execute_save_plan(&plan, None);
}
fn expect_written(k: &str, p: &Path, expected: &str) {
    let b = fs::read(p).unwrap();
    assert!(b.ends_with(&sample_mp3_audio()));
    let frame = new(k, expected);
    assert!(
        b.windows(frame.len()).any(|bytes| bytes == frame),
        "{k} {expected:?} должно сохраниться без изменения других значений"
    );
}

fn old(k: &str, text: &str) -> Vec<u8> {
    make_v23_frame(k, [0; 2], &text_payload_latin1(text.as_bytes()))
}
fn v23(k: &str, v: &str, a: &str) -> Vec<u8> {
    [
        make_v23_tag(&[old("TALB", a), old(k, v)], false, false, 0),
        sample_mp3_audio(),
    ]
    .concat()
}
fn change(p: &Path, b: &[u8]) {
    let t = p.with_extension("tmp");
    fs::write(&t, b).unwrap();
    fs::rename(t, p).unwrap()
}
fn issues(w: &Workspace, n: u64) -> Vec<String> {
    w.entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .decisions
        .iter()
        .map(|d| d.id.clone())
        .collect()
}
fn remove_row(w: &mut Workspace, n: u64, k: &str, i: usize) {
    let row = w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .list_row_ids(k)[i]
        .clone();
    w.edit_list_row(n, k, &row, None)
}

fn exact(w: &Workspace, n: u64, k: &str, text: &str) {
    assert_eq!(
        rows(w, n, k),
        text.split('\0').map(str::to_owned).collect::<Vec<_>>(),
        "Порядок и число значений {k}"
    );
}
fn external(w: &mut Workspace, n: u64, p: &Path, next: &[u8]) {
    change(p, next);
    let t = stamp(p);
    save(w, n);
    assert!(w.entry(n).unwrap().externally_modified);
    assert_eq!(stamp(p), t);
    assert!(fs::read(p).unwrap() == next);
    w.reload_reapply_edits(n).unwrap();
}
fn split_case(k: &str, mode: &str) {
    let d = TempTestDir::new("a19split");
    let (p, mut w, n) = write_and_add_one(&d, "split.mp3", &v23(k, "One / Two", "Keep"));
    w.apply_slash_split(n, k).unwrap();
    exact(&w, n, k, "One\0Two");
    let want = match mode {
        "plain" => "One\0Two",
        "drop" => {
            remove_row(&mut w, n, k, 0);
            "Two"
        }
        "second" => {
            edit_row(&mut w, n, k, 1, "Changed");
            "One\0Changed"
        }
        "append" => {
            w.edit_list_row(n, k, "new-000000000001", Some("Third".into()));
            "One\0Two\0Third"
        }
        _ => {
            edit_row(&mut w, n, k, 0, "Changed");
            "Changed\0Two"
        }
    };
    exact(&w, n, k, want);
    let mut album = "Keep";
    if mode != "direct" {
        album = "Outside";
        let next = v23(
            k,
            if mode == "different" {
                "New / Other"
            } else {
                "One / Two"
            },
            album,
        );
        external(&mut w, n, &p, &next);
        if mode == "different" {
            let t = stamp(&p);
            for _ in 0..2 {
                assert_eq!(
                    w.entry(n).unwrap().readiness(),
                    ReadinessKind::NeedsDecision
                );
                save(&mut w, n);
                assert!(fs::read(&p).unwrap() == next);
                assert_eq!(stamp(&p), t);
                w.reload_reapply_edits(n).unwrap();
            }
            return;
        }
        if mode == "twice" {
            album = "Outside2";
            change(&p, &v23(k, "One / Two", album));
            w.reload_reapply_edits(n).unwrap();
        }
    }
    assert!(issues(&w, n).is_empty(), "{:?}", issues(&w, n));
    save(&mut w, n);
    expect_written("TALB", &p, album);
    expect_written(k, &p, want);
    exact(&w, n, k, want);
}
fn switch(k: &str, change_reading: bool) {
    let d = TempTestDir::new("a19switch");
    let src = [
        make_v23_tag(
            &[
                old("TALB", "Keep"),
                make_v23_frame(k, [0; 2], b"\0One / \xd2\xe5\xf1\xf2"),
            ],
            false,
            false,
            0,
        ),
        sample_mp3_audio(),
    ]
    .concat();
    let (p, mut w, n) = write_and_add_one(&d, "read.mp3", &src);
    let t = stamp(&p);
    w.set_encoding_for_file(
        n,
        None,
        if change_reading {
            LegacyEncoding::Latin1
        } else {
            LegacyEncoding::Windows1251
        },
    );
    w.apply_slash_split(n, k).unwrap();
    edit_row(&mut w, n, k, 0, "Changed");
    if change_reading {
        exact(&w, n, k, "Changed\0Òåñò");
        w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    }
    if change_reading && w.entry(n).unwrap().readiness() == ReadinessKind::NeedsDecision {
        // Новый вопрос допустим, если черновик сохраняется. В интерфейсе и
        // отдельном тесте обязательно пройти решение до записи Changed + Тест.
        save(&mut w, n);
        assert!(fs::read(&p).unwrap() == src);
        assert_eq!(t, stamp(&p));
        assert!(w.entry(n).unwrap().edits.has_any());
        return;
    }
    save(&mut w, n);
    expect_written(k, &p, "Changed\0Тест");
}
fn modern(k: &str, v: &str, a: &str) -> Vec<u8> {
    single24(vec![new("TALB", a), new(k, v)])
}
fn resolve(w: &mut Workspace, n: u64, k: &str, append: bool) {
    let id = format!("list_rows:{k}");
    let token = w.entry(n).unwrap().reload_issue_review_token(&id).unwrap();
    w.resolve_list_rows(n, k, append, &token);
}
fn order(k: &str) {
    let d = TempTestDir::new("a19order");
    let (p, mut w, n) = write_and_add_one(&d, "order.mp3", &modern(k, "Two\0One", "Keep"));
    edit_row(&mut w, n, k, 0, "First");
    edit_row(&mut w, n, k, 1, "Second");
    exact(&w, n, k, "First\0Second");
    external(&mut w, n, &p, &modern(k, "Different", "Outside"));
    resolve(&mut w, n, k, true);
    save(&mut w, n);
    expect_written(k, &p, "Different\0First\0Second");
}
fn recover(k: &str, discard_second: bool) {
    let d = TempTestDir::new("a19repeat");
    let (p, mut w, n) = write_and_add_one(&d, "repeat.mp3", &modern(k, "Two", "Keep"));
    edit_row(&mut w, n, k, 0, "First");
    external(&mut w, n, &p, &modern(k, "Different", "Outside"));
    resolve(&mut w, n, k, true);
    exact(&w, n, k, "Different\0First");
    external(&mut w, n, &p, &modern(k, "Two", "Outside2"));
    exact(&w, n, k, "Two\0First");
    edit_row(&mut w, n, k, 0, "Next");
    exact(&w, n, k, "Next\0First");
    external(&mut w, n, &p, &modern(k, "Else", "Outside3"));
    exact(&w, n, k, "Else\0First");
    resolve(&mut w, n, k, !discard_second);
    save(&mut w, n);
    expect_written("TALB", &p, "Outside3");
    expect_written(
        k,
        &p,
        if discard_second {
            "Else\0First"
        } else {
            "Else\0First\0Next"
        },
    );
}
#[test]
fn tpe1_first() {
    split_case("TPE1", "first")
}
#[test]
fn tpe1_drop() {
    split_case("TPE1", "drop")
}
#[test]
fn tpe1_second() {
    split_case("TPE1", "second")
}
#[test]
fn tpe1_append() {
    split_case("TPE1", "append")
}
#[test]
fn tpe1_plain() {
    split_case("TPE1", "plain")
}
#[test]
fn tpe1_direct() {
    split_case("TPE1", "direct")
}
#[test]
fn tpe1_different() {
    split_case("TPE1", "different")
}
#[test]
fn tpe1_twice() {
    split_case("TPE1", "twice")
}
#[test]
fn tpe1_switch() {
    switch("TPE1", true)
}
#[test]
fn tpe1_stable() {
    switch("TPE1", false)
}

#[test]
fn tcom_first() {
    split_case("TCOM", "first")
}
#[test]
fn tcom_drop() {
    split_case("TCOM", "drop")
}
#[test]
fn tcom_second() {
    split_case("TCOM", "second")
}
#[test]
fn tcom_append() {
    split_case("TCOM", "append")
}
#[test]
fn tcom_plain() {
    split_case("TCOM", "plain")
}
#[test]
fn tcom_direct() {
    split_case("TCOM", "direct")
}
#[test]
fn tcom_different() {
    split_case("TCOM", "different")
}
#[test]
fn tcom_twice() {
    split_case("TCOM", "twice")
}
#[test]
fn tcom_switch() {
    switch("TCOM", true)
}
#[test]
fn tcom_stable() {
    switch("TCOM", false)
}

#[test]
fn tpe1_order() {
    order("TPE1")
}
#[test]
fn tpe1_recover() {
    recover("TPE1", false)
}
#[test]
fn tpe1_discard() {
    recover("TPE1", true)
}

#[test]
fn tcom_order() {
    order("TCOM")
}
#[test]
fn tcom_recover() {
    recover("TCOM", false)
}
#[test]
fn tcom_discard() {
    recover("TCOM", true)
}

#[test]
fn tcon_order() {
    order("TCON")
}
#[test]
fn tcon_recover() {
    recover("TCON", false)
}
#[test]
fn tcon_discard() {
    recover("TCON", true)
}

#[test]
fn reading_confirmation_tracks_each_current_preview() {
    for key in ["TPE1", "TCOM"] {
        let dir = TempTestDir::new("a19-reconfirm");
        let source = [
            make_v23_tag(
                &[
                    old("TALB", "Keep"),
                    make_v23_frame(key, [0; 2], b"\0One / \xd2\xe5\xf1\xf2"),
                ],
                false,
                false,
                0,
            ),
            sample_mp3_audio(),
        ]
        .concat();
        let (path, mut w, id) = write_and_add_one(&dir, "reading.mp3", &source);
        w.set_encoding_for_file(id, None, LegacyEncoding::Latin1);
        w.apply_slash_split(id, key).unwrap();
        edit_row(&mut w, id, key, 0, "Changed");
        w.set_encoding_for_file(id, None, LegacyEncoding::Windows1251);
        let stale = w.entry(id).unwrap().slash_split_review_token(key).unwrap();
        let before = stamp(&path);
        save(&mut w, id);
        assert_eq!(stamp(&path), before);
        assert_eq!(fs::read(&path).unwrap(), source);
        w.set_encoding_for_file(id, None, LegacyEncoding::Latin1);
        exact(&w, id, key, "Changed\0Òåñò");
        w.set_encoding_for_file(id, None, LegacyEncoding::Windows1251);
        assert!(w.apply_reviewed_slash_split(id, key, &stale).is_err());
        w.apply_slash_split(id, key).unwrap();
        exact(&w, id, key, "Changed\0Тест");
        save(&mut w, id);
        expect_written(key, &path, "Changed\0Тест");
    }
}

#[test]
fn two_confirmed_splits_follow_their_frames_and_equal_parts_follow_position() {
    let dir = TempTestDir::new("a19-both");
    let file = |album| {
        [
            make_v23_tag(
                &[
                    old("TALB", album),
                    old("TCOM", "Same / Same"),
                    old("TPE1", "Same / Same"),
                ],
                false,
                false,
                0,
            ),
            sample_mp3_audio(),
        ]
        .concat()
    };
    let (path, mut w, id) = write_and_add_one(&dir, "both.mp3", &file("Keep"));
    for key in ["TPE1", "TCOM"] {
        w.apply_slash_split(id, key).unwrap();
    }
    edit_row(&mut w, id, "TCOM", 1, "Second");
    edit_row(&mut w, id, "TPE1", 0, "First");
    external(&mut w, id, &path, &file("Outside"));
    save(&mut w, id);
    expect_written("TPE1", &path, "First\0Same");
    expect_written("TCOM", &path, "Same\0Second");
}

#[test]
fn discarding_rejected_split_preserves_independent_additions() {
    for key in ["TPE1", "TCOM"] {
        let dir = TempTestDir::new("a19-discard-split");
        let (path, mut w, id) = write_and_add_one(&dir, "skip.mp3", &v23(key, "One / Two", "Keep"));
        w.apply_slash_split(id, key).unwrap();
        remove_row(&mut w, id, key, 0);
        w.edit_list_row(id, key, "new-independent", Some("Third".into()));
        external(&mut w, id, &path, &v23(key, "New / Other", "Outside"));
        let stale = w.entry(id).unwrap().reload_split_review_token(key).unwrap();
        w.reload_reapply_edits(id).unwrap();
        assert!(!w.discard_reviewed_reload_split(id, key, &stale));
        let token = w.entry(id).unwrap().reload_split_review_token(key).unwrap();
        assert!(w.discard_reviewed_reload_split(id, key, &token));
        save(&mut w, id);
        expect_written(key, &path, "New / Other\0Third");
    }
}

#[test]
fn restored_values_keep_latest_source_order_and_given_append_order() {
    for key in ["TPE1", "TCOM", "TCON"] {
        let dir = TempTestDir::new("a19-rebase-order");
        let (path, mut w, id) =
            write_and_add_one(&dir, "order.mp3", &modern(key, "Two\0One\0Remove", "Keep"));
        edit_row(&mut w, id, key, 1, "Second");
        edit_row(&mut w, id, key, 0, "First");
        remove_row(&mut w, id, key, 2);
        w.edit_list_row(id, key, "new-z", Some("Same".into()));
        w.edit_list_row(id, key, "new-a", Some("Same".into()));
        external(
            &mut w,
            id,
            &path,
            &modern(key, "One\0Two\0Remove", "Outside"),
        );
        assert!(!w.entry(id).unwrap().can_restore_list_values(key));
        external(&mut w, id, &path, &modern(key, "Different", "Outside2"));
        assert!(w.entry(id).unwrap().can_restore_list_values(key));
        resolve(&mut w, id, key, true);
        exact(&w, id, key, "Different\0Same\0Same\0Second\0First");
        save(&mut w, id);
        expect_written(key, &path, "Different\0Same\0Same\0Second\0First");
    }
}

#[test]
fn unmatched_removal_keeps_external_file_when_discarded() {
    let dir = TempTestDir::new("a19-removed");
    let (path, mut w, id) =
        write_and_add_one(&dir, "remove.mp3", &modern("TCOM", "Old\0Old", "Keep"));
    remove_row(&mut w, id, "TCOM", 1);
    let outside = modern("TCOM", "Old\0Other\0Old", "Outside");
    external(&mut w, id, &path, &outside);
    assert!(!w.entry(id).unwrap().can_restore_list_values("TCOM"));
    let before = stamp(&path);
    save(&mut w, id);
    assert_eq!(stamp(&path), before);
    resolve(&mut w, id, "TCOM", false);
    save(&mut w, id);
    assert_eq!(stamp(&path), before);
    assert_eq!(fs::read(&path).unwrap(), outside);
}

#[test]
fn choosing_a_different_source_cannot_apply_an_old_part_to_its_whole_row() {
    for key in ["TPE1", "TCOM"] {
        let dir = TempTestDir::new("a19-choice");
        let source = [
            make_v23_tag(&[old(key, "One / Two"), old(key, "AC/DC")], false, false, 0),
            sample_mp3_audio(),
        ]
        .concat();
        let (path, mut w, id) = write_and_add_one(&dir, "conflict.mp3", &source);
        w.resolve_conflict(id, &format!("conflict:{key}"), 0);
        w.apply_slash_split(id, key).unwrap();
        edit_row(&mut w, id, key, 0, "Changed");
        w.resolve_conflict(id, &format!("conflict:{key}"), 1);
        exact(&w, id, key, "AC/DC");
        let before = stamp(&path);
        save(&mut w, id);
        assert_eq!(stamp(&path), before);
        let token = w.entry(id).unwrap().reload_split_review_token(key).unwrap();
        assert!(w.discard_reviewed_reload_split(id, key, &token));
        save(&mut w, id);
        expect_written(key, &path, "AC/DC");
    }
}
