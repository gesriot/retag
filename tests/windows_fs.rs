#![cfg(windows)]

mod common;
use common::*;
use retag::fs_macos::*;
use std::fs;

#[test]
fn replace_and_rollback_on_windows() {
    let dir = TempTestDir::new("windows");
    let audio = sample_mp3_audio();
    let path = dir.write_file("Музыка 01.mp3", &audio);
    let snap = compute_file_snapshot(&path, 0, audio.len() as u64, None).unwrap();
    let tag = make_v24_tag(
        &[make_v24_frame("TIT2", [0, 0], &text_payload_utf8("Тест"))],
        false,
        false,
        false,
        0,
    );
    let save = |fail| {
        safe_replace_file_with_post_hook(
            &path,
            &snap,
            &tag,
            |_, _, _, _| Ok(()),
            |_, _| if fail { Err("rollback".into()) } else { Ok(()) },
        )
    };
    let error = save(true).unwrap_err();
    assert!(
        matches!(error, ReplaceError::VerificationFailed(ref msg) if msg == "rollback"),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), audio);
    save(false).unwrap();
    let written = fs::read(&path).unwrap();
    assert_eq!(written, [tag.clone(), audio].concat());
    assert!(matches!(save(false), Err(ReplaceError::ExternallyModified)));
    assert_eq!(fs::read(&path).unwrap(), written);
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 1);
    fs::hard_link(&path, dir.path.join("link.mp3")).unwrap();
    assert!(matches!(
        check_file_allowed(&path),
        Err(FsRestriction::HardLinked { .. })
    ));
}
