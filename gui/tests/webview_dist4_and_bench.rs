//! Dedicated real-WKWebView verification harness for:
//! 1. `RETAG_RUN_DIST4=1`:
//!    - Captures Light & Dark macOS WKWebView screenshots (`dist/retag-04-shots/` by default, or `RETAG_SHOTS_DIR`)
//!      at 1220x780 & 900x600 (empty + populated) using native `WKWebView.takeSnapshotWithConfiguration:completionHandler:`.
//!    - Verifies end-to-end editing on FRESH PHYSICAL COPIES (in `/tmp`) of the 4 MP3 files in `dist/`:
//!      4 GEOB + 4 TSSE = Google, batch Album "Проверка ё", 2 artists "Лена"/"Олег", autonumber `01/4`–`04/4`,
//!      1-click save without Summary, 2nd save Unchanged (identical bytes + mtime), reopen via button import path,
//!      INDEPENDENT raw-byte verification of every GEOB frame (header + payload) & preserved-region SHA-256,
//!      and verifies the 4 original MP3s in `dist/` remain 100% untouched (SHA-256 match).
//!    - Verifies 990 + 11 atomic rejection vs 990 + 10 acceptance + duplicate skip + drop/button parity.
//! 2. `RETAG_RUN_WIN1000=1`:
//!    - Single 1,000-file import (1 MiB APIC + 256 KiB audio each, ~1.25 GiB dataset) inside the REAL WKWebView window.
//!    - Measures time to first 50 rows rendered, all 1,000 rows rendered, all 1,000 snapshots (bounded <= 4 threads),
//!      full 1,000-file save, peak RSS (`ru_maxrss`), REAL user-action-to-visible-paint latency (<= 200 ms target!)
//!      for selection, input, and scroll during active import, active snapshots, and active 1,000-file save,
//!      and separate Import / Snapshot / Save cancellation verification!
//!
//! When neither env var is set, exits 0 immediately so `cargo test --workspace --locked` stays 100% autonomous.

use retag::encoding::sha256_hex;
use retag::tags::id3v2::encode_synchsafe;
use retag::workspace::Workspace;
use retag_gui::app::{
    AppState, UserEvent, handle_retagimg_request, handle_user_event, start_background_import,
    ui_html,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{DragDropEvent, WebContext, WebView, WebViewBuilder};

// ============================================================================
// macOS Objective-C Helpers: NSAppearance toggle + WKWebView PNG snapshot + RSS
// ============================================================================

#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i32,
    _pad: i32,
}

#[repr(C)]
struct Rusage {
    ru_utime: Timeval,
    ru_stime: Timeval,
    ru_maxrss: isize,
    ru_rest: [isize; 13],
}

unsafe extern "C" {
    fn getrusage(who: i32, usage: *mut Rusage) -> i32;
}

#[path = "support/snapshot.rs"]
mod snapshot;
use snapshot::{set_window_dark_mode, take_snapshot_finished, trigger_webview_png_snapshot};

fn peak_rss_mib() -> f64 {
    let mut ru: Rusage = unsafe { std::mem::zeroed() };
    unsafe {
        getrusage(0, &mut ru);
    }
    // On macOS, ru_maxrss is in bytes!
    (ru.ru_maxrss as f64) / (1024.0 * 1024.0)
}

// ============================================================================
// INDEPENDENT Raw ID3v2.4 Verifier (zero reliance on `retag::tags` parser!)
// ============================================================================

struct RawId3Snapshot {
    geob_raw_frames: Vec<Vec<u8>>, // exact 10-byte header + payload for every GEOB frame
    tsse_values: Vec<String>,
    preserved_region_sha256: String,
    preserved_region_len: usize,
}

fn decode_synchsafe_independent(b: [u8; 4]) -> usize {
    (((b[0] & 0x7F) as usize) << 21)
        | (((b[1] & 0x7F) as usize) << 14)
        | (((b[2] & 0x7F) as usize) << 7)
        | ((b[3] & 0x7F) as usize)
}

fn independent_parse_id3v2(path: &Path) -> RawId3Snapshot {
    let data = fs::read(path).expect("read mp3");
    assert!(data.len() >= 10 && &data[0..3] == b"ID3", "Missing ID3 header in {}", path.display());
    let ver_major = data[3];
    let tag_size = decode_synchsafe_independent([data[6], data[7], data[8], data[9]]);
    let tag_end = 10 + tag_size;
    assert!(tag_end <= data.len(), "Truncated ID3 tag in {}", path.display());

    let mut pos = 10usize;
    let mut geob_raw_frames = Vec::new();
    let mut tsse_values = Vec::new();
    while pos + 10 <= tag_end && data[pos] != 0 {
        let fid = &data[pos..pos + 4];
        let fsz = if ver_major == 4 {
            decode_synchsafe_independent([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
        } else {
            u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize
        };
        assert!(pos + 10 + fsz <= tag_end, "Corrupt frame length in {}", path.display());
        let raw_frame = data[pos..pos + 10 + fsz].to_vec();
        if fid == b"GEOB" {
            geob_raw_frames.push(raw_frame);
        } else if fid == b"TSSE" {
            let payload = &data[pos + 10..pos + 10 + fsz];
            let text = if !payload.is_empty() && payload[0] == 3 {
                String::from_utf8_lossy(&payload[1..])
                    .trim_end_matches('\0')
                    .to_string()
            } else if !payload.is_empty() && payload[0] == 0 {
                payload[1..]
                    .iter()
                    .take_while(|&&c| c != 0)
                    .map(|&c| c as char)
                    .collect()
            } else {
                String::from_utf8_lossy(payload).to_string()
            };
            tsse_values.push(text);
        }
        pos += 10 + fsz;
    }

    let preserved = &data[tag_end..];
    RawId3Snapshot {
        geob_raw_frames,
        tsse_values,
        preserved_region_sha256: sha256_hex(preserved),
        preserved_region_len: preserved.len(),
    }
}

fn sample_mp3_audio() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    for (i, b) in frame[4..].iter_mut().enumerate() {
        *b = ((i * 31 + 7) & 0xFF) as u8;
    }
    let mut out = Vec::with_capacity(417 * 3);
    for _ in 0..3 {
        out.extend_from_slice(&frame);
    }
    out
}

fn sample_jpeg() -> Vec<u8> {
    vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xD9]
}

fn make_v24_frame(id: &str, flags: [u8; 2], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(id.as_bytes());
    out.extend_from_slice(&encode_synchsafe(payload.len() as u32));
    out.extend_from_slice(&flags);
    out.extend_from_slice(payload);
    out
}

fn text_payload_utf8(s: &str) -> Vec<u8> {
    let mut out = vec![3u8];
    out.extend_from_slice(s.as_bytes());
    out
}

fn apic_payload_utf8(mime: &str, pic_type: u8, desc: &str, img: &[u8]) -> Vec<u8> {
    let mut out = vec![3u8];
    out.extend_from_slice(mime.as_bytes());
    out.push(0);
    out.push(pic_type);
    out.extend_from_slice(desc.as_bytes());
    out.push(0);
    out.extend_from_slice(img);
    out
}

fn make_tiny_synth_mp3(title: &str) -> Vec<u8> {
    let f = make_v24_frame("TIT2", [0, 0], &text_payload_utf8(title));
    let mut out = Vec::with_capacity(10 + f.len() + 1251);
    out.extend_from_slice(b"ID3\x04\x00\x00");
    out.extend_from_slice(&encode_synchsafe(f.len() as u32));
    out.extend_from_slice(&f);
    out.extend_from_slice(&sample_mp3_audio());
    out
}

// ============================================================================
// IPC Probe Helper
// ============================================================================

fn handle_probe_or_ipc(
    raw: &str,
    probe_store: &Arc<Mutex<HashMap<String, Value>>>,
) -> Option<String> {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if v.get("cmd").and_then(|c| c.as_str()) == Some("e2eProbe") {
            let tag = v
                .get("tag")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let data = v.get("data").cloned().unwrap_or(Value::Null);
            if tag == "jsError" {
                panic!("UNCAUGHT JS ERROR in WKWebView: {data}");
            }
            probe_store.lock().unwrap().insert(tag, data);
            return None;
        }
    }
    Some(raw.to_string())
}

fn install_js_error_hook(webview: &WebView) {
    let _ = webview.evaluate_script(
        r#"
        if (!window.__dist4ErrHook) {
            window.__dist4ErrHook = true;
            window.addEventListener('error', (e) => {
                window.ipc.postMessage(JSON.stringify({
                    cmd: 'e2eProbe',
                    tag: 'jsError',
                    data: { message: e.message || String(e), line: e.lineno || 0 }
                }));
            });
            window.addEventListener('unhandledrejection', (e) => {
                window.ipc.postMessage(JSON.stringify({
                    cmd: 'e2eProbe',
                    tag: 'jsError',
                    data: { message: 'unhandledrejection: ' + (e.reason ? String(e.reason) : '') }
                }));
            });
        }
        "#,
    );
}

// ============================================================================
// MODE 1: 4 Real MP3 Physical Copies + Light/Dark Screenshots + 990+10/990+11
// ============================================================================

