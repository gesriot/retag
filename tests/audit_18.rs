mod common;
use common::form::{FieldMode, FormField, FormTestExt};
use common::*;
use retag::{
    model::{FieldEdit, ReadinessKind},
    workspace::Workspace,
};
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
fn ordinary(k: &str, first: &str) {
    let d = TempTestDir::new("a18");
    let before = format!("{first}\0Old");
    let src = single24(vec![new("TALB", "Keep"), new(k, &before)]);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let original = rows(&w, n, k);
    assert_eq!(original.join("\0"), before);
    edit_row(&mut w, n, k, original.len() - 1, "Changed");
    save(&mut w, n);
    expect_written(k, &p, &format!("{first}\0Changed"));
}
fn legacy(k: &str, mode: &str) {
    let d = TempTestDir::new("a18");
    let src = single24(vec![
        new("TALB", "Keep"),
        make_v24_frame(k, [0; 2], b"\0\xd2\xe5\xf1\xf2\0Old"),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let meta = stamp(&p);
    assert_eq!(
        w.entry(n).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    let enc = w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .decisions
        .iter()
        .find(|d| d.id.starts_with("enc:"))
        .unwrap()
        .id
        .clone();
    if mode == "replace" {
        edit_row(&mut w, n, k, 0, "Manual");
        save(&mut w, n);
        expect_written(k, &p, "Manual\0Old");
        return;
    }
    if mode == "early" {
        w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    }
    edit_row(&mut w, n, k, 1, "Changed");
    if mode == "late" {
        save(&mut w, n);
        assert!(
            fs::read(&p).unwrap() == src,
            "Записано до подтверждения кодировки"
        );
        assert_eq!(meta, stamp(&p));
        assert!(
            w.entry(n)
                .unwrap()
                .analysis
                .as_ref()
                .unwrap()
                .decisions
                .iter()
                .any(|d| d.id == enc)
        );
        assert_eq!(rows(&w, n, k)[1], "Changed");
        w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    }
    save(&mut w, n);
    expect_written(k, &p, "Тест\0Changed");
}
#[test]
fn tpe1_spaces() {
    ordinary("TPE1", "   ")
}
#[test]
fn tpe1_padded() {
    ordinary("TPE1", "  First  ")
}
#[test]
fn tpe1_nfd() {
    ordinary("TPE1", "Cafe\u{301}")
}
#[test]
fn tpe1_inner_empty() {
    ordinary("TPE1", "Alpha\0")
}
#[test]
fn tpe1_literal_slash() {
    ordinary("TPE1", "AC/DC")
}
#[test]
fn tpe1_late() {
    legacy("TPE1", "late")
}
#[test]
fn tpe1_early() {
    legacy("TPE1", "early")
}
#[test]
fn tpe1_replace() {
    legacy("TPE1", "replace")
}
#[test]
fn tcom_spaces() {
    ordinary("TCOM", "   ")
}
#[test]
fn tcom_padded() {
    ordinary("TCOM", "  First  ")
}
#[test]
fn tcom_nfd() {
    ordinary("TCOM", "Cafe\u{301}")
}
#[test]
fn tcom_inner_empty() {
    ordinary("TCOM", "Alpha\0")
}
#[test]
fn tcom_literal_slash() {
    ordinary("TCOM", "AC/DC")
}
#[test]
fn tcom_late() {
    legacy("TCOM", "late")
}
#[test]
fn tcom_early() {
    legacy("TCOM", "early")
}
#[test]
fn tcom_replace() {
    legacy("TCOM", "replace")
}
#[test]
fn tcon_spaces() {
    ordinary("TCON", "   ")
}
#[test]
fn tcon_padded() {
    ordinary("TCON", "  First  ")
}
#[test]
fn tcon_nfd() {
    ordinary("TCON", "Cafe\u{301}")
}
#[test]
fn tcon_inner_empty() {
    ordinary("TCON", "Alpha\0")
}
#[test]
fn tcon_literal_slash() {
    ordinary("TCON", "AC/DC")
}
#[test]
fn tcon_late() {
    legacy("TCON", "late")
}
#[test]
fn tcon_early() {
    legacy("TCON", "early")
}
#[test]
fn tcon_replace() {
    legacy("TCON", "replace")
}
// Adding a blank control is local to the form. Committing or removing that unsaved row is inert.
fn add_remove_blank(w: &mut Workspace, n: u64, k: &str) {
    w.edit_list_row(n, k, "new-1", Some(String::new()));
    w.edit_list_row(n, k, "new-1", None);
}
fn reload(k: &str, blank: bool) {
    let d = TempTestDir::new("a18external");
    let src = single24(vec![new("TALB", "Keep"), new(k, "Alpha\0Beta")]);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    if blank {
        add_remove_blank(&mut w, n, k);
    }
    w.type_field(n, FormField::Album, "Changed");
    let outside = single24(vec![new("TALB", "Outside"), new(k, "New\0Beta\0Extra")]);
    let tmp = p.with_extension("other");
    fs::write(&tmp, &outside).unwrap();
    fs::rename(tmp, &p).unwrap();
    let meta = stamp(&p);
    save(&mut w, n);
    assert!(fs::read(&p).unwrap() == outside);
    assert_eq!(stamp(&p), meta);
    w.reload_reapply_edits(n).unwrap();
    save(&mut w, n);
    expect_written("TALB", &p, "Changed");
    expect_written(k, &p, "New\0Beta\0Extra");
}
fn undo(k: &str) {
    let d = TempTestDir::new("a18undo");
    let src = single24(vec![
        new("TALB", "Keep"),
        make_v24_frame(k, [0; 2], b"\0\xd2\xe5\xf1\xf2\0Old"),
    ]);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let meta = stamp(&p);
    add_remove_blank(&mut w, n, k);
    save(&mut w, n);
    assert!(
        fs::read(&p).unwrap() == src,
        "Записано после отменённого добавления пустой строки"
    );
    assert_eq!(stamp(&p), meta);
    let entry = w.entry(n).unwrap();
    assert_eq!(entry.readiness(), ReadinessKind::NeedsDecision);
    assert!(!entry.analysis.as_ref().unwrap().has_user_edits);
}
#[test]
fn tpe1_reload_undo() {
    reload("TPE1", true)
}
#[test]
fn tpe1_reload_control() {
    reload("TPE1", false)
}
#[test]
fn tpe1_undo() {
    undo("TPE1")
}

#[test]
fn tcom_reload_undo() {
    reload("TCOM", true)
}
#[test]
fn tcom_reload_control() {
    reload("TCOM", false)
}
#[test]
fn tcom_undo() {
    undo("TCOM")
}

#[test]
fn tcon_reload_undo() {
    reload("TCON", true)
}
#[test]
fn tcon_reload_control() {
    reload("TCON", false)
}
#[test]
fn tcon_undo() {
    undo("TCON")
}

fn outside(path: &Path, frames: Vec<Vec<u8>>) {
    let other = path.with_extension("outside");
    fs::write(&other, single24(frames)).unwrap();
    fs::rename(other, path).unwrap();
}

#[test]
fn row_operations_follow_unique_bytes_across_reorder_and_repeated_reload() {
    for k in ["TPE1", "TCOM", "TCON"] {
        let d = TempTestDir::new("a18-reorder");
        let (p, mut w, n) =
            write_and_add_one(&d, "p.mp3", &single24(vec![new(k, "Original\0Old")]));
        edit_row(&mut w, n, k, 1, "  e\u{301}, X; Y  ");
        add_remove_blank(&mut w, n, k);
        outside(&p, vec![new(k, "Old\0Different\0Extra")]);
        for _ in 0..2 {
            w.reload_reapply_edits(n).unwrap();
        }
        save(&mut w, n);
        expect_written(k, &p, "  é, X; Y  \0Different\0Extra");
    }
}

#[test]
fn duplicate_target_requires_review_and_discard_preserves_external_bytes() {
    for k in ["TPE1", "TCOM", "TCON"] {
        let d = TempTestDir::new("a18-duplicates");
        let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &single24(vec![new(k, "Old\0Old")]));
        edit_row(&mut w, n, k, 1, "Draft");
        outside(&p, vec![new(k, "Old\0New\0Old")]);
        let bytes = fs::read(&p).unwrap();
        let stat = stamp(&p);
        for _ in 0..2 {
            w.reload_reapply_edits(n).unwrap();
            save(&mut w, n);
            assert_eq!(fs::read(&p).unwrap(), bytes);
            assert_eq!(stamp(&p), stat);
        }
        let issue = format!("list_rows:{k}");
        let token = w
            .entry(n)
            .unwrap()
            .reload_issue_review_token(&issue)
            .unwrap();
        w.resolve_list_rows(n, k, false, &token);
        assert!(!w.entry(n).unwrap().edits.has_any());
        save(&mut w, n);
        assert_eq!(stamp(&p), stat);
    }
}

#[test]
fn changed_encoding_marker_requires_matching_the_new_source() {
    for k in ["TPE1", "TCOM", "TCON"] {
        let d = TempTestDir::new("a18-raw");
        let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &single24(vec![new(k, "Old\0Other")]));
        edit_row(&mut w, n, k, 0, "Draft");
        outside(&p, vec![make_v24_frame(k, [0, 0], b"\0Old\0Other")]);
        w.reload_reapply_edits(n).unwrap();
        let issue = format!("list_rows:{k}");
        let token = w
            .entry(n)
            .unwrap()
            .reload_issue_review_token(&issue)
            .unwrap();
        w.resolve_list_rows(n, k, true, &token);
        save(&mut w, n);
        expect_written(k, &p, "Old\0Other\0Draft");
    }
}

#[test]
fn deleting_before_two_legacy_values_preserves_their_independent_readings() {
    for k in ["TPE1", "TCOM", "TCON"] {
        let d = TempTestDir::new("a18-two-encodings");
        let (p, mut w, n) = write_and_add_one(
            &d,
            "p.mp3",
            &single24(vec![make_v24_frame(
                k,
                [0, 0],
                b"\0Remove\0\xd2\0\xe5\0Old",
            )]),
        );
        let row = w
            .entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .list_row_ids(k)[0]
            .clone();
        w.edit_list_row(n, k, &row, None);
        edit_row(&mut w, n, k, 2, "Changed");
        let a = w.entry(n).unwrap().analysis.as_ref().unwrap();
        assert_eq!(a.pending_encodings.len(), 2);
        let second = a.pending_encodings[1].id.clone();
        w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
        w.set_encoding_for_file(n, Some(&second), LegacyEncoding::Latin1);
        save(&mut w, n);
        expect_written(k, &p, "Т\0å\0Changed");
    }
}

#[test]
fn partial_change_cannot_bypass_status_flags() {
    for k in ["TPE1", "TCOM", "TCON"] {
        for flag in [0x10, 0x40] {
            let d = TempTestDir::new("a18-flags");
            let bytes = single24(vec![make_v24_frame(k, [flag, 0], b"\x03One\0Old")]);
            let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &bytes);
            edit_row(&mut w, n, k, 1, "Changed");
            save(&mut w, n);
            assert_eq!(fs::read(&p).unwrap(), bytes);
            assert_eq!(
                w.entry(n).unwrap().readiness(),
                ReadinessKind::NeedsDecision
            );
        }
    }
}

