//! Возврат исходного текста без потери составных символов, служебных флагов и соседей.
mod common;
use common::*;
use retag::{
    model::{ExtraEditValue, FieldEdit},
    workspace::Workspace,
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn frame(k: &str, v: &str, flag: u8) -> Vec<u8> {
    let b = if matches!(k, "USLT" | "COMM") {
        format!("und\0{v}")
    } else {
        v.into()
    };
    make_v24_frame(k, [flag, 0], &text_payload_utf8(&b))
}
fn stamp(p: &Path) -> (u64, i64, i64) {
    let s = fs::metadata(p).unwrap();
    (s.ino(), s.mtime(), s.mtime_nsec())
}
fn edit(w: &mut Workspace, id: u64, k: &str, v: &str) {
    match k {
        "USLT" | "COMM" => w.edit_extra_item(
            id,
            &format!("{k}:und:"),
            FieldEdit::Set(if k == "COMM" {
                ExtraEditValue::CommentText(v.into())
            } else {
                ExtraEditValue::LyricsText(v.into())
            }),
        ),
        "TIT2" => w.edit_single_field(id, |e| e.title = FieldEdit::Set(v.into())),
        "TALB" => w.edit_single_field(id, |e| e.album = FieldEdit::Set(v.into())),
        _ => {
            let row = w
                .entry(id)
                .unwrap()
                .analysis
                .as_ref()
                .unwrap()
                .list_row_ids(k)[0]
                .clone();
            w.edit_list_row(id, k, &row, Some(v.into()));
        }
    }
}
fn check(k: &str, v: &str, flag: u8, neighbor: bool) {
    let d = TempTestDir::new("retag22");
    let raw = if matches!(k, "TPE1" | "TCOM" | "TCON") {
        format!("{v}\0Old")
    } else {
        v.into()
    };
    let f = frame(k, &raw, flag);
    let old = [
        make_v24_tag(
            &[f.clone(), frame("TALB", "Keep", 0)],
            false,
            false,
            false,
            149,
        ),
        sample_mp3_audio(),
    ]
    .concat();
    let (p, mut w, id) = write_and_add_one(&d, "22.mp3", &old);
    let t = stamp(&p);
    assert_eq!(
        w.build_save_plan(&[id], &Default::default()).unchanged_ids,
        [id],
        "исходный P4"
    );
    edit(&mut w, id, k, &format!("{v}x"));
    assert!(
        !w.unsaved_ids_in(None).is_empty(),
        "промежуточная правка потеряна"
    );
    edit(&mut w, id, k, v);
    if neighbor {
        edit(&mut w, id, "TALB", "Changed");
    }
    let plan = w.build_save_plan(&[id], &Default::default());
    let r = w.execute_save_plan(&plan, None);
    let out = fs::read(&p).unwrap();
    assert!(out.ends_with(&sample_mp3_audio()));
    if !neighbor {
        assert!(
            r.saved.is_empty() && out == old && t == stamp(&p),
            "лишняя запись {k}, флаг {flag:?}, исходный кадр на месте = {}",
            out.windows(f.len()).any(|win| win == f)
        );
        assert_eq!(plan.unchanged_ids, [id]);
        assert!(w.unsaved_ids_in(None).is_empty(), "ложный черновик");
    } else if flag == 64 {
        assert_eq!(plan.not_ready_ids, [id], "нужно решение tag-alter");
        assert!(r.saved.is_empty() && old == out && t == stamp(&p));
    } else {
        assert_eq!(r.saved.len(), 1);
        for target in [f, frame("TALB", "Changed", 0)] {
            assert!(
                out.windows(target.len()).any(|win| win == target),
                "потерян {target:?}"
            );
        }
    }
}
const NFD: &str = "Cafe\u{301}";
macro_rules! back{
    ($($name:ident: $k:literal,$value:expr,$f:literal,$neighbor:literal;)*)=>{$(#[test] fn $name(){check($k,$value,$f,$neighbor)})*}
}
back! {
    title_control:"TIT2",NFD,0,false;
    title_other_control:"TIT2",NFD,0,true;
    artist_control:"TPE1","Café",0,false;
    composer_control:"TCOM","Café",0,false;
    genre_control:"TCON","Café",0,false;
    artist:"TPE1",NFD,0,false;
    composer:"TCOM",NFD,0,false;
    genre:"TCON",NFD,0,false;
    artist_other:"TPE1",NFD,0,true;
    composer_other:"TCOM",NFD,0,true;
    genre_other:"TCON",NFD,0,true;
    artist_flag:"TPE1",NFD,64,true;
    composer_flag:"TCOM",NFD,64,true;
    genre_flag:"TCON",NFD,64,true;
    comment:"COMM",NFD,0,false;
    lyrics:"USLT",NFD,0,false;
    comment_other:"COMM",NFD,0,true;
    lyrics_other:"USLT",NFD,0,true;
    comment_plain:"COMM","Hello",0,false;
    lyrics_plain:"USLT","Hello",0,false;
    comment_flag:"COMM","Guard",64,false;
    lyrics_flag:"USLT","Guard",64,false;
    comment_flag_other:"COMM","Guard",64,true;
    lyrics_flag_other:"USLT","Guard",64,true;
    comment_file_flag:"COMM","Guard",32,true;
    lyrics_file_flag:"USLT","Guard",32,true;
}
