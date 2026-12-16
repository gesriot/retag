//! Замер стоимости анализа старой даты в памяти. Без записи и без таймингов в штатном прогоне.
mod common;
use common::*;
use retag::{
    analyzer::analyze_and_plan,
    model::{FieldEdit, ManualEdits},
    tags::scan_mp3_file,
};
use std::{io::Cursor, time::Instant};
#[test]
#[ignore]
fn cost_of_legacy_dates() {
    for n in [6, 12, 16, 20, 22, 28] {
        let mut frames = vec![];
        for i in 1..=n {
            for (id, value) in [
                ("TYER", format!("{}", 2000 + i)),
                ("TDAT", format!("{i:02}01")),
                ("TIME", format!("12{i:02}")),
            ] {
                frames.push(make_v23_frame(
                    id,
                    [0, 0],
                    &text_payload_latin1(value.as_bytes()),
                ));
            }
        }
        let tag = make_v23_tag(&frames, false, false, 0);
        let size = tag.len();
        let src = [tag, sample_mp3_audio()].concat();
        let scanned = scan_mp3_file(&mut Cursor::new(src)).unwrap();
        let edits = ManualEdits {
            album: FieldEdit::Set("Draft".into()),
            ..Default::default()
        };
        let start = Instant::now();
        let (a, _) = analyze_and_plan(&scanned, &edits, &Default::default());
        let elapsed = start.elapsed();
        let count: usize = a.conflicts.iter().map(|c| c.candidates.len()).sum();
        println!(
            "n={n} frames={} tag_bytes={size} choices={count} decisions={} unsupported={} analysis_ms={:.3}",
            frames.len(),
            a.decisions.len(),
            a.unsupported_reasons.len(),
            elapsed.as_secs_f64() * 1000.
        );
        assert!(
            !a.decisions.is_empty() || !a.unsupported_reasons.is_empty(),
            "нужна проверка источника"
        );
        if elapsed.as_millis() > 300 {
            break;
        }
    }
}

#[test]
fn multiple_ambiguous_components_are_exposed_without_cartesian_expansion() {
    use retag::model::UserDecisions;

    for n in [7, 28] {
        let mut frames = Vec::new();
        for i in 1..=n {
            for (id, value) in [
                ("TYER", format!("{}", 2000 + i)),
                ("TDAT", format!("{i:02}01")),
                ("TIME", format!("12{i:02}")),
            ] {
                frames.push(make_v23_frame(
                    id,
                    [0, 0],
                    &text_payload_latin1(value.as_bytes()),
                ));
            }
        }
        let src = [make_v23_tag(&frames, false, false, 0), sample_mp3_audio()].concat();
        let scanned = scan_mp3_file(&mut Cursor::new(src)).unwrap();
        let edits = ManualEdits {
            album: FieldEdit::Set("Draft".into()),
            ..Default::default()
        };
        let (view, _) = analyze_and_plan(&scanned, &edits, &Default::default());
        assert_eq!(view.conflicts.len(), 3);
        assert_eq!(view.decisions.len(), 3);
        assert!(view.full_date_display.is_none());
        let mut decisions = UserDecisions::default();
        for conflict in &view.conflicts {
            assert_eq!(conflict.candidates.len(), n);
            assert!(conflict.blocking && conflict.chosen_index.is_none());
            assert!(conflict.candidates.iter().all(|option| !option.is_proposed));
            decisions
                .conflicts
                .insert(conflict.id.clone(), (conflict.fingerprint.clone(), n - 1));
        }
        let (chosen, _) = analyze_and_plan(&scanned, &edits, &decisions);
        assert!(chosen.decisions.is_empty());
        assert_eq!(
            chosen.full_date_display,
            Some(format!("{}-01-{n:02}T12:{n:02}", 2000 + n))
        );
    }
}
