//! Проверка 05. Новые файлы создаются только во временном каталоге.
mod common;
use common::*;
use retag::{
    encoding::LegacyEncoding,
    model::{FieldEdit, ReadinessKind},
    workspace::Workspace,
};
use std::fs;

fn tag(frames: &[Vec<u8>]) -> Vec<u8> {
    make_v24_tag(frames, false, false, false, 0)
}
fn frame(id: &str, b: &[u8]) -> Vec<u8> {
    make_v24_frame(id, [0, 0], b)
}
fn text(id: &str, s: &str) -> Vec<u8> {
    frame(id, &text_payload_utf8(s))
}
fn song(f: Vec<u8>) -> Vec<u8> {
    [tag(&[f]), sample_mp3_audio()].concat()
}
fn has(b: &[u8], f: &[u8]) -> bool {
    b.windows(f.len()).any(|p| p == f)
}
fn album(w: &mut Workspace, id: u64) {
    w.edit_single_field(id, |e| e.album = FieldEdit::Set("Album".into()));
}
fn titled(id: &str, legacy: bool, data: &str) -> Vec<u8> {
    let mut p = vec![if legacy { 0 } else { 3 }];
    if matches!(id, "COMM" | "USLT" | "SYLT") {
        p.extend(b"rus");
    }
    if id == "SYLT" {
        p.extend([2, 1]);
    }
    if legacy {
        p.extend(cp1251_bytes("Тест"));
    } else {
        p.extend("Тест".as_bytes());
    }
    p.push(0);
    p.extend(data.as_bytes());
    if id == "SYLT" {
        p.push(0);
        p.extend(1000u32.to_be_bytes());
    }
    frame(id, &p)
}
fn converted_key(id: &str, equal: bool) {
    let dir = TempTestDir::new("audit05-key");
    let (a, b) = if id == "WXXX" {
        ("https://example.org/a", "https://example.org/b")
    } else {
        ("One", "Two")
    };
    let b = if equal { a } else { b };
    let f = titled(id, false, a);
    let old = [tag(std::slice::from_ref(&f)), song(titled(id, true, b))].concat();
    let (path, mut w, n) = write_and_add_one(&dir, "keys.mp3", &old);
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    album(&mut w, n);
    assert_eq!(
        w.entry(n).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    let e = w.entry(n).unwrap();
    let status = e.readiness();
    let conflict = e
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| c.frame_id == id && c.blocking)
        .map(|c| c.id.clone());
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let bytes = fs::read(&path).unwrap();
    let entries = bytes.windows(4).filter(|x| *x == id.as_bytes()).count();
    let g = titled(id, false, b);
    if equal {
        assert!(
            rep.saved.len() == 1 && entries == 1 && has(&bytes, &f),
            "identical {id}, count={entries}, {rep:?}"
        );
    } else {
        assert!(
            status == ReadinessKind::NeedsDecision
                && bytes == old
                && conflict.is_some()
                && rep.saved.is_empty(),
            "{id}: status={status:?} conflict={conflict:?} saved={} frames={entries} first={} second={} after_reopen={:?}",
            rep.saved.len(),
            has(&bytes, &f),
            has(&bytes, &g),
            w.entry(n).unwrap().readiness()
        );
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
        w.resolve_conflict(n, &conflict.unwrap(), 1);
        save_and_verify_ok(&mut w, n);
        let after = fs::read(&path).unwrap();
        assert!(has(&after, &g) && !has(&after, &f));
    }
}
#[test]
fn decoded_key_txxx() {
    converted_key("TXXX", false);
}
#[test]
fn decoded_key_wxxx() {
    converted_key("WXXX", false);
}
#[test]
fn decoded_key_comm() {
    converted_key("COMM", false);
}
#[test]
fn decoded_key_uslt() {
    converted_key("USLT", false);
}
#[test]
fn decoded_key_sylt() {
    converted_key("SYLT", false);
}
#[test]
fn decoded_key_equal_values_merge() {
    converted_key("TXXX", true);
}