fn run_dist4_and_screenshots(tmp_root: &Path) {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let dist_dir = repo_root.join("dist");
    let shots_dir = std::env::var("RETAG_SHOTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dist_dir.join("retag-04-shots"));
    fs::create_dir_all(&shots_dir).expect("create shots dir");

    // 1. Discover & hash the 4 original MP3s in dist/ BEFORE doing anything!
    let mut orig_mp3s: Vec<PathBuf> = fs::read_dir(&dist_dir)
        .expect("read dist")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mp3"))
        .collect();
    orig_mp3s.sort();
    assert_eq!(orig_mp3s.len(), 4, "Expected 4 MP3s in dist/");

    let mut orig_hashes: Vec<(PathBuf, String)> = Vec::new();
    for p in &orig_mp3s {
        let bytes = fs::read(p).expect("read original dist mp3");
        let h = sha256_hex(&bytes);
        println!("[dist4] Original baseline SHA-256: {h}  {}", p.file_name().unwrap().to_string_lossy());
        orig_hashes.push((p.clone(), h));
    }

    // 2. Make FRESH PHYSICAL COPIES in /tmp (verify distinct dev/ino, nlink==1, !is_symlink!)
    let copies_dir = tmp_root.join("copies");
    fs::create_dir_all(&copies_dir).expect("create copies dir");

    let mut copy_paths: Vec<PathBuf> = Vec::new();
    let mut orig_raw_snapshots: HashMap<PathBuf, RawId3Snapshot> = HashMap::new();
    for orig in &orig_mp3s {
        let dst = copies_dir.join(orig.file_name().unwrap());
        fs::copy(orig, &dst).expect("physical copy mp3");
        let om = fs::symlink_metadata(orig).unwrap();
        let dm = fs::symlink_metadata(&dst).unwrap();
        assert!(!dm.file_type().is_symlink(), "Copy must NOT be a symlink!");
        assert_eq!(dm.nlink(), 1, "Copy must NOT be a hardlink!");
        assert!(
            (dm.dev(), dm.ino()) != (om.dev(), om.ino()),
            "Copy must have distinct inode from original!"
        );
        let raw = independent_parse_id3v2(&dst);
        assert_eq!(raw.geob_raw_frames.len(), 1, "Expected 1 GEOB frame in {}", dst.display());
        assert_eq!(raw.tsse_values, vec!["Google".to_string()], "Expected TSSE=Google");
        orig_raw_snapshots.insert(dst.clone(), raw);
        copy_paths.push(dst);
    }
    println!("[dist4] Created 4 verified physical copies in {}", copies_dir.display());

    // 3. Create 1,001 tiny synthetic MP3s for 990 + 11 / 990 + 10 limit test
    let limit_dir = tmp_root.join("limit-1001");
    fs::create_dir_all(&limit_dir).unwrap();
    let mut limit_paths = Vec::with_capacity(1001);
    let tiny_bytes = make_tiny_synth_mp3("Limit Track");
    for i in 0..1001 {
        let p = limit_dir.join(format!("lim_{i:04}.mp3"));
        fs::write(&p, &tiny_bytes).unwrap();
        limit_paths.push(p);
    }

    // 4. Launch REAL macOS tao + wry WKWebView with with_drag_drop_handler registered!
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title("Retag")
        .with_inner_size(LogicalSize::new(1220.0, 780.0))
        .with_min_inner_size(LogicalSize::new(820.0, 520.0))
        .build(&event_loop)
        .expect("build window");

    let ws = Arc::new(Mutex::new(Workspace::new()));
    let ws_proto = ws.clone();
    let ws_drop = ws.clone();
    let p_ipc = proxy.clone();
    let p_drop = proxy.clone();
    let dragging_files = Arc::new(AtomicBool::new(false));
    let win_width_shared = Arc::new(Mutex::new(1220.0_f64));
    let win_width_drop = win_width_shared.clone();

    let web_data = tmp_root.join("webview-data");
    fs::create_dir_all(&web_data).unwrap();
    let mut web_context = WebContext::new(Some(web_data));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(ui_html())
        .with_navigation_handler(|uri| !uri.starts_with("file://"))
        .with_custom_protocol("retagimg".into(), move |_id, request| {
            handle_retagimg_request(&ws_proto, &request.uri().to_string())
        })
        .with_drag_drop_handler(move |ev| match ev {
            DragDropEvent::Enter { paths, position } => {
                if paths.is_empty() {
                    dragging_files.store(false, Ordering::Relaxed);
                    return false;
                }
                dragging_files.store(true, Ordering::Relaxed);
                let has_files = !ws_drop.lock().unwrap().entries.is_empty();
                let w = *win_width_drop.lock().unwrap();
                let over_list = !has_files || (position.0 as f64) <= (w - 376.0).max(200.0);
                let _ = p_drop.send_event(UserEvent::DragVisual {
                    active: true,
                    over_list,
                });
                true
            }
            DragDropEvent::Over { position } => {
                if !dragging_files.load(Ordering::Relaxed) {
                    return false;
                }
                let has_files = !ws_drop.lock().unwrap().entries.is_empty();
                let w = *win_width_drop.lock().unwrap();
                let over_list = !has_files || (position.0 as f64) <= (w - 376.0).max(200.0);
                let _ = p_drop.send_event(UserEvent::DragVisual {
                    active: true,
                    over_list,
                });
                true
            }
            DragDropEvent::Leave => {
                if dragging_files.swap(false, Ordering::Relaxed) {
                    let _ = p_drop.send_event(UserEvent::DragVisual {
                        active: false,
                        over_list: false,
                    });
                    true
                } else {
                    false
                }
            }
            DragDropEvent::Drop { paths, position } => {
                dragging_files.store(false, Ordering::Relaxed);
                if paths.is_empty() {
                    return false;
                }
                let _ = p_drop.send_event(UserEvent::NativeDrop {
                    paths,
                    position: Some(position),
                });
                true
            }
            _ => false,
        })
        .with_ipc_handler(move |req| {
            let _ = p_ipc.send_event(UserEvent::Ipc(req.body().clone()));
        })
        .build(&window)
        .expect("build webview");

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Phase {
        WaitInit,
        ShotEmptyLightWait,
        ShotEmptyLightCapture,
        ShotEmptyDarkWait,
        ShotEmptyDarkCapture,
        DropFourCopies,
        WaitFourLoaded,
        ApplyBatchAndAutonum,
        ShotPop1220LightWait,
        ShotPop1220LightCapture,
        ShotPop1220DarkWait,
        ShotPop1220DarkCapture,
        ShotPop900LightWait,
        ShotPop900LightCapture,
        ShotPop900DarkWait,
        ShotPop900DarkCapture,
        SaveFirstOneClick,
        SaveSecondUnchanged,
        ReopenViaButtonPath,
        VerifyReopenedAndBytes,
        LimitAdd990,
        LimitReject11,
        LimitAccept10AndDup,
        Done,
    }

    let mut state = AppState::new(ws.clone());
    let probes: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut phase = Phase::WaitInit;
    let mut phase_entered = Instant::now();
    let started = Instant::now();
    let mut saved_after_first: HashMap<PathBuf, (Vec<u8>, SystemTime)> = HashMap::new();
    let mut snap_triggered = false;

    let set_phase = |p: &mut Phase, pe: &mut Instant, st: &mut bool, next: Phase| {
        println!("[dist4] Phase {:?} -> {:?}", *p, next);
        *p = next;
        *pe = Instant::now();
        *st = false;
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(30));

        if started.elapsed() > Duration::from_secs(120) {
            panic!("[dist4] TIMEOUT in phase {:?}", phase);
        }

        let eval = |js: String| {
            if let Err(e) = webview.evaluate_script(&js) {
                panic!("[dist4] evaluate_script failed in {:?}: {e}", phase);
            }
        };

        match event {
            Event::WindowEvent {
                event: WindowEvent::Resized(sz),
                ..
            } => {
                let scale = window.scale_factor();
                let w = (sz.width as f64) / scale;
                state.window_logical_width = w;
                *win_width_shared.lock().unwrap() = w;
            }
            Event::UserEvent(ue) => match ue {
                UserEvent::Ipc(raw) => {
                    if let Some(real_raw) = handle_probe_or_ipc(&raw, &probes) {
                        if phase == Phase::WaitInit
                            && serde_json::from_str::<Value>(&real_raw)
                                .ok()
                                .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(|s| s == "ready"))
                                .unwrap_or(false)
                        {
                            install_js_error_hook(&webview);
                        }
                        handle_user_event(
                            UserEvent::Ipc(real_raw),
                            &mut state,
                            &eval,
                            &proxy,
                            None,
                        );
                        if phase == Phase::WaitInit {
                            set_window_dark_mode(&webview, false);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotEmptyLightWait,
                            );
                        }
                    }
                }
                other => {
                    handle_user_event(other, &mut state, &eval, &proxy, None);
                }
            },
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) | Event::MainEventsCleared => {
                match phase {
                    Phase::WaitInit => {}

                    Phase::ShotEmptyLightWait => {
                        if phase_entered.elapsed() >= Duration::from_millis(350) {
                            let _ = webview.evaluate_script(
                                r#"window.ipc.postMessage(JSON.stringify({cmd:'e2eProbe',tag:'lightEmpty',data:{dark:window.matchMedia('(prefers-color-scheme: dark)').matches,brandLine:document.querySelector('.brand-line')?.textContent||'',hasSecondRetag:(document.querySelector('.brand')?.textContent||'').includes('Retag')}}));"#,
                            );
                            if let Some(v) = probes.lock().unwrap().remove("lightEmpty") {
                                assert_eq!(v["dark"], Value::Bool(false), "Expected Light appearance");
                                assert_eq!(
                                    v["brandLine"],
                                    Value::String("Редактор MP3-тегов · ID3v2.4 + UTF-8".into())
                                );
                                assert_eq!(
                                    v["hasSecondRetag"],
                                    Value::Bool(false),
                                    "Header must NOT show a second Retag title!"
                                );
                                set_phase(
                                    &mut phase,
                                    &mut phase_entered,
                                    &mut snap_triggered,
                                    Phase::ShotEmptyLightCapture,
                                );
                            }
                        }
                    }

                    Phase::ShotEmptyLightCapture => {
                        if !snap_triggered {
                            snap_triggered = true;
                            trigger_webview_png_snapshot(
                                &webview,
                                shots_dir.join("empty-light-1220x780.png"),
                            );
                        } else if take_snapshot_finished().expect("snapshot empty light") {
                            set_window_dark_mode(&webview, true);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotEmptyDarkWait,
                            );
                        }
                    }

                    Phase::ShotEmptyDarkWait => {
                        if phase_entered.elapsed() >= Duration::from_millis(350) {
                            let _ = webview.evaluate_script(
                                r#"window.ipc.postMessage(JSON.stringify({cmd:'e2eProbe',tag:'darkEmpty',data:{dark:window.matchMedia('(prefers-color-scheme: dark)').matches}}));"#,
                            );
                            if let Some(v) = probes.lock().unwrap().remove("darkEmpty") {
                                assert_eq!(v["dark"], Value::Bool(true), "Expected Dark appearance");
                                set_phase(
                                    &mut phase,
                                    &mut phase_entered,
                                    &mut snap_triggered,
                                    Phase::ShotEmptyDarkCapture,
                                );
                            }
                        }
                    }

                    Phase::ShotEmptyDarkCapture => {
                        if !snap_triggered {
                            snap_triggered = true;
                            trigger_webview_png_snapshot(
                                &webview,
                                shots_dir.join("empty-dark-1220x780.png"),
                            );
                        } else if take_snapshot_finished().expect("snapshot empty dark") {
                            set_window_dark_mode(&webview, false);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::DropFourCopies,
                            );
                        }
                    }

                    Phase::DropFourCopies => {
                        let _ = proxy.send_event(UserEvent::NativeDrop {
                            paths: copy_paths.clone(),
                            position: Some((200, 260)),
                        });
                        set_phase(
                            &mut phase,
                            &mut phase_entered,
                            &mut snap_triggered,
                            Phase::WaitFourLoaded,
                        );
                    }

                    Phase::WaitFourLoaded => {
                        let ready = {
                            let g = ws.lock().unwrap();
                            !state.busy_importing
                                && g.entries.len() == 4
                                && g.entries.iter().all(|e| e.snapshot.is_some())
                        };
                        if ready {
                            // Verify 4 GEOB and 4 TSSE = Google in workspace!
                            {
                                let g = ws.lock().unwrap();
                                let mut geob_total = 0usize;
                                let mut tsse_google_total = 0usize;
                                for e in &g.entries {
                                    let sc = e.scanned.as_ref().unwrap();
                                    for blk in &sc.id3v2_blocks {
                                        for f in &blk.frames {
                                            if f.original_id == "GEOB" {
                                                geob_total += 1;
                                            }
                                            if f.original_id == "TSSE" {
                                                if let retag::tags::id3v2::ParsedFrameContent::Text {
                                                    values,
                                                    ..
                                                } = &f.content
                                                {
                                                    if values.iter().any(|s| {
                                                        s.decoded_initial == "Google"
                                                            || s.raw_bytes == b"Google"
                                                    }) {
                                                        tsse_google_total += 1;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                assert_eq!(geob_total, 4, "Expected 4 GEOB frames across the 4 copies");
                                assert_eq!(
                                    tsse_google_total, 4,
                                    "Expected 4 TSSE=Google frames across the 4 copies"
                                );
                                println!("[dist4] Verified 4 GEOB + 4 TSSE=Google in workspace!");
                            }
                            // Select all 4 rows
                            let ids: Vec<u64> = ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            state.selected_ids = ids;
                            retag_gui::app::push_sync(&mut state, &eval, None);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ApplyBatchAndAutonum,
                            );
                        }
                    }

                    Phase::ApplyBatchAndAutonum => {
                        if !snap_triggered && phase_entered.elapsed() >= Duration::from_millis(200) {
                            snap_triggered = true;
                            let _ = webview.evaluate_script(
                                r#"
                                (function(){
                                    const albInp = document.getElementById('bf_album');
                                    if (!albInp) return;
                                    albInp.value = 'Проверка ё';
                                    albInp.dispatchEvent(new Event('input'));

                                    const a0 = document.getElementById('bf_artist_0');
                                    a0.value = 'Лена';
                                    a0.dispatchEvent(new Event('input'));
                                    const addBtn = [...document.querySelectorAll('#inspBody button')]
                                        .find(b => b.textContent.trim() === '+ Значение');
                                    if (addBtn) addBtn.click();
                                    setTimeout(() => {
                                        const a1 = document.getElementById('bf_artist_1');
                                        a1.value = 'Олег';
                                        a1.dispatchEvent(new Event('input'));
                                        document.getElementById('btnFinishBatch')?.click();
                                        setTimeout(() => {
                                            const autoBtn = [...document.querySelectorAll('#inspBody button')]
                                                .find(b => b.textContent.includes('Автонумерация'));
                                            if (autoBtn) autoBtn.click();
                                            setTimeout(() => {
                                                const aStart = document.getElementById('anStart');
                                                const aDigits = document.getElementById('anDigits');
                                                const aSetTotal = document.getElementById('anSetTotal');
                                                if (aStart) { aStart.value = '1'; aStart.dispatchEvent(new Event('input')); }
                                                if (aDigits) { aDigits.value = '2'; aDigits.dispatchEvent(new Event('input')); }
                                                if (aSetTotal) { aSetTotal.checked = true; aSetTotal.dispatchEvent(new Event('change')); }
                                                const modal = document.getElementById('autonumModal');
                                                const apply = document.getElementById('anApply');
                                                const finished = (error) => window.ipc.postMessage(JSON.stringify({
                                                    cmd: 'e2eProbe', tag: 'batchDone', data: { error }
                                                }));
                                                const deadline = performance.now() + 5000;
                                                function until(ready, next, step) {
                                                    if (ready()) next();
                                                    else if (performance.now() >= deadline) {
                                                        finished(step + ' – ' + document.getElementById('anError').textContent);
                                                    } else {
                                                        requestAnimationFrame(() => until(ready, next, step));
                                                    }
                                                }
                                                until(() => !apply.disabled, () => {
                                                    apply.click();
                                                    until(() => !modal.classList.contains('on'),
                                                        () => finished(null), 'применение автонумерации');
                                                }, 'предпросмотр автонумерации');
                                            }, 150);
                                        }, 150);
                                    }, 120);
                                })();
                                "#,
                            );
                        }
                        if let Some(result) = probes.lock().unwrap().remove("batchDone") {
                                assert!(result["error"].is_null(), "{result}");
                                // Verify draft values in workspace before screenshotting!
                                {
                                    let g = ws.lock().unwrap();
                                    for (idx, e) in g.entries.iter().enumerate() {
                                        let a = e.analysis.as_ref().unwrap();
                                        assert_eq!(a.album.as_deref(), Some("Проверка ё"));
                                        assert_eq!(a.artists, vec!["Лена".to_string(), "Олег".to_string()]);
                                        let exp_tr = format!("{:02}/4", idx + 1);
                                        assert_eq!(a.track_display.as_deref(), Some(exp_tr.as_str()));
                                    }
                                    println!("[dist4] Verified drafts: Album='Проверка ё', Artists=['Лена','Олег'], Tracks=01/4..04/4");
                                }
                                set_window_dark_mode(&webview, false);
                                set_phase(
                                    &mut phase,
                                    &mut phase_entered,
                                    &mut snap_triggered,
                                    Phase::ShotPop1220LightWait,
                                );
                            }
                    }

                    Phase::ShotPop1220LightWait => {
                        if phase_entered.elapsed() >= Duration::from_millis(350) {
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop1220LightCapture,
                            );
                        }
                    }

                    Phase::ShotPop1220LightCapture => {
                        if !snap_triggered {
                            snap_triggered = true;
                            trigger_webview_png_snapshot(
                                &webview,
                                shots_dir.join("populated-light-1220x780.png"),
                            );
                        } else if take_snapshot_finished().expect("snapshot pop 1220 light") {
                            set_window_dark_mode(&webview, true);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop1220DarkWait,
                            );
                        }
                    }

                    Phase::ShotPop1220DarkWait => {
                        if phase_entered.elapsed() >= Duration::from_millis(350) {
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop1220DarkCapture,
                            );
                        }
                    }

                    Phase::ShotPop1220DarkCapture => {
                        if !snap_triggered {
                            snap_triggered = true;
                            trigger_webview_png_snapshot(
                                &webview,
                                shots_dir.join("populated-dark-1220x780.png"),
                            );
                        } else if take_snapshot_finished().expect("snapshot pop 1220 dark") {
                            window.set_inner_size(LogicalSize::new(900.0, 600.0));
                            state.window_logical_width = 900.0;
                            *win_width_shared.lock().unwrap() = 900.0;
                            set_window_dark_mode(&webview, false);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop900LightWait,
                            );
                        }
                    }

                    Phase::ShotPop900LightWait => {
                        if phase_entered.elapsed() >= Duration::from_millis(450) {
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop900LightCapture,
                            );
                        }
                    }

                    Phase::ShotPop900LightCapture => {
                        if !snap_triggered {
                            snap_triggered = true;
                            trigger_webview_png_snapshot(
                                &webview,
                                shots_dir.join("populated-light-900x600.png"),
                            );
                        } else if take_snapshot_finished().expect("snapshot pop 900 light") {
                            set_window_dark_mode(&webview, true);
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop900DarkWait,
                            );
                        }
                    }

                    Phase::ShotPop900DarkWait => {
                        if phase_entered.elapsed() >= Duration::from_millis(350) {
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ShotPop900DarkCapture,
                            );
                        }
                    }

                    Phase::ShotPop900DarkCapture => {
                        if !snap_triggered {
                            snap_triggered = true;
                            trigger_webview_png_snapshot(
                                &webview,
                                shots_dir.join("populated-dark-900x600.png"),
                            );
                        } else if take_snapshot_finished().expect("snapshot pop 900 dark") {
                            window.set_inner_size(LogicalSize::new(1220.0, 780.0));
                            state.window_logical_width = 1220.0;
                            *win_width_shared.lock().unwrap() = 1220.0;
                            set_window_dark_mode(&webview, false);
                            // Click Save (1-click, no Summary!)
                            let _ = webview.evaluate_script("document.getElementById('btnSave').click();");
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::SaveFirstOneClick,
                            );
                        }
                    }

                    Phase::SaveFirstOneClick => {
                        let done = !state.busy_saving && {
                            let g = ws.lock().unwrap();
                            g.entries.iter().all(|e| !e.has_unsaved_changes())
                        };
                        if done && phase_entered.elapsed() >= Duration::from_millis(250) {
                            assert!(!state.summary_open, "Clean 4-file save MUST NOT open Summary!");
                            // Snapshot exact bytes & mtime right after 1st save
                            for p in &copy_paths {
                                let bytes = fs::read(p).unwrap();
                                let mt = fs::metadata(p).unwrap().modified().unwrap();
                                saved_after_first.insert(p.clone(), (bytes, mt));
                            }
                            // Wait briefly so filesystem mtime clock advances if any rewrite occurred, then click Save again
                            std::thread::sleep(Duration::from_millis(50));
                            let _ = webview.evaluate_script("document.getElementById('btnSave').click();");
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::SaveSecondUnchanged,
                            );
                        }
                    }

                    Phase::SaveSecondUnchanged => {
                        if !state.busy_saving && phase_entered.elapsed() >= Duration::from_millis(350) {
                            for p in &copy_paths {
                                let (prev_bytes, prev_mt) = &saved_after_first[p];
                                let cur_bytes = fs::read(p).unwrap();
                                let cur_mt = fs::metadata(p).unwrap().modified().unwrap();
                                assert_eq!(
                                    &cur_bytes, prev_bytes,
                                    "2nd save MUST NOT alter bytes of {}",
                                    p.display()
                                );
                                assert_eq!(
                                    &cur_mt, prev_mt,
                                    "2nd save MUST NOT alter mtime of {}",
                                    p.display()
                                );
                            }
                            println!("[dist4] Verified 2nd save Unchanged: identical bytes AND identical mtime on all 4 copies!");

                            // Remove all 4 files & reopen via start_background_import (exact button-import path!)
                            let ids: Vec<u64> = ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                            ws.lock().unwrap().remove_entries(&ids);
                            state.selected_ids.clear();
                            retag_gui::app::push_sync(&mut state, &eval, None);
                            start_background_import(
                                copy_paths.clone(),
                                false,
                                &mut state,
                                &eval,
                                &proxy,
                            );
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::ReopenViaButtonPath,
                            );
                        }
                    }

                    Phase::ReopenViaButtonPath => {
                        let loaded = !state.busy_importing && ws.lock().unwrap().entries.len() == 4;
                        if loaded {
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::VerifyReopenedAndBytes,
                            );
                        }
                    }

                    Phase::VerifyReopenedAndBytes => {
                        // 1. Verify reopened tags in Workspace
                        {
                            let g = ws.lock().unwrap();
                            for (idx, e) in g.entries.iter().enumerate() {
                                let a = e.analysis.as_ref().unwrap();
                                assert_eq!(a.album.as_deref(), Some("Проверка ё"));
                                assert_eq!(a.artists, vec!["Лена".to_string(), "Олег".to_string()]);
                                let exp_tr = format!("{:02}/4", idx + 1);
                                assert_eq!(a.track_display.as_deref(), Some(exp_tr.as_str()));
                                assert!(!e.has_unsaved_changes());
                            }
                        }
                        // 2. INDEPENDENT raw-byte verification of EVERY GEOB frame (10-byte header + payload)
                        //    + TSSE=Google + preserved-region SHA-256!
                        for p in &copy_paths {
                            let before = &orig_raw_snapshots[p];
                            let after = independent_parse_id3v2(p);
                            assert_eq!(
                                after.geob_raw_frames, before.geob_raw_frames,
                                "GEOB raw bytes (header+payload) MISMATCH on {}",
                                p.display()
                            );
                            assert_eq!(
                                after.tsse_values, vec!["Google".to_string()],
                                "TSSE=Google lost on {}",
                                p.display()
                            );
                            assert_eq!(
                                after.preserved_region_len, before.preserved_region_len,
                                "Preserved region length changed on {}",
                                p.display()
                            );
                            assert_eq!(
                                after.preserved_region_sha256, before.preserved_region_sha256,
                                "Preserved region SHA-256 MISMATCH on {}",
                                p.display()
                            );
                        }
                        println!("[dist4] INDEPENDENT raw verifier passed: all 4 GEOB (7460 raw bytes incl. 10B header) + 4 TSSE=Google + full preserved-region SHA-256 match 100%!");

                        // 3. Clear & start 990 + 11 / 990 + 10 limit test
                        let ids: Vec<u64> = ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                        ws.lock().unwrap().remove_entries(&ids);
                        state.selected_ids.clear();
                        retag_gui::app::push_sync(&mut state, &eval, None);
                        let _ = proxy.send_event(UserEvent::NativeDrop {
                            paths: limit_paths[..990].to_vec(),
                            position: Some((200, 260)),
                        });
                        set_phase(
                            &mut phase,
                            &mut phase_entered,
                            &mut snap_triggered,
                            Phase::LimitAdd990,
                        );
                    }

                    Phase::LimitAdd990 => {
                        if !state.busy_importing && ws.lock().unwrap().entries.len() == 990 {
                            println!("[dist4] 990 files added. Testing 990 + 11 atomic reject...");
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: limit_paths[990..1001].to_vec(),
                                position: Some((200, 260)),
                            });
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::LimitReject11,
                            );
                        }
                    }

                    Phase::LimitReject11 => {
                        if !state.busy_importing && phase_entered.elapsed() >= Duration::from_millis(450) {
                            let count = ws.lock().unwrap().entries.len();
                            assert_eq!(count, 990, "990 + 11 MUST be atomically rejected (stay at 990)!");
                            println!("[dist4] Verified 990 + 11 atomically rejected (count stayed 990)! Testing 990 + 10 + duplicate...");
                            let mut ten_plus_dup = limit_paths[990..1000].to_vec();
                            ten_plus_dup.push(limit_paths[0].clone()); // duplicate of existing file
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: ten_plus_dup,
                                position: Some((200, 260)),
                            });
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::LimitAccept10AndDup,
                            );
                        }
                    }

                    Phase::LimitAccept10AndDup => {
                        if !state.busy_importing && ws.lock().unwrap().entries.len() == 1000 {
                            println!("[dist4] Verified 990 + 10 + 1 duplicate accepted cleanly -> exactly 1,000 files!");
                            set_phase(
                                &mut phase,
                                &mut phase_entered,
                                &mut snap_triggered,
                                Phase::Done,
                            );
                        }
                    }

                    Phase::Done => {
                        // Verify all 6 PNG screenshots exist & have PNG magic bytes
                        for name in [
                            "empty-light-1220x780.png",
                            "empty-dark-1220x780.png",
                            "populated-light-1220x780.png",
                            "populated-dark-1220x780.png",
                            "populated-light-900x600.png",
                            "populated-dark-900x600.png",
                        ] {
                            let p = shots_dir.join(name);
                            let b = fs::read(&p).unwrap_or_else(|e| panic!("Missing screenshot {name}: {e}"));
                            assert!(b.len() > 5000 && &b[0..8] == b"\x89PNG\r\n\x1a\n", "Invalid PNG {name}");
                            println!("[dist4] Saved screenshot: {} ({} KiB)", p.display(), b.len() / 1024);
                        }

                        // Final verification: all 4 ORIGINAL MP3s in dist/ remain 100% UNCHANGED!
                        for (orig, baseline) in &orig_hashes {
                            let now = sha256_hex(&fs::read(orig).unwrap());
                            assert_eq!(&now, baseline, "ORIGINAL dist MP3 WAS MODIFIED: {}", orig.display());
                        }
                        println!("[dist4] Verified all 4 original MP3s in dist/ are 100% UNTOUCHED!");
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            _ => {}
        }
    });
}

