mod common;
use common::*;
use retag::{
    model::{ExtraEditValue, FieldEdit, ReadinessKind},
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
fn has(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|w| w == s)
}
fn ready(w: &Workspace, n: u64) -> ReadinessKind {
    w.entry(n).unwrap().readiness()
}
fn single24(f: Vec<Vec<u8>>) -> Vec<u8> {
    [make_v24_tag(&f, false, false, false, 0), sample_mp3_audio()].concat()
}

fn lang(id: &str, l: &[u8], desc: &str, txt: &[u8], flag: u8) -> Vec<u8> {
    make_v24_frame(
        id,
        [flag, 0],
        &[b"\x03".as_slice(), l, desc.as_bytes(), &[0u8], txt].concat(),
    )
}

fn record(k: &str, desc: &str, value: &str) -> Vec<u8> {
    lang(k, b"und", desc, value.as_bytes(), 0)
}
fn song(album: &str, mut items: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = vec![new("TALB", album)];
    v.append(&mut items);
    single24(v)
}
fn edit(w: &mut Workspace, id: u64, k: &str) {
    let value = if k == "COMM" {
        ExtraEditValue::CommentText("Draft".into())
    } else {
        ExtraEditValue::LyricsText("Draft".into())
    };
    w.edit_extra_item(id, &format!("{k}:und:"), FieldEdit::Set(value));
}
fn check_guard(k: &str, original: &str, later: &str, repeat: bool, apply: bool) {
    let d = TempTestDir::new("a17");
    let base = song("Keep", vec![record(k, original, "Original")]);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &base);
    edit(&mut w, n, k);
    let next = song("Outside", vec![record(k, later, "External")]);
    fs::write(&p, &next).unwrap();
    let s = stamp(&p);
    w.reload_reapply_edits(n).unwrap();
    if repeat {
        w.reload_reapply_edits(n).unwrap()
    }
    let key = format!("{k}:und:");
    let r = ready(&w, n);
    let has_question = w
        .entry(n)
        .unwrap()
        .reload_mismatches
        .iter()
        .any(|x| x.id == format!("reload_mismatch:{key}"));
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        has_question
            && r == ReadinessKind::NeedsDecision
            && rep.saved.is_empty()
            && rep.errors.is_empty()
            && s == stamp(&p)
            && b == next
            && w.entry(n).unwrap().edits.extra_edits.contains_key(&key),
        "before={original:?} after={later:?} state={r:?} question={has_question} saved={} ext={} draft={} unchanged={}",
        rep.saved.len(),
        has(&b, b"External"),
        has(&b, b"Draft"),
        b == next
    );
    w.resolve_reload_mismatch(n, &key, apply);
    assert!(w.entry(n).unwrap().reload_mismatches.is_empty());
    if apply {
        save_and_verify_ok(&mut w, n);
        let b = fs::read(&p).unwrap();
        assert!(
            has(&b, &record(k, "", "Draft"))
                && b.ends_with(&sample_mp3_audio())
                && has(&b, &new("TALB", "Outside"))
        );
        assert_eq!(has(&b, &record(k, later, "External")), !later.is_empty());
    } else {
        let plan = w.build_save_plan(&[n], &Default::default());
        let rep = w.execute_save_plan(&plan, None);
        assert!(
            rep.saved.is_empty()
                && rep.errors.is_empty()
                && fs::read(&p).unwrap() == next
                && stamp(&p) == s
        );
    }
}
fn unique(k: &str, desc: &str, fresh: bool) {
    let d = TempTestDir::new("a17-unique");
    let base = song(
        "Keep",
        vec![if fresh {
            record(k, desc, "Named")
        } else {
            record(k, "", "Original")
        }],
    );
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &base);
    edit(&mut w, n, k);
    let mut items = vec![record(k, desc, "Named")];
    if !fresh {
        items.push(record(k, "", "Original"));
    }
    fs::write(&p, song("Outside", items)).unwrap();
    w.reload_reapply_edits(n).unwrap();
    assert!(
        w.entry(n).unwrap().reload_mismatches.is_empty(),
        "unrelated descriptor {desc:?} blocked the draft"
    );
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &record(k, "", "Draft"))
            && has(&b, &record(k, desc, "Named"))
            && has(&b, &new("TALB", "Outside"))
            && b.ends_with(&sample_mp3_audio())
    );
    assert_eq!(b.windows(4).filter(|x| *x == k.as_bytes()).count(), 2)
}
#[test]
fn a_new_comment_vs_external() {
    check_guard("COMM", " ", "", false, false)
}
#[test]
fn b_new_lyrics_vs_external() {
    check_guard("USLT", "\u{a0}", "", false, true)
}
#[test]
fn c_comment_became_named() {
    check_guard("COMM", "", " ", false, true)
}
#[test]
fn c_lyrics_became_named() {
    check_guard("USLT", "", "\u{a0}", false, false)
}
#[test]
fn d_lyrics_alongside_space() {
    unique("USLT", " ", false)
}
#[test]
fn d_comment_alongside_nbsp() {
    unique("COMM", "\u{a0}", false)
}
#[test]
fn new_lyrics_alongside_named() {
    unique("USLT", " ", true)
}
#[test]
fn repeated_reload_fullwidth() {
    check_guard("COMM", "\u{3000}", "", true, true)
}
#[test]
fn repeated_reload_spaces() {
    check_guard("USLT", "", "   ", true, false)
}
#[test]
fn e_control_discard() {
    check_guard("COMM", "Archive", "", false, false)
}
#[test]
fn e_control_apply() {
    check_guard("USLT", "Archive", "", false, true)
}
#[test]
fn f_control_named() {
    unique("COMM", "Archive", false)
}
#[test]
fn control_absent_repeated() {
    check_guard("COMM", "", "Archive", true, true)
}
#[test]
fn control_untouched_lyrics_and_comments() {
    for k in ["COMM", "USLT"] {
        for body in ["\nAlpha", "\n\nBeta\nGamma", "Delta", "\n", "e\u{301}"] {
            let d = TempTestDir::new("a17-lines");
            let src = song("Keep", vec![record(k, "", body)]);
            let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
            let s = stamp(&p);
            let entry = w
                .entry(n)
                .unwrap()
                .analysis
                .as_ref()
                .unwrap()
                .extras
                .iter()
                .find(|x| x.logical_key == format!("{k}:und:"))
                .unwrap();
            assert_eq!(entry.editable_values.as_ref().unwrap()[0], body);
            let plan = w.build_save_plan(&[n], &Default::default());
            let rep = w.execute_save_plan(&plan, None);
            assert!(
                rep.saved.is_empty()
                    && rep.errors.is_empty()
                    && fs::read(&p).unwrap() == src
                    && stamp(&p) == s
            );
        }
    }
}