fn url_tail(id: &str, with_tail: bool) {
    let dir = TempTestDir::new("audit05-url");
    let mut body = vec![];
    if id == "WXXX" {
        body.extend(b"\x03site\0");
    }
    body.extend(b"https://example.org/a");
    let first = frame(id, &body);
    body.extend([0, 0]);
    if with_tail {
        body.extend(b"https://example.org/b");
    }
    let orig = song(frame(id, &body));
    let (path, mut w, n) = write_and_add_one(&dir, "urls.mp3", &orig);
    album(&mut w, n);
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let status = w.entry(n).unwrap().readiness();
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let bytes = fs::read(&path).unwrap();
    if with_tail {
        assert!(
            bytes == orig
                && rep.saved.is_empty()
                && matches!(
                    status,
                    ReadinessKind::NeedsDecision | ReadinessKind::Unsupported
                ),
            "{id}: status={status:?} saved={} first={} tail={}",
            rep.saved.len(),
            has(&bytes, &first),
            has(&bytes, b"https://example.org/b")
        );
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    } else {
        assert!(has(&bytes, &first) && rep.saved.len() == 1, "{rep:?}");
    }
}
#[test]
fn woar_nonzero_tail_requires_decision() {
    url_tail("WOAR", true);
}
#[test]
fn wxxx_nonzero_tail_requires_decision() {
    url_tail("WXXX", true);
}
#[test]
fn url_padding_control() {
    url_tail("WOAR", false);
    url_tail("WXXX", false);
}

fn change_year(t: &[u8]) {
    let dir = TempTestDir::new("audit05-year");
    let orig = song(frame("TDRC", t));
    let (p, mut w, n) = write_and_add_one(&dir, "date.mp3", &orig);
    let t = fs::metadata(&p).unwrap().modified().unwrap();
    w.edit_single_field(n, |e| e.year = FieldEdit::Set("2024".into()));
    let status = w.entry(n).unwrap().readiness();
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        b == orig
            && rep.saved.is_empty()
            && fs::metadata(&p).unwrap().modified().unwrap() == t
            && matches!(
                status,
                ReadinessKind::InputError | ReadinessKind::NeedsDecision
            ),
        "status={status:?}, saved={}, after={:?}",
        rep.saved.len(),
        String::from_utf8_lossy(&b[..b.len() - sample_mp3_audio().len()])
    );
}
#[test]
fn malformed_second_date_year_edit() {
    change_year(b"\x032020-04-17\0bad");
}
#[test]
fn invalid_utf8_second_date_year_edit() {
    change_year(b"\x032020-04-17\0\xff");
}
#[test]
fn two_valid_dates_year_edit_control() {
    change_year(b"\x032020-04-17\x002021");
}

#[test]
fn same_title_with_readonly_copy_does_not_lose_flag() {
    let dir = TempTestDir::new("audit05-ro");
    let ro = make_v24_frame("TIT2", [0x10, 0], b"\x03Test");
    let orig = [tag(&[text("TIT2", "Test")]), song(ro.clone())].concat();
    let (p, mut w, n) = write_and_add_one(&dir, "ro.mp3", &orig);
    let t = fs::metadata(&p).unwrap().modified().unwrap();
    album(&mut w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        (b == orig
            && rep.saved.is_empty()
            && fs::metadata(&p).unwrap().modified().unwrap() == t
            && w.entry(n).unwrap().readiness() == ReadinessKind::NeedsDecision)
            || (has(&b, &ro) && rep.saved.len() == 1 && !has(&b, &text("TIT2", "Test"))),
        "saved={} lost read-only flag, after={:?}",
        rep.saved.len(),
        String::from_utf8_lossy(&b[..b.len() - sample_mp3_audio().len()])
    );
}

