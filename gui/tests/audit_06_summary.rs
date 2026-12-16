//! Проверка сводки без запуска окна, на синтетических данных.
struct Files(std::path::PathBuf);
impl Files {
    fn new(kind: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "retag06-{}-{}-{}",
            kind.replace(':', "-"),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        Files(path)
    }
    fn write_file(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
use retag::{model::FieldEdit, workspace::Workspace};
use retag_gui::ipc::build_summary_modal;
fn check(kind: &str) {
    let dir = Files::new(kind);
    let (flags, payload) = match kind {
        "readonly:TIT2" => ([0x10, 0], b"\x03Track".as_slice()),
        "flag_tap:basic:TIT2" => ([0x40, 0], b"\x03Track".as_slice()),
        "invalid" => ([0, 0], b"\x03\xff".as_slice()),
        _ => unreachable!(),
    };
    assert!(payload.len() < 118);
    let song = [
        b"ID3\x04\0\0\0\0\0".as_slice(),
        &[10 + payload.len() as u8],
        b"TIT2\0\0\0",
        &[payload.len() as u8],
        &flags,
        payload,
        &retag::mpeg::make_valid_mp3_frames(6),
    ]
    .concat();
    let mut w = Workspace::new();
    let ids = w
        .add_files(&[
            dir.write_file("One.mp3", &song),
            dir.write_file("Two.mp3", &song),
        ])
        .added_ids;
    assert_eq!(ids.len(), 2);
    for &n in &ids {
        w.build_snapshot_for_entry(n, None).unwrap();
        w.edit_single_field(n, |e| {
            if kind == "readonly:TIT2" {
                e.title = FieldEdit::Set("New".into())
            } else {
                e.album = FieldEdit::Set("Album".into())
            }
        });
    }
    let view = build_summary_modal(&w, &ids, &Default::default(), true, 1);
    for &n in &ids {
        let rows: Vec<_> = view
            .unsupported_items
            .iter()
            .filter(|s| s.file_id == n && !s.explicitly_excluded)
            .collect();
        let other: Vec<_> = view
            .picture_issues
            .iter()
            .filter(|s| s.file_id == n)
            .map(|s| s.decision.id.as_str())
            .collect();
        assert_eq!(rows.len(), 1, "missing explicit exclusion for {kind}");
        assert!(rows[0].can_exclude);
        assert!(
            other.is_empty(),
            "duplicate for file {n}, exclusion={}, extra={other:?}",
            rows[0].extra_id
        );
    }
}
#[test]
fn one_readonly_decision_per_file() {
    check("readonly:TIT2")
}
#[test]
fn one_tag_alter_decision_per_file() {
    check("flag_tap:basic:TIT2")
}
#[test]
fn damaged_unicode_summary_control() {
    check("invalid")
}

#[test]
fn file_alter_and_readonly_are_distinct_and_have_one_action_row_each() {
    let dir = Files::new("two-constraints");
    fn text_frame(id: &[u8], flags: u8) -> Vec<u8> {
        [id, &[0, 0, 0, 5, flags, 0], b"\x03Test"].concat()
    }
    let title = text_frame(b"TIT2", 0x10);
    let album = text_frame(b"TALB", 0x20);
    let song = [
        b"ID3\x04\0\0\0\0\0\x1e".as_slice(),
        &title,
        &album,
        &retag::mpeg::make_valid_mp3_frames(6),
        b"TAG",
        &[0u8; 125],
    ]
    .concat();
    let path = dir.write_file("source.mp3", &song);
    let mut w = Workspace::new();
    let id = w.add_files(&[path]).added_ids[0];
    w.build_snapshot_for_entry(id, None).unwrap();
    w.edit_single_field(id, |e| e.title = FieldEdit::Set("New".into()));
    let view = build_summary_modal(&w, &[id, id], &Default::default(), true, 1);
    assert_eq!(view.files.len(), 1);
    assert_eq!(view.files[0].decision_count, 2);
    assert!(view.picture_issues.is_empty());
    let rows = &view.unsupported_items;
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|row| row.extra_id == "flag_fap:basic:TALB" && row.revert_target.is_none())
    );
    assert!(
        rows.iter()
            .any(|row| row.extra_id == "readonly:TIT2"
                && row.revert_target.as_deref() == Some("TIT2"))
    );
    w.revert_basic_field_edit(id, "TIT2");
    let after = build_summary_modal(&w, &[id], &Default::default(), true, 2);
    assert_eq!(after.files[0].decision_count, 1);
    assert_eq!(after.unsupported_items[0].extra_id, "flag_fap:basic:TALB");
}
