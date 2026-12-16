//! Retag desktop application core loop, IPC dispatch, native Finder drag-and-drop,
//! and non-blocking off-mutex workers (import, snapshots, unified save, reload, inspector).

use crate::ipc::*;
use retag::fs_macos::{
    FileSnapshot, FsRestriction, compute_file_snapshot, has_mp3_extension,
    lstat_no_materialize, open_readonly_guarded,
};
use retag::model::*;
use retag::tags::id3v2::undo_unsync;
use retag::workspace::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::http::{Response, header::CONTENT_TYPE};
use wry::{DragDropEvent, WebContext, WebViewBuilder};

const UI: &str = include_str!("ui.html");
const LOGO_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/logo-96.png"));

pub fn ui_html() -> String {
    UI.replace(
        "__APP_LOGO__",
        &format!("data:image/png;base64,{}", base64_encode(LOGO_PNG)),
    )
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

pub fn url_decode_seg(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn webview_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    let base = std::env::home_dir()
        .map(|h| h.join("Library/Caches"))
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(target_os = "macos"))]
    let base = std::env::temp_dir();
    base.join("Retag").join("WebView")
}

#[derive(Debug)]
pub enum UserEvent {
    Ipc(String),
    Menu(String),
    DragVisual {
        active: bool,
        over_list: bool,
    },
    NativeDrop {
        paths: Vec<PathBuf>,
        position: Option<(i32, i32)>,
    },
    ImportProgress {
        done: usize,
        total: usize,
    },
    AddChunk {
        staged: Vec<StagedEntryData>,
    },
    AddFinished {
        report: AddReport,
        remaining_staged: Vec<StagedEntryData>,
        cancelled: bool,
    },
    SnapshotDone {
        id: u64,
        generation: u64,
        result: Result<FileSnapshot, FsRestriction>,
    },
    SaveProgress {
        done: usize,
        total: usize,
        current: String,
    },
    SaveNeedsReconfirm {
        message: String,
    },
    FullClearSnapshotsReady {
        orig_frozen: FrozenSavePlan,
        from_summary: bool,
        after_action: Option<String>,
        after_remove_ids: Option<Vec<u64>>,
        cancelled: bool,
    },
    SaveFinished {
        report: SaveReport,
        from_summary: bool,
        after_action: Option<String>,
        after_remove_ids: Option<Vec<u64>>,
    },
    ReloadFinished {
        reapply_edits: bool,
        /// `(file_id, reload_req_seq, expected_content_gen, expected_draft_ver, disk_result)`
        results: Vec<(
            u64,
            u64,
            u64,
            u64,
            Result<(retag::fs_macos::FileStat, retag::tags::ScannedFile, FileSnapshot), FsRestriction>,
        )>,
    },
    CoverLoaded {
        req_seq: u64,
        /// `(file_id, expected_content_gen, expected_draft_ver)`
        targets: Vec<(u64, u64, u64)>,
        result: Result<NewPictureData, String>,
    },
    InspectReady {
        req_id: u64,
        file_id: u64,
        content_generation: u64,
        result: Result<FileDiskInspection, String>,
    },
    RawPageReady {
        inspection_id: u64,
        req_id: u64,
        file_id: u64,
        content_generation: u64,
        result: Result<RawPageResult, String>,
    },
    ForceQuit,
}

type SnapshotJob = (u64, u64, PathBuf, u64, u64, Arc<AtomicBool>);

/// Bounded shared background pool for SHA-256 snapshots (Task 02 §3.2):
/// guarantees at most `available_parallelism().clamp(1, 4)` worker threads total even when
/// 20 streaming 50-file import chunks arrive back-to-back!
#[derive(Clone)]
pub struct SnapshotPool {
    queue: Arc<(Mutex<VecDeque<SnapshotJob>>, Condvar)>,
    active_workers: Arc<AtomicUsize>,
    max_workers: usize,
}

impl Default for SnapshotPool {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotPool {
    pub fn new() -> Self {
        let max_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        Self {
            queue: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())),
            active_workers: Arc::new(AtomicUsize::new(0)),
            max_workers,
        }
    }

    pub fn active_workers(&self) -> usize {
        self.active_workers.load(Ordering::Acquire)
    }

    pub fn max_workers(&self) -> usize {
        self.max_workers
    }

    pub fn clear_pending(&self) {
        let (lock, cvar) = &*self.queue;
        lock.lock().unwrap().clear();
        cvar.notify_all();
    }

    pub fn enqueue(
        &self,
        jobs: Vec<(u64, u64, PathBuf, u64, u64)>,
        cancel: Arc<AtomicBool>,
        proxy: EventLoopProxy<UserEvent>,
    ) {
        if jobs.is_empty() || cancel.load(Ordering::Relaxed) {
            return;
        }
        {
            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap();
            for (id, generation, path, pres_start, pres_len) in jobs {
                q.push_back((id, generation, path, pres_start, pres_len, cancel.clone()));
            }
            cvar.notify_all();
        }

        // Spawn workers lazily up to `self.max_workers` total!
        loop {
            let cur = self.active_workers.load(Ordering::Acquire);
            if cur >= self.max_workers {
                break;
            }
            if self
                .active_workers
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let q_arc = self.queue.clone();
                let active = self.active_workers.clone();
                let proxy_bg = proxy.clone();
                std::thread::spawn(move || {
                    let (lock, cvar) = &*q_arc;
                    loop {
                        let job_opt = {
                            let mut q = lock.lock().unwrap();
                            if let Some(j) = q.pop_front() {
                                Some(j)
                            } else {
                                // Wait briefly for adjacent 50-file streaming chunks, then retire thread cleanly!
                                let (mut q2, _) = cvar
                                    .wait_timeout(q, std::time::Duration::from_millis(250))
                                    .unwrap();
                                q2.pop_front()
                            }
                        };
                        let Some((id, generation, path, pres_start, pres_len, cancel_bg)) = job_opt
                        else {
                            break;
                        };
                        if cancel_bg.load(Ordering::Relaxed) {
                            continue;
                        }
                        let res =
                            compute_file_snapshot(&path, pres_start, pres_len, Some(&cancel_bg));
                        if cancel_bg.load(Ordering::Relaxed) {
                            continue;
                        }
                        let _ = proxy_bg.send_event(UserEvent::SnapshotDone {
                            id,
                            generation,
                            result: res,
                        });
                    }
                    active.fetch_sub(1, Ordering::AcqRel);
                });
            }
        }
    }
}

/// Server-side one-time confirmation bound to an exact `FrozenSavePlan`.
pub struct PendingFullClear {
    pub token: String,
    pub frozen: FrozenSavePlan,
    pub from_summary: bool,
    pub after_action: Option<String>,
    pub after_remove_ids: Option<Vec<u64>>,
}

pub struct AppState {
    pub ws: Arc<Mutex<Workspace>>,
    pub selected_ids: Vec<u64>,
    selection_request: u64,
    pub summary_open: bool,
    pub summary_for_save: bool,
    pub summary_fixed_ids: Vec<u64>,
    pub summary_excluded: HashSet<u64>,
    pub rev: u64,
    pub busy_saving: bool,
    pub busy_importing: bool,
    pub import_cancel: Arc<AtomicBool>,
    pub snapshot_cancel: Arc<AtomicBool>,
    pub save_cancel: Arc<AtomicBool>,
    pub snapshot_pool: SnapshotPool,
    pub pending_full_clear: Option<PendingFullClear>,
    pub pending_drop: Option<PendingDrop>,
    drop_request_seq: u64,
    pub pending_close_check: bool,
    pub token_seq: u64,
    pub reload_seq: u64,
    pub latest_reload_req: HashMap<u64, u64>,
    pub cover_req_seq: Arc<AtomicU64>,
    cover_decode_gate: Arc<Mutex<()>>,
    pub latest_inspect_req: u64,
    pub latest_raw_req: u64,
    pub active_inspect_file_id: Option<u64>,
    pub active_inspect_gen: Option<u64>,
    inspected_disk: Option<Arc<FileDiskInspection>>,
    pub window_logical_width: f64,
    pub pending_snap_ui_updates: usize,
    pub last_snap_ui_at: std::time::Instant,
    pub streamed_added_ids: Vec<u64>,
}

#[derive(Debug)]
pub struct PendingDrop {
    pub request_id: u64,
    pub paths: Vec<PathBuf>,
}

impl AppState {
    pub fn new(ws: Arc<Mutex<Workspace>>) -> Self {
        Self {
            ws,
            selected_ids: Vec::new(),
            selection_request: 0,
            summary_open: false,
            summary_for_save: false,
            summary_fixed_ids: Vec::new(),
            summary_excluded: HashSet::new(),
            rev: 1,
            busy_saving: false,
            busy_importing: false,
            import_cancel: Arc::new(AtomicBool::new(false)),
            snapshot_cancel: Arc::new(AtomicBool::new(false)),
            save_cancel: Arc::new(AtomicBool::new(false)),
            snapshot_pool: SnapshotPool::new(),
            pending_full_clear: None,
            pending_drop: None,
            drop_request_seq: 0,
            pending_close_check: false,
            token_seq: 1,
            reload_seq: 0,
            latest_reload_req: HashMap::new(),
            cover_req_seq: Arc::new(AtomicU64::new(0)),
            cover_decode_gate: Arc::new(Mutex::new(())),
            latest_inspect_req: 0,
            latest_raw_req: 0,
            active_inspect_file_id: None,
            active_inspect_gen: None,
            inspected_disk: None,
            window_logical_width: 1220.0,
            pending_snap_ui_updates: 0,
            last_snap_ui_at: std::time::Instant::now(),
            streamed_added_ids: Vec::new(),
        }
    }

    pub fn bump_rev(&mut self) -> u64 {
        self.rev = self.rev.wrapping_add(1);
        self.rev
    }

    pub fn invalidate_full_clear(&mut self) {
        self.pending_full_clear = None;
    }