// When changing how the first description is read, initially equal descriptions
// cease to match. Losing the second, genuinely UTF-8 one is not a valid merge.
#[test]
fn decoded_keys_must_also_split() {
    let dir = TempTestDir::new("audit05-split");
    let cp = titled("TXXX", true, "One");
    let utf = titled("TXXX", false, "One");
    let literal = frame("TXXX", "\u{3}Òåñò\0One".as_bytes());
    let orig = [tag(&[cp]), song(literal.clone())].concat();
    let (p, mut w, n) = write_and_add_one(&dir, "split.mp3", &orig);
    assert_eq!(
        w.entry(n).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
    w.set_encoding_for_file(n, None, LegacyEncoding::Windows1251);
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        rep.saved.len() == 1 && has(&b, &utf) && has(&b, &literal),
        "saved={}, has UTF-8 Тест={}, retained literal Òåñò={}",
        rep.saved.len(),
        has(&b, &utf),
        has(&b, &literal)
    );
}

use retag::{fs_macos::ReplaceError, tags::writer::OutputFrame};
fn bad_plan(input: &[Vec<u8>], corrupt: impl FnOnce(&mut Vec<OutputFrame>)) {
    let dir = TempTestDir::new("audit05-plan");
    let orig = [tag(input), sample_mp3_audio()].concat();
    let (p, mut w, n) = write_and_add_one(&dir, "plan.mp3", &orig);
    album(&mut w, n);
    let good = w.prepare_save_job(n, None).unwrap();
    let mut job = good.clone();
    let t = fs::metadata(&p).unwrap().modified().unwrap();
    corrupt(&mut job.out_frames);
    let result = Workspace::execute_prepared_save_job(job).result;
    let b = fs::read(&p).unwrap();
    if result.is_ok() {
        eprintln!(
            "accepted=true, replaced={}, bytes={:?}",
            b != orig,
            &b[..b.len().min(70)]
        );
    }
    assert!(
        matches!(result, Err(ReplaceError::VerificationFailed(_))) && b == orig,
        "accepted={}, replaced={}",
        result.is_ok(),
        b != orig
    );
    assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), t);
    assert!(Workspace::execute_prepared_save_job(good).result.is_ok());
    let b = fs::read(&p).unwrap();
    assert!(has(&b, &text("TALB", "Album")));
    let positions: Vec<_> = input
        .iter()
        .map(|f| b.windows(f.len()).position(|s| s == f).unwrap())
        .collect();
    assert!(positions.windows(2).all(|p| p[0] < p[1]));
}
#[test]
fn reject_plan_dropping_file_alter_flag() {
    bad_plan(
        &[make_v24_frame("TIT2", [0x20, 0], b"\x03Test")],
        |frames| {
            for f in frames {
                if let OutputFrame::Text {
                    id, status_flags, ..
                } = f
                {
                    if id == "TIT2" {
                        assert!(status_flags.file_alter_preservation);
                        status_flags.file_alter_preservation = false;
                        return;
                    }
                }
            }
            panic!("missing TIT2");
        },
    );
}
#[test]
fn reject_plan_reversing_opaque_order() {
    bad_plan(&[frame("XAAA", b"one"), frame("XBBB", b"two")], |frames| {
        let pos = |fid: &str| {
            frames
                .iter()
                .position(|f| matches!(f,OutputFrame::Opaque{id,..} if id==fid))
                .unwrap()
        };
        let (a, b) = (pos("XAAA"), pos("XBBB"));
        assert!(a < b);
        frames.swap(a, b);
    });
}

#[test]
fn unmodified_plan_keeps_flag_and_order_control() {
    let dir = TempTestDir::new("audit05-good");
    let input = [
        make_v24_frame("TIT2", [0x20, 0], b"\x03Test"),
        frame("XAAA", b"one"),
        frame("XBBB", b"two"),
    ];
    let orig = [tag(&input), sample_mp3_audio()].concat();
    let (p, mut w, n) = write_and_add_one(&dir, "good.mp3", &orig);
    album(&mut w, n);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(&p).unwrap();
    assert!(has(&b, &text("TALB", "Album")) && has(&b, &input[0]));
    let at = |i: usize| {
        b.windows(input[i].len())
            .position(|s| s == input[i])
            .unwrap()
    };
    assert!(at(1) < at(2));
    assert!(b.ends_with(&sample_mp3_audio()));
}

