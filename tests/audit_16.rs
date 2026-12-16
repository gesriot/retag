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
fn has(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|w| w == s)
}
fn ready(w: &Workspace, n: u64) -> ReadinessKind {
    w.entry(n).unwrap().readiness()
}
fn blockers(w: &Workspace, n: u64) -> Vec<String> {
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
fn album(w: &mut Workspace, n: u64) {
    w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
}

fn must_hold(src: Vec<u8>, change: bool) {
    let d = TempTestDir::new("a16-guard");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let s = stamp(&p);
    if change {
        w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
    }
    let r = ready(&w, n);
    let decisions = blockers(&w, n);
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let b = fs::read(&p).unwrap();
    assert!(
        r == ReadinessKind::NeedsDecision
            && !decisions.is_empty()
            && rep.saved.is_empty()
            && rep.errors.is_empty()
            && s == stamp(&p)
            && b == src,
        "state={r:?} decisions={decisions:?} saved={} errors={} bytes_equal={} und={} COMM_or_USLT_count={}",
        rep.saved.len(),
        rep.errors.len(),
        b == src,
        has(&b, b"und"),
        b.windows(4)
            .filter(|q| *q == b"COMM" || *q == b"USLT")
            .count()
    );
    if change {
        assert!(w.entry(n).unwrap().edits.album.is_changed());
    }
}

fn collision(id: &str, l: &[u8], desc: &str, rev: bool) -> Vec<u8> {
    let mut f = vec![
        lang(id, b"und", desc, b"Same", 0),
        lang(id, l, desc, b"Same", 0),
    ];
    if rev {
        f.reverse()
    }
    single24([vec![new("TALB", "Keep")], f].concat())
}
fn lone(id: &str, l: &[u8]) -> Vec<u8> {
    single24(vec![new("TALB", "Keep"), lang(id, l, "", b"Same", 0)])
}
#[test]
fn a_comment_zero_after_und() {
    must_hold(collision("COMM", b"\0\0\0", "", false), true)
}
#[test]
fn a_comment_zero_before_und() {
    must_hold(collision("COMM", b"\0\0\0", "", true), true)
}
#[test]
fn b_lyrics_blank_before_und() {
    must_hold(collision("USLT", b"   ", "", true), true)
}
#[test]
fn b_lyrics_blank_after_und() {
    must_hold(collision("USLT", b"   ", "", false), true)
}
#[test]
fn c_comment_zero_alone() {
    must_hold(lone("COMM", b"\0\0\0"), true)
}
#[test]
fn d_named_lyrics() {
    must_hold(collision("USLT", b"   ", "Archive", false), true)
}
#[test]
fn d_named_comment() {
    must_hold(collision("COMM", b"   ", "iTunNORM", false), true)
}
#[test]
fn e_digit_lyrics() {
    must_hold(lone("USLT", b"e1g"), true)
}
#[test]
fn e_punctuation_comment() {
    must_hold(lone("COMM", b"a?b"), true)
}
#[test]
fn legacy_com() {
    let x = make_v22_tag(&[make_v22_frame("COM", b"\0\0\0\0\0Same")], false);
    must_hold([x, sample_mp3_audio()].concat(), false)
}
#[test]
fn legacy_ult() {
    let x = make_v22_tag(&[make_v22_frame("ULT", b"\0   \0Same")], false);
    must_hold([x, sample_mp3_audio()].concat(), false)
}
#[test]
fn legacy_comm() {
    let x = make_v23_tag(
        &[make_v23_frame("COMM", [0; 2], b"\0   \0Same")],
        false,
        false,
        0,
    );
    must_hold([x, sample_mp3_audio()].concat(), false)
}
#[test]
fn legacy_uslt() {
    let x = make_v23_tag(
        &[make_v23_frame("USLT", [0; 2], b"\0e1g\0Same")],
        false,
        false,
        0,
    );
    must_hold([x, sample_mp3_audio()].concat(), false)
}

fn exclude(id: &str, l: &[u8], desc: &str, rev: bool) {
    let d = TempTestDir::new("a16-exclude");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &collision(id, l, desc, rev));
    album(&mut w, n);
    let q = blockers(&w, n);
    assert_eq!(q.len(), 1, "one decision for the malformed record");
    w.set_extra_included(n, &q[0], false);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &lang(id, b"und", desc, b"Same", 0))
            && has(&b, &new("TALB", "Changed"))
            && b.ends_with(&sample_mp3_audio())
    );
    assert_eq!(b.windows(4).filter(|q| *q == id.as_bytes()).count(), 1)
}
#[test]
fn exclude_only_bad_comm() {
    exclude("COMM", b"\0\0\0", "", false)
}
#[test]
fn exclude_only_bad_uslt() {
    exclude("USLT", b"   ", "Archive", true)
}
#[test]
fn inspector_does_not_claim_two_und() {
    for id in ["COMM", "USLT"] {
        let d = TempTestDir::new("a16-show");
        let (_, w, n) = write_and_add_one(&d, "p.mp3", &collision(id, b"\0\0\0", "", false));
        let disk = w.inspect_file_from_disk(n).unwrap();
        let rec = &disk.blocks[0].frames;
        assert!(!rec[1].is_unsupported && rec[1].value.contains("und"));
        let f = &rec[2];
        assert!(
            f.is_unsupported
                && !f.value.starts_with("(und)")
                && f.raw_offset.is_some()
                && f.raw_len.is_some(),
            "{f:?}"
        )
    }
}
fn preserve(f: Vec<Vec<u8>>, count: usize) {
    let d = TempTestDir::new("a16-ok");
    let (p, mut w, n) = write_and_add_one(
        &d,
        "p.mp3",
        &single24([vec![new("TALB", "Keep")], f.clone()].concat()),
    );
    album(&mut w, n);
    assert!(blockers(&w, n).is_empty());
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(has(&b, &new("TALB", "Changed")) && b.ends_with(&sample_mp3_audio()));
    for x in f {
        assert!(has(&b, &x), "missing frame {x:?}")
    }
    assert_eq!(
        b.windows(4)
            .filter(|q| *q == b"COMM" || *q == b"USLT")
            .count(),
        count
    )
}
#[test]
fn f_unknown_comm() {
    preserve(vec![lang("COMM", b"XXX", "", b"Same", 0)], 1)
}
#[test]
fn f_unknown_uslt() {
    preserve(vec![lang("USLT", b"XXX", "", b"Same", 0)], 1)
}
#[test]
fn g_two_languages() {
    preserve(
        vec![
            lang("USLT", b"rus", "", b"Same", 0),
            lang("USLT", b"eng", "", b"Same", 0),
        ],
        2,
    )
}
#[test]
fn h_two_descriptions() {
    preserve(
        vec![
            lang("COMM", b"und", "", b"Same", 0),
            lang("COMM", b"und", "Archive", b"Same", 0),
        ],
        2,
    )
}
#[test]
fn real_equal_und_can_merge() {
    preserve(vec![lang("COMM", b"und", "", b"Same", 0); 2], 1)
}
#[test]
fn non_ascii_language_already_guarded() {
    must_hold(lone("USLT", b"\xff\0a"), true)
}
#[test]
fn non_ascii_comment_exclusion() {
    exclude("COMM", b"\xff\0a", "", true)
}