    fn next_token(&mut self) -> String {
        self.token_seq = self.token_seq.wrapping_add(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("fc-{}-{nanos}", self.token_seq)
    }
}

#[cfg(target_os = "macos")]
pub struct MacMenus {
    _menu: muda::Menu,
    pub inspect_item: muda::MenuItem,
    pub extra_item: muda::MenuItem,
    pub autonum_item: muda::MenuItem,
    pub save_item: muda::MenuItem,
    pub remove_item: muda::MenuItem,
}

#[cfg(target_os = "macos")]
pub fn setup_macos_menu(proxy: EventLoopProxy<UserEvent>) -> MacMenus {
    use muda::accelerator::{Accelerator, Code, Modifiers};
    use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    let menu = Menu::new();

    // App menu
    let quit_item = MenuItem::with_id(
        "app.quit",
        "Завершить Retag",
        true,
        Some(Accelerator::new(Modifiers::META, Code::KeyQ)),
    );
    let app_sub = Submenu::with_items(
        "Retag",
        true,
        &[
            &PredefinedMenuItem::about(Some("О программе Retag"), None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(Some("Скрыть Retag")),
            &PredefinedMenuItem::hide_others(Some("Скрыть остальные")),
            &PredefinedMenuItem::show_all(Some("Показать все")),
            &PredefinedMenuItem::separator(),
            &quit_item,
        ],
    )
    .unwrap();

    // File menu
    let add_files_item = MenuItem::with_id(
        "file.addFiles",
        "Добавить файлы…",
        true,
        Some(Accelerator::new(Modifiers::META, Code::KeyO)),
    );
    let add_folder_item = MenuItem::with_id(
        "file.addFolder",
        "Добавить папку…",
        true,
        Some(Accelerator::new(
            Modifiers::META | Modifiers::SHIFT,
            Code::KeyO,
        )),
    );
    let save_item = MenuItem::with_id(
        "file.save",
        "Сохранить",
        false,
        Some(Accelerator::new(Modifiers::META, Code::KeyS)),
    );
    let remove_item = MenuItem::with_id(
        "file.remove",
        "Убрать из списка",
        false,
        Some(Accelerator::new(Modifiers::META, Code::Backspace)),
    );
    let file_sub = Submenu::with_items(
        "Файл",
        true,
        &[
            &add_files_item,
            &add_folder_item,
            &PredefinedMenuItem::separator(),
            &save_item,
            &PredefinedMenuItem::separator(),
            &remove_item,
        ],
    )
    .unwrap();

    // Keep Cmd+A in WebKit's keyboard event stream so a following edit sees the selection.
    // The native menu still offers the same action when opened directly.
    let select_all_item = MenuItem::with_id(
        "edit.selectAll",
        "Выбрать все",
        true,
        None,
    );
    let edit_sub = Submenu::with_items(
        "Правка",
        true,
        &[
            &PredefinedMenuItem::undo(Some("Отменить")),
            &PredefinedMenuItem::redo(Some("Повторить")),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(Some("Вырезать")),
            &PredefinedMenuItem::copy(Some("Копировать")),
            &PredefinedMenuItem::paste(Some("Вставить")),
            &select_all_item,
        ],
    )
    .unwrap();

    // Metadata menu
    let autonum_item = MenuItem::with_id(
        "meta.autonumber",
        "Автонумерация треков…",
        false,
        Some(Accelerator::new(Modifiers::META, Code::KeyN)),
    );
    let extra_item = MenuItem::with_id(
        "meta.extras",
        "Дополнительные метаданные и перенос…",
        false,
        Some(Accelerator::new(Modifiers::META, Code::KeyE)),
    );
    let inspect_item = MenuItem::with_id(
        "meta.inspect",
        "Все данные файла…",
        false, // Dynamically enabled ONLY when selection count == 1!
        Some(Accelerator::new(Modifiers::META, Code::KeyI)),
    );
    let meta_sub = Submenu::with_items(
        "Метаданные",
        true,
        &[
            &autonum_item,
            &PredefinedMenuItem::separator(),
            &extra_item,
            &PredefinedMenuItem::separator(),
            &inspect_item,
        ],
    )
    .unwrap();

    let _ = menu.append(&app_sub);
    let _ = menu.append(&file_sub);
    let _ = menu.append(&edit_sub);
    let _ = menu.append(&meta_sub);
    menu.init_for_nsapp();

    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        let _ = proxy.send_event(UserEvent::Menu(ev.id.0));
    }));

    MacMenus {
        _menu: menu,
        inspect_item,
        extra_item,
        autonum_item,
        save_item,
        remove_item,
    }
}

/// Custom protocol handler (`retagimg://`) reading images on demand WITHOUT holding Workspace Mutex during disk I/O!
pub fn handle_retagimg_request(
    ws: &Arc<Mutex<Workspace>>,
    uri: &str,
) -> Response<std::borrow::Cow<'static, [u8]>> {
    let stripped = uri
        .strip_prefix("retagimg://")
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    let parts: Vec<&str> = stripped.split('/').collect();

    if let ["choice", id, index, token] = parts.as_slice() {
        let current_preview = || {
            let id = id.parse().ok()?;
            let index = index.parse().ok()?;
            let token = url_decode_seg(token);
            let target = ws.lock().unwrap().cover_preview_target(id, &token, index)?;
            let (mime, bytes) = target.load()?;
            ws.lock().unwrap().cover_preview_target(id, &token, index)?;
            Some((mime.to_owned(), bytes))
        };
        return image_response(current_preview());
    }

    if let ["disk", id, offset, len, strip, mime, token] = parts.as_slice() {
        let preview = || {
            let id = id.parse().ok()?;
            let offset = offset.parse().ok()?;
            let len = len.parse().ok()?;
            let path = ws.lock().unwrap().entry(id)?.path.clone();
            let mut file = open_readonly_guarded(&path).ok()?;
            if len > 64 * 1024 * 1024 || file.stat.version_token() != *token {
                return None;
            }
            let raw = file.read_slice(offset, len).ok()?;
            file.verify_version(&path, &file.stat).ok()?;
            Some((url_decode_seg(mime), if *strip == "1" { undo_unsync(&raw) } else { raw }))
        };
        return image_response(preview());
    }

    // Copy only the lightweight metadata + BlobData handle under lock, then release Mutex before disk read!
    let target = {
        let guard = ws.lock().unwrap();
        if parts.len() >= 2 && parts[0] == "front" {
            parts[1].parse::<u64>().ok().and_then(|fid| {
                let e = guard.entry(fid)?;
                let fc = e.analysis.as_ref()?.front_cover.as_ref()?;
                let blob = fc.blob.clone()?;
                Some((fc.mime_type.clone(), blob, e.path.clone()))
            })
        } else if parts.len() >= 3 && parts[0] == "extra" {
            let fid = parts[1].parse::<u64>().ok();
            let xid = url_decode_seg(parts[2]);
            fid.and_then(|id| {
                let e = guard.entry(id)?;
                let item = e.analysis.as_ref()?.extras.iter().find(|x| x.id == xid)?;
                let blob = item.picture_blob.clone()?;
                let mime = item
                    .picture_mime
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".into());
                Some((mime, blob, e.path.clone()))
            })
        } else {
            None
        }
    };

    let img_opt = target.and_then(|(mime, blob, path)| {
        blob.load_logical_bytes(Some(&path))
            .ok()
            .map(|bytes| (mime, bytes))
    });

    image_response(img_opt)
}

fn image_response(img_opt: Option<(String, Vec<u8>)>) -> Response<std::borrow::Cow<'static, [u8]>> {
    match img_opt {
        Some((mime, bytes)) => Response::builder()
            .status(200)
            .header(CONTENT_TYPE, mime)
            .header("Cache-Control", "no-store")
            .body(bytes.into())
            .unwrap(),
        None => Response::builder()
            .status(404)
            .header(CONTENT_TYPE, "text/plain")
            .header("Cache-Control", "no-store")
            .body(Vec::<u8>::new().into())
            .unwrap(),
    }
}

pub fn spawn_snapshot_workers(
    pool: &SnapshotPool,
    jobs: Vec<(u64, u64, PathBuf, u64, u64)>,
    cancel: Arc<AtomicBool>,
    proxy: EventLoopProxy<UserEvent>,
) {
    pool.enqueue(jobs, cancel, proxy);
}

fn collect_snapshot_jobs(ws: &Workspace, ids: &[u64]) -> Vec<(u64, u64, PathBuf, u64, u64)> {
    ids.iter()
        .filter_map(|&id| {
            let e = ws.entry(id)?;
            if e.fs_restriction.is_some() || e.externally_modified {
                return None;
            }
            let sc = e.scanned.as_ref()?;
            Some((
                id,
                e.content_generation,
                e.path.clone(),
                sc.preserved_start,
                sc.preserved_len,
            ))
        })
        .collect()
}

pub fn push_sync(
    state: &mut AppState,
    eval: &dyn Fn(String),
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) {
    let rev = state.bump_rev();
    let dto = {
        let ws = state.ws.lock().unwrap();
        let existing: HashSet<u64> = ws.entries.iter().map(|e| e.id).collect();
        state.selected_ids.retain(|id| existing.contains(id));
        build_workspace_sync(&ws, &state.selected_ids, rev)
    };

    #[cfg(target_os = "macos")]
    if let Some(m) = menus {
        let n = state.selected_ids.len();
        m.inspect_item.set_enabled(n == 1);
        m.extra_item.set_enabled(n >= 1);
        m.autonum_item.set_enabled(n >= 1);
        m.save_item.set_enabled(n >= 1 && !state.busy_saving);
        m.remove_item.set_enabled(n >= 1 && !state.busy_saving);
    }

    if let Ok(json) = serde_json::to_string(&dto) {
        eval(format!("app.sync({json},{},{rev})", state.selection_request));
    }

    if state.summary_open {
        let s_dto = {
            let ws = state.ws.lock().unwrap();
            build_summary_modal(
                &ws,
                &state.summary_fixed_ids,
                &state.summary_excluded,
                state.summary_for_save,
                rev,
            )
        };
        if let Ok(json) = serde_json::to_string(&s_dto) {
            eval(format!("app.updateSummary({json})"));
        }
    }
}

/// Lightweight selection-only sync (~1 KiB instead of full 1,000-row payload) so clicking rows
/// during active 1,000-file import, snapshots, or save stays well below 200 ms!
pub fn push_selection_sync(
    state: &mut AppState,
    eval: &dyn Fn(String),
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) {
    let rev = state.bump_rev();
    let inspector = {
        let ws = state.ws.lock().unwrap();
        let existing: HashSet<u64> = ws.entries.iter().map(|e| e.id).collect();
        state.selected_ids.retain(|id| existing.contains(id));
        build_inspector(&ws, &state.selected_ids, rev)
    };

    #[cfg(target_os = "macos")]
    if let Some(m) = menus {
        let n = state.selected_ids.len();
        m.inspect_item.set_enabled(n == 1);
        m.extra_item.set_enabled(n >= 1);
        m.autonum_item.set_enabled(n >= 1);
        m.save_item.set_enabled(n >= 1 && !state.busy_saving);
        m.remove_item.set_enabled(n >= 1 && !state.busy_saving);
    }

    if let (Ok(sel_j), Ok(insp_j)) = (
        serde_json::to_string(&state.selected_ids),
        serde_json::to_string(&inspector),
    ) {
        let request = state.selection_request;
        eval(format!(
            "app.syncSelection({{selectedIds:{sel_j},inspector:{insp_j},selectionRequest:{request},revision:{rev}}})"
        ));
    }
}

/// Lightweight single-row sync (~2 KiB instead of 1,000-row payload) so typing in an inspector
/// field stays well below 200 ms even with 1,000 files loaded or active background work!
pub fn push_single_row_sync(
    state: &mut AppState,
    file_id: u64,
    eval: &dyn Fn(String),
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) {
    let rev = state.bump_rev();
    let (row_opt, unsaved_count, inspector) = {
        let ws = state.ws.lock().unwrap();
        let existing: HashSet<u64> = ws.entries.iter().map(|e| e.id).collect();
        state.selected_ids.retain(|id| existing.contains(id));
        let row = ws.entry(file_id).map(build_row_dto);
        let unsaved = ws.entries.iter().filter(|e| e.has_unsaved_changes()).count();
        let insp = build_inspector(&ws, &state.selected_ids, rev);
        (row, unsaved, insp)
    };

    #[cfg(target_os = "macos")]
    if let Some(m) = menus {
        let n = state.selected_ids.len();
        m.inspect_item.set_enabled(n == 1);
        m.extra_item.set_enabled(n >= 1);
        m.autonum_item.set_enabled(n >= 1);
        m.save_item.set_enabled(n >= 1 && !state.busy_saving);
        m.remove_item.set_enabled(n >= 1 && !state.busy_saving);
    }

    if let (Ok(row_j), Ok(sel_j), Ok(insp_j)) = (
        serde_json::to_string(&row_opt),
        serde_json::to_string(&state.selected_ids),
        serde_json::to_string(&inspector),
    ) {
        let request = state.selection_request;
        eval(format!(
            "app.updateRow({{row:{row_j},unsavedCount:{unsaved_count},selectedIds:{sel_j},inspector:{insp_j},selectionRequest:{request},revision:{rev}}})"
        ));
    }
}