#[test]
fn regrouping_does_not_reuse_an_exclusion_and_encoding_can_change_back() {
    let dir = TempTestDir::new("audit05-regroup");
    let unicode = titled("TXXX", false, "One");
    let legacy = titled("TXXX", true, "Two");
    let before = [tag(&[unicode]), song(legacy)].concat();
    let (path, mut ws, id) = write_and_add_one(&dir, "regroup.mp3", &before);
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    let removed = analysis
        .extras
        .iter()
        .find(|item| item.logical_key == "TXXX:Тест")
        .unwrap()
        .id
        .clone();
    let encoding_id = analysis.pending_encodings[0].id.clone();
    ws.set_extra_included(id, &removed, false);
    ws.set_encoding_for_file(id, Some(&encoding_id), LegacyEncoding::Windows1251);
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert!(
        analysis
            .extras
            .iter()
            .any(|item| item.logical_key == "TXXX:Тест" && item.included)
    );
    assert_eq!(analysis.pending_encodings[0].id, encoding_id);
    let conflict_id = analysis.conflicts[0].id.clone();
    ws.resolve_conflict(id, &conflict_id, 1);
    ws.set_encoding_for_file(id, Some(&encoding_id), LegacyEncoding::Latin1);
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    assert!(analysis.conflicts.is_empty());
    assert!(
        analysis
            .extras
            .iter()
            .any(|item| item.logical_key == "TXXX:Òåñò" && item.included)
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    save_and_verify_ok(&mut ws, id);
    let actual = fs::read(&path).unwrap();
    assert!(has(&actual, &frame("TXXX", "\x03Òåñò\0Two".as_bytes())));
    assert_eq!(
        actual
            .windows(4)
            .filter(|window| *window == b"TXXX")
            .count(),
        1
    );
}

#[test]
fn equivalent_apic_descriptions_are_regrouped_before_saving() {
    let dir = TempTestDir::new("audit05-apic");
    for split in [false, true] {
        let image = sample_png();
        let desc = if split { "Òåñò" } else { "Тест" };
        let a = frame("APIC", &apic_payload_utf8("image/png", 4, desc, &image));
        let b = frame(
            "APIC",
            &[b"\0image/png\0\x04\xd2\xe5\xf1\xf2\0".as_slice(), &image].concat(),
        );
        let original = [tag(&[a]), song(b)].concat();
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("image-{split}.mp3"), &original);
        assert_eq!(
            ws.entry(id).unwrap().readiness(),
            ReadinessKind::NeedsDecision
        );
        ws.set_encoding_for_file(id, None, LegacyEncoding::Windows1251);
        save_and_verify_ok(&mut ws, id);
        let actual = fs::read(&path).unwrap();
        assert_eq!(
            actual
                .windows(4)
                .filter(|window| *window == b"APIC")
                .count(),
            if split { 2 } else { 1 }
        );
        assert!(has(
            &actual,
            &frame("APIC", &apic_payload_utf8("image/png", 4, "Тест", &image))
        ));
        assert!(actual.ends_with(&sample_mp3_audio()));
        let mut reopened = Workspace::new();
        let reopened_id = reopened.add_files(&[path]).added_ids[0];
        reopened
            .build_snapshot_for_entry(reopened_id, None)
            .unwrap();
        assert_eq!(
            reopened.entry(reopened_id).unwrap().readiness(),
            ReadinessKind::Ready
        );
    }
}