#[test]
fn blank_first_control_and_explicit_clear_can_be_edited_again() {
    use retag::model::ExtraEditValue;
    for k in ["TPE1", "TCOM", "TCON"] {
        let d = TempTestDir::new("a18-first");
        let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &single24(vec![new("TALB", "Keep")]));
        add_remove_blank(&mut w, n, k);
        assert!(!w.entry(n).unwrap().edits.has_any());
        w.edit_list_row(n, k, "new-1", Some("First".into()));
        w.edit_list_row(n, k, "new-2", Some("Second".into()));
        w.edit_list_row(n, k, "new-1", None);
        assert_eq!(rows(&w, n, k), ["Second"]);
        if k == "TPE1" {
            w.set_mode(&[n], FormField::Artists, FieldMode::Clear);
        } else {
            w.edit_extra_item(n, k, FieldEdit::<ExtraEditValue>::Clear);
        }
        let a = w.entry(n).unwrap().analysis.as_ref().unwrap();
        assert!(a.list_row_ids(k).is_empty());
        assert!(a.extras.iter().all(|item| item.logical_key != k || !item.included));
        w.edit_list_row(n, k, "new-3", Some("17".into()));
        save(&mut w, n);
        expect_written(k, &p, if k == "TCON" { "Rock" } else { "17" });
    }
}
