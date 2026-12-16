//! Аудит 09. Решения по разным источникам одного поля. Только временные MP3.
mod common;
use common::*;
use retag::{
    model::{ExtraEditValue, FieldEdit, ReadinessKind},
    workspace::{Workspace, make_new_picture},
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn stamp(p: &Path) -> (u64, i64, i64) {
    let m = fs::metadata(p).unwrap();
    (m.ino(), m.mtime(), m.mtime_nsec())
}
fn has(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|x| x == s)
}
fn tag(frames: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(frames, false, false, false, 0)
}
fn text(id: &str, value: &str) -> Vec<u8> {
    frame(id, 0, value, false)
}
fn frame(id: &str, flags: u8, value: &str, latin: bool) -> Vec<u8> {
    let data = match id {
        "COMM" | "USLT" => comm_payload_utf8("eng", "", value),
        "APIC" => apic_payload_utf8("image/jpeg", 3, value, &sample_jpeg()),
        _ => text_payload_utf8(value),
    };
    let mut payload = data;
    if latin {
        payload[0] = 0;
    }
    make_v24_frame(id, [flags, 0], &payload)
}
fn pair(a: Vec<u8>, b: Vec<u8>) -> Vec<u8> {
    [
        tag(&[a, text("TALB", "Keep")]),
        tag(&[b]),
        sample_mp3_audio(),
    ]
    .concat()
}
fn conflict(w: &Workspace, n: u64) -> String {
    let cs = &w.entry(n).unwrap().analysis.as_ref().unwrap().conflicts;
    assert_eq!(cs.len(), 1, "{cs:?}");
    cs[0].id.clone()
}
fn ready(w: &Workspace, n: u64) -> ReadinessKind {
    w.entry(n).unwrap().readiness()
}
fn reasons(w: &Workspace, n: u64) -> Vec<String> {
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
fn options(id: &str) -> (&'static str, &'static str, &'static str) {
    match id {
        "TRCK" | "TPOS" => ("1/5", "2/5", "3/5"),
        "TDRC" => ("2020", "2021", "2022"),
        "TCON" => ("Rock", "Jazz", "Pop"),
        _ => ("Alpha", "Beta", "Changed"),
    }
}

fn switch_source(id: &str, flags: u8, latin: bool) {
    let (a, b, _) = options(id);
    let orig = pair(frame(id, flags, a, latin), frame(id, flags, b, latin));
    let dir = TempTestDir::new("audit09-switch");
    let (p, mut w, n) = write_and_add_one(&dir, "pair.mp3", &orig);
    let meta = stamp(&p);
    let choice = conflict(&w, n);
    w.resolve_conflict(n, &choice, 0);
    let issues = reasons(&w, n);
    assert_eq!(issues.len(), 1, "first source: {issues:?}");
    let issue = issues[0].clone();
    w.set_extra_included(n, &issue, false);
    assert_eq!(
        ready(&w, n),
        ReadinessKind::Ready,
        "first exclusion: {:?}",
        reasons(&w, n)
    );
    let old = w.build_save_plan(&[n], &Default::default());
    assert_eq!(old.ready_to_write_ids, [n]);
    assert_eq!(conflict(&w, n), choice);
    w.resolve_conflict(n, &choice, 1);
    let state = ready(&w, n);
    let c = &w.entry(n).unwrap().analysis.as_ref().unwrap().conflicts[0];
    assert_eq!(c.chosen_index, Some(1));
    let after_choice = reasons(&w, n);
    assert!(w.execute_save_plan(&old, None).saved.is_empty());
    let plan = w.build_save_plan(&[n], &Default::default());
    let report = w.execute_save_plan(&plan, None);
    let bytes = fs::read(&p).unwrap();
    assert!(
        state == ReadinessKind::NeedsDecision
            && after_choice.len() == 1
            && plan.ready_to_write_ids.is_empty()
            && report.saved.is_empty()
            && bytes == orig
            && stamp(&p) == meta,
        "id={id} first={issue} selected=1 state={state:?} reasons={after_choice:?} saved={} size={}->{} clear={:?} keep_album={} audio={}",
        report.saved.len(),
        orig.len(),
        bytes.len(),
        plan.full_clear_ids,
        has(&bytes, &text("TALB", "Keep")),
        bytes.ends_with(&sample_mp3_audio())
    );
    w.set_extra_included(n, &after_choice[0], false);
    save_and_verify_ok(&mut w, n);
    let result = fs::read(&p).unwrap();
    assert!(
        has(&result, &text("TALB", "Keep"))
            && !has(&result, id.as_bytes())
            && result.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn title_switch_readonly() {
    switch_source("TIT2", 0x10, true)
}
#[test]
fn title_switch_tag_alter() {
    switch_source("TIT2", 0x40, false)
}
#[test]
fn artist_switch_file_alter() {
    switch_source("TPE1", 0x20, false)
}
#[test]
fn track_switch_tag_alter() {
    switch_source("TRCK", 0x40, false)
}
#[test]
fn front_switch_tag_alter() {
    switch_source("APIC", 0x40, false)
}
#[test]
fn comment_switch_readonly() {
    switch_source("COMM", 0x10, true)
}
#[test]
fn lyrics_switch_readonly() {
    switch_source("USLT", 0x10, true)
}
#[test]
fn genre_switch_readonly() {
    switch_source("TCON", 0x10, true)
}
#[test]
fn composer_switch_readonly() {
    switch_source("TCOM", 0x10, true)
}

fn edit(w: &mut Workspace, n: u64, id: &str, val: &str) {
    match id {
        "TIT2" => w.edit_single_field(n, |e| e.title = FieldEdit::Set(val.into())),
        "TPE1" => w.edit_single_field(n, |e| e.artists = FieldEdit::Set(vec![val.into()])),
        "TRCK" => w.edit_single_field(n, |e| e.track = FieldEdit::Set(val.into())),
        "TPOS" => w.edit_single_field(n, |e| e.disc = FieldEdit::Set(val.into())),
        "TDRC" => w.edit_single_field(n, |e| e.year = FieldEdit::Set(val.into())),
        "TCON" => w.edit_extra_item(
            n,
            id,
            FieldEdit::Set(ExtraEditValue::Genres(vec![val.into()])),
        ),
        "TCOM" => w.edit_extra_item(
            n,
            id,
            FieldEdit::Set(ExtraEditValue::Composers(vec![val.into()])),
        ),
        "COMM" => w.edit_extra_item(
            n,
            "COMM:eng:",
            FieldEdit::Set(ExtraEditValue::CommentText(val.into())),
        ),
        "USLT" => w.edit_extra_item(
            n,
            "USLT:eng:",
            FieldEdit::Set(ExtraEditValue::LyricsText(val.into())),
        ),
        "APIC" => w.edit_single_field(n, |e| {
            e.front_cover = FieldEdit::Set(make_new_picture(sample_png(), None).unwrap())
        }),
        _ => unreachable!(),
    }
}
fn edit_winner(id: &str, reverse: bool) {
    let (a, b, new) = options(id);
    let plain = frame(id, 0, a, false);
    let locked = frame(id, 0x10, b, false);
    let orig = if reverse {
        pair(locked, plain)
    } else {
        pair(plain, locked)
    };
    let dir = TempTestDir::new("audit09-selected");
    let (p, mut w, n) = write_and_add_one(&dir, "pick.mp3", &orig);
    let cid = conflict(&w, n);
    w.resolve_conflict(n, &cid, usize::from(reverse));
    assert_eq!(ready(&w, n), ReadinessKind::Ready, "before edit {id}");
    edit(&mut w, n, id, new);
    assert_eq!(
        ready(&w, n),
        ReadinessKind::Ready,
        "edited={id} selected={a} other={b} decisions={:?}",
        reasons(&w, n)
    );
    save_and_verify_ok(&mut w, n);
    let saved = fs::read(p).unwrap();
    let target = if id == "APIC" {
        sample_png()
    } else {
        frame(id, 0, new, false)
    };
    assert!(
        has(&saved, &target)
            && has(&saved, &text("TALB", "Keep"))
            && saved.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn edit_selected_title() {
    edit_winner("TIT2", false)
}
#[test]
fn edit_selected_title_second() {
    edit_winner("TIT2", true)
}
#[test]
fn edit_selected_artist() {
    edit_winner("TPE1", true)
}
#[test]
fn edit_selected_track() {
    edit_winner("TRCK", false)
}
#[test]
fn edit_selected_disc() {
    edit_winner("TPOS", true)
}
#[test]
fn edit_selected_year() {
    edit_winner("TDRC", false)
}
#[test]
fn edit_selected_comment() {
    edit_winner("COMM", true)
}
#[test]
fn edit_selected_lyrics() {
    edit_winner("USLT", false)
}
#[test]
fn edit_selected_genre() {
    edit_winner("TCON", true)
}
#[test]
fn edit_selected_composer() {
    edit_winner("TCOM", true)
}
#[test]
fn edit_selected_cover() {
    edit_winner("APIC", false)
}

#[test]
fn selected_readonly_and_equal_duplicate_stay_protected() {
    for first in ["Alpha", "Beta"] {
        let dir = TempTestDir::new("audit09-protected");
        let ro = frame("TIT2", 0x10, "Beta", false);
        let original = pair(text("TIT2", first), ro.clone());
        let (p, mut w, n) = write_and_add_one(&dir, "keep.mp3", &original);
        if first != "Beta" {
            let c = conflict(&w, n);
            w.resolve_conflict(n, &c, 1);
        }
        edit(&mut w, n, "TIT2", "Modified");
        assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
        let plan = w.build_save_plan(&[n], &Default::default());
        assert!(w.execute_save_plan(&plan, None).saved.is_empty());
        assert_eq!(fs::read(&p).unwrap(), original);
        w.revert_basic_field_edit(n, "TIT2");
        save_and_verify_ok(&mut w, n);
        assert!(has(&fs::read(p).unwrap(), &ro));
    }
}
#[test]
fn bad_v1_title_exclusion_keeps_comment_track_genre_and_artist() {
    let original = [
        sample_mp3_audio(),
        make_id3v1(
            b"Bad\0Hidden",
            b"Singer",
            b"",
            b"2024",
            b"Note",
            Some(7),
            17,
            0,
        ),
    ]
    .concat();
    let dir = TempTestDir::new("audit09-v1");
    let (p, mut w, n) = write_and_add_one(&dir, "v1.mp3", &original);
    let ids = reasons(&w, n);
    assert_eq!(ids.len(), 1);
    w.set_extra_included(n, &ids[0], false);
    save_and_verify_ok(&mut w, n);
    let raw = fs::read(p).unwrap();
    for (id, v) in [
        ("TPE1", "Singer"),
        ("TDRC", "2024"),
        ("TRCK", "7"),
        ("TCON", "Rock"),
    ] {
        assert!(has(&raw, &text(id, v)));
    }
    assert!(has(&raw, b"Note") && !has(&raw, b"TIT2") && raw.ends_with(&sample_mp3_audio()));
}

#[test]
fn independent_damaged_artist_and_title_decisions_control() {
    let orig = [
        sample_mp3_audio(),
        make_id3v1(b"Text\0A", b"Band\0B", b"Keep", b"", b"", None, 255, 0),
    ]
    .concat();
    let dir = TempTestDir::new("audit09-v1-two");
    let (p, mut w, n) = write_and_add_one(&dir, "two.mp3", &orig);
    let ids = reasons(&w, n);
    assert_eq!(ids.len(), 2);
    w.set_extra_included(n, &ids[0], false);
    assert_eq!(reasons(&w, n), [ids[1].clone()]);
    let plan = w.build_save_plan(&[n], &Default::default());
    assert!(w.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(&p).unwrap(), orig);
    w.set_extra_included(n, &ids[1], false);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(has(&b, &text("TALB", "Keep")) && b.ends_with(&sample_mp3_audio()));
}

#[test]
fn unrelated_edit_keeps_an_unchanged_source_exclusion() {
    let orig = pair(
        frame("TIT2", 0x40, "Alpha", false),
        frame("TIT2", 0x40, "Beta", false),
    );
    let dir = TempTestDir::new("audit09-unchanged");
    let (p, mut w, n) = write_and_add_one(&dir, "same.mp3", &orig);
    let cid = conflict(&w, n);
    w.resolve_conflict(n, &cid, 0);
    let issue = reasons(&w, n)[0].clone();
    w.set_extra_included(n, &issue, false);
    w.edit_single_field(n, |e| e.album = FieldEdit::Set("Fresh".into()));
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &text("TALB", "Fresh")) && !has(&b, b"TIT2") && b.ends_with(&sample_mp3_audio())
    );
}
