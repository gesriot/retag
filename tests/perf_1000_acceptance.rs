//! Core release performance and memory acceptance test for 1,000 MP3 files with 1 MiB embedded
//! artwork tags, matching the real GUI streaming pipeline:
//! - Single streaming import (`expand_input_paths` + 50-file `stage_candidate_path` + `commit_staged_entries`)
//!   measuring time to first 50 & all 1,000 indexed
//! - Bounded 4-worker parallel SHA-256 snapshots (off-mutex `compute_file_snapshot`)
//! - Off-mutex serialization + safe macOS APFS replacement for all 1,000 files
//!   (`prepare_save_job` + `execute_prepared_save_job` + `commit_prepared_save_outcome`),
//!   measuring max Workspace Mutex hold duration
//! - Peak RSS (`ru_maxrss`, target <= 512 MiB)
//! - Cancellation accounting check (each selected file accounted for exactly once with drafts preserved)
//!
//! Run with:
//!   cargo test --release --locked --test perf_1000_acceptance -- --ignored --nocapture
//! Set `RETAG_AUDIO_MB=20` for full 20 MB/file (20 GB total) reference benchmark.

mod common;

use common::*;
use retag::fs_macos::compute_file_snapshot;
use retag::model::FieldEdit;
use retag::tags::id3v2::encode_synchsafe;
use retag::workspace::{
    SaveOneOutcome, StagePathOutcome, Workspace, expand_input_paths, stage_candidate_path,
};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
fn peak_rss_mib() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
    }
    // On macOS, ru_maxrss is in bytes!
    #[cfg(target_os = "macos")]
    {
        (usage.ru_maxrss as f64) / (1024.0 * 1024.0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        (usage.ru_maxrss as f64) / 1024.0
    }
}