#[test]
fn changing_or_removing_a_planned_language_record_is_rejected_before_replace() {
    use retag::{fs_macos::ReplaceError, tags::writer::OutputFrame};
    let dir = TempTestDir::new("a16-plan");
    let selected = lang("COMM", b"XXX", "", b"Some text", 0);
    let neighbour = lang("USLT", b"und", "Archive", b"Keep this too", 0);
    let src = single24(vec![selected.clone(), neighbour.clone()]);
    let (path, mut w, id) = write_and_add_one(&dir, "lang.mp3", &src);
    album(&mut w, id);
    let before = stamp(&path);
    for mutation in 0..4 {
        let mut job = w.prepare_save_job(id, None).unwrap();
        let index = job
            .out_frames
            .iter()
            .position(|frame| matches!(frame, OutputFrame::LangText { id, .. } if id == "COMM"))
            .unwrap();
        let OutputFrame::LangText { language, text, .. } = &mut job.out_frames[index] else {
            unreachable!()
        };
        match mutation {
            0 => *language = "xxx".into(),
            1 => job
                .out_frames
                .retain(|frame| !matches!(frame, OutputFrame::LangText { id, .. } if id == "USLT")),
            2 => *text = "Other source".into(),
            3 => *language = "e1g".into(),
            _ => unreachable!(),
        }
        let execution = Workspace::execute_prepared_save_job(job);
        assert!(
            matches!(execution.result, Err(ReplaceError::VerificationFailed(_)))
                || mutation == 3 && execution.result.is_err()
        );
        w.commit_save_result(execution);
        assert_eq!(fs::read(&path).unwrap(), src);
        assert_eq!(stamp(&path), before);
        assert!(w.entry(id).unwrap().edits.album.is_changed());
    }
    save_and_verify_ok(&mut w, id);
    let bytes = fs::read(&path).unwrap();
    assert!(has(&bytes, &selected) && has(&bytes, &neighbour));
    assert!(
        !w.inspect_file_from_disk(id).unwrap().blocks[0]
            .frames
            .iter()
            .any(|frame| frame.is_unsupported)
    );
}