#[test]
fn approved_addition_requires_a_new_review_if_reloaded_again_before_save() {
    let dir = TempTestDir::new("a17-approved");
    let (path, mut ws, id) = write_and_add_one(&dir, "p.mp3", &song("Keep", vec![]));
    edit(&mut ws, id, "COMM");
    for value in ["External", "Second"] {
        let replacement = song("Outside", vec![record("COMM", "", value)]);
        fs::write(&path, &replacement).unwrap();
        ws.reload_reapply_edits(id).unwrap();
        assert_eq!(ready(&ws, id), ReadinessKind::NeedsDecision);
        assert_eq!(fs::read(&path).unwrap(), replacement);
        ws.resolve_reload_mismatch(id, "COMM:und:", true);
    }
    save_and_verify_ok(&mut ws, id);
    assert!(has(&fs::read(path).unwrap(), &record("COMM", "", "Draft")));
}

#[test]
fn clear_after_first_save_counts_original_positions_and_preserves_named_and_other_languages() {
    let dir = TempTestDir::new("a17-clear");
    let (path, mut ws, id) = write_and_add_one(&dir, "p.mp3", &song("Keep", vec![]));
    edit(&mut ws, id, "USLT");
    save_and_verify_ok(&mut ws, id);
    ws.edit_extra_item(id, "USLT:und:", FieldEdit::Clear);
    let regular = record("USLT", "", "Draft");
    let named = record("USLT", "   ", "Named");
    let other = lang("USLT", b"XXX", "", b"Other", 0);
    let external = song("Outside", vec![regular.clone(), regular, named.clone(), other.clone()]);
    fs::write(&path, &external).unwrap();
    ws.reload_reapply_edits(id).unwrap();
    assert_eq!(ready(&ws, id), ReadinessKind::NeedsDecision);
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert!(ws.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(fs::read(&path).unwrap(), external);
    ws.resolve_reload_mismatch(id, "USLT:und:", true);
    save_and_verify_ok(&mut ws, id);
    let saved = fs::read(&path).unwrap();
    assert!(has(&saved, &named) && has(&saved, &other));
    assert!(!has(&saved, b"Draft") && saved.ends_with(&sample_mp3_audio()));
}