/// Start an off-mutex, cancellable background import of files and/or folders.
/// Streams the first 50 rows early whenever `existing + candidates <= 1000`;
/// when borderline (`> 1000`), stages all off-mutex first so the 1,000-file limit stays 100% atomic!
pub fn start_background_import(
    paths: Vec<PathBuf>,
    include_subfolders: bool,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
) {
    if paths.is_empty() {
        return;
    }
    if state.busy_importing {
        eval("app.toast('Добавление файлов уже выполняется', 'warn')".into());
        return;
    }
    if state.busy_saving {
        eval("app.toast('Дождитесь окончания сохранения перед добавлением файлов', 'warn')".into());
        return;
    }

    state.invalidate_full_clear();
    state.streamed_added_ids.clear();
    state.busy_importing = true;
    state.import_cancel = Arc::new(AtomicBool::new(false));
    state.snapshot_cancel = Arc::new(AtomicBool::new(false));
    eval("app.setBusy({label:'Чтение файлов…',cancellable:true,kind:'import'})".into());

    let ws_arc = state.ws.clone();
    let cancel = state.import_cancel.clone();
    let proxy_bg = proxy.clone();

    std::thread::spawn(move || {
        // 1. Expand folders & files off-mutex under DatalessGuard
        let (expanded, mut skipped) = expand_input_paths(&paths, include_subfolders, Some(&cancel));
        if cancel.load(Ordering::Relaxed) {
            let _ = proxy_bg.send_event(UserEvent::AddFinished {
                report: AddReport {
                    added_ids: vec![],
                    duplicates_skipped: 0,
                    skipped: vec![],
                    limit_exceeded: false,
                    limit_message: None,
                },
                remaining_staged: vec![],
                cancelled: true,
            });
            return;
        }

        // Snapshot existing identities & count under brief lock
        let (existing_count, mut seen_ids, mut seen_paths) = {
            let ws = ws_arc.lock().unwrap();
            (
                ws.entries.len(),
                ws.existing_identities(),
                ws.existing_paths(),
            )
        };

        // Pre-dedup candidate list using fast non-materializing lstat (zero tag scan yet!)
        let mut duplicates_skipped = 0usize;
        let mut deduped_pairs: Vec<(PathBuf, bool)> = Vec::with_capacity(expanded.len());
        let mut pre_seen_ids = seen_ids.clone();
        let mut pre_seen_paths = seen_paths.clone();

        for (p, explicit) in expanded {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if has_mp3_extension(&p) {
                if let Ok(st) = lstat_no_materialize(&p) {
                    if !st.is_symlink {
                        if !pre_seen_ids.insert(st.identity) {
                            duplicates_skipped += 1;
                            continue;
                        }
                        pre_seen_paths.insert(p.clone());
                    } else if !pre_seen_paths.insert(p.clone()) {
                        duplicates_skipped += 1;
                        continue;
                    }
                }
            }
            deduped_pairs.push((p, explicit));
        }

        if cancel.load(Ordering::Relaxed) {
            let _ = proxy_bg.send_event(UserEvent::AddFinished {
                report: AddReport {
                    added_ids: vec![],
                    duplicates_skipped,
                    skipped,
                    limit_exceeded: false,
                    limit_message: None,
                },
                remaining_staged: vec![],
                cancelled: true,
            });
            return;
        }

        let total = deduped_pairs.len();
        // Safe to stream early chunks of 50 ONLY when even all candidates cannot exceed 1,000!
        let can_stream_early = existing_count + total <= MAX_WORKSPACE_FILES;
        const CHUNK_SIZE: usize = 50;

        let mut chunk_buf: Vec<StagedEntryData> = Vec::with_capacity(CHUNK_SIZE);
        let mut all_staged_atomic: Vec<StagedEntryData> = Vec::new();
        let mut cancelled = false;

        for (idx, (path, explicit)) in deduped_pairs.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            match stage_candidate_path(&path, explicit) {
                StagePathOutcome::Ready(data) => {
                    let is_new = if let Some(ident) = data.identity {
                        if seen_ids.insert(ident) {
                            seen_paths.insert(data.path.clone());
                            true
                        } else {
                            false
                        }
                    } else {
                        seen_paths.insert(data.path.clone())
                    };
                    if !is_new {
                        duplicates_skipped += 1;
                        continue;
                    }
                    if can_stream_early {
                        chunk_buf.push(data);
                        if chunk_buf.len() >= CHUNK_SIZE {
                            let batch = std::mem::replace(
                                &mut chunk_buf,
                                Vec::with_capacity(CHUNK_SIZE),
                            );
                            let _ = proxy_bg.send_event(UserEvent::AddChunk { staged: batch });
                            let _ = proxy_bg.send_event(UserEvent::ImportProgress {
                                done: idx + 1,
                                total,
                            });
                        }
                    } else {
                        all_staged_atomic.push(data);
                        if (idx + 1) % CHUNK_SIZE == 0 {
                            let _ = proxy_bg.send_event(UserEvent::ImportProgress {
                                done: idx + 1,
                                total,
                            });
                        }
                    }
                }
                StagePathOutcome::Skipped(item) => {
                    skipped.push(item);
                }
            }
        }

        let remaining_staged = if can_stream_early {
            chunk_buf
        } else if cancelled {
            // If cancelled before atomic commit, do not partially add!
            Vec::new()
        } else {
            all_staged_atomic
        };

        let _ = proxy_bg.send_event(UserEvent::AddFinished {
            report: AddReport {
                added_ids: vec![],
                duplicates_skipped,
                skipped,
                limit_exceeded: false,
                limit_message: None,
            },
            remaining_staged,
            cancelled,
        });
    });
}

/// Handle a native Finder drop (or programmatic `DropPaths`), checking for directories without materializing!
pub fn handle_native_drop(
    paths: Vec<PathBuf>,
    position: Option<(i32, i32)>,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
) {
    eval("app.setDropActive(false, false)".into());
    if paths.is_empty() {
        return;
    }
    if state.pending_drop.is_some() {
        eval("app.toast('Сначала ответьте на вопрос о подпапках для предыдущего перетаскивания', 'warn')".into());
        return;
    }
    if state.busy_saving || state.busy_importing {
        eval("app.toast('Дождитесь окончания текущей операции', 'warn')".into());
        return;
    }

    // On populated screen, accept drops over the file list (left side), not directly over the right inspector inputs
    let has_files = !state.ws.lock().unwrap().entries.is_empty();
    if has_files {
        if let Some((x, _)) = position {
            let list_right_edge = (state.window_logical_width - 376.0).max(200.0);
            if (x as f64) > list_right_edge {
                return;
            }
        }
    }

    // Check if any dropped item is a real local directory (never following symlinks or materializing dataless dirs!)
    let mut folder_count = 0usize;
    for p in &paths {
        if let Ok(st) = lstat_no_materialize(p) {
            if st.is_dir && !st.is_symlink && !st.is_dataless {
                folder_count += 1;
            }
        }
    }

    if folder_count > 0 {
        // Ask "Включать подпапки?" ONCE for the entire dropped group (OFF by default, NO second folder picker!)
        let total = paths.len();
        state.drop_request_seq += 1;
        let request_id = state.drop_request_seq;
        state.pending_drop = Some(PendingDrop { request_id, paths });
        eval(format!(
            "app.promptDropSubfolders({{requestId:{request_id},folderCount:{folder_count},totalCount:{total}}})"
        ));
    } else {
        start_background_import(paths, false, state, eval, proxy);
    }
}

/// Prepare missing snapshots for a full-clear plan BEFORE displaying the one-time P0 confirmation modal
/// so every P0 target's `snapshot_full_sha256` is verified and bound to the server token (Task 02 §1.3)!
fn prepare_full_clear_snapshots_then_confirm(
    orig_frozen: FrozenSavePlan,
    from_summary: bool,
    after_action: Option<String>,
    after_remove_ids: Option<Vec<u64>>,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
) {
    state.busy_saving = true;
    state.save_cancel = Arc::new(AtomicBool::new(false));
    eval("app.setBusy({label:'Подготовка контрольных снимков…',cancellable:true,kind:'save'})".into());

    let ws_arc = state.ws.clone();
    let cancel = state.save_cancel.clone();
    let proxy_bg = proxy.clone();
    let waiting = orig_frozen.plan.waiting_for_snapshots.clone();
    let total = waiting.len();

    std::thread::spawn(move || {
        let mut cancelled = false;
        for (idx, wid) in waiting.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            let job = {
                let ws = ws_arc.lock().unwrap();
                ws.entry(wid).and_then(|e| {
                    if e.snapshot.is_some() || e.fs_restriction.is_some() || e.externally_modified {
                        None
                    } else {
                        e.scanned.as_ref().map(|sc| {
                            (
                                e.content_generation,
                                e.path.clone(),
                                sc.preserved_start,
                                sc.preserved_len,
                                e.file_name.clone(),
                            )
                        })
                    }
                })
            };
            if let Some((generation, path, ps, pl, name)) = job {
                let _ = proxy_bg.send_event(UserEvent::SaveProgress {
                    done: idx,
                    total,
                    current: format!("Снимок: {name}"),
                });
                let res = compute_file_snapshot(&path, ps, pl, Some(&cancel));
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                ws_arc
                    .lock()
                    .unwrap()
                    .apply_background_snapshot_for_gen(wid, generation, res);
            }
        }
        let _ = proxy_bg.send_event(UserEvent::FullClearSnapshotsReady {
            orig_frozen,
            from_summary,
            after_action,
            after_remove_ids,
            cancelled,
        });
    });
}