#[test]
fn source_bound_decisions_for_two_bad_comments_survive_neither_replacement_nor_reordering() {
    use retag::model::ExtraEditValue;
    let dir = TempTestDir::new("a16-two");
    let first = make_v24_tag(
        &[lang("COMM", b" 0 ", "iTunNORM", b"One", 0)],
        false,
        false,
        false,
        0,
    );
    let other = |code: &[u8]| {
        make_v24_tag(
            &[
                lang("COMM", code, "", b"Same", 0),
                lang("COMM", b"UND", "", b"Same", 0),
            ],
            false,
            false,
            false,
            0,
        )
    };
    let source = [first.clone(), other(b"123"), sample_mp3_audio()].concat();
    let (path, mut w, id) = write_and_add_one(&dir, "multi.mp3", &source);
    w.edit_single_field(id, |edit| {
        edit.extra_edits.insert(
            "COMM:und:".into(),
            FieldEdit::Set(ExtraEditValue::CommentText("Edited".into())),
        );
    });
    let rows = blockers(&w, id);
    assert_eq!(rows.len(), 2);
    w.set_extra_included(id, &rows[0], false);
    assert_eq!(blockers(&w, id).len(), 1);
    let s = stamp(&path);
    let plan = w.build_save_plan(&[id], &Default::default());
    assert!(w.execute_save_plan(&plan, None).saved.is_empty());
    assert_eq!(stamp(&path), s);
    let replacement = [other(b"!! "), first, sample_mp3_audio()].concat();
    fs::write(&path, &replacement).unwrap();
    w.reload_reapply_edits(id).unwrap();
    let rows = blockers(&w, id);
    assert_eq!(rows.len(), 2);
    for row in rows {
        w.set_extra_included(id, &row, false);
    }
    save_and_verify_ok(&mut w, id);
    assert!(has(
        &fs::read(path).unwrap(),
        &lang("COMM", b"UND", "", b"Edited", 0)
    ));
}

#[test]
fn changing_the_path_or_open_file_during_a_read_discards_the_result() {
    use retag::fs_macos::{FsRestriction, open_readonly_guarded};
    use std::io::{Read, Seek, SeekFrom};

    for replace in [false, true] {
        let dir = TempTestDir::new("a16-mid-read");
        let (path, _, _) = write_and_add_one(&dir, "reader.mp3", &lone("COMM", b"eng"));
        let mut guarded = open_readonly_guarded(&path).unwrap();
        let old_time = fs::metadata(&path).unwrap().modified().unwrap();
        let result = guarded.read_versioned(&path, |file| -> std::io::Result<_> {
            let mut bytes = [0u8; 6];
            file.read_exact(&mut bytes[..3])?;
            let target = if replace { path.with_extension("new") } else { path.clone() };
            fs::write(&target, lone("COMM", b"rus"))?;
            fs::File::options().write(true).open(&target)?.set_modified(old_time)?;
            if replace { fs::rename(target, &path)?; }
            file.seek(SeekFrom::Start(3))?;
            file.read_exact(&mut bytes[3..])?;
            Ok(bytes)
        });
        assert!(matches!(result, Err(FsRestriction::ChangedDuringRead)));
        assert_eq!(fs::read(path).unwrap(), lone("COMM", b"rus"));
    }
}

#[test]
fn inspector_without_sylt_checks_the_version_and_owns_its_frame_ranges() {
    use retag::workspace::RawInspectMode::{LogicalPayload, RawDiskBytes};
    let dir = TempTestDir::new("a16-inspector");
    let initial = lone("COMM", b"eng");
    let (path, _, _) = write_and_add_one(&dir, "p.mp3", &initial);
    let inspect = || Workspace::inspect_path_from_disk(&path, "p.mp3", initial.len() as u64).unwrap();
    let old = inspect();
    let frame = &old.blocks[0].frames[1];
    let read = |view: &retag::workspace::FileDiskInspection, mode| {
        let (base, len) = if mode == RawDiskBytes { (frame.raw_offset, frame.raw_len) }
            else { (frame.payload_offset, frame.payload_raw_len) };
        view.raw_page(mode, base.unwrap(), len.unwrap(), len.unwrap()-1, 3, false)
    };
    assert_eq!(read(&old, LogicalPayload).unwrap().text, "e");
    assert!(old.raw_page(RawDiskBytes, 0, initial.len(), 0, 100, false).is_err());
    let replacement = path.with_extension("new");
    fs::write(&replacement, lone("COMM", b"rus")).unwrap();
    fs::rename(replacement, &path).unwrap();
    for mode in [RawDiskBytes, LogicalPayload] {
        assert!(read(&old, mode).unwrap_err().contains("Файл изменился"));
        assert_eq!(read(&inspect(), mode).unwrap().text, "e");
    }
}
