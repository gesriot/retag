//! Аудит 21. Возврат исходного значения и контроль явных правок в чистом P4.
mod common;
use common::form::{FieldMode, FormField, FormTestExt};
use common::*;
use retag::{
    workspace::Workspace,
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn frame(k: &str, v: &str, flag: u8) -> Vec<u8> {
    make_v24_frame(k, [flag, 0], &text_payload_utf8(v))
}
fn src(k: &str, v: &str, flag: u8) -> Vec<u8> {
    let mut f = vec![frame(k, v, flag)];
    if k != "TALB" {
        f.push(frame("TALB", "Keep", 0));
    }
    [
        make_v24_tag(&f, false, false, false, 149),
        sample_mp3_audio(),
    ]
    .concat()
}
fn stamp(p: &Path) -> (u64, i64, i64) {
    let m = fs::metadata(p).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}
fn set(w: &mut Workspace, n: u64, k: &str, value: &str) {
    if k == "TPE1" {
        let id = w
            .entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .list_row_ids(k)[0]
            .clone();
        w.edit_list_row(n, k, &id, Some(value.into()));
        return;
    }
    let field = match k {
        "TIT2" => FormField::Title,
        "TALB" => FormField::Album,
        "TDRC" => FormField::Year,
        "TRCK" => FormField::Track,
        "TPOS" => FormField::Disc,
        _ => unreachable!(),
    };
    w.type_field(n, field, value);
}
fn back(w: &mut Workspace, n: u64, k: &str, visible: &str) {
    let interim = match k {
        "TDRC" => "2024".to_string(),
        "TRCK" | "TPOS" => format!("{visible}3"),
        _ => format!("{visible}x"),
    };
    set(w, n, k, &interim);
    set(w, n, k, visible);
}
fn unchanged(k: &str, v: &str, visible: &str, flag: u8) {
    let tmp = TempTestDir::new("retag21back");
    let initial = src(k, v, flag);
    let (p, mut w, n) = write_and_add_one(&tmp, "back.mp3", &initial);
    assert_eq!(
        w.build_save_plan(&[n], &Default::default()).unchanged_ids,
        [n]
    );
    let t = stamp(&p);
    back(&mut w, n, k, visible);
    let plan = w.build_save_plan(&[n], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    assert_eq!(plan.unchanged_ids, [n], "{k} итог совпал, запись не нужна");
    assert!(report.saved.is_empty());
    assert_eq!(stamp(&p), t);
    assert!(fs::read(&p).unwrap() == initial);
    assert!(
        w.unsaved_ids_in(Some(&[n])).is_empty(),
        "{k} ложное предупреждение при удалении из списка после сохранения"
    );
}
fn contains(p: &Path, k: &str, value: &str, flag: u8) {
    let b = fs::read(p).unwrap();
    let f = frame(k, value, flag);
    assert!(b.ends_with(&sample_mp3_audio()));
    assert!(
        b.windows(f.len()).any(|s| s == f),
        "{k} не сохранены {value:?} с флагом {flag:#x}"
    );
}
fn other(v: &str, visible: &str, flag: u8) {
    let d = TempTestDir::new("retag21other");
    let b = src("TIT2", v, flag);
    let (p, mut w, n) = write_and_add_one(&d, "other.mp3", &b);
    let t = stamp(&p);
    back(&mut w, n, "TIT2", visible);
    set(&mut w, n, "TALB", "Changed");
    let plan = w.build_save_plan(&[n], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    if flag == 0x40 {
        assert_eq!(
            plan.not_ready_ids,
            [n],
            "Как и без возврата, нужна проверка tag-alter"
        );
        assert_eq!(stamp(&p), t);
        assert!(r.saved.is_empty() && fs::read(&p).unwrap() == b);
    } else {
        assert_eq!(r.saved.len(), 1);
        contains(&p, "TIT2", v, flag);
        contains(&p, "TALB", "Changed", 0);
    }
}
#[test]
fn tag_alter_with_other_edit() {
    other("Guard", "Guard", 0x40)
}
#[test]
fn file_alter_with_other_edit() {
    other("Guard", "Guard", 0x20)
}
#[test]
fn readonly_with_other_edit() {
    other("Guard", "Guard", 0x10)
}
#[test]
fn two_values_with_other_edit() {
    other("One\0Two", "One / Two", 0)
}
#[test]
fn nfd_with_other_edit() {
    other("Cafe\u{301}", "Cafe\u{301}", 0)
}
#[test]
fn spaces_with_other_edit() {
    other("  Name  ", "  Name  ", 0)
}
#[test]
fn literal_slash_with_other_edit_control() {
    other("One / Two", "One / Two", 0)
}
#[test]
fn explicit_title_control() {
    let d = TempTestDir::new("retag21new");
    let (p, mut w, n) = write_and_add_one(&d, "new.mp3", &src("TIT2", "One", 0));
    set(&mut w, n, "TIT2", "Changed");
    save_and_verify_ok(&mut w, n);
    contains(&p, "TIT2", "Changed", 0)
}
#[test]
fn explicit_track_spelling_control() {
    let d = TempTestDir::new("retag21track");
    let (p, mut w, n) = write_and_add_one(&d, "new.mp3", &src("TRCK", "003/012", 0));
    set(&mut w, n, "TRCK", "3/12");
    save_and_verify_ok(&mut w, n);
    contains(&p, "TRCK", "3/12", 0)
}
#[test]
fn empty_title_was_absent() {
    let d = TempTestDir::new("retag21empty");
    let (p, mut w, n) = write_and_add_one(&d, "empty.mp3", &src("TALB", "Keep", 0));
    let t = stamp(&p);
    set(&mut w, n, "TIT2", "Added");
    set(&mut w, n, "TIT2", "");
    let plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(plan.unchanged_ids, [n]);
    w.execute_save_plan(&plan, None);
    assert_eq!(stamp(&p), t);
    assert!(w.unsaved_ids_in(None).is_empty());
}
#[test]
fn batch_year_return_does_not_keep_a_stale_draft() {
    let d = TempTestDir::new("retag21year");
    let (p, mut w, n) = write_and_add_one(&d, "year.mp3", &src("TDRC", "2020-04-02", 0));
    let t = stamp(&p);
    let other_path = d.write_file("other.mp3", &src("TDRC", "2020-03-02", 0));
    let other = w.add_files(&[other_path]).added_ids[0];
    for y in ["2024", "2020"] {
        w.type_slot(&[n, other], FormField::Year, 0, y).unwrap();
    }
    let plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(plan.unchanged_ids, [n]);
    w.execute_save_plan(&plan, None);
    assert_eq!(stamp(&p), t);
    assert!(w.unsaved_ids_in(None).is_empty());
}
#[test]
fn untouched_batch_control() {
    let d = TempTestDir::new("retag21keep");
    let (p, mut w, n) =
        write_and_add_one(&d, "list.mp3", &src("TPE1", "  Cafe\u{301}  \0\0Old", 0));
    let t = stamp(&p);
    let other_path = d.write_file("other.mp3", &src("TPE1", "Alpha", 0));
    let other = w.add_files(&[other_path]).added_ids[0];
    w.set_mode(&[n, other], FormField::Artists, FieldMode::Keep);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(plan.unchanged_ids, [n]);
    w.execute_save_plan(&plan, None);
    assert_eq!(stamp(&p), t);
}
#[test]
fn explicit_list_replacement_control() {
    let d = TempTestDir::new("retag21artists");
    let (p, mut w, n) = write_and_add_one(&d, "list.mp3", &src("TPE1", "Alpha\0Beta", 0));
    let other_path = d.write_file("other.mp3", &src("TPE1", "Alpha\0Beta", 0));
    let other = w.add_files(&[other_path]).added_ids[0];
    w.replace_batch_artists(&[n, other], &["Alpha", "Beta", "New"]);
    save_and_verify_ok(&mut w, n);
    contains(&p, "TPE1", "Alpha\0Beta\0New", 0)
}
#[test]
fn back_title() {
    unchanged("TIT2", "Name", "Name", 0)
}
#[test]
fn back_album() {
    unchanged("TALB", "Keep", "Keep", 0)
}
#[test]
fn back_multititle() {
    unchanged("TIT2", "One\0Two", "One / Two", 0)
}
#[test]
fn back_multialbum() {
    unchanged("TALB", "One\0Two", "One / Two", 0)
}
#[test]
fn back_track() {
    unchanged("TRCK", "003/012", "003/012", 0)
}
#[test]
fn back_disc() {
    unchanged("TPOS", "02/04", "02/04", 0)
}
#[test]
fn back_year() {
    unchanged("TDRC", "2020-04-02", "2020", 0)
}
#[test]
fn back_artist_control() {
    unchanged("TPE1", "Left\0Right", "Left", 0)
}
#[test]
fn back_tag_alter() {
    unchanged("TIT2", "Guard", "Guard", 64)
}
#[test]
fn back_file_alter() {
    unchanged("TALB", "Guard", "Guard", 32)
}
#[test]
fn back_read_only() {
    unchanged("TIT2", "Guard", "Guard", 16)
}
#[test]
fn back_nfd() {
    unchanged("TIT2", "Cafe\u{301}", "Cafe\u{301}", 0)
}
#[test]
fn back_padded() {
    unchanged("TALB", "  Keep  ", "  Keep  ", 0)
}