/// Launch the unified background save thread for an already-verified `FrozenSavePlan`!
fn launch_frozen_save(
    frozen: FrozenSavePlan,
    from_summary: bool,
    after_action: Option<String>,
    after_remove_ids: Option<Vec<u64>>,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
) {
    state.busy_saving = true;
    state.save_cancel = Arc::new(AtomicBool::new(false));
    eval("app.setBusy({label:'Сохранение файлов…',cancellable:true,kind:'save'})".into());

    let ws_arc = state.ws.clone();
    let cancel = state.save_cancel.clone();
    let proxy_bg = proxy.clone();

    std::thread::spawn(move || {
        let mut report = SaveReport::default();
        let mut accounted: HashSet<u64> = HashSet::new();

        // 1. Wait/compute snapshots ONLY for selected files that still need one (using generation-tagged apply!)
        for &wid in &frozen.plan.waiting_for_snapshots {
            if cancel.load(Ordering::Relaxed) {
                ws_arc.lock().unwrap().record_cancelled_unprocessed(
                    &frozen.plan.selected_ids,
                    &mut accounted,
                    &mut report,
                );
                let _ = proxy_bg.send_event(UserEvent::SaveFinished {
                    report,
                    from_summary,
                    after_action,
                    after_remove_ids,
                });
                return;
            }
            let job = {
                let ws = ws_arc.lock().unwrap();
                ws.entry(wid).and_then(|e| {
                    if e.snapshot.is_some() || e.fs_restriction.is_some() || e.externally_modified {
                        None
                    } else {
                        e.scanned.as_ref().map(|sc| {
                            (
                                e.content_generation,
                                e.path.clone(),
                                sc.preserved_start,
                                sc.preserved_len,
                                e.file_name.clone(),
                            )
                        })
                    }
                })
            };
            if let Some((generation, path, ps, pl, name)) = job {
                let _ = proxy_bg.send_event(UserEvent::SaveProgress {
                    done: 0,
                    total: frozen.plan.ready_to_write_ids.len(),
                    current: format!("Снимок: {name}"),
                });
                let res = compute_file_snapshot(&path, ps, pl, Some(&cancel));
                if cancel.load(Ordering::Relaxed) {
                    ws_arc.lock().unwrap().record_cancelled_unprocessed(
                        &frozen.plan.selected_ids,
                        &mut accounted,
                        &mut report,
                    );
                    let _ = proxy_bg.send_event(UserEvent::SaveFinished {
                        report,
                        from_summary,
                        after_action,
                        after_remove_ids,
                    });
                    return;
                }
                ws_arc
                    .lock()
                    .unwrap()
                    .apply_background_snapshot_for_gen(wid, generation, res);
            }
        }

        // 2. Revalidate frozen plan using the EXACT SAME Workspace rule as `execute_save_plan`!
        //    Checks draft drift, generation drift, snapshot hash drift, AND exact full_clear_ids match
        //    (catching BOTH grown AND shrunk confirmed P0 sets!) before the first byte is written!
        let active_frozen = {
            let ws = ws_arc.lock().unwrap();
            match ws.revalidate_plan_after_snapshots(&frozen) {
                Ok(f) => f,
                Err(message) => {
                    let _ = proxy_bg.send_event(UserEvent::SaveNeedsReconfirm { message });
                    return;
                }
            }
        };

        // 3. Record unchanged / excluded / not-ready using the EXACT SAME Workspace method as core tests!
        {
            let mut ws = ws_arc.lock().unwrap();
            accounted.extend(ws.record_non_write_outcomes(&active_frozen.plan, &mut report));
        }

        // 4. Write ready files one by one using the unified prepare -> off-mutex serialize & execute -> commit pipeline!
        let total = active_frozen.plan.ready_to_write_ids.len();
        let mut last_prog_at = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_millis(100))
            .unwrap_or_else(std::time::Instant::now);
        for (idx, &fid) in active_frozen.plan.ready_to_write_ids.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                ws_arc.lock().unwrap().record_cancelled_unprocessed(
                    &active_frozen.plan.selected_ids,
                    &mut accounted,
                    &mut report,
                );
                break;
            }
            accounted.insert(fid);
            let fname = ws_arc
                .lock()
                .unwrap()
                .entry(fid)
                .map(|e| e.file_name.clone())
                .unwrap_or_default();
            if idx == 0
                || idx + 1 == total
                || last_prog_at.elapsed() >= std::time::Duration::from_millis(50)
            {
                last_prog_at = std::time::Instant::now();
                let _ = proxy_bg.send_event(UserEvent::SaveProgress {
                    done: idx,
                    total,
                    current: fname.clone(),
                });
            }

            let prep = ws_arc
                .lock()
                .unwrap()
                .prepare_save_job(fid, active_frozen.targets.get(&fid));

            let outcome = match prep {
                Ok(job) => {
                    // PURE OFF-MUTEX SERIALIZATION + DISK WRITE + VERIFICATION + COORDINATED REPLACE + POST-VERIFY + RESCAN!
                    let exec = Workspace::execute_prepared_save_job(job);
                    ws_arc.lock().unwrap().commit_save_result(exec)
                }
                Err(o) => o,
            };

            match outcome {
                SaveOneOutcome::Saved => report.saved.push((fid, fname)),
                SaveOneOutcome::Unchanged => report.unchanged.push((fid, fname)),
                SaveOneOutcome::Skipped(why) => report.skipped.push((fid, fname, why)),
                SaveOneOutcome::Unsupported(why) => report.unsupported.push((fid, fname, why)),
                SaveOneOutcome::Error(why) => report.errors.push((fid, fname, why)),
            }

            if idx + 1 == total || last_prog_at.elapsed() >= std::time::Duration::from_millis(50) {
                last_prog_at = std::time::Instant::now();
                let _ = proxy_bg.send_event(UserEvent::SaveProgress {
                    done: idx + 1,
                    total,
                    current: String::new(),
                });
            }
        }

        let _ = proxy_bg.send_event(UserEvent::SaveFinished {
            report,
            from_summary,
            after_action,
            after_remove_ids,
        });
    });
}

/// Safe IPC JSON parser: logs ONLY command name + parse reason (NEVER tag payloads!) and notifies UI visibly!
pub fn handle_ipc_raw(
    msg: &str,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) {
    let cmd: UiCommand = match serde_json::from_str(msg) {
        Ok(c) => c,
        Err(e) => {
            let cmd_name = serde_json::from_str::<serde_json::Value>(msg)
                .ok()
                .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(str::to_string))
                .unwrap_or_else(|| "<unknown>".into());
            eprintln!("Retag IPC parse error [cmd={cmd_name}]: {e}");
            let user_msg = format!(
                "Ошибка обработки команды интерфейса ({cmd_name}): черновики сохранены"
            );
            if let Ok(j) = serde_json::to_string(&user_msg) {
                eval(format!("app.toast({j}, 'err')"));
            }
            return;
        }
    };
    handle_ipc(
        cmd,
        state,
        eval,
        proxy,
        #[cfg(target_os = "macos")]
        menus,
    );
}

