mod common;
use common::*;
use retag::{
    model::{FieldEdit, ReadinessKind},
    workspace::{BatchEditRequest, BatchFieldAction, Workspace},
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
fn choose(w: &mut Workspace, n: u64, prefix: &str, index: usize) {
    let e = w.entry(n).unwrap();
    let c = e
        .analysis
        .as_ref()
        .unwrap()
        .conflicts
        .iter()
        .find(|c| c.id.starts_with(prefix))
        .unwrap();
    let id = c.id.clone();
    let token = e.conflict_review_token(c);
    assert!(w.resolve_reviewed_conflict(n, &id, &token, index));
}

fn single24(f: Vec<Vec<u8>>) -> Vec<u8> {
    [make_v24_tag(&f, false, false, false, 0), sample_mp3_audio()].concat()
}

use retag::workspace::make_new_picture;
fn pic(kind: u8, label: &str, blob: &[u8], flag: u8) -> Vec<u8> {
    make_v24_frame(
        "APIC",
        [flag, 0],
        &apic_payload_utf8("image/png", kind, label, blob),
    )
}
const RED: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 211, 73, 68, 65, 84, 120, 1, 1, 200, 0, 55, 255, 0, 224, 48,
    48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 0, 224, 48, 48,
    224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 224, 48, 48, 110,
    153, 80, 1, 32, 94, 165, 78, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const BLUE: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 211, 73, 68, 65, 84, 120, 1, 1, 200, 0, 55, 255, 0, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48,
    112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48,
    112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48,
    112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238,
    0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48,
    112, 238, 48, 112, 238, 48, 112, 238, 0, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112,
    238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 48, 112, 238, 177, 130, 99, 129, 207, 51, 116,
    177, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const GREEN: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 8, 0, 0, 0, 8, 8, 2, 0,
    0, 0, 75, 109, 41, 220, 0, 0, 0, 211, 73, 68, 65, 84, 120, 1, 1, 200, 0, 55, 255, 0, 36, 167,
    93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 0, 36, 167, 93,
    36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 36, 167, 93, 220,
    44, 74, 1, 86, 232, 200, 174, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const GRAY: &[u8] = &[
    255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 255, 219, 0, 67, 0, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    255, 192, 0, 11, 8, 0, 8, 0, 8, 1, 1, 17, 0, 255, 196, 0, 38, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 218, 0, 8, 1,
    1, 0, 0, 63, 0, 63, 255, 217,
];

fn origin(flag: u8) -> Vec<u8> {
    single24(vec![
        new("TALB", "Keep"),
        pic(3, "Old", RED, 0),
        pic(4, "Front cover", BLUE, flag),
    ])
}

fn invalid_one(b: &[u8], file: &str) {
    let d = TempTestDir::new("a14-input");
    let src = origin(0);
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    let s = stamp(&p);
    let result = make_new_picture(b.to_vec(), Some(file.to_string()));
    let accepted = result.is_ok();
    if let Ok(data) = result {
        w.edit_single_field(n, |e| e.front_cover = FieldEdit::Set(data));
    }
    let plan = w.build_save_plan(&[n], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    let t = fs::read(&p).unwrap();
    assert!(
        !accepted && rep.saved.is_empty() && src == t && s == stamp(&p),
        "{file}: accepted={accepted} saved={} original={} old_front={} new_bytes={} back={} audio={}",
        rep.saved.len(),
        src == t,
        has(&t, RED),
        has(&t, b),
        has(&t, BLUE),
        t.ends_with(&sample_mp3_audio())
    );
}
#[test]
fn png_signature_only() {
    invalid_one(&GREEN[..8], "short.png")
}
#[test]
fn jpeg_signature_only() {
    invalid_one(&GRAY[..3], "short.jpg")
}
#[test]
fn jpeg_header_no_scan() {
    invalid_one(&GRAY[..102], "header.jpg")
}
#[test]
fn png_mid_idat() {
    invalid_one(&GREEN[..53], "partial.png")
}
#[test]
fn png_broken_compressed_payload() {
    let mut corrupt = GREEN.to_vec();
    // Invalid zlib header but valid PNG chunk boundaries and CRC. Still includes IEND.
    corrupt[41] = 0;
    let mut r = u32::MAX;
    for byte in &corrupt[37..252] {
        r ^= *byte as u32;
        for _ in 0..8 {
            r = if r & 1 == 1 {
                (r >> 1) ^ 0xedb88320
            } else {
                r >> 1
            };
        }
    }
    corrupt[252..256].copy_from_slice(&(!r).to_be_bytes());
    invalid_one(&corrupt, "stream.png");
}
fn batch_case(valid: bool) {
    let src = origin(0);
    let d = TempTestDir::new("a14-group");
    let (p, mut w, n) = write_and_add_one(&d, "one.mp3", &src);
    let q = d.write_file("two.mp3", &src);
    let m = w.add_files(&[q.clone()]).added_ids[0];
    w.build_snapshot_for_entry(m, None).unwrap();
    let before = [stamp(&p), stamp(&q)];
    let target = if valid { GRAY } else { &GREEN[..53] };
    let result = make_new_picture(target.to_vec(), None);
    if let Ok(data) = result {
        let mut req = BatchEditRequest::default();
        req.front_cover = BatchFieldAction::Replace(data);
        w.apply_batch_edit(&[n, m], &req);
    }
    let plan = w.build_save_plan(&[n, m], &Default::default());
    let rep = w.execute_save_plan(&plan, None);
    assert!(rep.errors.is_empty());
    let disk = [fs::read(&p).unwrap(), fs::read(&q).unwrap()];
    if valid {
        assert_eq!(rep.saved.len(), 2);
        for t in disk {
            assert!(
                !has(&t, RED)
                    && has(&t, BLUE)
                    && has(&t, b"image/jpeg")
                    && has(&t, GRAY)
                    && t.ends_with(&sample_mp3_audio())
            );
        }
    } else {
        assert!(
            disk.iter().all(|x| x == &src)
                && [stamp(&p), stamp(&q)] == before
                && rep.saved.is_empty(),
            "saved={} signatures={:?}",
            rep.saved.len(),
            disk.map(|x| (has(&x, RED), has(&x, BLUE), has(&x, target)))
        );
    }
}
#[test]
fn invalid_batch_leaves_both_files_unchanged() {
    batch_case(false)
}
#[test]
fn valid_jpeg_batch_preserves_back_and_audio() {
    batch_case(true)
}
#[test]
fn failed_choice_keeps_unsaved_png() {
    let d = TempTestDir::new("a14-draft");
    let (_, mut w, n) = write_and_add_one(&d, "draft.mp3", &origin(0));
    w.edit_single_field(n, |e| {
        e.front_cover = FieldEdit::Set(make_new_picture(GREEN.to_vec(), None).unwrap())
    });
    let v = w.entry(n).unwrap().draft_version;
    if let Ok(pic) = make_new_picture(GRAY[..3].to_vec(), None) {
        w.edit_single_field(n, |e| e.front_cover = FieldEdit::Set(pic));
    }
    assert_eq!(v, w.entry(n).unwrap().draft_version);
    assert_eq!(w.load_front_cover_bytes(n).unwrap().1, GREEN);
}
fn description_case(flag: u8, remove: bool, occupied_next: bool) {
    let mut frames = vec![
        new("TALB", "Keep"),
        pic(3, "Old", RED, 0),
        pic(4, "Front cover", BLUE, flag),
    ];
    if occupied_next {
        frames.push(pic(5, "Front cover (2)", RED, 0))
    }
    let src = single24(frames);
    let d = TempTestDir::new("a14-desc");
    let (p, mut w, n) = write_and_add_one(&d, "cover.mp3", &src);
    w.edit_single_field(n, |e| {
        e.front_cover = FieldEdit::Set(make_new_picture(GREEN.to_vec(), None).unwrap())
    });
    if remove {
        let id = if flag != 0 {
            assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
            blockers(&w, n)
                .into_iter()
                .find(|x| x.starts_with("flag_tap:pic_other"))
                .unwrap()
        } else {
            w.entry(n)
                .unwrap()
                .analysis
                .as_ref()
                .unwrap()
                .extras
                .iter()
                .find(|x| x.picture_type == Some(4))
                .unwrap()
                .id
                .clone()
        };
        w.set_extra_included(n, &id, false);
    }
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    let name = w
        .entry(n)
        .unwrap()
        .analysis
        .as_ref()
        .unwrap()
        .front_cover
        .as_ref()
        .unwrap()
        .description
        .clone();
    save_and_verify_ok(&mut w, n);
    let t = fs::read(&p).unwrap();
    let expected = if remove {
        "Front cover"
    } else if occupied_next {
        "Front cover (3)"
    } else {
        "Front cover (2)"
    };
    assert_eq!(has(&t, BLUE), !remove);
    assert!(has(&t, GREEN) && t.ends_with(&sample_mp3_audio()));
    assert!(
        has(&t, &pic(3, expected, GREEN, 0)) && name == expected,
        "expected={expected}, proposed={name}, written_second={}",
        has(&t, &pic(3, "Front cover (2)", GREEN, 0))
    );
}
#[test]
fn kept_back_occupies_first() {
    description_case(0, false, false)
}
#[test]
fn kept_back_and_booklet_occupy_two() {
    description_case(0, false, true)
}
#[test]
fn ordinary_uncheck_releases_first() {
    description_case(0, true, false)
}
#[test]
fn tag_alter_exclusion_releases_first() {
    description_case(64, true, false)
}
#[test]
fn tag_alter_exclusion_with_booklet_releases_first() {
    description_case(64, true, true)
}
#[test]
fn choose_second_same_label_same_size() {
    let src = single24(vec![
        new("TALB", "Keep"),
        pic(3, "Front", RED, 0),
        pic(3, "Front", BLUE, 0),
    ]);
    let d = TempTestDir::new("a14-choice");
    let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
    assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
    choose(&mut w, n, "conflict:APIC", 1);
    assert_eq!(ready(&w, n), ReadinessKind::Ready);
    assert_eq!(w.load_front_cover_bytes(n).unwrap().1, BLUE);
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(!has(&b, RED) && has(&b, BLUE));
}
fn legacy_pic(tp: u8) -> Vec<u8> {
    make_v24_frame(
        "APIC",
        [0, 0],
        &[
            b"\0image/png\0".as_slice(),
            &[tp],
            &cp1251_bytes("Тест"),
            &[0],
            RED,
        ]
        .concat(),
    )
}
fn pair(tp: u8, rev: bool) -> Vec<u8> {
    let mut pics = vec![pic(tp, "Тест", RED, 0), legacy_pic(tp)];
    if rev {
        pics.reverse();
    }
    single24([vec![new("TALB", "Keep")], pics].concat())
}

#[test]
fn uncertain_apic_description_not_silently_lost() {
    for tp in [3, 4] {
        for rev in [false, true] {
            let src = pair(tp, rev);
            let d = TempTestDir::new("a14-enc");
            let (p, mut w, n) = write_and_add_one(&d, "p.mp3", &src);
            let s = stamp(&p);
            assert_eq!(ready(&w, n), ReadinessKind::NeedsDecision);
            assert!(
                !w.entry(n)
                    .unwrap()
                    .analysis
                    .as_ref()
                    .unwrap()
                    .pending_encodings
                    .is_empty()
            );
            let plan = w.build_save_plan(&[n], &Default::default());
            assert!(w.execute_save_plan(&plan, None).saved.is_empty());
            assert!(s == stamp(&p) && src == fs::read(p).unwrap());
        }
    }
}
#[test]
fn unrelated_edit_preserves_preexisting_opaque_picture() {
    let src = single24(vec![
        new("TALB", "Keep"),
        pic(3, "Legacy", &GREEN[..53], 0),
        pic(4, "Other", BLUE, 0),
    ]);
    let d = TempTestDir::new("a14-legacy");
    let (p, mut w, n) = write_and_add_one(&d, "old.mp3", &src);
    w.edit_single_field(n, |e| e.album = FieldEdit::Set("Changed".into()));
    save_and_verify_ok(&mut w, n);
    let b = fs::read(p).unwrap();
    assert!(
        has(&b, &pic(3, "Legacy", &GREEN[..53], 0))
            && has(&b, BLUE)
            && has(&b, b"Changed")
            && b.ends_with(&sample_mp3_audio())
    );
}

#[test]
fn jpeg_with_real_eoi_but_missing_entropy_is_rejected() {
    let mut bytes = GRAY[..GRAY.len() - 3].to_vec();
    bytes.extend_from_slice(b"\xff\xd9");
    invalid_one(&bytes, "missing-scan-data.jpg");
}

#[test]
fn validated_progressive_jpeg_is_written_without_transcoding() {
    let dir = TempTestDir::new("a14-progressive");
    let bytes = sample_jpeg_with_luma(155, true);
    assert!(has(&bytes, b"\xff\xc2"));
    let input = dir.path.join("incorrect-extension.png");
    fs::write(&input, &bytes).unwrap();
    let picture = retag::workspace::read_new_picture(&input).unwrap();
    assert_eq!(picture.mime_type, "image/jpeg");
    assert_eq!(picture.sha256, retag::encoding::sha256_hex(&bytes));
    assert_eq!(picture.bytes.as_slice(), bytes);
    let (path, mut workspace, id) = write_and_add_one(&dir, "progressive.mp3", &origin(0));
    workspace.edit_single_field(id, |edit| edit.front_cover = FieldEdit::Set(picture));
    save_and_verify_ok(&mut workspace, id);
    let disk = fs::read(path).unwrap();
    assert!(has(&disk, &apic_payload_utf8("image/jpeg", 3, "Front cover (2)", &bytes)));
    assert!(has(&disk, &pic(4, "Front cover", BLUE, 0)));
    assert!(disk.ends_with(&sample_mp3_audio()));
}

#[test]
fn png_depth_palette_and_decode_limits() {
    let mut png16 = Vec::new();
    let mut encoder = png::Encoder::new(&mut png16, 1, 1);
    encoder.set_depth(png::BitDepth::Sixteen);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0x55, 0xff]).unwrap();
    writer.finish().unwrap();
    assert!(make_new_picture(png16, None).is_ok());

    let mut indexed = Vec::new();
    let mut encoder = png::Encoder::new(&mut indexed, 1, 1);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::One);
    encoder.set_palette(vec![255, 0, 0, 0, 0, 255]);
    encoder.set_trns(vec![128, 255]);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0]).unwrap();
    writer.finish().unwrap();
    assert!(make_new_picture(indexed, None).is_ok());

    let mut oversized = GRAY.to_vec();
    let sof = oversized.windows(2).position(|marker| marker == b"\xff\xc0").unwrap();
    oversized[sof + 5..sof + 9].copy_from_slice(b"\x40\x00\x40\x00");
    assert!(make_new_picture(oversized, None).unwrap_err().contains("слишком большое"));
    assert!(make_new_picture(Vec::new(), None).is_err());
}

