mod common;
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

use retag::model::ExtraEditValue;
fn add_base(w: &mut Workspace, n: u64, k: &str, txt: &str) {
    let vals = vec![txt.into()];
    w.edit_extra_item(
        n,
        k,
        FieldEdit::Set(if k == "TCOM" {
            ExtraEditValue::Composers(vals)
        } else {
            ExtraEditValue::Genres(vals)
        }),
    )
}

fn reread(w: &mut Workspace, n: u64, p: &Path, b: &[u8]) {
    change(p, b);
    let t = stamp(p);
    save(w, n);
    assert!(w.entry(n).unwrap().externally_modified);
    assert!(fs::read(p).unwrap() == b);
    assert_eq!(t, stamp(p));
    w.reload_reapply_edits(n).unwrap();
}
fn blocked(w: &mut Workspace, n: u64, p: &Path, b: &[u8]) {
    let t = stamp(p);
    assert_eq!(
        w.entry(n).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    save(w, n);
    assert_eq!(t, stamp(p));
    assert!(fs::read(p).unwrap() == b);
}
fn whole(k: &str, mode: &str) {
    let d = TempTestDir::new("a20whole");
    let mut orig = vec![new("TALB", "Keep")];
    let mut outside = vec![new("TALB", "Outside")];
    if mode == "cleared" {
        orig.push(new(k, "Original"));
    } else {
        outside.push(new(k, "External"));
    }
    let (p, mut w, n) = write_and_add_one(&d, "one.mp3", &single24(orig));
    if mode == "cleared" {
        w.edit_extra_item(n, k, FieldEdit::Clear);
        w.edit_list_row(n, k, "new-000000000001", Some("First".into()));
    } else {
        add_base(&mut w, n, k, "First");
        if mode != "plain" {
            w.edit_list_row(n, k, "new-000000000002", Some("Second".into()));
        }
        if mode == "renamed" {
            edit_row(&mut w, n, k, 0, "Manual");
        }
        if mode == "removed" {
            remove_row(&mut w, n, k, 0);
        }
    }
    let other = if k == "TCOM" { "TCON" } else { "TCOM" };
    if mode == "neighbor" {
        add_base(&mut w, n, other, "Neighbor");
        w.edit_list_row(n, other, "new-000000000004", Some("Other".into()));
    }
    let b = single24(outside);
    reread(&mut w, n, &p, &b);
    let t = stamp(&p);
    let id = format!("reload_mismatch:{k}");
    assert!(w.entry(n).unwrap().reload_issue_review_token(&id).is_some());
    blocked(&mut w, n, &p, &b);
    let apply = mode == "apply";
    w.resolve_reload_mismatch(n, k, apply);
    assert!(w.entry(n).unwrap().reload_issue_review_token(&id).is_none());
    if !apply {
        assert!(
            issues(&w, n).is_empty(),
            "Остался вопрос после отказа от всего поля {:?}",
            issues(&w, n)
        );
        if mode != "cleared" {
            assert_eq!(rows(&w, n, k), vec!["External"]);
        }
    }
    save(&mut w, n);
    if apply {
        expect_written(k, &p, "First\0Second");
        expect_written("TALB", &p, "Outside");
    } else if mode == "neighbor" {
        expect_written(other, &p, "Neighbor\0Other");
        expect_written(k, &p, "External");
        expect_written("TALB", &p, "Outside");
    } else {
        assert_eq!(stamp(&p), t, "После отказа файл заменён");
        assert!(fs::read(&p).unwrap() == b);
        assert!(!w.entry(n).unwrap().has_unsaved_changes());
    }
}
fn ambiguous(k: &str, mode: &str) {
    let d = TempTestDir::new("a20rows");
    let (p, mut w, n) = write_and_add_one(
        &d,
        "duplicate.mp3",
        &single24(vec![new("TALB", "Keep"), new(k, "Old\0Old")]),
    );
    edit_row(&mut w, n, k, 1, "Draft");
    let b = single24(vec![new("TALB", "Outside"), new(k, "Old\0Extra\0Old")]);
    reread(&mut w, n, &p, &b);
    let issue = format!("list_rows:{k}");
    let prior = w
        .entry(n)
        .unwrap()
        .reload_issue_review_token(&issue)
        .unwrap();
    blocked(&mut w, n, &p, &b);
    let at = if mode == "first" { 0 } else { 2 };
    if mode == "delete" {
        remove_row(&mut w, n, k, at);
    } else {
        edit_row(&mut w, n, k, at, "New");
    }
    // An unresolved edit must survive any operation on an ambiguous visible row.
    assert!(
        issues(&w, n).contains(&issue),
        "Без решения потеряна правка Draft для {k}"
    );
    blocked(&mut w, n, &p, &b);
    let token = w
        .entry(n)
        .unwrap()
        .reload_issue_review_token(&issue)
        .unwrap();
    if token != prior {
        w.resolve_list_rows(n, k, false, &prior);
        assert!(issues(&w, n).contains(&issue));
    }
    let before = rows(&w, n, k);
    let mut expected = vec!["Old".to_owned(), "Extra".to_owned(), "Old".to_owned()];
    if mode == "delete" {
        expected.remove(at);
    } else {
        expected[at] = "New".to_owned();
    }
    // Accept a deliberate lock on just the ambiguous row until the conflict is resolved.
    let held = before == ["Old", "Extra", "Old"] && at == 2;
    if !held {
        assert_eq!(before, expected);
    }
    let append = mode != "discard";
    w.resolve_list_rows(n, k, append, &token);
    assert!(issues(&w, n).is_empty());
    if held {
        if mode == "delete" {
            remove_row(&mut w, n, k, at);
        } else {
            edit_row(&mut w, n, k, at, "New");
        }
    }
    if append {
        expected.push("Draft".into());
    }
    assert_eq!(rows(&w, n, k), expected);
    save(&mut w, n);
    expect_written(k, &p, &expected.join("\0"));
    expect_written("TALB", &p, "Outside");
}
#[test]
fn whole_tcom_second() {
    whole("TCOM", "second");
}
#[test]
fn whole_tcom_renamed() {
    whole("TCOM", "renamed");
}
#[test]
fn whole_tcom_removed() {
    whole("TCOM", "removed");
}
#[test]
fn whole_tcom_cleared() {
    whole("TCOM", "cleared");
}
#[test]
fn whole_tcom_neighbor() {
    whole("TCOM", "neighbor");
}
#[test]
fn whole_tcom_apply() {
    whole("TCOM", "apply");
}
#[test]
fn whole_tcom_plain() {
    whole("TCOM", "plain");
}
#[test]
fn whole_tcon_second() {
    whole("TCON", "second");
}
#[test]
fn whole_tcon_renamed() {
    whole("TCON", "renamed");
}
#[test]
fn whole_tcon_removed() {
    whole("TCON", "removed");
}
#[test]
fn whole_tcon_cleared() {
    whole("TCON", "cleared");
}
#[test]
fn whole_tcon_neighbor() {
    whole("TCON", "neighbor");
}
#[test]
fn whole_tcon_apply() {
    whole("TCON", "apply");
}
#[test]
fn whole_tcon_plain() {
    whole("TCON", "plain");
}
#[test]
fn ambiguous_tpe1_replace() {
    ambiguous("TPE1", "replace");
}
#[test]
fn ambiguous_tpe1_delete() {
    ambiguous("TPE1", "delete");
}
#[test]
fn ambiguous_tpe1_discard() {
    ambiguous("TPE1", "discard");
}
#[test]
fn ambiguous_tpe1_first() {
    ambiguous("TPE1", "first");
}
#[test]
fn ambiguous_tcom_replace() {
    ambiguous("TCOM", "replace");
}
#[test]
fn ambiguous_tcom_delete() {
    ambiguous("TCOM", "delete");
}
#[test]
fn ambiguous_tcom_discard() {
    ambiguous("TCOM", "discard");
}
#[test]
fn ambiguous_tcom_first() {
    ambiguous("TCOM", "first");
}
#[test]
fn ambiguous_tcon_replace() {
    ambiguous("TCON", "replace");
}
#[test]
fn ambiguous_tcon_delete() {
    ambiguous("TCON", "delete");
}
#[test]
fn ambiguous_tcon_discard() {
    ambiguous("TCON", "discard");
}
#[test]
fn ambiguous_tcon_first() {
    ambiguous("TCON", "first");
}