#[test]
fn decoded_description_compares_nfc_but_keeps_text_and_language() {
    let dir = TempTestDir::new("audit05-nfc-lang");
    let raw = [
        frame("COMM", b"\0eng\xe9\0One"),
        frame("COMM", "\x03enge\u{301}\0One".as_bytes()),
        frame("COMM", "\x03fraé\0Two".as_bytes()),
    ];
    let before = [tag(&raw), sample_mp3_audio()].concat();
    let (path, mut ws, id) = write_and_add_one(&dir, "comments.mp3", &before);
    ws.set_encoding_for_file(id, None, LegacyEncoding::Latin1);
    save_and_verify_ok(&mut ws, id);
    let actual = fs::read(&path).unwrap();
    assert_eq!(
        actual
            .windows(4)
            .filter(|window| *window == b"COMM")
            .count(),
        2
    );
    assert!(has(&actual, &frame("COMM", "\x03engé\0One".as_bytes())));
    assert!(has(&actual, &raw[2]));
}

#[test]
fn explicit_date_choice_preserves_month_and_day_after_batch_year_edit() {
    use retag::workspace::{BatchEditRequest, BatchFieldAction};
    let dir = TempTestDir::new("audit05-date-repair");
    for (name, damage) in [("bad", b"bad".as_slice()), ("unicode", b"\xff")] {
        let date = [b"\x032020-04-17\0".as_slice(), damage].concat();
        let old = song(frame("TDRC", &date));
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("{name}.mp3"), &old);
        ws.apply_batch_edit(
            &[id],
            &BatchEditRequest {
                year: BatchFieldAction::Replace("2024".into()),
                ..Default::default()
            },
        );
        assert_eq!(ws.accept_proposed_priority_for_conflicts(&[id]), 0);
        assert_eq!(ws.unsaved_ids_in(None), vec![id]);
        let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
        let issue = analysis.conflicts.first().unwrap();
        assert!(issue.field_label.contains("1: 2020-04-17"));
        assert!(issue.field_label.contains("2:"));
        let key = issue.id.clone();
        ws.resolve_conflict(id, &key, 0);
        save_and_verify_ok(&mut ws, id);
        assert!(has(&fs::read(&path).unwrap(), &text("TDRC", "2024-04-17")));
    }
}

#[test]
fn read_only_title_wins_in_both_orders_and_blocks_later_edits() {
    let dir = TempTestDir::new("audit05-ro-orders");
    let protected = make_v24_frame("TIT2", [0x10, 0], b"\x03Test");
    let plain = text("TIT2", "Test");
    for (i, frames) in [
        [protected.clone(), plain.clone()],
        [plain, protected.clone()],
    ]
    .into_iter()
    .enumerate()
    {
        let old = [tag(&[frames[0].clone()]), song(frames[1].clone())].concat();
        let (path, mut ws, id) = write_and_add_one(&dir, &format!("flags-{i}.mp3"), &old);
        album(&mut ws, id);
        save_and_verify_ok(&mut ws, id);
        let saved = fs::read(&path).unwrap();
        assert!(has(&saved, &protected));
        ws.edit_single_field(id, |ed| ed.title = FieldEdit::Set("Changed".into()));
        assert_eq!(
            ws.entry(id).unwrap().readiness(),
            ReadinessKind::NeedsDecision
        );
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
}

#[test]
fn exclusive_url_tail_has_a_p0_guard_after_explicit_exclusion() {
    let dir = TempTestDir::new("audit05-url-p0");
    let before = song(frame("WOAR", b"https://example.org/one\0\x01"));
    let (_, mut ws, id) = write_and_add_one(&dir, "links.mp3", &before);
    let analysis = ws.entry(id).unwrap().analysis.as_ref().unwrap();
    let item = analysis
        .extras
        .iter()
        .find(|item| item.requires_explicit_exclusion)
        .unwrap();
    assert!(
        item.issue_reason
            .as_ref()
            .unwrap()
            .contains("после терминатора URL")
    );
    let exclusion = item.id.clone();
    ws.set_extra_included(id, &exclusion, false);
    let plan = ws.build_save_plan(&[id], &Default::default());
    assert_eq!(plan.full_clear_ids, [id]);
    ws.set_extra_included(id, &exclusion, true);
    assert_eq!(
        ws.entry(id).unwrap().readiness(),
        ReadinessKind::NeedsDecision
    );
}
