//! Точное значение введённого текста и отмена создания новой записи в ⌘E.
mod common;
use common::*;
use retag::{
    model::{ExtraEditValue, FieldEdit},
    workspace::{BatchEditRequest, BatchFieldAction, Workspace},
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn frame(k: &str, value: &str) -> Vec<u8> {
    let s = if matches!(k, "COMM" | "USLT") {
        format!("und\0{value}")
    } else {
        value.into()
    };
    make_v24_frame(k, [0, 0], &text_payload_utf8(&s))
}
fn file(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 149),
        sample_mp3_audio(),
    ]
    .concat()
}
fn stamp(p: &Path) -> (u64, i64, i64) {
    let m = fs::metadata(p).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}
fn contains(b: &[u8], f: &[u8]) -> bool {
    b.windows(f.len()).any(|w| w == f)
}
fn key(k: &str) -> String {
    if matches!(k, "COMM" | "USLT") {
        format!("{k}:und:")
    } else {
        k.into()
    }
}
fn new_item(w: &mut Workspace, n: u64, k: &str, s: &str) {
    let v = match k {
        "TCOM" => ExtraEditValue::Composers(vec![s.into()]),
        "TCON" => ExtraEditValue::Genres(vec![s.into()]),
        "COMM" => ExtraEditValue::CommentText(s.into()),
        "USLT" => ExtraEditValue::LyricsText(s.into()),
        _ => unreachable!(),
    };
    w.edit_extra_item(n, &key(k), FieldEdit::Set(v));
}
fn exact(k: &str, before: &str, entered: &str, expected: &str, batch: bool) {
    let d = TempTestDir::new("retag23text");
    let keep = frame("TPE1", "Keep");
    let old = file(&[frame(k, before), keep.clone()]);
    let (p, mut w, n) = write_and_add_one(&d, "23.mp3", &old);
    assert_eq!(
        w.build_save_plan(&[n], &Default::default()).unchanged_ids,
        [n]
    );
    if batch {
        w.apply_batch_edit(
            &[n],
            &BatchEditRequest {
                album: BatchFieldAction::Replace(entered.into()),
                ..Default::default()
            },
        );
    } else {
        match k {
            "TIT2" => w.edit_single_field(n, |e| e.title = FieldEdit::Set(entered.into())),
            "TALB" => w.edit_single_field(n, |e| e.album = FieldEdit::Set(entered.into())),
            _ => new_item(&mut w, n, k, entered),
        }
    }
    let plan = w.build_save_plan(&[n], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    let saved = fs::read(p).unwrap();
    assert_eq!(r.saved.len(), 1);
    assert!(contains(&saved, &keep) && saved.ends_with(&sample_mp3_audio()));
    assert!(
        contains(&saved, &frame(k, expected)),
        "поле {k} записано не полностью, ожидалось {expected:?}"
    );
}
fn cancel(k: &str, blank_row: bool) {
    let d = TempTestDir::new("retag23cancel");
    let old = file(&[frame("TIT2", "Keep")]);
    let (p, mut w, n) = write_and_add_one(&d, "23.mp3", &old);
    let t = stamp(&p);
    new_item(&mut w, n, k, "Draft");
    assert_eq!(w.unsaved_ids_in(None), [n]);
    if blank_row {
        let row = w
            .entry(n)
            .unwrap()
            .analysis
            .as_ref()
            .unwrap()
            .list_row_ids(k)[0]
            .clone();
        w.edit_list_row(n, k, &row, Some(String::new()));
    } else {
        w.edit_extra_item(n, &key(k), FieldEdit::Clear);
    }
    let plan = w.build_save_plan(&[n], &Default::default());
    let pending = w.unsaved_ids_in(None);
    let r = w.execute_save_plan(&plan, None);
    assert!(
        pending.is_empty()
            && plan.unchanged_ids == [n]
            && r.saved.is_empty()
            && fs::read(&p).unwrap() == old
            && stamp(&p) == t,
        "{k} после удаления новой записи: черновики {pending:?}, без изменений {:?}, записи {:?}, inode/mtime совпали {}",
        plan.unchanged_ids,
        r.saved,
        stamp(&p) == t
    );
}
macro_rules! cases{
    ($($name:ident: $k:literal,$old:literal,$s:literal,$want:literal,$batch:literal;)*)=>{$(#[test]fn $name(){exact($k,$old,$s,$want,$batch)})*}
}
cases! {
    title_padding:"TIT2","  Old  ","  New  ","  New  ",false;
    album_padding:"TALB","  Old  ","  New  ","  New  ",false;
    album_batch:"TALB","  Old  ","  New  ","  New  ",true;
    title_lines:"TIT2","\r\nOld\n","\r\nNew\n","\r\nNew\n",false;
    album_lines:"TALB","\nOld\r","\nNew\r","\nNew\r",false;
    batch_lines:"TALB","\nOld\r","\nNew\r","\nNew\r",true;
    title_nbsp:"TIT2","\u{a0}Old\u{a0}","\u{a0}New\u{a0}","\u{a0}New\u{a0}",false;
    title_nfc:"TIT2","Old"," Cafe\u{301} "," Café ",false;
    title_inner_control:"TIT2","One\nOld","One\nNew","One\nNew",false;
    title_nfc_control:"TIT2","Old","Cafe\u{301}","Café",false;
    album_control:"TALB","Old","New","New",false;
    comment_control:"COMM","  Old  ","  New  ","  New  ",false;
    lyrics_control:"USLT","\r\nOld\n","\r\nNew\n","\r\nNew\n",false;
}
#[test]
fn cancel_comment() {
    cancel("COMM", false)
}
#[test]
fn cancel_lyrics() {
    cancel("USLT", false)
}
#[test]
fn cancel_composer() {
    cancel("TCOM", false)
}
#[test]
fn cancel_genre() {
    cancel("TCON", false)
}
#[test]
fn erase_composer() {
    cancel("TCOM", true)
}
#[test]
fn erase_genre() {
    cancel("TCON", true)
}

#[test]
fn cancellation_does_not_trigger_tag_alter() {
    let d = TempTestDir::new("retag23tagalter");
    let old = file(&[make_v24_frame(
        "TIT2",
        [0x40, 0],
        &text_payload_utf8("Keep"),
    )]);
    let (p, mut w, n) = write_and_add_one(&d, "guard.mp3", &old);
    let t = stamp(&p);
    assert_eq!(
        w.build_save_plan(&[n], &Default::default()).unchanged_ids,
        [n]
    );
    new_item(&mut w, n, "COMM", "Draft");
    w.edit_extra_item(n, &key("COMM"), FieldEdit::Clear);
    let plan = w.build_save_plan(&[n], &Default::default());
    let reasons = &w.entry(n).unwrap().analysis.as_ref().unwrap().decisions;
    eprintln!(
        "После добавления и очистки COMM: сводка {}, пропуск {:?}, решения {:?}",
        plan.requires_summary, plan.not_ready_ids, reasons
    );
    assert!(!plan.requires_summary && plan.unchanged_ids == [n]);
    assert_eq!(fs::read(&p).unwrap(), old);
    assert_eq!(stamp(&p), t);
}

#[test]
fn clear_existing_control() {
    let d = TempTestDir::new("retag23realclear");
    let keep = frame("TIT2", "Keep");
    let old = file(&[keep.clone(), frame("COMM", "Saved")]);
    let (p, mut w, n) = write_and_add_one(&d, "remove.mp3", &old);
    w.edit_extra_item(n, &key("COMM"), FieldEdit::Clear);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(plan.ready_to_write_ids, [n]);
    assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
    let out = fs::read(&p).unwrap();
    assert!(
        contains(&out, &keep) && !contains(&out, b"COMM") && out.ends_with(&sample_mp3_audio())
    );
}

#[test]
fn separate_draft_control() {
    let d = TempTestDir::new("retag23independent");
    let keep = frame("TIT2", "Keep");
    let old = file(std::slice::from_ref(&keep));
    let (p, mut w, n) = write_and_add_one(&d, "other.mp3", &old);
    new_item(&mut w, n, "USLT", "Still here");
    new_item(&mut w, n, "COMM", "Draft");
    w.edit_extra_item(n, &key("COMM"), FieldEdit::Clear);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert_eq!(plan.ready_to_write_ids, [n]);
    assert_eq!(w.execute_save_plan(&plan, None).saved.len(), 1);
    let out = fs::read(&p).unwrap();
    assert!(
        contains(&out, &keep)
            && contains(&out, &frame("USLT", "Still here"))
            && !contains(&out, b"COMM")
            && out.ends_with(&sample_mp3_audio())
    );
}