pub fn handle_ipc(
    cmd: UiCommand,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) {
    match cmd {
        UiCommand::Ready => {
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::PickFiles => {
            if let Some(files) = rfd::FileDialog::new()
                .set_title("Добавить MP3-файлы")
                .add_filter("MP3 аудио", &["mp3", "MP3"])
                .pick_files()
            {
                start_background_import(files, false, state, eval, proxy);
            }
        }

        UiCommand::PickFolder { include_subfolders } => {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Добавить папку с MP3")
                .pick_folder()
            {
                start_background_import(vec![folder], include_subfolders, state, eval, proxy);
            }
        }

        UiCommand::DropPaths { paths } => {
            let pbufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
            handle_native_drop(pbufs, None, state, eval, proxy);
        }

        UiCommand::ConfirmDropSubfolders { request_id, include_subfolders } => {
            if state.pending_drop.as_ref().is_some_and(|pending| pending.request_id == request_id)
                && let Some(pending) = state.pending_drop.take()
            {
                start_background_import(pending.paths, include_subfolders, state, eval, proxy);
            }
        }

        UiCommand::CancelDropSubfolders { request_id } => {
            if state.pending_drop.as_ref().is_some_and(|pending| pending.request_id == request_id) {
                state.pending_drop = None;
            }
        }

        UiCommand::Select { ids, request } => {
            if let Some(request) = request {
                if request <= state.selection_request {
                    return;
                }
                state.selection_request = request;
            }
            if state.summary_open {
                // A selection requested before the modal became visible still needs an acknowledgement.
                push_selection_sync(state, eval, #[cfg(target_os = "macos")] menus);
                return;
            }
            state.invalidate_full_clear();
            if state.active_inspect_file_id.is_some_and(|id| ids.as_slice() != [id]) {
                state.active_inspect_file_id = None;
                state.active_inspect_gen = None;
                state.inspected_disk = None;
                state.latest_inspect_req = state.latest_inspect_req.wrapping_add(1);
                eval("app.dismissDiskInspector()".into());
            }
            state.selected_ids = ids;
            push_selection_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::Sort { column, ascending } => {
            state.invalidate_full_clear();
            state.ws.lock().unwrap().sort_by(column, ascending);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::MoveSelected { direction } => {
            state.invalidate_full_clear();
            let sel = state.selected_ids.clone();
            state.ws.lock().unwrap().move_selected(&sel, direction);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::RequestRemove { ids } => {
            if ids.is_empty() {
                return;
            }
            if state.busy_saving {
                eval("app.toast('Нельзя убирать файлы во время сохранения', 'warn')".into());
                return;
            }
            state.invalidate_full_clear();
            let unsaved = state.ws.lock().unwrap().unsaved_ids_in(Some(&ids));
            if unsaved.is_empty() {
                state.ws.lock().unwrap().remove_entries(&ids);
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            } else if let (Ok(u_json), Ok(r_json)) =
                (serde_json::to_string(&unsaved), serde_json::to_string(&ids))
            {
                eval(format!(
                    "app.promptUnsaved({{kind:'removeFiles',ids:{u_json},removeIds:{r_json}}})"
                ));
            }
        }

        UiCommand::ConfirmRemoveDiscard { ids } => {
            if state.busy_saving {
                eval("app.toast('Нельзя убирать файлы во время сохранения', 'warn')".into());
                return;
            }
            state.invalidate_full_clear();
            state.ws.lock().unwrap().remove_entries(&ids);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::CloseCheckReady => {
            if !state.pending_close_check {
                return;
            }
            state.pending_close_check = false;
            if state.busy_saving {
                eval("app.toast('Идёт сохранение – дождитесь завершения или нажмите «Остановить»', 'warn')".into());
                return;
            }
            let unsaved = state.ws.lock().unwrap().unsaved_ids_in(None);
            if unsaved.is_empty() {
                let _ = proxy.send_event(UserEvent::ForceQuit);
            } else if let Ok(json) = serde_json::to_string(&unsaved) {
                eval(format!("app.promptUnsaved({{kind:'closeApp',ids:{json}}})"));
            }
        }

        UiCommand::ConfirmCloseDiscard => {
            let _ = proxy.send_event(UserEvent::ForceQuit);
        }

        UiCommand::EditListRow { file_id, logical_key, row_id, value, sequence } => {
            state.invalidate_full_clear();
            state.ws.lock().unwrap().edit_list_row(file_id, &logical_key, &row_id, value);
            eval(format!("acceptListEdit({sequence})"));
            push_sync(state, eval, #[cfg(target_os = "macos")] menus);
        }
        UiCommand::EditSingle {
            id,
            field,
            action,
            value,
            values,
        } => {
            state.invalidate_full_clear();
            let mut ws = state.ws.lock().unwrap();
            if ws.is_saving(id) {
                drop(ws);
                eval("app.toast('Файл сейчас записывается – редактирование временно недоступно', 'warn')".into());
                return;
            }
            let valid = matches!(
                (field.as_str(), action.as_str()),
                ("title" | "artists" | "album" | "year" | "track" | "disc", "set" | "clear")
                    | ("year", "keepYearOnly")
            );
            if !valid {
                drop(ws);
                eval("app.toast('Недопустимая команда редактирования поля', 'err')".into());
                return;
            }
            ws.edit_single_field(id, |ed| match (field.as_str(), action.as_str()) {
                ("title", "set") => {
                    let v = value.unwrap_or_default();
                    ed.title = if v.is_empty() {
                        FieldEdit::Clear
                    } else {
                        FieldEdit::Set(v)
                    };
                }
                ("title", "clear") => ed.title = FieldEdit::Clear,
                ("artists", "set") => {
                    let list = values.unwrap_or_default();
                    if list.iter().all(|s| s.trim().is_empty()) {
                        ed.artists = FieldEdit::Clear;
                    } else {
                        ed.artists = FieldEdit::Set(list);
                    }
                }
                ("artists", "clear") => {
                    ed.list_edits.remove("TPE1");
                    ed.artists = FieldEdit::Clear;
                }
                ("album", "set") => {
                    let v = value.unwrap_or_default();
                    ed.album = if v.is_empty() {
                        FieldEdit::Clear
                    } else {
                        FieldEdit::Set(v)
                    };
                }
                ("album", "clear") => ed.album = FieldEdit::Clear,
                ("year", "set") => {
                    let v = value.unwrap_or_default();
                    ed.year_keep_only = false;
                    ed.year = if v.trim().is_empty() {
                        FieldEdit::Clear
                    } else {
                        FieldEdit::Set(v)
                    };
                }
                ("year", "clear") => {
                    ed.year = FieldEdit::Clear;
                    ed.year_keep_only = false;
                }
                ("year", "keepYearOnly") => {
                    ed.year_keep_only = true;
                }
                ("track", "set") => {
                    ed.auto_track = None;
                    let v = value.unwrap_or_default();
                    ed.track = if v.trim().is_empty() {
                        FieldEdit::Clear
                    } else {
                        FieldEdit::Set(v)
                    };
                }
                ("track", "clear") => {
                    ed.auto_track = None;
                    ed.track = FieldEdit::Clear;
                }
                ("disc", "set") => {
                    let v = value.unwrap_or_default();
                    ed.disc = if v.trim().is_empty() {
                        FieldEdit::Clear
                    } else {
                        FieldEdit::Set(v)
                    };
                }
                ("disc", "clear") => ed.disc = FieldEdit::Clear,
                _ => {}
            });
            drop(ws);
            if state.summary_open {
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            } else {
                push_single_row_sync(
                    state,
                    id,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            }
        }

        UiCommand::PickFrontCover { ids } => {
            if ids.is_empty() {
                return;
            }
            let targets: Vec<(u64, u64, u64)> = {
                let ws = state.ws.lock().unwrap();
                if ws.any_saving(&ids) {
                    drop(ws);
                    eval("app.toast('Выбранные файлы сейчас записываются', 'warn')".into());
                    return;
                }
                ids.iter()
                    .filter_map(|&id| {
                        ws.entry(id)
                            .map(|e| (id, e.content_generation, e.draft_version))
                    })
                    .collect()
            };
            if targets.is_empty() {
                return;
            }
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Выбрать переднюю обложку (JPEG или PNG)")
                .add_filter(
                    "Изображения (JPEG, PNG)",
                    &["jpg", "jpeg", "png", "JPG", "JPEG", "PNG"],
                )
                .pick_file()
            {
                let seq = state.cover_req_seq.clone();
                let req_seq = seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                let decode_gate = state.cover_decode_gate.clone();
                let proxy_bg = proxy.clone();
                std::thread::spawn(move || {
                    let _decode = decode_gate.lock().unwrap();
                    if seq.load(Ordering::Relaxed) != req_seq {
                        return;
                    }
                    let res = read_new_picture(&path);
                    let _ = proxy_bg.send_event(UserEvent::CoverLoaded {
                        req_seq,
                        targets,
                        result: res,
                    });
                });
            }
        }

        UiCommand::ClearFrontCover { ids } => {
            if ids.is_empty() {
                return;
            }
            state.invalidate_full_clear();
            let mut req = BatchEditRequest::default();
            req.front_cover = BatchFieldAction::Clear;
            state.ws.lock().unwrap().apply_batch_edit(&ids, &req);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::ApplyBatch {
            ids,
            field,
            action,
            value,
            values,
        } => {
            state.invalidate_full_clear();
            let mut req = BatchEditRequest::default();
            match (field.as_str(), action.as_str()) {
                ("album", "replace") => {
                    let v = value.unwrap_or_default();
                    if v.trim().is_empty() {
                        eval("app.toast('Поле «Альбом» в режиме «Заменить» пустое – индивидуальные значения сохранены; введите текст или выберите «Очистить»', 'warn')".into());
                        return;
                    }
                    req.album = BatchFieldAction::Replace(v);
                }
                ("album", "clear") => req.album = BatchFieldAction::Clear,
                ("year", "replace") => {
                    let v = value.unwrap_or_default();
                    if v.trim().is_empty() {
                        eval("app.toast('Поле «Год» в режиме «Заменить» пустое – индивидуальные значения сохранены; введите год или выберите «Очистить»', 'warn')".into());
                        return;
                    }
                    req.year = BatchFieldAction::Replace(v);
                }
                ("year", "clear") => req.year = BatchFieldAction::Clear,
                ("artists", "replace") => {
                    let list = values.unwrap_or_default();
                    if list.iter().all(|s| s.trim().is_empty()) {
                        eval("app.toast('Поле «Исполнитель» в режиме «Заменить» пустое – индивидуальные значения сохранены; введите значение или выберите «Очистить»', 'warn')".into());
                        return;
                    }
                    req.artists = BatchFieldAction::Replace(list);
                }
                ("artists", "clear") => req.artists = BatchFieldAction::Clear,
                ("disc", "replace") => {
                    let v = value.unwrap_or_default();
                    if v.trim().is_empty() {
                        eval("app.toast('Поле «Номер диска» в режиме «Заменить» пустое – индивидуальные значения сохранены; введите значение или выберите «Очистить»', 'warn')".into());
                        return;
                    }
                    req.disc = BatchFieldAction::Replace(v);
                }
                ("disc", "clear") => req.disc = BatchFieldAction::Clear,
                (_, "keep") => return,
                _ => {
                    eval("app.toast('Недопустимая команда пакетного редактирования', 'err')".into());
                    return;
                }
            }
            let res = state.ws.lock().unwrap().apply_batch_edit_checked(&ids, &req);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if let Err(msg) = res {
                if let Ok(j) = serde_json::to_string(&msg) {
                    eval(format!("app.toast({j}, 'warn')"));
                }
            }
        }

        UiCommand::ApplyBatchArtistRows { targets, changes, additions } => {
            let result = state.ws.lock().unwrap().apply_batch_artist_rows(&targets, &changes, &additions);
            if result.is_ok() {
                state.invalidate_full_clear();
            }
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if let Err(message) = result {
                if let Ok(json) = serde_json::to_string(&message) {
                    eval(format!("app.toast({json}, 'warn')"));
                }
            }
        }

        UiCommand::PreviewAutonumber { ids, options, request } => {
            let preview = state.ws.lock().unwrap().preview_autonumber(&ids, &options);
            if let Ok(json) = serde_json::to_string(&preview) {
                eval(format!("app.receiveAutonumberPreview({request}, {json})"));
            }
        }

        UiCommand::Autonumber { ids, options, fingerprint, request } => {
            let result = state.ws.lock().unwrap()
                .apply_autonumber_checked(&ids, &options, fingerprint.as_deref());
            if result.is_ok() {
                state.invalidate_full_clear();
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
                eval("app.toast('Черновик автонумерации обновлён', 'ok')".into());
            }
            let error = result.err();
            if let Some(request) = request {
                if let Ok(json) = serde_json::to_string(&error) {
                    eval(format!("app.finishAutonumber({request}, {json})"));
                }
            } else if let Some(error) = error {
                if let Ok(json) = serde_json::to_string(&error) {
                    eval(format!("app.toast({json}, 'err')"));
                }
            }
        }

        UiCommand::OpenSummary { ids, for_save } => {
            if ids.is_empty() {
                state.summary_open = false;
                return;
            }
            state.invalidate_full_clear();
            state.summary_open = true;
            state.summary_for_save = for_save;
            state.summary_fixed_ids = ids;
            state.summary_excluded.clear();
            let rev = state.bump_rev();
            let dto = {
                let ws = state.ws.lock().unwrap();
                build_summary_modal(
                    &ws,
                    &state.summary_fixed_ids,
                    &state.summary_excluded,
                    for_save,
                    rev,
                )
            };
            if let Ok(json) = serde_json::to_string(&dto) {
                eval(format!("app.openSummary({json})"));
            }
        }

        UiCommand::CloseSummary => {
            state.invalidate_full_clear();
            state.summary_open = false;
            state.summary_for_save = false;
            state.summary_excluded.clear();
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::ToggleSummaryInclude { id, included } => {
            state.invalidate_full_clear();
            if included {
                state.summary_excluded.remove(&id);
            } else {
                state.summary_excluded.insert(id);
            }
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::ConfirmSuggestedEncodings { ids } => {
            state.invalidate_full_clear();
            let n = state.ws.lock().unwrap().confirm_suggested_encodings(&ids);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            eval(format!(
                "app.toast('Подтверждено вариантов кодировки: {n}', 'ok')"
            ));
        }

        UiCommand::SetEncoding {
            file_id,
            item_id,
            encoding,
        } => {
            state.invalidate_full_clear();
            if let Some(enc) = parse_legacy_encoding(&encoding) {
                state
                    .ws
                    .lock()
                    .unwrap()
                    .set_encoding_for_file(file_id, item_id.as_deref(), enc);
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            } else {
                eval("app.toast('Неизвестная кодировка', 'err')".into());
            }
        }

        UiCommand::SetEncodingBulk { targets, encoding } => {
            state.invalidate_full_clear();
            if let Some(enc) = parse_legacy_encoding(&encoding) {
                let mut ws = state.ws.lock().unwrap();
                for (fid, item_id) in targets {
                    ws.set_encoding_for_file(fid, Some(&item_id), enc);
                }
                drop(ws);
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            } else {
                eval("app.toast('Неизвестная кодировка', 'err')".into());
            }
        }

        UiCommand::AcceptProposedConflicts { targets } => {
            state.invalidate_full_clear();
            let n = {
                let mut ws = state.ws.lock().unwrap();
                targets.into_iter().filter(|(file_id, conflict_id, token, index)| {
                    ws.accept_reviewed_priority(*file_id, conflict_id, token, *index)
                }).count()
            };
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            eval(format!(
                "app.toast('Принят предложенный приоритет для конфликтов: {n}', 'ok')"
            ));
        }

        UiCommand::ResolveConflict {
            file_id,
            conflict_id,
            chosen_index,
            review_token,
        } => {
            state.invalidate_full_clear();
            state
                .ws
                .lock()
                .unwrap()
                .resolve_reviewed_conflict(file_id, &conflict_id, &review_token, chosen_index);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::SetExtraIncluded {
            file_id,
            extra_id,
            included,
            review_token,
        } => {
            state.invalidate_full_clear();
            let applied = state
                .ws
                .lock()
                .unwrap()
                .set_reviewed_extra_included(file_id, &extra_id, &review_token, included);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if !applied {
                eval("app.toast('Источник изменился – проверьте решение в сводке', 'warn')".into());
            }
        }

        UiCommand::SetCategoryTransfer { targets, included }
        | UiCommand::SetAltExclusionBulk { targets, included } => {
            state.invalidate_full_clear();
            {
                let mut ws = state.ws.lock().unwrap();
                for (id, extra_id, token) in targets {
                    ws.set_reviewed_extra_included(id, &extra_id, &token, included);
                }
            }
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::ApplySlashSplit { file_id, frame_id, review_token } => {
            let res = state
                .ws
                .lock()
                .unwrap()
                .apply_reviewed_slash_split(file_id, &frame_id, &review_token);
            match res {
                Ok(()) => {
                    state.invalidate_full_clear();
                    push_sync(
                        state,
                        eval,
                        #[cfg(target_os = "macos")]
                        menus,
                    );
                }
                Err(err) => {
                    if let Ok(j) = serde_json::to_string(&err) {
                        eval(format!("app.toast({j}, 'err')"));
                    }
                }
            }
        }

        UiCommand::EditExtra {
            file_id,
            logical_key,
            kind,
            action,
            value,
            values,
        } => {
            state.invalidate_full_clear();
            let edit = if action == "clear" {
                FieldEdit::Clear
            } else if action == "set" {
                match kind.as_str() {
                    "genres" => FieldEdit::Set(ExtraEditValue::Genres(values.unwrap_or_default())),
                    "composers" => {
                        FieldEdit::Set(ExtraEditValue::Composers(values.unwrap_or_default()))
                    }
                    "comment" => {
                        let s = value.unwrap_or_default();
                        if s.is_empty() {
                            FieldEdit::Clear
                        } else {
                            FieldEdit::Set(ExtraEditValue::CommentText(s))
                        }
                    }
                    "lyrics" => {
                        let s = value.unwrap_or_default();
                        if s.is_empty() {
                            FieldEdit::Clear
                        } else {
                            FieldEdit::Set(ExtraEditValue::LyricsText(s))
                        }
                    }
                    _ => {
                        eval("app.toast('Неизвестный тип дополнительной записи', 'err')".into());
                        return;
                    }
                }
            } else {
                eval("app.toast('Недопустимое действие для дополнительной записи', 'err')".into());
                return;
            };
            state
                .ws
                .lock()
                .unwrap()
                .edit_extra_item(file_id, &logical_key, edit);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::RevertFieldEdit { file_id, target } => {
            state.invalidate_full_clear();
            {
                let mut ws = state.ws.lock().unwrap();
                if let Some(lkey) = target.strip_prefix("extra:") {
                    ws.revert_extra_edit(file_id, lkey);
                } else {
                    ws.revert_basic_field_edit(file_id, &target);
                }
            }
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::DiscardReloadSlashSplit { file_id, frame_id, review_token } => {
            state.invalidate_full_clear();
            let applied = state.ws.lock().unwrap().discard_reviewed_reload_split(file_id, &frame_id, &review_token);
            if !applied {
                eval("app.toast('Решение изменилось – проверьте текущую сводку', 'warn')".into());
            }
            push_sync(state, eval, #[cfg(target_os = "macos")] menus);
        }

        UiCommand::ResolveReloadMismatch {
            file_id,
            logical_key,
            apply_as_new,
            review_token,
        } => {
            state.invalidate_full_clear();
            let mut ws = state.ws.lock().unwrap();
            let issue = format!("reload_mismatch:{logical_key}");
            if let Some(key) = logical_key.strip_prefix("list_rows:") {
                ws.resolve_list_rows(file_id, key, apply_as_new, &review_token);
            } else {
                let applied = ws.entry(file_id).is_some_and(|entry|
                    entry.reload_issue_review_token(&issue).as_ref() == Some(&review_token))
                    && ws.resolve_reload_mismatch(file_id, &logical_key, apply_as_new);
                if !apply_as_new {
                    let key = serde_json::to_string(&logical_key).unwrap();
                    eval(format!("finishExtraDiscard({file_id},{key},{applied})"));
                }
                if !applied {
                    eval("app.toast('Решение изменилось – проверьте текущую сводку', 'warn')".into());
                }
            }
            drop(ws);
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
        }

        UiCommand::StartSave {
            ids,
            from_summary,
            confirmed_full_clear: _untrusted_js_bool,
            after_action,
            after_remove_ids,
        } => {
            if state.busy_saving || state.busy_importing || ids.is_empty() {
                return;
            }
            // Never allow bypassing an open Summary modal with a normal non-summary StartSave (e.g. Cmd+S)!
            // Exception: explicit `after_action` ("closeApp" / "removeFiles") from the Unsaved Changes prompt
            // operates on ALL unsaved files (which may include drafts outside the currently open Summary) and
            // closes the prior Summary before running the full save plan (re-opening Summary if required)!
            if state.summary_open && !from_summary {
                if after_action.is_some() {
                    state.summary_open = false;
                    state.summary_for_save = false;
                    state.summary_excluded.clear();
                    eval("app.closeSummary()".into());
                } else {
                    eval("app.toast('Сначала завершите или закройте открытую сводку', 'warn')".into());
                    return;
                }
            }
            let effective_ids = if from_summary && !state.summary_fixed_ids.is_empty() {
                state.summary_fixed_ids.clone()
            } else {
                ids
            };
            let excluded = if from_summary {
                state.summary_excluded.clone()
            } else {
                HashSet::new()
            };

            let frozen = state
                .ws
                .lock()
                .unwrap()
                .freeze_save_plan(&effective_ids, &excluded);

            // Summary rule checked across ALL selected files (even when M == 0!)
            if !from_summary && frozen.plan.requires_summary {
                state.invalidate_full_clear();
                state.summary_open = true;
                state.summary_for_save = true;
                state.summary_fixed_ids = effective_ids;
                state.summary_excluded.clear();
                let rev = state.bump_rev();
                let dto = {
                    let ws = state.ws.lock().unwrap();
                    build_summary_modal(
                        &ws,
                        &state.summary_fixed_ids,
                        &state.summary_excluded,
                        true,
                        rev,
                    )
                };
                if let Ok(json) = serde_json::to_string(&dto) {
                    let after_j = serde_json::to_string(&after_action).unwrap_or("null".into());
                    let rids_j = serde_json::to_string(&after_remove_ids).unwrap_or("null".into());
                    eval(format!(
                        "app.openSummary({json}, {{afterAction:{after_j},afterRemoveIds:{rids_j}}})"
                    ));
                }
                return;
            }

            // If all included ready files are unchanged (M == 0)
            if frozen.plan.ready_to_write_ids.is_empty() {
                let mut report = SaveReport::default();
                {
                    let mut ws = state.ws.lock().unwrap();
                    ws.record_non_write_outcomes(&frozen.plan, &mut report);
                }
                if from_summary {
                    state.summary_open = false;
                    state.summary_for_save = false;
                    state.summary_excluded.clear();
                    eval("app.closeSummary()".into());
                }
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
                // Spec T10: continue close/remove on Unchanged too if zero unsaved edits remain!
                if try_continue_after_save(
                    &after_action,
                    &after_remove_ids,
                    false,
                    state,
                    eval,
                    proxy,
                    #[cfg(target_os = "macos")]
                    menus,
                ) {
                    return;
                }
                if let Ok(json) = serde_json::to_string(&report) {
                    eval(format!("app.onSaveReport({json})"));
                }
                return;
            }

            // Server-enforced ONE-TIME full clear confirmation bound to an exact, fully-snapshotted `FrozenSavePlan`!
            // NEVER trusts a bare `confirmed_full_clear` boolean from JS!
            if !frozen.plan.full_clear_ids.is_empty() {
                // If any file in the group still lacks a verified snapshot, compute snapshots FIRST
                // so the one-time token binds every P0 file's exact snapshot hash (Task 02 §1.3)!
                if !frozen.plan.waiting_for_snapshots.is_empty() {
                    prepare_full_clear_snapshots_then_confirm(
                        frozen,
                        from_summary,
                        after_action,
                        after_remove_ids,
                        state,
                        eval,
                        proxy,
                    );
                    return;
                }
                let count = frozen.plan.full_clear_ids.len();
                let token = state.next_token();
                state.pending_full_clear = Some(PendingFullClear {
                    token: token.clone(),
                    frozen,
                    from_summary,
                    after_action,
                    after_remove_ids,
                });
                let tok_j = serde_json::to_string(&token).unwrap_or("\"\"".into());
                eval(format!("app.confirmFullClear({{count:{count},token:{tok_j}}})"));
                return;
            }

            launch_frozen_save(
                frozen,
                from_summary,
                after_action,
                after_remove_ids,
                state,
                eval,
                proxy,
            );
        }

        UiCommand::ConfirmFullClearSave { token } => {
            if state.busy_saving {
                return;
            }
            let Some(pending) = state.pending_full_clear.take() else {
                eval("app.toast('Подтверждение полной очистки истекло или уже использовано – повторите сохранение', 'warn')".into());
                return;
            };
            if pending.token != token {
                eval("app.toast('Недействительный токен подтверждения – повторите сохранение', 'warn')".into());
                return;
            }
            let verify_res = state
                .ws
                .lock()
                .unwrap()
                .verify_frozen_plan_current(&pending.frozen);
            if let Err(reason) = verify_res {
                if let Ok(j) = serde_json::to_string(&reason) {
                    eval(format!("app.toast({j}, 'warn')"));
                }
                return;
            }
            launch_frozen_save(
                pending.frozen,
                pending.from_summary,
                pending.after_action,
                pending.after_remove_ids,
                state,
                eval,
                proxy,
            );
        }

        UiCommand::CancelFullClearPrompt => {
            state.invalidate_full_clear();
        }

        UiCommand::CancelOperation => {
            // Cancel ONLY the active foreground operation (NEVER cancel unrelated background snapshots during save!)
            if state.busy_saving {
                state.save_cancel.store(true, Ordering::Relaxed);
                eval("app.toast('Остановка сохранения…', 'info')".into());
            } else if state.busy_importing {
                state.import_cancel.store(true, Ordering::Relaxed);
                eval("app.toast('Остановка добавления файлов…', 'info')".into());
            }
        }

        UiCommand::CancelImport => {
            state.import_cancel.store(true, Ordering::Relaxed);
            eval("app.toast('Остановка добавления файлов…', 'info')".into());
        }

        UiCommand::CancelSnapshots => {
            state.snapshot_cancel.store(true, Ordering::Relaxed);
            state.snapshot_pool.clear_pending();
            eval("app.toast('Фоновое построение снимков остановлено', 'info')".into());
        }

        UiCommand::CancelSave => {
            state.save_cancel.store(true, Ordering::Relaxed);
            eval("app.toast('Остановка сохранения…', 'info')".into());
        }

        UiCommand::ReloadFiles { ids, reapply_edits } => {
            if ids.is_empty() {
                return;
            }
            state.invalidate_full_clear();
            // Tag each file with (reload_req_seq, content_generation, draft_version) so late Ok/Err
            // responses can NEVER clobber a newer reload, save, or draft edit (Task 02 §1.2)!
            let jobs: Vec<(u64, u64, u64, u64, PathBuf)> = {
                let ws = state.ws.lock().unwrap();
                let mut out = Vec::new();
                for &id in &ids {
                    if let Some(e) = ws.entry(id) {
                        if matches!(e.last_op, LastOperation::Saving) {
                            continue;
                        }
                        state.reload_seq = state.reload_seq.wrapping_add(1);
                        let rseq = state.reload_seq;
                        state.latest_reload_req.insert(id, rseq);
                        out.push((
                            id,
                            rseq,
                            e.content_generation,
                            e.draft_version,
                            e.path.clone(),
                        ));
                    }
                }
                out
            };
            if jobs.is_empty() {
                return;
            }
            let proxy_bg = proxy.clone();
            std::thread::spawn(move || {
                let mut results = Vec::with_capacity(jobs.len());
                for (id, rseq, exp_gen, exp_draft, path) in jobs {
                    let res = Workspace::read_file_for_reload(&path);
                    results.push((id, rseq, exp_gen, exp_draft, res));
                }
                let _ = proxy_bg.send_event(UserEvent::ReloadFinished {
                    reapply_edits,
                    results,
                });
            });
        }

        UiCommand::InspectDisk { id } => {
            // Strictly enforce single selection IN RUST too!
            if state.selected_ids.len() != 1 || state.selected_ids[0] != id {
                eval("app.toast('«Все данные файла…» доступно только для одного выбранного MP3', 'warn')".into());
                return;
            }
            let target = {
                let ws = state.ws.lock().unwrap();
                ws.entry(id).map(|e| {
                    (
                        e.path.clone(),
                        e.file_name.clone(),
                        e.file_size,
                        e.content_generation,
                    )
                })
            };
            let Some((path, file_name, file_size, content_gen)) = target else {
                eval("app.toast('Выбранный файл не найден', 'err')".into());
                return;
            };
            state.latest_inspect_req = state.latest_inspect_req.wrapping_add(1);
            let req_id = state.latest_inspect_req;
            state.latest_raw_req = 0;
            state.active_inspect_file_id = Some(id);
            state.active_inspect_gen = Some(content_gen);
            state.inspected_disk = None;
            let proxy_bg = proxy.clone();
            std::thread::spawn(move || {
                let res = Workspace::inspect_path_from_disk_for_id(
                    Some(id),
                    &path,
                    &file_name,
                    file_size,
                );
                let _ = proxy_bg.send_event(UserEvent::InspectReady {
                    req_id,
                    file_id: id,
                    content_generation: content_gen,
                    result: res,
                });
            });
        }

        UiCommand::CloseDiskInspector => {
            state.active_inspect_file_id = None;
            state.active_inspect_gen = None;
            state.inspected_disk = None;
            state.latest_inspect_req = state.latest_inspect_req.wrapping_add(1);
            state.latest_raw_req = state.latest_raw_req.wrapping_add(1);
        }

        UiCommand::InspectSyltPage { id, inspection_id, frame_offset, cursor, request } => {
            let generation = state.ws.lock().unwrap().entry(id).map(|e| e.content_generation);
            if state.selected_ids.as_slice() != [id]
                || state.active_inspect_file_id != Some(id)
                || state.latest_inspect_req != inspection_id
                || generation.is_none()
                || state.active_inspect_gen != generation
            {
                return;
            }
            if let Some(inspection) = &state.inspected_disk {
                let page = inspection.sylt_page(frame_offset, cursor);
                if let Ok(json) = serde_json::to_string(&page) {
                    eval(format!("app.showSyltPage({inspection_id}, {request}, {json})"));
                }
            }
        }

        UiCommand::InspectRawSlice { id, inspection_id, request_id, offset, len } => {
            request_raw_page(state, proxy, id, inspection_id, request_id, RawInspectMode::RawDiskBytes,
                offset, len, 0, 64 * 1024, false);
        }
        UiCommand::InspectRawPage { id, inspection_id, request_id, mode, base_offset,
            raw_total_len, page_offset, page_size, strip_unsync } => {
            request_raw_page(state, proxy, id, inspection_id, request_id, mode,
                base_offset, raw_total_len, page_offset, page_size, strip_unsync);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn request_raw_page(state: &mut AppState, proxy: &EventLoopProxy<UserEvent>, file_id: u64,
    inspection_id: u64, req_id: u64, mode: RawInspectMode, base_offset: u64, raw_total_len: usize,
    page_offset: usize, page_size: usize, strip_unsync: bool) {
    if state.selected_ids.as_slice() != [file_id] || state.latest_inspect_req != inspection_id
        || state.active_inspect_file_id != Some(file_id) || req_id <= state.latest_raw_req { return; }
    let Some(content_generation) = state.active_inspect_gen else { return };
    if state.ws.lock().unwrap().entry(file_id).map(|entry| entry.content_generation) != Some(content_generation) {
        return;
    }
    let Some(inspection) = state.inspected_disk.clone() else { return };
    state.latest_raw_req = req_id;
    let proxy = proxy.clone();
    std::thread::spawn(move || {
        let result = inspection.raw_page(mode, base_offset, raw_total_len, page_offset, page_size, strip_unsync);
        let _ = proxy.send_event(UserEvent::RawPageReady { inspection_id, req_id, file_id, content_generation, result });
    });
}

fn try_continue_after_save(
    after_action: &Option<String>,
    after_remove_ids: &Option<Vec<u64>>,
    cancelled: bool,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) -> bool {
    if cancelled {
        return false;
    }
    let Some(act) = after_action else {
        return false;
    };
    if act == "closeApp" {
        let remaining = state.ws.lock().unwrap().unsaved_ids_in(None);
        if remaining.is_empty() {
            let _ = proxy.send_event(UserEvent::ForceQuit);
            return true;
        }
    } else if act == "removeFiles" {
        if let Some(rids) = after_remove_ids {
            let mut ws = state.ws.lock().unwrap();
            if ws.unsaved_ids_in(Some(rids)).is_empty() {
                ws.remove_entries(rids);
                drop(ws);
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
                return false;
            }
        }
    }
    false
}

/// Process a `UserEvent` on the main event loop. Returns `true` if the application should exit.
pub fn handle_user_event(
    ev: UserEvent,
    state: &mut AppState,
    eval: &dyn Fn(String),
    proxy: &EventLoopProxy<UserEvent>,
    #[cfg(target_os = "macos")] menus: Option<&MacMenus>,
) -> bool {
    match ev {
        UserEvent::ForceQuit => {
            state.import_cancel.store(true, Ordering::Relaxed);
            state.snapshot_cancel.store(true, Ordering::Relaxed);
            state.save_cancel.store(true, Ordering::Relaxed);
            state.snapshot_pool.clear_pending();
            return true;
        }

        UserEvent::DragVisual { active, over_list } => {
            eval(format!("app.setDropActive({active}, {over_list})"));
        }

        UserEvent::NativeDrop { paths, position } => {
            handle_native_drop(paths, position, state, eval, proxy);
        }

        UserEvent::Menu(menu_id) => match menu_id.as_str() {
            "app.quit" => {
                if state.busy_saving {
                    eval("app.toast('Идёт сохранение – дождитесь завершения или нажмите «Остановить»', 'warn')".into());
                } else {
                    state.pending_close_check = true;
                    eval("app.flushBeforeClose()".into());
                }
            }
            "file.addFiles" => eval("uiPickFiles()".into()),
            "file.addFolder" => eval("openFolderModal()".into()),
            "file.save" => eval("triggerMenuSave()".into()),
            "file.remove" => eval("requestRemoveSelected()".into()),
            "edit.selectAll" => eval("handleSelectAllShortcut()".into()),
            "meta.autonumber" => eval("openAutonumberModal()".into()),
            "meta.extras" => eval("openMetadata()".into()),
            "meta.inspect" => eval("openSelectedDiskInspector()".into()),
            _ => {}
        },

        UserEvent::ImportProgress { done, total } => {
            eval(format!(
                "app.saveProgress({{done:{done},total:{total},current:'Индексация MP3…'}})"
            ));
        }

        UserEvent::AddChunk { staged } => {
            let was_first_chunk = state.streamed_added_ids.is_empty();
            let (added_ids, jobs, chunk_rows, total_files, snap_pending, snap_total, is_manual_order) = {
                let mut ws = state.ws.lock().unwrap();
                let rep = ws.commit_staged_entries(staged, vec![], 0);
                let jobs = collect_snapshot_jobs(&ws, &rep.added_ids);
                let is_manual = matches!(ws.sort_mode, SortMode::Manual);
                let chunk_rows: Vec<RowDto> = if !was_first_chunk && is_manual {
                    let added_set: HashSet<u64> = rep.added_ids.iter().copied().collect();
                    ws.entries
                        .iter()
                        .filter(|e| added_set.contains(&e.id))
                        .map(build_row_dto)
                        .collect()
                } else {
                    Vec::new()
                };
                let sp = ws
                    .entries
                    .iter()
                    .filter(|e| e.loading_snapshot && e.fs_restriction.is_none())
                    .count();
                let st = ws.entries.iter().filter(|e| e.fs_restriction.is_none()).count();
                (rep.added_ids, jobs, chunk_rows, ws.entries.len(), sp, st, is_manual)
            };
            state.streamed_added_ids.extend_from_slice(&added_ids);
            let sel_changed = !added_ids.is_empty() && state.selected_ids.is_empty();
            if sel_changed {
                state.selected_ids = vec![added_ids[0]];
            }
            if was_first_chunk || sel_changed || !is_manual_order {
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            } else if let Ok(rows_j) = serde_json::to_string(&chunk_rows) {
                eval(format!(
                    "app.appendRows({{rows:{rows_j},totalFiles:{total_files},snapshotPending:{snap_pending},snapshotTotal:{snap_total}}})"
                ));
            }
            if !jobs.is_empty() && !state.snapshot_cancel.load(Ordering::Relaxed) {
                spawn_snapshot_workers(&state.snapshot_pool, jobs, state.snapshot_cancel.clone(), proxy.clone());
            }
        }

        UserEvent::AddFinished {
            report,
            remaining_staged,
            cancelled,
        } => {
            state.busy_importing = false;
            eval("app.setBusy(null)".into());
            let (mut final_report, jobs) = if !remaining_staged.is_empty() {
                let mut ws = state.ws.lock().unwrap();
                let rep = ws.commit_staged_entries(
                    remaining_staged,
                    report.skipped,
                    report.duplicates_skipped,
                );
                let jobs = collect_snapshot_jobs(&ws, &rep.added_ids);
                (rep, jobs)
            } else {
                (report, vec![])
            };
            let mut all_added = std::mem::take(&mut state.streamed_added_ids);
            all_added.extend(final_report.added_ids);
            final_report.added_ids = all_added;
            if !final_report.added_ids.is_empty() && state.selected_ids.is_empty() {
                state.selected_ids = vec![final_report.added_ids[0]];
            }
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if cancelled {
                eval("app.toast('Добавление файлов остановлено', 'info')".into());
            } else if let Ok(json) = serde_json::to_string(&final_report) {
                eval(format!("app.onAddReport({json})"));
            }
            if !jobs.is_empty() && !state.snapshot_cancel.load(Ordering::Relaxed) {
                spawn_snapshot_workers(&state.snapshot_pool, jobs, state.snapshot_cancel.clone(), proxy.clone());
            }
        }

        UserEvent::SnapshotDone {
            id,
            generation,
            result,
        } => {
            let is_err = result.is_err();
            let (remaining, total) = {
                let mut ws_guard = state.ws.lock().unwrap();
                ws_guard.apply_background_snapshot_for_gen(id, generation, result);
                let rem = ws_guard
                    .entries
                    .iter()
                    .filter(|e| e.loading_snapshot && e.fs_restriction.is_none())
                    .count();
                let tot = ws_guard
                    .entries
                    .iter()
                    .filter(|e| e.fs_restriction.is_none())
                    .count();
                (rem, tot)
            };
            if remaining == 0 || is_err {
                state.pending_snap_ui_updates = 0;
                state.last_snap_ui_at = std::time::Instant::now();
                push_sync(
                    state,
                    eval,
                    #[cfg(target_os = "macos")]
                    menus,
                );
            } else if state.last_snap_ui_at.elapsed() >= std::time::Duration::from_millis(40) {
                state.last_snap_ui_at = std::time::Instant::now();
                eval(format!(
                    "app.setSnapshotPending({{pending:{remaining},total:{total}}})"
                ));
            }
        }

        UserEvent::SaveProgress {
            done,
            total,
            current,
        } => {
            if let Ok(cur_j) = serde_json::to_string(&current) {
                eval(format!(
                    "app.saveProgress({{done:{done},total:{total},current:{cur_j}}})"
                ));
            }
        }

        UserEvent::FullClearSnapshotsReady {
            orig_frozen,
            from_summary,
            after_action,
            after_remove_ids,
            cancelled,
        } => {
            state.busy_saving = false;
            eval("app.setBusy(null)".into());
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if cancelled {
                let mut report = SaveReport::default();
                let mut accounted = HashSet::new();
                state.ws.lock().unwrap().record_cancelled_unprocessed(
                    &orig_frozen.plan.selected_ids,
                    &mut accounted,
                    &mut report,
                );
                if let Ok(json) = serde_json::to_string(&report) {
                    eval(format!("app.onSaveReport({json})"));
                }
                return false;
            }
            // Revalidate after snapshot preparation; bind one-time token ONLY to fully-snapshotted plan!
            let revalidated = state
                .ws
                .lock()
                .unwrap()
                .revalidate_plan_after_snapshots(&orig_frozen);
            match revalidated {
                Ok(fresh_frozen) if !fresh_frozen.plan.full_clear_ids.is_empty() => {
                    let count = fresh_frozen.plan.full_clear_ids.len();
                    let token = state.next_token();
                    state.pending_full_clear = Some(PendingFullClear {
                        token: token.clone(),
                        frozen: fresh_frozen,
                        from_summary,
                        after_action,
                        after_remove_ids,
                    });
                    let tok_j = serde_json::to_string(&token).unwrap_or("\"\"".into());
                    eval(format!("app.confirmFullClear({{count:{count},token:{tok_j}}})"));
                }
                Ok(_) => {
                    eval("app.toast('Набор файлов для полной очистки изменился – повторите сохранение', 'warn')".into());
                }
                Err(msg) => {
                    if let Ok(j) = serde_json::to_string(&msg) {
                        eval(format!("app.toast({j}, 'warn')"));
                    }
                }
            }
        }

        UserEvent::SaveNeedsReconfirm { message } => {
            state.busy_saving = false;
            eval("app.setBusy(null)".into());
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if let Ok(j) = serde_json::to_string(&message) {
                eval(format!("app.toast({j}, 'warn')"));
            }
        }

        UserEvent::SaveFinished {
            report,
            from_summary,
            after_action,
            after_remove_ids,
        } => {
            state.busy_saving = false;
            if from_summary {
                state.summary_open = false;
                state.summary_for_save = false;
                state.summary_excluded.clear();
                eval("app.closeSummary()".into());
            }
            eval("app.setBusy(null)".into());
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );

            // Refresh open disk inspector if one of the saved files is currently inspected!
            if !report.saved.is_empty() {
                let saved_ids: Vec<u64> = report.saved.iter().map(|(id, _)| *id).collect();
                if let Ok(sj) = serde_json::to_string(&saved_ids) {
                    eval(format!("app.refreshDiskInspectorIfOpen({sj})"));
                }
            }

            if try_continue_after_save(
                &after_action,
                &after_remove_ids,
                report.cancelled,
                state,
                eval,
                proxy,
                #[cfg(target_os = "macos")]
                menus,
            ) {
                return false;
            }

            if let Ok(json) = serde_json::to_string(&report) {
                eval(format!("app.onSaveReport({json})"));
            }
        }

        UserEvent::ReloadFinished {
            reapply_edits,
            results,
        } => {
            let mut errs = Vec::new();
            let mut applied_any = false;
            {
                let mut ws = state.ws.lock().unwrap();
                for (id, rseq, exp_gen, exp_draft, res) in results {
                    // Reject stale / out-of-order reload responses (BOTH Ok and Err!)
                    if state.latest_reload_req.get(&id).copied() != Some(rseq) {
                        continue;
                    }
                    let gen_before = ws.entry(id).map(|e| e.content_generation);
                    let res_commit = ws.commit_reload_result_checked(
                        id,
                        Some(exp_gen),
                        Some(exp_draft),
                        reapply_edits,
                        res,
                    );
                    let gen_after = ws.entry(id).map(|e| e.content_generation);
                    match res_commit {
                        Ok(()) => {
                            if gen_after != gen_before {
                                applied_any = true;
                            }
                        }
                        Err(e) => errs.push(e),
                    }
                }
            }
            push_sync(
                state,
                eval,
                #[cfg(target_os = "macos")]
                menus,
            );
            if !errs.is_empty() {
                if let Ok(j) = serde_json::to_string(&errs.join("; ")) {
                    eval(format!("app.toast({j}, 'err')"));
                }
            } else if applied_any {
                let msg = if reapply_edits {
                    "Файлы перечитаны, явные правки применены"
                } else {
                    "Файлы перечитаны с диска"
                };
                eval(format!("app.toast('{msg}', 'ok')"));
            }
        }

        UserEvent::CoverLoaded {
            req_seq,
            targets,
            result,
        } => {
            if req_seq != state.cover_req_seq.load(Ordering::Relaxed) {
                return false;
            }
            let valid_ids: Vec<u64> = {
                let ws = state.ws.lock().unwrap();
                targets.into_iter().filter_map(|(id, generation, draft)| {
                    let entry = ws.entry(id)?;
                    (entry.content_generation == generation && entry.draft_version == draft
                        && !entry.externally_modified && !matches!(entry.last_op, LastOperation::Saving))
                        .then_some(id)
                }).collect()
            };
            if valid_ids.is_empty() {
                return false;
            }
            match result {
                Ok(pic) => {
                    state.invalidate_full_clear();
                    let mut req = BatchEditRequest::default();
                    req.front_cover = BatchFieldAction::Replace(pic);
                    state.ws.lock().unwrap().apply_batch_edit(&valid_ids, &req);
                    push_sync(
                        state,
                        eval,
                        #[cfg(target_os = "macos")]
                        menus,
                    );
                }
                Err(err) => {
                    if let Ok(j) = serde_json::to_string(&err) {
                        eval(format!("app.toast({j}, 'err')"));
                    }
                }
            }
        }

        UserEvent::InspectReady {
            req_id,
            file_id,
            content_generation,
            result,
        } => {
            let live_gen = state
                .ws
                .lock()
                .unwrap()
                .entry(file_id)
                .map(|e| e.content_generation);
            // Drop stale responses if inspector closed, selection changed, or file generation advanced!
            if req_id != state.latest_inspect_req
                || state.active_inspect_file_id != Some(file_id)
                || state.selected_ids.len() != 1
                || state.selected_ids[0] != file_id
                || live_gen != Some(content_generation)
            {
                return false;
            }
            match result {
                Ok(insp) => {
                    if insp.fs_restriction.is_none() && let Err(error) = insp.check_version() {
                        if let Ok(json) = serde_json::to_string(&error) { eval(format!("app.toast({json}, 'err')")); }
                        return false;
                    }
                    if let Ok(json) = serde_json::to_string(&insp) {
                        eval(format!("app.showDiskInspector({json}, {req_id})"));
                        state.inspected_disk = Some(Arc::new(insp));
                    }
                }
                Err(err) => {
                    if let Ok(j) = serde_json::to_string(&err) {
                        eval(format!("app.toast({j}, 'err')"));
                    }
                }
            }
        }

        UserEvent::RawPageReady { inspection_id, req_id, file_id, content_generation, result } => {
            let live_gen = state.ws.lock().unwrap().entry(file_id).map(|entry| entry.content_generation);
            if req_id != state.latest_raw_req || state.latest_inspect_req != inspection_id
                || state.selected_ids.as_slice() != [file_id] || state.active_inspect_file_id != Some(file_id)
                || state.active_inspect_gen != Some(content_generation) || live_gen != Some(content_generation) {
                return false;
            }
            let Some(inspection) = &state.inspected_disk else { return false };
            let result = result.and_then(|page| inspection.check_version().map(|()| page));
            if let Ok(json) = serde_json::to_string(&result) {
                eval(format!("app.showRawPage({file_id}, {inspection_id}, {req_id}, {json})"));
            }
        }

        UserEvent::Ipc(msg) => {
            handle_ipc_raw(
                &msg,
                state,
                eval,
                proxy,
                #[cfg(target_os = "macos")]
                menus,
            );
        }
    }
    false
}

pub fn run_gui() -> wry::Result<()> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    #[cfg(target_os = "macos")]
    let menus = setup_macos_menu(proxy.clone());

    let window = WindowBuilder::new()
        .with_title("Retag")
        .with_inner_size(LogicalSize::new(1220.0, 780.0))
        .with_min_inner_size(LogicalSize::new(900.0, 600.0))
        .build(&event_loop)
        .expect("window");

    let ws = Arc::new(Mutex::new(Workspace::new()));
    let ws_proto = ws.clone();
    let ws_previews = ws.clone();
    let (preview_sender, preview_receiver) =
        std::sync::mpsc::sync_channel::<(String, wry::RequestAsyncResponder)>(16);
    std::thread::spawn(move || {
        while let Ok((uri, responder)) = preview_receiver.recv() {
            responder.respond(handle_retagimg_request(&ws_previews, &uri));
        }
    });
    let p_ipc = proxy.clone();
    let p_drop = proxy.clone();
    let ws_drop = ws.clone();
    let dragging_files = Arc::new(AtomicBool::new(false));
    let win_width_shared = Arc::new(Mutex::new(1220.0_f64));
    let win_width_drop = win_width_shared.clone();

    let mut web_context = WebContext::new(Some(webview_data_dir()));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(ui_html())
        .with_navigation_handler(|uri| {
            // Never allow WebView to navigate away to dropped file:// URLs!
            !uri.starts_with("file://")
        })
        .with_asynchronous_custom_protocol("retagimg".into(), move |_id, request, responder| {
            let uri = request.uri().to_string();
            if uri.starts_with("retagimg://choice/") {
                if let Err(error) = preview_sender.try_send((uri, responder)) {
                    let (_, responder) = match error {
                        std::sync::mpsc::TrySendError::Full(job) | std::sync::mpsc::TrySendError::Disconnected(job) => job,
                    };
                    responder.respond(image_response(None));
                }
            } else {
                responder.respond(handle_retagimg_request(&ws_proto, &uri));
            }
        })
        .with_drag_drop_handler(move |ev| match ev {
            DragDropEvent::Enter { paths, position } => {
                if paths.is_empty() {
                    // Normal text drag inside inputs – let WebView handle it untouched!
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
                // Return true so WKWebView NEVER navigates to dropped file or double-handles drop!
                true
            }
            _ => false,
        })
        .with_ipc_handler(move |req| {
            let _ = p_ipc.send_event(UserEvent::Ipc(req.body().clone()));
        })
        .build(&window)?;

    let mut state = AppState::new(ws);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let eval = |js: String| {
            if let Err(e) = webview.evaluate_script(&js) {
                eprintln!("Retag JS eval error: {e}");
                let _ = webview.evaluate_script(
                    "app.toast('Ошибка обновления окна – черновики сохранены', 'err')",
                );
            }
        };

        match event {
            Event::WindowEvent {
                event: WindowEvent::Resized(phys),
                ..
            } => {
                let scale = window.scale_factor();
                let lw = phys.width as f64 / scale.max(1.0);
                state.window_logical_width = lw;
                *win_width_shared.lock().unwrap() = lw;
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if state.busy_saving {
                    eval("app.toast('Дождитесь окончания сохранения или нажмите «Остановить»', 'warn')".into());
                    return;
                }
                // Flush pending UI edits FIRST before checking unsaved_ids_in!
                state.pending_close_check = true;
                eval("app.flushBeforeClose()".into());
            }
            Event::UserEvent(ev) => {
                let should_exit = handle_user_event(
                    ev,
                    &mut state,
                    &eval,
                    &proxy,
                    #[cfg(target_os = "macos")]
                    Some(&menus),
                );
                if should_exit {
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}