#[test]
fn substituted_replacement_pixels_are_caught_before_replacing_mp3() {
    use retag::{fs_macos::ReplaceError, tags::{id3v2::BlobData, writer::OutputFrame}};
    let dir = TempTestDir::new("a14-substituted-picture");
    let original = origin(0);
    let (path, mut workspace, id) = write_and_add_one(&dir, "forged.mp3", &original);
    workspace.edit_single_field(id, |edit| {
        edit.front_cover = FieldEdit::Set(make_new_picture(GREEN.to_vec(), None).unwrap());
    });
    let before = stamp(&path);
    let mut job = workspace.prepare_save_job(id, None).unwrap();
    let data = job.out_frames.iter_mut().find_map(|frame| match frame {
        OutputFrame::Picture { picture_type: 3, data, .. } => Some(data),
        _ => None,
    }).unwrap();
    *data = BlobData::inline(RED.to_vec());
    let execution = Workspace::execute_prepared_save_job(job);
    assert!(matches!(execution.result, Err(ReplaceError::VerificationFailed(_))));
    workspace.commit_save_result(execution);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(stamp(&path), before);
    assert!(workspace.entry(id).unwrap().edits.front_cover.is_changed());
    save_and_verify_ok(&mut workspace, id);
}

#[test]
fn preview_is_bound_to_candidate_generation_and_current_disk_identity() {
    let dir = TempTestDir::new("a14-preview");
    let source = single24(vec![pic(3, "Front", BLUE, 0), pic(3, "Front", RED, 0)]);
    let (path, mut workspace, id) = write_and_add_one(&dir, "ordered.mp3", &source);
    let context = || "conflict:APIC_FRONT";
    let entry = workspace.entry(id).unwrap();
    let conflict = entry.analysis.as_ref().unwrap().conflicts.iter().find(|conflict| conflict.id == context()).unwrap();
    let token = entry.conflict_review_token(conflict);
    let blue = workspace.cover_preview_target(id, &token, 0).unwrap();
    assert_eq!(blue.load().unwrap().1, BLUE);
    assert_eq!(workspace.cover_preview_target(id, &token, 1).unwrap().load().unwrap().1, RED);
    assert!(workspace.resolve_reviewed_conflict(id, context(), &token, 0));
    assert!(workspace.cover_preview_target(id, &token, 0).is_none());
    assert!(!workspace.resolve_reviewed_conflict(id, context(), &token, 1));
    fs::write(path, single24(vec![new("TALB", "External"), pic(3, "Front", RED, 0)])).unwrap();
    assert!(blue.load().is_none());
}