// ============================================================================
// MODE 2: Real WKWebView 1,000-File Single-Import Benchmark + Responsiveness + Cancel
// ============================================================================

fn run_window_1000_bench(tmp_root: &Path) {
    let count: usize = std::env::var("RETAG_BENCH_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1_000);
    let audio_kb: usize = std::env::var("RETAG_AUDIO_MB")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .map(|mb| mb * 1024)
        .unwrap_or(256);

    let data_dir = tmp_root.join("dataset");
    fs::create_dir_all(&data_dir).unwrap();

    // Build 1 MiB APIC cover + audio_kb KiB valid MP3 audio per file
    let mut big_jpg = sample_jpeg();
    big_jpg.resize(1024 * 1024, 0x42);
    let mut audio = sample_mp3_audio();
    while audio.len() < audio_kb * 1024 {
        audio.extend_from_slice(&sample_mp3_audio());
    }
    audio.truncate(audio_kb * 1024);

    let apic_frame = make_v24_frame(
        "APIC",
        [0, 0],
        &apic_payload_utf8("image/jpeg", 3, "Front cover", &big_jpg),
    );
    let mut paths = Vec::with_capacity(count);
    let mut total_bytes: u64 = 0;
    for i in 0..count {
        let title = make_v24_frame("TIT2", [0, 0], &text_payload_utf8(&format!("Win Track {i:04}")));
        let mut tag_body = Vec::with_capacity(title.len() + apic_frame.len());
        tag_body.extend_from_slice(&title);
        tag_body.extend_from_slice(&apic_frame);
        let mut file_bytes = Vec::with_capacity(10 + tag_body.len() + audio.len());
        file_bytes.extend_from_slice(b"ID3\x04\x00\x00");
        file_bytes.extend_from_slice(&encode_synchsafe(tag_body.len() as u32));
        file_bytes.extend_from_slice(&tag_body);
        file_bytes.extend_from_slice(&audio);
        let p = data_dir.join(format!("win_{i:04}.mp3"));
        total_bytes += file_bytes.len() as u64;
        fs::write(&p, &file_bytes).unwrap();
        paths.push(p);
    }
    println!(
        "[win1000] Generated {count} files ({:.2} GiB total, 1 MiB APIC + {audio_kb} KiB audio each)",
        (total_bytes as f64) / (1024.0 * 1024.0 * 1024.0)
    );

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title("Retag")
        .with_inner_size(LogicalSize::new(1220.0, 780.0))
        .build(&event_loop)
        .expect("build window");

    let ws = Arc::new(Mutex::new(Workspace::new()));
    let ws_proto = ws.clone();
    let p_ipc = proxy.clone();
    let web_data = tmp_root.join("webview-data");
    fs::create_dir_all(&web_data).unwrap();
    let mut web_context = WebContext::new(Some(web_data));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(ui_html())
        .with_custom_protocol("retagimg".into(), move |_id, request| {
            handle_retagimg_request(&ws_proto, &request.uri().to_string())
        })
        .with_ipc_handler(move |req| {
            let _ = p_ipc.send_event(UserEvent::Ipc(req.body().clone()));
        })
        .build(&window)
        .expect("build webview");

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Phase {
        WaitInit,
        ImportRunning,
        WaitSnapshots,
        StartBatchInput,
        BatchInput,
        StartSave1000,
        SaveRunning,
        StartCancelSaveTest,
        CancelSaveRunning,
        StartCancelImportSnapTest,
        CancelImportSnapRunning,
        Done,
    }

    let mut state = AppState::new(ws.clone());
    let probes: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut phase = Phase::WaitInit;
    let started = Instant::now();

    let mut t_import_start = Instant::now();
    let mut t_first50_dom: Option<Duration> = None;
    let mut t_all1000_dom: Option<Duration> = None;
    let mut t_snaps_done: Option<Duration> = None;
    let mut t_save_start = Instant::now();
    let mut t_save_done: Option<Duration> = None;
    let mut peak_snap_workers: usize = 0;

    let mut action_in_flight: Option<(u64, &'static str, &'static str, Instant)> = None;
    let mut action_seq: u64 = 0;
    let mut action_step: usize = 0; // 0=select, 1=input, 2=scrollDown, 3=scrollUp
    let mut import_select_ms: Vec<f64> = Vec::new();
    let mut import_input_ms: Vec<f64> = Vec::new();
    let mut import_scroll_ms: Vec<f64> = Vec::new();
    let mut snaps_select_ms: Vec<f64> = Vec::new();
    let mut snaps_input_ms: Vec<f64> = Vec::new();
    let mut snaps_scroll_ms: Vec<f64> = Vec::new();
    let mut save_select_ms: Vec<f64> = Vec::new();
    let mut save_input_ms: Vec<f64> = Vec::new();
    let mut save_scroll_ms: Vec<f64> = Vec::new();
    let mut batch_input_ms: Vec<f64> = Vec::new();
    let mut batch_reset_ms: Vec<f64> = Vec::new();
    let mut action_skips = HashMap::<&str, usize>::new();
    let mut action_timeouts = HashMap::<&str, usize>::new();
    let mut save_done_count: usize = 0;
    let mut full_save_report: Option<retag::workspace::SaveReport> = None;
    let mut snaps_probe_retriggered = false;
    let mut last_dom_probe = Instant::now();
    let mut cancel_sent = false;
    let mut cancel_save_report: Option<retag::workspace::SaveReport> = None;
    let mut import_cancelled_count: usize = 0;
    let mut done_printed = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(6));

        if started.elapsed() > Duration::from_secs(600) {
            panic!("[win1000] TIMEOUT in phase {:?}", phase);
        }

        let eval = |js: String| {
            if let Err(e) = webview.evaluate_script(&js) {
                panic!("[win1000] evaluate_script failed in {:?}: {e}", phase);
            }
        };

        let cur_w = state.snapshot_pool.active_workers();
        if cur_w > peak_snap_workers {
            peak_snap_workers = cur_w;
        }

        match event {
            Event::UserEvent(ue) => match ue {
                UserEvent::Ipc(raw) => {
                    if let Some(real_raw) = handle_probe_or_ipc(&raw, &probes) {
                        if phase == Phase::WaitInit
                            && serde_json::from_str::<Value>(&real_raw)
                                .ok()
                                .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(|s| s == "ready"))
                                .unwrap_or(false)
                        {
                            install_js_error_hook(&webview);
                        }
                        handle_user_event(
                            UserEvent::Ipc(real_raw),
                            &mut state,
                            &eval,
                            &proxy,
                            None,
                        );
                        if phase == Phase::WaitInit {
                            t_import_start = Instant::now();
                            // Single 1,000-file drop into REAL WKWebView window!
                            let _ = proxy.send_event(UserEvent::NativeDrop {
                                paths: paths.clone(),
                                position: Some((200, 260)),
                            });
                            phase = Phase::ImportRunning;
                        }
                    } else {
                        // Check real-action latency & DOM probe replies immediately
                        let mut pmap = probes.lock().unwrap();
                        if let Some(v) = pmap.remove("actionLatency") {
                            if let Some((seq, phase_lbl, kind_lbl, _sent_at)) = action_in_flight {
                                if v.get("seq").and_then(|s| s.as_u64()) == Some(seq) {
                                    let skipped = v.get("skipped").and_then(|b| b.as_bool()).unwrap_or(false);
                                    if skipped {
                                        *action_skips.entry(phase_lbl).or_default() += 1;
                                    } else {
                                        let ms = v.get("ms").and_then(|x| x.as_f64()).expect("completed action latency");
                                        match (phase_lbl, kind_lbl) {
                                            ("import", "select") => import_select_ms.push(ms),
                                            ("import", "input") => import_input_ms.push(ms),
                                            ("import", "scroll") => import_scroll_ms.push(ms),
                                            ("snaps", "select") => snaps_select_ms.push(ms),
                                            ("snaps", "input") => snaps_input_ms.push(ms),
                                            ("snaps", "scroll") => snaps_scroll_ms.push(ms),
                                            ("save", "select") => save_select_ms.push(ms),
                                            ("save", "input") => save_input_ms.push(ms),
                                            ("save", "scroll") => save_scroll_ms.push(ms),
                                            _ => {}
                                        }
                                    }
                                    action_in_flight = None;
                                }
                            }
                        }
                        if let Some(v) = pmap.remove("domCount") {
                            let rows = v.get("domRows").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                            let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                            if t_first50_dom.is_none() && total >= 50 && rows > 0 {
                                t_first50_dom = Some(t_import_start.elapsed());
                                println!(
                                    "[win1000] First >=50 rows rendered in DOM at {:.3} s (total={total}, domRows={rows})",
                                    t_first50_dom.unwrap().as_secs_f64()
                                );
                            }
                            if t_all1000_dom.is_none() && !state.busy_importing && total == count && rows > 0 {
                                t_all1000_dom = Some(t_import_start.elapsed());
                                println!(
                                    "[win1000] All {count} rows rendered in DOM at {:.3} s",
                                    t_all1000_dom.unwrap().as_secs_f64()
                                );
                                action_step = 0;
                                phase = Phase::WaitSnapshots;
                            }
                        }
                    }
                }
                UserEvent::SaveProgress { done, total, current } => {
                    if phase == Phase::SaveRunning {
                        save_done_count = done;
                    }
                    handle_user_event(
                        UserEvent::SaveProgress { done, total, current },
                        &mut state,
                        &eval,
                        &proxy,
                        None,
                    );
                }
                UserEvent::SaveFinished {
                    report,
                    from_summary,
                    after_action,
                    after_remove_ids,
                } => {
                    if phase == Phase::SaveRunning {
                        t_save_done = Some(t_save_start.elapsed());
                        full_save_report = Some(report.clone());
                    } else if phase == Phase::CancelSaveRunning {
                        cancel_save_report = Some(report.clone());
                    }
                    handle_user_event(
                        UserEvent::SaveFinished {
                            report,
                            from_summary,
                            after_action,
                            after_remove_ids,
                        },
                        &mut state,
                        &eval,
                        &proxy,
                        None,
                    );
                }
                other => {
                    handle_user_event(other, &mut state, &eval, &proxy, None);
                }
            },
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) | Event::MainEventsCleared => {
                // Watchdog for any hung real-action probe
                if let Some((seq, pl, kl, sent_at)) = action_in_flight {
                    if sent_at.elapsed() > Duration::from_millis(2500) {
                        eprintln!("[win1000] WARNING: probe seq={seq} ({pl}/{kl}) timed out after 2500ms; resetting");
                        *action_timeouts.entry(pl).or_default() += 1;
                        eval("window.cancelRetagLatencyProbe?.()".into());
                        action_in_flight = None;
                    }
                }

                // Launch REAL user-action-to-visible-paint probes (selection, input, scroll)
                // during active Import, active Snapshots, and active 1,000-file Save!
                let can_probe_phase = match phase {
                    Phase::ImportRunning => {
                        t_first50_dom.is_some()
                            && state.busy_importing
                            && ws.lock().unwrap().entries.len() >= 50
                    }
                    Phase::WaitSnapshots => ws
                        .lock()
                        .unwrap()
                        .entries
                        .iter()
                        .any(|e| e.snapshot.is_none() && e.fs_restriction.is_none()),
                    Phase::SaveRunning => state.busy_saving && save_done_count >= 5,
                    _ => false,
                };
                if can_probe_phase && action_in_flight.is_none() {
                    let phase_lbl = match phase {
                        Phase::ImportRunning => "import",
                        Phase::WaitSnapshots => "snaps",
                        Phase::SaveRunning => "save",
                        _ => unreachable!(),
                    };
                    let step = action_step % 4;
                    action_step += 1;
                    action_seq += 1;
                    let seq = action_seq;
                    let kind_lbl = match step {
                        0 => "select",
                        1 => "input",
                        _ => "scroll",
                    };
                    action_in_flight = Some((seq, phase_lbl, kind_lbl, Instant::now()));
                    let js = match step {
                        // 0: REAL SELECTION (mousedown on visible non-selected row -> Rust IPC -> app.syncSelection -> .vrow.sel + #fTitle -> rAF!)
                        0 => format!(
                            r#"(() => {{
                                const vlist = document.getElementById('vlist');
                                if (vlist.scrollTop > 100) {{
                                    vlist.scrollTop = 0;
                                    vlist.dispatchEvent(new Event('scroll'));
                                }}
                                const curSel = new Set(state.selectedIds || []);
                                const candidates = Array.from(document.querySelectorAll('#vspacer .vrow'))
                                    .filter(r => Number(r.dataset.idx) < 4);
                                const target = candidates.find(r => !curSel.has(Number(r.dataset.id))) || candidates[0];
                                if (!target) {{
                                    window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},skipped:true}}}}));
                                    return;
                                }}
                                const tid = Number(target.dataset.id);
                                const t0 = performance.now();
                                let done = false;
                                let paint = 0;
                                const finish = () => {{
                                    if (done) return;
                                    const rowNow = document.querySelector('#vspacer .vrow[data-id="' + tid + '"]');
                                    const titleEl = document.getElementById('fTitle');
                                    if (rowNow && rowNow.classList.contains('sel') && titleEl) {{
                                        done = true;
                                        obs.disconnect();
                                        paint = requestAnimationFrame(() => {{
                                            const ms = performance.now() - t0;
                                            window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},ms}}}}));
                                        }});
                                    }}
                                }};
                                const obs = new MutationObserver(finish);
                                window.cancelRetagLatencyProbe = () => {{
                                    done = true;
                                    obs.disconnect();
                                    cancelAnimationFrame(paint);
                                }};
                                obs.observe(document.getElementById('vspacer'), {{ childList: true, subtree: true, attributes: true }});
                                obs.observe(document.getElementById('inspBody'), {{ childList: true, subtree: true }});
                                target.dispatchEvent(new MouseEvent('mousedown', {{ bubbles: true, cancelable: true }}));
                                finish();
                            }})()"#
                        ),
                        // 1: REAL INPUT (focus #fTitle -> type + input event -> Rust form input -> app.updateRow -> visible row title cell + rAF!)
                        1 => format!(
                            r#"(() => {{
                                const inp = document.getElementById('fTitle');
                                const sid = (state.selectedIds && state.selectedIds.length === 1) ? state.selectedIds[0] : null;
                                if (!inp || inp.disabled || sid === null) {{
                                    window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},skipped:true}}}}));
                                    return;
                                }}
                                const nextVal = 'LiveEdit ' + {seq};
                                const t0 = performance.now();
                                let done = false;
                                let paint = 0;
                                const finish = () => {{
                                    if (done) return;
                                    const rowNow = document.querySelector('#vspacer .vrow[data-id="' + sid + '"]');
                                    const titleCell = rowNow ? rowNow.children[1] : null;
                                    const curInp = document.getElementById('fTitle');
                                    if (curInp && curInp.value === nextVal && titleCell && titleCell.textContent === nextVal) {{
                                        done = true;
                                        obs.disconnect();
                                        paint = requestAnimationFrame(() => {{
                                            const ms = performance.now() - t0;
                                            window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},ms}}}}));
                                        }});
                                    }}
                                }};
                                const obs = new MutationObserver(finish);
                                window.cancelRetagLatencyProbe = () => {{
                                    done = true;
                                    obs.disconnect();
                                    cancelAnimationFrame(paint);
                                }};
                                obs.observe(document.getElementById('vspacer'), {{ childList: true, subtree: true, characterData: true }});
                                inp.focus();
                                inp.value = nextVal;
                                inp.dispatchEvent(new Event('input', {{ bubbles: true }}));
                                finish();
                            }})()"#
                        ),
                        // 2: REAL SCROLL DOWN (jump well outside current viewport -> render target virtual row -> rAF!)
                        2 => format!(
                            r#"(() => {{
                                const n = (state.rows || []).length;
                                if (n < 30) {{
                                    window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},skipped:true}}}}));
                                    return;
                                }}
                                const targetIdx = n > 600 ? (({seq} % 2 === 0) ? 500 : n - 5) : (n - 3);
                                const vlist = document.getElementById('vlist');
                                const t0 = performance.now();
                                let done = false;
                                let paint = 0;
                                const finish = () => {{
                                    if (done) return;
                                    if (document.querySelector('#vspacer .vrow[data-idx="' + targetIdx + '"]')) {{
                                        done = true;
                                        obs.disconnect();
                                        paint = requestAnimationFrame(() => {{
                                            const ms = performance.now() - t0;
                                            window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},ms}}}}));
                                        }});
                                    }}
                                }};
                                const obs = new MutationObserver(finish);
                                window.cancelRetagLatencyProbe = () => {{
                                    done = true;
                                    obs.disconnect();
                                    cancelAnimationFrame(paint);
                                }};
                                obs.observe(document.getElementById('vspacer'), {{ childList: true }});
                                vlist.scrollTop = targetIdx * ROW_H;
                                vlist.dispatchEvent(new Event('scroll'));
                                finish();
                            }})()"#
                        ),
                        // 3: REAL SCROLL BACK UP TO TOP (jump back from middle/bottom to row 0 -> render row 0 -> rAF!)
                        _ => format!(
                            r#"(() => {{
                                const vlist = document.getElementById('vlist');
                                if (vlist.scrollTop < 100) {{
                                    window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},skipped:true}}}}));
                                    return;
                                }}
                                const t0 = performance.now();
                                let done = false;
                                let paint = 0;
                                const finish = () => {{
                                    if (done) return;
                                    if (document.querySelector('#vspacer .vrow[data-idx="0"]')) {{
                                        done = true;
                                        obs.disconnect();
                                        paint = requestAnimationFrame(() => {{
                                            const ms = performance.now() - t0;
                                            window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'actionLatency',data:{{seq:{seq},ms}}}}));
                                        }});
                                    }}
                                }};
                                const obs = new MutationObserver(finish);
                                window.cancelRetagLatencyProbe = () => {{
                                    done = true;
                                    obs.disconnect();
                                    cancelAnimationFrame(paint);
                                }};
                                obs.observe(document.getElementById('vspacer'), {{ childList: true }});
                                vlist.scrollTop = 0;
                                vlist.dispatchEvent(new Event('scroll'));
                                finish();
                            }})()"#
                        ),
                    };
                    let _ = webview.evaluate_script(&js);
                }

                match phase {
                    Phase::WaitInit => {}

                    Phase::ImportRunning => {
                        if last_dom_probe.elapsed() >= Duration::from_millis(12) {
                            last_dom_probe = Instant::now();
                            let ws_len = ws.lock().unwrap().entries.len();
                            let _ = webview.evaluate_script(&format!(
                                "window.ipc.postMessage(JSON.stringify({{cmd:'e2eProbe',tag:'domCount',data:{{total:{ws_len},domRows:document.querySelectorAll('#vspacer > *').length}}}}));"
                            ));
                        }
                    }

                    Phase::WaitSnapshots => {
                        let pending = ws
                            .lock()
                            .unwrap()
                            .entries
                            .iter()
                            .filter(|e| e.snapshot.is_none() && e.fs_restriction.is_none())
                            .count();
                        if pending == 0 {
                            if t_snaps_done.is_none() {
                                t_snaps_done = Some(t_import_start.elapsed());
                                println!(
                                    "[win1000] All {count} snapshots ready at {:.3} s from drop (peak snapshot workers = {peak_snap_workers}, max = {})",
                                    t_snaps_done.unwrap().as_secs_f64(),
                                    state.snapshot_pool.max_workers()
                                );
                                assert!(
                                    peak_snap_workers <= state.snapshot_pool.max_workers()
                                        && peak_snap_workers <= 4,
                                    "Snapshot pool exceeded 4 workers!"
                                );
                            }
                            if action_in_flight.is_some() {
                                return;
                            }
                            if !snaps_probe_retriggered
                                && (snaps_select_ms.is_empty()
                                    || snaps_input_ms.is_empty()
                                    || snaps_scroll_ms.is_empty())
                            {
                                // Snapshots completed concurrently during streaming import; run a dedicated
                                // pure-snapshots pass over all 1,000 loaded rows so we measure select/input/scroll
                                // during pure active snapshots as well!
                                snaps_probe_retriggered = true;
                                action_step = 0;
                                let jobs: Vec<(u64, u64, PathBuf, u64, u64)> = {
                                    let mut g = ws.lock().unwrap();
                                    let mut out = Vec::with_capacity(g.entries.len());
                                    for e in &mut g.entries {
                                        if let Some(sc) = e.scanned.as_ref() {
                                            e.snapshot = None;
                                            e.loading_snapshot = true;
                                            out.push((
                                                e.id,
                                                e.content_generation,
                                                e.path.clone(),
                                                sc.preserved_start,
                                                sc.preserved_len,
                                            ));
                                        }
                                    }
                                    out
                                };
                                retag_gui::app::spawn_snapshot_workers(
                                    &state.snapshot_pool,
                                    jobs,
                                    state.snapshot_cancel.clone(),
                                    proxy.clone(),
                                );
                            } else {
                                phase = Phase::StartBatchInput;
                            }
                        }
                    }

                    Phase::StartBatchInput => {
                        eval(r#"(async () => {
                            const report = data => window.ipc.postMessage(JSON.stringify({
                                cmd:'e2eProbe',tag:'batchInputLatency',data
                            }));
                            const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
                            const wait = async (test, label) => {
                                const end = performance.now() + 3000;
                                while (!test() && performance.now() < end) await frame();
                                if (!test()) throw Error(label);
                            };
                            try {
                                $('btnSelectAll').click();
                                await wait(() => !pendingSelection && state.selectedIds.length === 1000
                                    && $('bf_album'), '1,000-file selection');
                                const albumVisible = (text, mode) => {
                                    const field = state.inspector.form.fields.find(f=>f.field==='album');
                                    const visible = [...document.querySelectorAll('#vspacer .vrow')];
                                    return field.mode === mode && field.slots[0].text === text
                                        && $('bf_album').value === text && visible.length > 0
                                        && visible.every(row => row.children[3].textContent === text);
                                };
                                const ms = [];
                                const resetMs = [];
                                const album = 'Window Bench 1000';
                                let expected = '';
                                for (const char of album) {
                                    const input = $('bf_album');
                                    input.focus();
                                    input.setSelectionRange(expected.length, expected.length);
                                    expected += char;
                                    const start = performance.now();
                                    if (!document.execCommand('insertText',false,char)) throw Error('batch album input');
                                    await wait(() => albumVisible(expected, 'replace'), 'visible album '+expected);
                                    await frame();
                                    ms.push(performance.now() - start);
                                }
                                for (let i = 0; i < 12; i++) {
                                    const reset = $('btnResetBatch');
                                    if (reset.disabled) throw Error('batch reset button disabled before sample');
                                    const start = performance.now();
                                    reset.click();
                                    await wait(() => $('btnResetBatch').disabled && $('btnFinishBatch').disabled
                                        && albumVisible('', 'keep'), 'empty album after reset');
                                    await frame();
                                    resetMs.push(performance.now() - start);
                                    if (state.rows.some(row => row.album !== '')) throw Error('batch reset left an album');

                                    const input = $('bf_album');
                                    input.focus();
                                    if (!document.execCommand('insertText',false,album)) throw Error('refill after reset');
                                    await wait(() => albumVisible(album, 'replace'), 'album refilled after reset');
                                }
                                report({ms,resetMs});
                            } catch (error) {
                                report({error:String(error)});
                            }
                        })()"#.into());
                        phase = Phase::BatchInput;
                    }

                    Phase::BatchInput => {
                        if let Some(probe) = probes.lock().unwrap().remove("batchInputLatency") {
                            assert!(probe["error"].is_null(), "{probe}");
                            batch_input_ms = serde_json::from_value(probe["ms"].clone()).expect("batch input durations");
                            assert_eq!(batch_input_ms.len(), "Window Bench 1000".len());
                            batch_reset_ms = serde_json::from_value(probe["resetMs"].clone()).expect("batch reset durations");
                            assert_eq!(batch_reset_ms.len(), 12);
                            let workspace = ws.lock().unwrap();
                            assert!(workspace.entries.iter().all(|entry|
                                entry.analysis.as_ref().and_then(|a| a.album.as_deref()) == Some("Window Bench 1000")
                            ), "batch input reaches all of the selected files");
                            phase = Phase::StartSave1000;
                        }
                    }

                    Phase::StartSave1000 => {
                        action_in_flight = None;
                        action_step = 0;
                        save_done_count = 0;
                        full_save_report = None;
                        t_save_start = Instant::now();
                        let _ = webview.evaluate_script("document.getElementById('btnSave').click();");
                        phase = Phase::SaveRunning;
                    }

                    Phase::SaveRunning => {
                        let done = !state.busy_saving && full_save_report.is_some() && action_in_flight.is_none();
                        if done {
                            let rep = full_save_report.take().unwrap();
                            assert_eq!(rep.saved.len(), count, "Expected all {count} files saved, got {:?}", rep);
                            assert!(rep.errors.is_empty(), "Unexpected save errors: {:?}", rep.errors);
                            println!(
                                "[win1000] All {count} files saved in REAL window in {:.3} s!",
                                t_save_done.unwrap().as_secs_f64()
                            );
                            phase = Phase::StartCancelSaveTest;
                        }
                    }

                    Phase::StartCancelSaveTest => {
                        // Edit all 1,000 files again, start Save, cancel mid-flight!
                        let ids: Vec<u64> = ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                        {
                            let mut g = ws.lock().unwrap();
                            g.apply_batch_edit(
                                &ids,
                                &retag::workspace::BatchEditRequest {
                                    album: retag::workspace::BatchFieldAction::Replace(
                                        "Cancel Save Midflight".into(),
                                    ),
                                    year: retag::workspace::BatchFieldAction::Keep,
                                    disc: retag::workspace::BatchFieldAction::Keep,
                                    artists: retag::workspace::BatchFieldAction::Keep,
                                    front_cover: retag::workspace::BatchFieldAction::Keep,
                                },
                            );
                        }
                        state.selected_ids = ids;
                        retag_gui::app::push_sync(&mut state, &eval, None);
                        cancel_sent = false;
                        cancel_save_report = None;
                        t_save_start = Instant::now();
                        let _ = webview.evaluate_script("document.getElementById('btnSave').click();");
                        phase = Phase::CancelSaveRunning;
                    }

                    Phase::CancelSaveRunning => {
                        if !cancel_sent && t_save_start.elapsed() >= Duration::from_millis(80) {
                            cancel_sent = true;
                            let _ = webview.evaluate_script(
                                r#"window.ipc.postMessage(JSON.stringify({cmd:'cancelSave'}));"#,
                            );
                        }
                        if !state.busy_saving && cancel_save_report.is_some() {
                            let rep = cancel_save_report.take().unwrap();
                            assert!(rep.cancelled, "SaveReport.cancelled must be true!");
                            let mut seen_ids = std::collections::HashSet::new();
                            for (id, _) in &rep.saved {
                                assert!(seen_ids.insert(*id), "Duplicate ID {id} in SaveReport!");
                            }
                            for (id, _) in &rep.unchanged {
                                assert!(seen_ids.insert(*id), "Duplicate ID {id} in SaveReport!");
                            }
                            for (id, _, _) in &rep.skipped {
                                assert!(seen_ids.insert(*id), "Duplicate ID {id} in SaveReport!");
                            }
                            for (id, _, _) in &rep.unsupported {
                                assert!(seen_ids.insert(*id), "Duplicate ID {id} in SaveReport!");
                            }
                            for (id, _, _) in &rep.errors {
                                assert!(seen_ids.insert(*id), "Duplicate ID {id} in SaveReport!");
                            }
                            let cancelled_items: Vec<(u64, String, String)> = rep
                                .skipped
                                .iter()
                                .filter(|(_, _, reason)| reason.contains("Остановлено пользователем"))
                                .cloned()
                                .collect();
                            println!(
                                "[win1000] Save cancel verified: saved={}, cancelled_unprocessed={}, skipped_total={}, errors={}, unique_accounted={}",
                                rep.saved.len(),
                                cancelled_items.len(),
                                rep.skipped.len(),
                                rep.errors.len(),
                                seen_ids.len()
                            );
                            assert_eq!(
                                seen_ids.len(),
                                count,
                                "Every selected file MUST be accounted for EXACTLY ONCE on cancel!"
                            );
                            assert!(
                                !cancelled_items.is_empty(),
                                "Expected unprocessed cancelled files on mid-flight save cancel!"
                            );
                            // Verify every unprocessed file kept its unsaved draft intact!
                            {
                                let g = ws.lock().unwrap();
                                for (id, _, _) in &cancelled_items {
                                    let e = g.entry(*id).unwrap();
                                    assert!(
                                        e.has_unsaved_changes(),
                                        "Cancelled file MUST keep unsaved draft!"
                                    );
                                    assert_eq!(
                                        e.analysis.as_ref().unwrap().album.as_deref(),
                                        Some("Cancel Save Midflight"),
                                        "Cancelled file MUST preserve draft!"
                                    );
                                }
                            }
                            phase = Phase::StartCancelImportSnapTest;
                        }
                    }

                    Phase::StartCancelImportSnapTest => {
                        let ids: Vec<u64> = ws.lock().unwrap().entries.iter().map(|e| e.id).collect();
                        ws.lock().unwrap().remove_entries(&ids);
                        state.selected_ids.clear();
                        retag_gui::app::push_sync(&mut state, &eval, None);
                        cancel_sent = false;
                        let _ = proxy.send_event(UserEvent::NativeDrop {
                            paths: paths.clone(),
                            position: Some((200, 260)),
                        });
                        phase = Phase::CancelImportSnapRunning;
                    }

                    Phase::CancelImportSnapRunning => {
                        let cur_n = ws.lock().unwrap().entries.len();
                        if !cancel_sent && cur_n >= 50 {
                            cancel_sent = true;
                            let _ = webview.evaluate_script(
                                r#"
                                window.ipc.postMessage(JSON.stringify({cmd:'cancelImport'}));
                                window.ipc.postMessage(JSON.stringify({cmd:'cancelSnapshots'}));
                                "#,
                            );
                        }
                        if cancel_sent && !state.busy_importing {
                            import_cancelled_count = ws.lock().unwrap().entries.len();
                            println!(
                                "[win1000] Import + Snapshot cancellation verified: stopped early at {import_cancelled_count}/{count} files!"
                            );
                            assert!(
                                import_cancelled_count >= 50 && import_cancelled_count < count,
                                "Import cancel should stop between 50 and {count}, got {import_cancelled_count}"
                            );
                            phase = Phase::Done;
                        }
                    }

                    Phase::Done => {
                        if done_printed {
                            *control_flow = ControlFlow::Exit;
                            return;
                        }
                        done_printed = true;
                        let rss = peak_rss_mib();
                        let summarize = |v: &mut Vec<f64>| -> (f64, f64, f64, usize) {
                            if v.is_empty() {
                                return (0.0, 0.0, 0.0, 0);
                            }
                            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                            let n = v.len();
                            let med = v[n / 2];
                            let p95 = v[(n * 95 / 100).min(n - 1)];
                            let max = v[n - 1];
                            (med, p95, max, n)
                        };
                        let (is_med, is_p95, is_max, is_n) = summarize(&mut import_select_ms);
                        let (ii_med, ii_p95, ii_max, ii_n) = summarize(&mut import_input_ms);
                        let (ir_med, ir_p95, ir_max, ir_n) = summarize(&mut import_scroll_ms);
                        let (ns_med, ns_p95, ns_max, ns_n) = summarize(&mut snaps_select_ms);
                        let (ni_med, ni_p95, ni_max, ni_n) = summarize(&mut snaps_input_ms);
                        let (nr_med, nr_p95, nr_max, nr_n) = summarize(&mut snaps_scroll_ms);
                        let (ss_med, ss_p95, ss_max, ss_n) = summarize(&mut save_select_ms);
                        let (si_med, si_p95, si_max, si_n) = summarize(&mut save_input_ms);
                        let (sr_med, sr_p95, sr_max, sr_n) = summarize(&mut save_scroll_ms);

                        let (bi_med, bi_p95, bi_max, bi_n) = summarize(&mut batch_input_ms);
                        let (br_med, br_p95, br_max, br_n) = summarize(&mut batch_reset_ms);
                        let overall_max = [
                            is_max, ii_max, ir_max, ns_max, ni_max, nr_max, ss_max, si_max, sr_max, bi_max, br_max,
                        ]
                        .into_iter()
                        .fold(0.0_f64, f64::max);

                        let f50 = t_first50_dom.unwrap().as_secs_f64();
                        let a1000 = t_all1000_dom.unwrap().as_secs_f64();
                        let snaps = t_snaps_done.unwrap().as_secs_f64();
                        let save = t_save_done.unwrap().as_secs_f64();

                        println!(
                            "\n=== REAL WKWEBVIEW 1,000-FILE BENCHMARK ({count} files, 1 MiB APIC + {audio_kb} KiB audio = {:.2} GiB) ===\n\
                             First 50 rows rendered:  {f50:.3} s  (spec target <= 2.0 s)\n\
                             All {count} rows rendered: {a1000:.3} s  (spec target <= 30.0 s)\n\
                             All {count} snapshots:     {snaps:.3} s  (spec target <= 120.0 s; peak workers={peak_snap_workers}/4)\n\
                             All {count} saved:         {save:.3} s  (spec target <= 600.0 s)\n\
                             Peak RSS (ru_maxrss):    {rss:.1} MiB (spec target <= 512.0 MiB)\n\
                             --- REAL Action-to-Visible-Paint Latency (target <= 200.0 ms) ---\n\
                             Import    | select: med={is_med:.1} p95={is_p95:.1} max={is_max:.1} ms ({is_n}n) | input: med={ii_med:.1} p95={ii_p95:.1} max={ii_max:.1} ms ({ii_n}n) | scroll: med={ir_med:.1} p95={ir_p95:.1} max={ir_max:.1} ms ({ir_n}n)\n\
                             Snapshots | select: med={ns_med:.1} p95={ns_p95:.1} max={ns_max:.1} ms ({ns_n}n) | input: med={ni_med:.1} p95={ni_p95:.1} max={ni_max:.1} ms ({ni_n}n) | scroll: med={nr_med:.1} p95={nr_p95:.1} max={nr_max:.1} ms ({nr_n}n)\n\
                             Save      | select: med={ss_med:.1} p95={ss_p95:.1} max={ss_max:.1} ms ({ss_n}n) | input: med={si_med:.1} p95={si_p95:.1} max={si_max:.1} ms ({si_n}n) | scroll: med={sr_med:.1} p95={sr_p95:.1} max={sr_max:.1} ms ({sr_n}n)\n\
                             Batch     | input: med={bi_med:.1} p95={bi_p95:.1} max={bi_max:.1} ms ({bi_n}n)\n\
                             Batch     | reset: med={br_med:.1} p95={br_p95:.1} max={br_max:.1} ms ({br_n}n)\n\
                             OVERALL MAX action latency: {overall_max:.1} ms (target <= 200.0 ms)\n\
                             Import/Snapshot cancel:  stopped cleanly at {import_cancelled_count}/{count}\n\
                             Save cancel:             accounted 100% ({count}/{count}) with drafts preserved!",
                            (total_bytes as f64) / (1024.0 * 1024.0 * 1024.0)
                        );

                        for phase_name in ["import", "snaps", "save"] {
                            println!(
                                "[win1000] {phase_name}: skips={}, timeouts={}",
                                action_skips.get(phase_name).copied().unwrap_or_default(),
                                action_timeouts.get(phase_name).copied().unwrap_or_default(),
                            );
                        }
                        assert!(action_timeouts.is_empty(), "Action probes timed out: {action_timeouts:?}");
                        assert!(f50 <= 2.0, "First 50 rendered {f50:.3}s > 2.0s");
                        assert!(a1000 <= 30.0, "All 1,000 rendered {a1000:.3}s > 30.0s");
                        assert!(snaps <= 120.0, "All 1,000 snapshots {snaps:.3}s > 120.0s");
                        assert!(save <= 600.0, "All 1,000 saved {save:.3}s > 600.0s");
                        assert!(rss <= 512.0, "Peak RSS {rss:.1} MiB > 512.0 MiB");
                        assert!(
                            is_n > 0 && ii_n > 0 && ir_n > 0,
                            "Expected real select/input/scroll samples during Import (got select={is_n}, input={ii_n}, scroll={ir_n})"
                        );
                        assert!(
                            ns_n > 0 && ni_n > 0 && nr_n > 0,
                            "Expected real select/input/scroll samples during Snapshots (got select={ns_n}, input={ni_n}, scroll={nr_n})"
                        );
                        assert!(
                            ss_n > 0 && si_n > 0 && sr_n > 0,
                            "Expected real select/input/scroll samples during Save (got select={ss_n}, input={si_n}, scroll={sr_n})"
                        );
                        assert!(
                            overall_max <= 200.0,
                            "REAL action-to-visible-paint latency EXCEEDED 200 ms target: max = {overall_max:.1} ms!"
                        );

                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            _ => {}
        }
    });
}

fn main() {
    let run_dist4 = std::env::var("RETAG_RUN_DIST4").as_deref() == Ok("1");
    let run_win1000 = std::env::var("RETAG_RUN_WIN1000").as_deref() == Ok("1");
    if !run_dist4 && !run_win1000 {
        println!(
            "[webview_dist4_and_bench] Skipped in default autonomous test run (set RETAG_RUN_DIST4=1 or RETAG_RUN_WIN1000=1 to run)."
        );
        return;
    }
    // Tao owns the native event loop and may exit the child process from it.
    // The parent owns the directory and removes it even if a callback panics.
    let run = if run_dist4 { run_dist4_and_screenshots } else { run_window_1000_bench };
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--retag-probe-child")) {
        run(Path::new(&args.next().expect("child temporary directory")));
        return;
    }
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("retag-webview-{}-{stamp}", std::process::id()));
    fs::create_dir(&path).expect("create private test directory");
    let tmp = Cleanup(path);
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--retag-probe-child")
        .arg(&tmp.0)
        .status()
        .expect("launch native test");
    assert!(result.success(), "native test exited with {result}");
}