#[test]
#[ignore]
fn perf_1000_mp3_with_1mb_tags_indexing_snapshots_save_and_rss() {
    let count: usize = std::env::var("RETAG_BENCH_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1_000);
    let audio_kb: usize = std::env::var("RETAG_AUDIO_MB")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .map(|mb| mb * 1024)
        .unwrap_or(256); // default 256 KiB audio + 1 MiB APIC tag = ~1.25 GiB dataset

    let dir = TempTestDir::new("perf-1000");

    // Build 1 MiB fake JPEG cover + audio chunk
    let mut big_jpg = sample_jpeg();
    big_jpg.resize(1024 * 1024, 0x42);
    let mut audio = sample_mp3_audio();
    while audio.len() < audio_kb * 1024 {
        audio.extend_from_slice(&sample_mp3_audio());
    }
    audio.truncate(audio_kb * 1024);

    // Prebuild APIC payload (1 MiB)
    let apic_frame = make_v24_frame(
        "APIC",
        [0, 0],
        &apic_payload_utf8("image/jpeg", 3, "Front cover", &big_jpg),
    );
    let mut total_bytes: u64 = 0;
    for i in 0..count {
        let title = make_v24_frame("TIT2", [0, 0], &text_payload_utf8(&format!("Track {i:04}")));
        let mut tag_body = Vec::with_capacity(title.len() + apic_frame.len());
        tag_body.extend_from_slice(&title);
        tag_body.extend_from_slice(&apic_frame);
        let mut file_bytes = Vec::with_capacity(10 + tag_body.len() + audio.len());
        file_bytes.extend_from_slice(b"ID3\x04\x00\x00");
        file_bytes.extend_from_slice(&encode_synchsafe(tag_body.len() as u32));
        file_bytes.extend_from_slice(&tag_body);
        file_bytes.extend_from_slice(&audio);
        total_bytes += file_bytes.len() as u64;
        dir.write_file(&format!("perf_{i:04}.mp3"), &file_bytes);
    }

    // 1. SINGLE streaming import of the entire directory (chunk size = 50, matching GUI!)
    let ws = Arc::new(Mutex::new(Workspace::new()));
    let mut max_lock_hold = Duration::ZERO;
    let t0 = Instant::now();
    let (expanded, skipped) = expand_input_paths(&[dir.path.clone()], false, None);
    assert!(skipped.is_empty());
    assert_eq!(expanded.len(), count);

    let mut chunk_buf = Vec::with_capacity(50);
    let mut t_first50: Option<Duration> = None;
    for (p, explicit) in expanded {
        match stage_candidate_path(&p, explicit) {
            StagePathOutcome::Ready(data) => {
                chunk_buf.push(data);
                if chunk_buf.len() >= 50 {
                    let batch = std::mem::take(&mut chunk_buf);
                    let lk0 = Instant::now();
                    let rep = ws.lock().unwrap().commit_staged_entries(batch, vec![], 0);
                    max_lock_hold = max_lock_hold.max(lk0.elapsed());
                    assert_eq!(rep.added_ids.len(), 50);
                    if t_first50.is_none() {
                        t_first50 = Some(t0.elapsed());
                    }
                }
            }
            StagePathOutcome::Skipped(s) => panic!("Unexpected skip: {s:?}"),
        }
    }
    if !chunk_buf.is_empty() {
        let lk0 = Instant::now();
        ws.lock().unwrap().commit_staged_entries(chunk_buf, vec![], 0);
        max_lock_hold = max_lock_hold.max(lk0.elapsed());
        if t_first50.is_none() {
            t_first50 = Some(t0.elapsed());
        }
    }
    let t_first50 = t_first50.unwrap();
    let t_all_index = t0.elapsed();
    assert_eq!(ws.lock().unwrap().entries.len(), count);

    // 2. Bounded 4-worker parallel SHA-256 snapshots (off-mutex!)
    let t_snap_start = Instant::now();
    let jobs: VecDeque<(u64, u64, std::path::PathBuf, u64, u64)> = {
        let g = ws.lock().unwrap();
        g.entries
            .iter()
            .map(|e| {
                let sc = e.scanned.as_ref().unwrap();
                (e.id, e.content_generation, e.path.clone(), sc.preserved_start, sc.preserved_len)
            })
            .collect()
    };
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    let queue = Arc::new(Mutex::new(jobs));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let q = queue.clone();
        let ws_bg = ws.clone();
        handles.push(std::thread::spawn(move || {
            let mut local_max_lk = Duration::ZERO;
            loop {
                let job = q.lock().unwrap().pop_front();
                let Some((id, generation, path, ps, pl)) = job else {
                    break;
                };
                let snap = compute_file_snapshot(&path, ps, pl, None);
                let lk0 = Instant::now();
                ws_bg
                    .lock()
                    .unwrap()
                    .apply_background_snapshot_for_gen(id, generation, snap);
                local_max_lk = local_max_lk.max(lk0.elapsed());
            }
            local_max_lk
        }));
    }
    for h in handles {
        max_lock_hold = max_lock_hold.max(h.join().unwrap());
    }
    let t_snaps = t_snap_start.elapsed();

    // 3. Edit title on every file & measure off-mutex full save of all 1,000 files!
    let all_ids: Vec<u64> = {
        let mut g = ws.lock().unwrap();
        let ids: Vec<u64> = g.entries.iter().map(|e| e.id).collect();
        for (idx, &id) in ids.iter().enumerate() {
            g.edit_single_field(id, |ed| {
                ed.title = FieldEdit::Set(format!("Updated Track {idx:04}"));
            });
        }
        ids
    };
    let plan = ws.lock().unwrap().build_save_plan(&all_ids, &HashSet::new());
    assert!(!plan.requires_summary);
    assert_eq!(plan.ready_to_write_ids.len(), count);

    let t_save_start = Instant::now();
    let mut saved_count = 0usize;
    let mut max_save_lock = Duration::ZERO;
    for &id in &plan.ready_to_write_ids {
        let target = plan.targets.get(&id);
        let lk0 = Instant::now();
        let prep = ws.lock().unwrap().prepare_save_job(id, target);
        max_save_lock = max_save_lock.max(lk0.elapsed());
        let job = prep.expect("prepare_save_job");
        let exec = Workspace::execute_prepared_save_job(job);
        let lk1 = Instant::now();
        let outcome = ws.lock().unwrap().commit_save_result(exec);
        max_save_lock = max_save_lock.max(lk1.elapsed());
        assert!(matches!(outcome, SaveOneOutcome::Saved), "unexpected outcome: {outcome:?}");
        saved_count += 1;
    }
    let t_save = t_save_start.elapsed();
    assert_eq!(saved_count, count);

    // 4. Verify save cancellation accounting (every file accounted for exactly once & drafts kept!)
    {
        let mut g = ws.lock().unwrap();
        for (idx, &id) in all_ids.iter().enumerate() {
            g.edit_single_field(id, |ed| {
                ed.title = FieldEdit::Set(format!("Cancel Check {idx:04}"));
            });
        }
    }
    let cancel_plan = ws.lock().unwrap().build_save_plan(&all_ids, &HashSet::new());
    let cancel_flag = AtomicBool::new(true); // cancel immediately before 1st write
    let cancel_rep = ws.lock().unwrap().execute_save_plan(&cancel_plan, Some(&cancel_flag));
    assert!(cancel_rep.cancelled);
    assert_eq!(cancel_rep.skipped.len(), count);
    assert!(
        ws.lock().unwrap().entries.iter().all(|e| e.has_unsaved_changes()),
        "All cancelled files MUST preserve unsaved drafts!"
    );

    let rss = peak_rss_mib();
    println!(
        "=== Core Release Perf Acceptance ({count} files, 1 MiB APIC + {audio_kb} KiB audio = {:.2} GiB) ===\n\
         First 50 indexed:      {:.3} s  (target <= 2.0 s)\n\
         All {count} indexed:     {:.3} s  (target <= 30.0 s)\n\
         All {count} snapshots:   {:.3} s  (target <= 120.0 s; {workers} workers)\n\
         All {count} saved:       {:.3} s  (target <= 600.0 s)\n\
         Peak RSS (ru_maxrss):  {:.1} MiB (target <= 512.0 MiB)\n\
         Max Mutex hold (imp):  {:.2} ms\n\
         Max Mutex hold (save): {:.2} ms (off-mutex serialization & disk I/O!)\n\
         Save cancellation:     100% ({count}/{count}) accounted & drafts preserved!",
        (total_bytes as f64) / (1024.0 * 1024.0 * 1024.0),
        t_first50.as_secs_f64(),
        t_all_index.as_secs_f64(),
        t_snaps.as_secs_f64(),
        t_save.as_secs_f64(),
        rss,
        max_lock_hold.as_secs_f64() * 1000.0,
        max_save_lock.as_secs_f64() * 1000.0,
    );

    assert!(t_first50.as_secs_f64() <= 2.0);
    assert!(t_all_index.as_secs_f64() <= 30.0);
    assert!(t_snaps.as_secs_f64() <= 120.0);
    assert!(t_save.as_secs_f64() <= 600.0);
    assert!(rss <= 512.0, "Peak RSS {rss:.1} MiB exceeded 512 MiB limit!");
}
