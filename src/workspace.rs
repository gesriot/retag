//! Workspace state manager: up to 1,000 MP3 files, deduplication by `(dev, ino)`,
//! atomic add-batch limit enforcement, stable numeric sorting, manual reordering,
//! batch editing, autonumbering (T5), unified save plan (T10), saving, reload modes,
//! and the "Все данные файла" disk inspector.

use crate::analyzer::{
    analyze_and_plan, build_source_accounting_expectations, friendly_frame_name, picture_type_label,
    lang_text_key, original_scalar_input, slash_source_encoding_id,
};
use crate::encoding::{LegacyEncoding, bytes_to_hex, nfc_eq, sha256_hex};
use crate::form::{FormField, FormState};
use crate::fs_macos::{
    FileIdentity, FileSnapshot, FsRestriction, ReplaceError, ScanReportItem, check_file_allowed,
    compute_file_snapshot, has_mp3_extension, lstat_no_materialize, next_op_seq,
    open_readonly_guarded, safe_replace_file_and_rescan,
    scan_folder_for_mp3_cancellable,
};
use crate::model::*;
use crate::tags::ScannedFile;
use crate::tags::id3v2::{BlobData, ParsedFrameContent, RawId3v2Frame, SyltFragment, undo_unsync};
use crate::tags::scan_mp3_file;
use crate::tags::writer::{
    OutputFrame, SourceAccountingExpectations, serialize_id3v24,
    verify_serialized_tag_against_accounting, verify_written_temp_file_with_accounting,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::AtomicBool;

pub const MAX_WORKSPACE_FILES: usize = 1_000;
pub const MAX_COVER_FILE_BYTES: usize = 64 * 1024 * 1024;

pub struct CoverPreviewRead {
    path: PathBuf,
    identity: FileIdentity,
    size: u64,
    mtime: (i64, i64),
    mime: &'static str,
    blob: BlobData,
    sha256: String,
}

impl CoverPreviewRead {
    pub fn load(&self) -> Option<(&'static str, Vec<u8>)> {
        let is_current = || check_file_allowed(&self.path).is_ok_and(|stat| {
            stat.identity == self.identity && stat.size == self.size
                && (stat.mtime_sec, stat.mtime_nsec) == self.mtime
        });
        if !is_current() {
            return None;
        }
        let bytes = self.blob.load_logical_bytes(Some(&self.path)).ok()?;
        if !is_current() || detect_allowed_image_mime(&bytes).ok()? != self.mime {
            return None;
        }
        if matches!(self.blob, BlobData::Inline(_)) && sha256_hex(&bytes) != self.sha256 {
            return None;
        }
        if self.mime == "image/png" {
            crate::cover_image::validate_png(&bytes).ok()?;
        } else {
            crate::cover_image::validate_jpeg(&bytes).ok()?;
        }
        is_current().then_some((self.mime, bytes))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortColumn {
    FileName,
    Title,
    Artist,
    Album,
    Track,
    Disc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortMode {
    Manual,
    Column { column: SortColumn, ascending: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MoveDirection {
    Up,
    Down,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddReport {
    pub added_ids: Vec<u64>,
    pub duplicates_skipped: usize,
    pub skipped: Vec<ScanReportItem>,
    pub limit_exceeded: bool,
    pub limit_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonumberOptions {
    pub start: u32,
    pub reset_per_disc: bool,
    pub set_total: bool,
    pub keep_leading_zeros: bool,
    pub min_digits: usize,
}

impl Default for AutonumberOptions {
    fn default() -> Self {
        Self {
            start: 1,
            reset_per_disc: false,
            set_total: false,
            keep_leading_zeros: true,
            min_digits: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonumberPreview {
    pub rows: Vec<AutonumberRow>,
    pub fingerprint: String,
    pub can_apply: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonumberRow {
    pub id: u64,
    pub file_name: String,
    pub disc: Option<u32>,
    pub number: Option<String>,
    pub problem: Option<String>,
    #[serde(skip)]
    pending: Option<AutonumberTrackEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BatchFieldAction<T> {
    Keep,
    Replace(T),
    Clear,
}

impl<T> Default for BatchFieldAction<T> {
    fn default() -> Self {
        BatchFieldAction::Keep
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchEditRequest {
    pub album: BatchFieldAction<String>,
    pub year: BatchFieldAction<String>,
    pub artists: BatchFieldAction<Vec<String>>,
    pub disc: BatchFieldAction<String>,
    pub front_cover: BatchFieldAction<NewPictureData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchArtistTarget {
    pub id: u64,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchArtistRowChange {
    pub index: usize,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchArtistAddition {
    pub id: String,
    pub value: String,
}

impl FileEntry {
    /// Bind the positions of the common form to this file's current TPE1 projection.
    pub fn batch_artist_token(&self) -> Option<String> {
        let analysis = self.analysis.as_ref()?;
        let rows = analysis.list_views.get("TPE1")?;
        let conflict = analysis.conflicts.iter().find(|c| c.frame_id == "TPE1")
            .map(|c| (&c.fingerprint, c.chosen_index));
        let fingerprint = sha256_hex(format!("{rows:?}:{:?}:{conflict:?}", analysis.artists).as_bytes());
        Some(self.review_token(&fingerprint))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavePlan {
    pub selected_ids: Vec<u64>,
    pub requires_summary: bool,
    pub waiting_for_snapshots: Vec<u64>,
    pub ready_to_write_ids: Vec<u64>,  // M
    pub unchanged_ids: Vec<u64>,       // U
    pub not_ready_ids: Vec<u64>,       // K
    pub excluded_ids: Vec<u64>,        // E
    pub full_clear_ids: Vec<u64>,      // Subset of M turning meaningful source data into P0
    pub not_ready_reasons: Vec<(u64, String, String)>, // (id, file_name, reason)
    /// Frozen per-file version/snapshot anchors captured when the plan was constructed so stale
    /// plans can NEVER execute mutated drafts or unexpected full clears (Task 02 §1.3)!
    #[serde(skip)]
    pub targets: HashMap<u64, FrozenTarget>,
}

/// Frozen per-file version anchor bound to a `SavePlan` / `FrozenSavePlan` (prevents TOCTOU draft/snapshot drift!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenTarget {
    pub id: u64,
    pub file_name: String,
    pub path: PathBuf,
    pub content_generation: u64,
    pub draft_version: u64,
    pub snapshot_full_sha256: Option<String>,
    pub is_full_clear: bool,
}

/// Immutable save plan binding exact selection, exclusions, content generations, draft versions,
/// and snapshot hashes so GUI and core share one single verified save pipeline.
#[derive(Debug, Clone)]
pub struct FrozenSavePlan {
    pub plan: SavePlan,
    pub excluded_in_summary: HashSet<u64>,
    pub targets: HashMap<u64, FrozenTarget>,
}

/// Prepared save payload ready to be serialized & written OFF the workspace mutex.
#[derive(Debug, Clone)]
pub struct PreparedSaveJob {
    pub id: u64,
    pub file_name: String,
    pub path: PathBuf,
    pub content_generation: u64,
    pub draft_version: u64,
    pub snapshot: FileSnapshot,
    pub out_frames: Vec<OutputFrame>,
    pub accounting: SourceAccountingExpectations,
}

/// Result of executing a `PreparedSaveJob` off-mutex, ready to be committed back to `Workspace`.
#[derive(Debug)]
pub struct ExecutedSaveJob {
    pub id: u64,
    pub file_name: String,
    pub content_generation: u64,
    pub draft_version: u64,
    pub result: Result<(FileSnapshot, ScannedFile), ReplaceError>,
}

/// Mode for paginated raw inspection (distinguishing on-disk bytes from de-unsynced logical payload!).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RawInspectMode {
    RawDiskBytes,
    LogicalPayload,
}

/// One page of raw hex/text bytes returned by `load_raw_page_for_inspector`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawPageResult {
    pub mode: RawInspectMode,
    pub base_offset: u64,
    pub total_len: usize,
    pub page_offset: usize,
    pub page_len: usize,
    pub absolute_start: u64,
    pub absolute_end: u64,
    pub has_prev: bool,
    pub has_next: bool,
    pub hex: String,
    pub text: String,
}

/// Pre-indexed candidate staged off-mutex before committing into `Workspace`.
#[derive(Debug, Clone)]
pub struct StagedEntryData {
    pub path: PathBuf,
    pub file_name: String,
    pub identity: Option<FileIdentity>,
    pub file_size: u64,
    pub indexed_mtime_sec: i64,
    pub indexed_mtime_nsec: i64,
    pub fs_restriction: Option<FsRestriction>,
    pub scanned: Option<ScannedFile>,
    pub analysis: Option<AnalyzedFile>,
    pub original_extra_keys: HashSet<String>,
}

/// Outcome of staging a single candidate path off-mutex.
#[derive(Debug)]
pub enum StagePathOutcome {
    Ready(StagedEntryData),
    Skipped(ScanReportItem),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveReport {
    pub saved: Vec<(u64, String)>,
    pub unchanged: Vec<(u64, String)>,
    pub skipped: Vec<(u64, String, String)>,
    pub unsupported: Vec<(u64, String, String)>,
    pub errors: Vec<(u64, String, String)>,
    pub cancelled: bool,
}

/// Complete disk inspection result for the "Все данные файла" window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiskInspection {
    pub file_name: String,
    pub path: String,
    pub file_size: u64,
    pub preserved_start: u64,
    pub preserved_len: u64,
    pub fs_restriction: Option<String>,
    pub audio_info: Option<crate::mpeg::AudioInfo>,
    pub ambiguous_boundaries: Vec<String>,
    pub blocks: Vec<InspectedBlock>,
    pub conflicts: Vec<ConflictItem>,
    pub auto_notes: Vec<String>,
    #[serde(skip)]
    source: Option<Arc<InspectionSource>>,
}

#[derive(Debug)]
struct InspectionSource {
    path: PathBuf,
    stat: crate::fs_macos::FileStat,
    records: HashMap<u64, PagedSylt>,
}

#[derive(Debug)]
struct PagedSylt {
    description: String,
    unit: u8,
    fragments: Vec<(String, u32)>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SyltPageCursor {
    pub row: usize,
    pub offset: usize,
}

#[derive(Debug, Serialize)]
pub struct SyltPage {
    pub text: String,
    pub next: Option<SyltPageCursor>,
}

const INSPECTION_CHANGED: &str = "Файл изменился – откройте инспектор заново";

fn inspector_read_error(error: FsRestriction) -> String {
    match error {
        FsRestriction::ChangedDuringRead => INSPECTION_CHANGED.into(),
        other => other.message_ru(),
    }
}

impl FileDiskInspection {
    pub fn check_version(&self) -> Result<(), String> {
        let source = self.source.as_ref().ok_or_else(|| "Данные инспектора недоступны".to_owned())?;
        let current = check_file_allowed(&source.path).map_err(|reason| reason.message_ru())?;
        if source.stat.same_version(&current) { Ok(()) } else { Err(INSPECTION_CHANGED.into()) }
    }

    pub fn raw_page(&self, mode: RawInspectMode, base_offset: u64, raw_total_len: usize,
        page_offset: usize, page_size: usize, strip_unsync: bool) -> Result<RawPageResult, String> {
        let source = self.source.as_ref().ok_or_else(|| "Данные инспектора недоступны".to_owned())?;
        let known = self.blocks.iter().any(|block| {
            (mode == RawInspectMode::RawDiskBytes && !strip_unsync
                && block.raw_block_offset == base_offset && block.raw_block_len == raw_total_len as u64)
            || block.frames.iter().any(|frame| match mode {
                RawInspectMode::RawDiskBytes => !strip_unsync
                    && frame.raw_offset == Some(base_offset) && frame.raw_len == Some(raw_total_len),
                RawInspectMode::LogicalPayload => frame.payload_offset == Some(base_offset)
                    && frame.payload_raw_len == Some(raw_total_len) && frame.payload_unsync == strip_unsync,
            })
        });
        if !known { return Err("Диапазон отсутствует в открытом инспекторе".into()); }
        let mut guarded = open_readonly_guarded(&source.path).map_err(|error| error.message_ru())?;
        if !source.stat.same_version(&guarded.stat) { return Err(INSPECTION_CHANGED.into()); }
        guarded.read_versioned(&source.path, |file| {
            Workspace::read_raw_page(file, mode, base_offset, raw_total_len, page_offset, page_size, strip_unsync)
        }).map_err(inspector_read_error)?
    }

    pub fn sylt_page(&self, frame_offset: u64, mut cursor: SyltPageCursor) -> Result<SyltPage, String> {
        let unavailable = || "Запись SYLT недоступна – откройте инспектор заново".to_owned();
        let data = self.source.as_ref().ok_or_else(unavailable)?;
        let source = data.records.get(&frame_offset).ok_or_else(unavailable)?;
        self.check_version()?;
        let row_count = source.fragments.len() + 1;
        if cursor.row >= row_count {
            return Err(unavailable());
        }
        const PAGE_BYTES: usize = 8192;
        let mut text = String::new();
        while cursor.row < row_count && text.len() + 64 <= PAGE_BYTES {
            let (prefix, value) = if cursor.row == 0 {
                ("Описание – ".into(), source.description.as_str())
            } else {
                let (fragment, timestamp) = &source.fragments[cursor.row - 1];
                (sylt_time_prefix(source.unit, *timestamp), fragment.as_str())
            };
            let remaining = value.get(cursor.offset..).ok_or_else(unavailable)?;
            if cursor.offset == 0 {
                text.push_str(&prefix);
            }
            let cut = remaining.floor_char_boundary((PAGE_BYTES - text.len() - 1).min(remaining.len()));
            text.push_str(&remaining[..cut]);
            if cut < remaining.len() {
                cursor.offset += cut;
                break;
            }
            text.push('\n');
            cursor = SyltPageCursor { row: cursor.row + 1, offset: 0 };
        }
        Ok(SyltPage { text, next: (cursor.row < row_count).then_some(cursor) })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectedBlock {
    pub kind: String,
    pub offset: u64,
    pub length: u64,
    pub location: String,
    pub flags_summary: String,
    pub structural_error: Option<String>,
    pub is_reliably_empty: bool,
    pub frames: Vec<InspectedRecord>,
    pub raw_block_hex_preview: Option<String>,
    pub raw_block_text_preview: Option<String>,
    pub raw_block_truncated: bool,
    pub raw_block_offset: u64,
    pub raw_block_len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectedRecord {
    pub id: String,
    pub friendly_name: String,
    pub encoding: String,
    pub flags: String,
    pub size: usize,
    pub value: String,
    pub is_binary: bool,
    pub is_unsupported: bool,
    pub raw_offset: Option<u64>,
    pub raw_len: Option<usize>,
    pub payload_offset: Option<u64>,
    pub payload_raw_len: Option<usize>,
    pub logical_len: Option<usize>,
    pub payload_unsync: bool,
    pub raw_hex_preview: Option<String>,
    pub raw_truncated: bool,
    pub picture_type: Option<u8>,
    pub picture_mime: Option<String>,
    pub picture_data_url: Option<String>,
    #[serde(default)]
    pub sylt_paginated: bool,
}

/// Workspace holding the active file list (up to 1,000 MP3 files).
pub struct Workspace {
    pub entries: Vec<FileEntry>,
    pub sort_mode: SortMode,
    next_id: u64,
    pub(crate) form: Mutex<FormState>,
}

#[derive(Clone, Copy)]
pub(crate) enum DraftReset {
    Basic,
    WholeList,
    ListRows,
    Extra,
    Split,
    ReviewSplit,
    Transfer,
}

pub(crate) fn basic_flag_exclusions(key: &str) -> [String; 3] {
    [
        format!("readonly:{key}"),
        format!("flag_tap:basic:{key}"),
        format!("flag_fap:basic:{key}"),
    ]
}

#[derive(Default)]
pub(crate) struct DraftEffects<'a> {
    resets: Vec<(&'a str, DraftReset)>,
    clear_failed_operation: bool,
    artist_layout_changed: bool,
}

impl<'a> DraftEffects<'a> {
    pub(crate) fn reset(&mut self, key: &'a str, reset: DraftReset) {
        self.resets.push((key, reset));
    }

    pub(crate) fn clear_failed_operation(&mut self) {
        self.clear_failed_operation = true;
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

/// Expand a mixed list of dropped/picked files and folders into `(path, explicit_file_pick)` candidates
/// under `DatalessGuard`, respecting `include_subfolders` and cancellation, without ever following
/// symlink directories or materializing dataless directories!
pub fn expand_input_paths(
    paths: &[PathBuf],
    include_subfolders: bool,
    cancel: Option<&AtomicBool>,
) -> (Vec<(PathBuf, bool)>, Vec<ScanReportItem>) {
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();

    for p in paths {
        if let Some(c) = cancel {
            if c.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
        }
        match lstat_no_materialize(p) {
            Ok(st) if st.is_dir && !st.is_symlink => {
                if st.is_dataless {
                    skipped.push(ScanReportItem {
                        path: p.display().to_string(),
                        reason: "Облачный каталог не загружен локально (dataless) – пропуск без загрузки".into(),
                    });
                } else {
                    let scan = scan_folder_for_mp3_cancellable(p, include_subfolders, cancel);
                    for mp3 in scan.candidate_mp3s {
                        candidates.push((mp3, false));
                    }
                    skipped.extend(scan.skipped);
                }
            }
            Ok(st) if st.is_symlink => {
                // Never follow symlink dirs; if .mp3 file symlink, pass as explicit so T8 records reason!
                if has_mp3_extension(p) {
                    candidates.push((p.clone(), true));
                } else {
                    skipped.push(ScanReportItem {
                        path: p.display().to_string(),
                        reason: "Символическая ссылка не поддерживается в первой версии".into(),
                    });
                }
            }
            Ok(_) => {
                candidates.push((p.clone(), true));
            }
            Err(FsRestriction::DatalessStub) => {
                if has_mp3_extension(p) {
                    candidates.push((p.clone(), true));
                } else {
                    skipped.push(ScanReportItem {
                        path: p.display().to_string(),
                        reason: "Облачный объект не загружен локально (dataless) – пропуск без загрузки".into(),
                    });
                }
            }
            Err(r) => {
                skipped.push(ScanReportItem {
                    path: p.display().to_string(),
                    reason: r.message_ru(),
                });
            }
        }
    }
    (candidates, skipped)
}

/// Inspect and Phase-1 index a single candidate path COMPLETELY OFF the Workspace mutex!
/// Enforces `.mp3` case-insensitive extension, `DatalessGuard`, symlink/hardlink/dataless checks,
/// MPEG presence check, and clean analysis.
pub fn stage_candidate_path(path: &Path, explicit_file_pick: bool) -> StagePathOutcome {
    let path_str = path.display().to_string();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path_str.clone());

    if !has_mp3_extension(path) {
        return StagePathOutcome::Skipped(ScanReportItem {
            path: path_str,
            reason: "Неподдерживаемое расширение файла (требуется .mp3)".into(),
        });
    }

    let make_restricted = |identity: Option<FileIdentity>, file_size: u64, r: FsRestriction| {
        StagePathOutcome::Ready(StagedEntryData {
            path: path.to_path_buf(),
            file_name: file_name.clone(),
            identity,
            file_size,
            indexed_mtime_sec: 0,
            indexed_mtime_nsec: 0,
            fs_restriction: Some(r),
            scanned: None,
            analysis: None,
            original_extra_keys: HashSet::new(),
        })
    };

    let st = match lstat_no_materialize(path) {
        Ok(s) => s,
        Err(FsRestriction::DatalessStub) => {
            return make_restricted(None, 0, FsRestriction::DatalessStub);
        }
        Err(r) => {
            return StagePathOutcome::Skipped(ScanReportItem {
                path: path_str,
                reason: r.message_ru(),
            });
        }
    };

    match check_file_allowed(path) {
        Ok(checked_st) => match open_readonly_guarded(path) {
            Ok(mut guarded) => {
                let open_st = guarded.stat;
                match scan_mp3_file(&mut guarded.file) {
                    Ok(scanned) => {
                        if scanned.audio_info.is_none() && scanned.ambiguous_boundaries.is_empty() {
                            return StagePathOutcome::Skipped(ScanReportItem {
                                path: path_str,
                                reason: "Файл не содержит корректного MP3-аудио".into(),
                            });
                        }
                        let (analysis, _) = analyze_and_plan(
                            &scanned,
                            &ManualEdits::default(),
                            &UserDecisions::default(),
                        );
                        let original_extra_keys: HashSet<String> =
                            count_raw_editable_extra_keys(&scanned).into_keys().collect();
                        StagePathOutcome::Ready(StagedEntryData {
                            path: path.to_path_buf(),
                            file_name,
                            identity: Some(open_st.identity),
                            file_size: open_st.size,
                            indexed_mtime_sec: open_st.mtime_sec,
                            indexed_mtime_nsec: open_st.mtime_nsec,
                            fs_restriction: None,
                            scanned: Some(scanned),
                            analysis: Some(analysis),
                            original_extra_keys,
                        })
                    }
                    Err(e) => {
                        if crate::fs_macos::is_deadlk_error(&e) {
                            make_restricted(
                                Some(open_st.identity),
                                open_st.size,
                                FsRestriction::DatalessStub,
                            )
                        } else {
                            StagePathOutcome::Skipped(ScanReportItem {
                                path: path_str,
                                reason: format!("Ошибка чтения файла: {e}"),
                            })
                        }
                    }
                }
            }
            Err(r) if r.is_unsupported() => {
                make_restricted(Some(checked_st.identity), checked_st.size, r)
            }
            Err(r) => StagePathOutcome::Skipped(ScanReportItem {
                path: path_str,
                reason: r.message_ru(),
            }),
        },
        Err(r) if r.is_unsupported() => {
            if matches!(r, FsRestriction::NotRegularFile) && !explicit_file_pick {
                return StagePathOutcome::Skipped(ScanReportItem {
                    path: path_str,
                    reason: r.message_ru(),
                });
            }
            make_restricted(
                if st.is_symlink {
                    None
                } else {
                    Some(st.identity)
                },
                st.size,
                r,
            )
        }
        Err(r) => StagePathOutcome::Skipped(ScanReportItem {
            path: path_str,
            reason: r.message_ru(),
        }),
    }
}

/// Validate that a computed `FileSnapshot` strictly matches the Phase-1 indexed `FileEntry`:
/// same physical identity, size, mtime, preserved boundaries, tag-regions SHA-256, and preserved-edges SHA-256!
/// Note: changing only Finder xattrs on macOS updates `ctime` (NOT `mtime`) and leaves all MP3 bytes intact,
/// so Finder-tag-only changes remain fully allowed while any byte or layout change is caught immediately!
pub fn validate_snapshot_against_entry(entry: &FileEntry, snap: &FileSnapshot) -> bool {
    let Some(ref sc) = entry.scanned else {
        return false;
    };
    entry.identity == Some(snap.identity)
        && entry.file_size == snap.size
        && entry.indexed_mtime_sec == snap.mtime_sec
        && entry.indexed_mtime_nsec == snap.mtime_nsec
        && snap.preserved_start == sc.preserved_start
        && snap.preserved_len == sc.preserved_len
        && snap.tag_regions_sha256 == sc.tag_regions_sha256
        && snap.preserved_edges_sha256 == sc.preserved_edges_sha256
}

impl Workspace {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            sort_mode: SortMode::Manual,
            next_id: 1,
            form: Mutex::default(),
        }
    }

    pub fn entry(&self, id: u64) -> Option<&FileEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn entry_mut(&mut self, id: u64) -> Option<&mut FileEntry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    pub fn existing_identities(&self) -> HashSet<FileIdentity> {
        self.entries.iter().filter_map(|e| e.identity).collect()
    }

    pub fn existing_paths(&self) -> HashSet<PathBuf> {
        self.entries.iter().map(|e| e.path.clone()).collect()
    }

    /// Add individual files chosen by the user.
    /// Enforces deduplication by `(dev, ino)` and atomic 1,000-file limit!
    pub fn add_files(&mut self, paths: &[PathBuf]) -> AddReport {
        let pairs: Vec<(PathBuf, bool)> = paths.iter().map(|p| (p.clone(), true)).collect();
        self.add_candidate_pairs(&pairs, Vec::new())
    }

    /// Add a folder with `include_subfolders` (default false per spec).
    /// Never follows symlink dirs and never materializes dataless dirs!
    pub fn add_folder(&mut self, folder: &Path, include_subfolders: bool) -> AddReport {
        let scan = scan_folder_for_mp3_cancellable(folder, include_subfolders, None);
        let pairs: Vec<(PathBuf, bool)> = scan
            .candidate_mp3s
            .into_iter()
            .map(|p| (p, false))
            .collect();
        self.add_candidate_pairs(&pairs, scan.skipped)
    }

    /// Add a mixed drop/selection of files and folders as ONE unified atomic operation!
    pub fn add_mixed_paths(&mut self, paths: &[PathBuf], include_subfolders: bool) -> AddReport {
        let (pairs, skipped) = expand_input_paths(paths, include_subfolders, None);
        self.add_candidate_pairs(&pairs, skipped)
    }

    /// Commit a pre-staged batch of `StagedEntryData` into the workspace with deduplication by
    /// `(dev, ino)` and atomic 1,000-file limit enforcement (used by both sync API and streaming GUI worker!).
    pub fn commit_staged_entries(
        &mut self,
        staged_items: Vec<StagedEntryData>,
        skipped: Vec<ScanReportItem>,
        extra_duplicates: usize,
    ) -> AddReport {
        let mut seen_ids = self.existing_identities();
        let mut seen_paths = self.existing_paths();
        let mut duplicates_skipped = extra_duplicates;
        let mut unique_items: Vec<StagedEntryData> = Vec::new();

        for item in staged_items {
            if let Some(ident) = item.identity {
                if !seen_ids.insert(ident) {
                    duplicates_skipped += 1;
                    continue;
                }
                seen_paths.insert(item.path.clone());
            } else if !seen_paths.insert(item.path.clone()) {
                duplicates_skipped += 1;
                continue;
            }
            unique_items.push(item);
        }

        let projected = self.entries.len() + unique_items.len();
        if projected > MAX_WORKSPACE_FILES {
            return AddReport {
                added_ids: Vec::new(),
                duplicates_skipped,
                skipped,
                limit_exceeded: true,
                limit_message: Some(format!(
                    "Добавление отменено: в списке уже {} файлов, новых подходящих – {} (итого {}, лимит – {}). Прежний список сохранён без изменений.",
                    self.entries.len(),
                    unique_items.len(),
                    projected,
                    MAX_WORKSPACE_FILES
                )),
            };
        }

        let mut added_ids = Vec::with_capacity(unique_items.len());
        for item in unique_items {
            let id = self.next_id;
            self.next_id += 1;
            added_ids.push(id);
            let loading_snapshot = item.fs_restriction.is_none() && item.scanned.is_some();
            let now_seq = next_op_seq();
            self.entries.push(FileEntry {
                id,
                path: item.path,
                file_name: item.file_name,
                identity: item.identity,
                file_size: item.file_size,
                indexed_mtime_sec: item.indexed_mtime_sec,
                indexed_mtime_nsec: item.indexed_mtime_nsec,
                content_generation: 1,
                draft_version: 0,
                original_extra_keys: item.original_extra_keys,
                last_edit_seq: 0,
                last_content_seq: now_seq,
                edited_extra_existed_in_source: HashMap::new(),
                loading_index: false,
                loading_snapshot,
                fs_restriction: item.fs_restriction,
                externally_modified: false,
                scanned: item.scanned,
                snapshot: None,
                edits: ManualEdits::default(),
                decisions: UserDecisions::default(),
                reload_mismatches: Vec::new(),
                analysis: item.analysis,
                last_op: LastOperation::None,
            });
        }

        AddReport {
            added_ids,
            duplicates_skipped,
            skipped,
            limit_exceeded: false,
            limit_message: None,
        }
    }

    fn add_candidate_pairs(
        &mut self,
        pairs: &[(PathBuf, bool)],
        mut skipped: Vec<ScanReportItem>,
    ) -> AddReport {
        let mut seen_ids = self.existing_identities();
        let mut seen_paths = self.existing_paths();
        let mut duplicates_skipped = 0usize;
        let mut staged: Vec<StagedEntryData> = Vec::new();

        for (path, explicit) in pairs {
            // Fast pre-dedup by lstat before scanning tags!
            if has_mp3_extension(path) {
                if let Ok(st) = lstat_no_materialize(path) {
                    if !st.is_symlink && seen_ids.contains(&st.identity) {
                        duplicates_skipped += 1;
                        continue;
                    }
                    if st.is_symlink && seen_paths.contains(path) {
                        duplicates_skipped += 1;
                        continue;
                    }
                }
            }

            match stage_candidate_path(path, *explicit) {
                StagePathOutcome::Ready(data) => {
                    if let Some(ident) = data.identity {
                        if !seen_ids.insert(ident) {
                            duplicates_skipped += 1;
                            continue;
                        }
                        seen_paths.insert(data.path.clone());
                    } else if !seen_paths.insert(data.path.clone()) {
                        duplicates_skipped += 1;
                        continue;
                    }
                    staged.push(data);
                }
                StagePathOutcome::Skipped(item) => skipped.push(item),
            }
        }

        self.commit_staged_entries(staged, skipped, duplicates_skipped)
    }

    /// Compute and attach the full SHA-256 snapshot for an entry (called on background workers or on demand),
    /// verifying full consistency with the Phase-1 indexed tags & boundaries (Findings 1 & 2)!
    pub fn build_snapshot_for_entry(
        &mut self,
        id: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        let (path, pres_start, pres_len, generation) = {
            let Some(e) = self.entry(id) else {
                return Err("Файл не найден".into());
            };
            if e.fs_restriction.is_some() || e.externally_modified {
                return Ok(());
            }
            if e.snapshot.is_some() && !e.loading_snapshot {
                return Ok(());
            }
            let Some(ref sc) = e.scanned else {
                return Ok(());
            };
            (
                e.path.clone(),
                sc.preserved_start,
                sc.preserved_len,
                e.content_generation,
            )
        };

        let res = compute_file_snapshot(&path, pres_start, pres_len, cancel);
        self.apply_background_snapshot_for_gen(id, generation, res);

        if let Some(e) = self.entry(id) {
            if e.externally_modified {
                return Err("Файл был изменён вне редактора после открытия".into());
            }
            if let Some(ref r) = e.fs_restriction {
                return Err(r.message_ru());
            }
        }
        Ok(())
    }

    /// Apply a snapshot computed asynchronously on a worker thread, rejecting stale generations
    /// and verifying exact consistency with indexed tag regions, boundaries, and audio edges!
    pub fn apply_background_snapshot_for_gen(
        &mut self,
        id: u64,
        expected_generation: u64,
        result: Result<FileSnapshot, FsRestriction>,
    ) {
        let Some(e) = self.entry_mut(id) else {
            return;
        };
        // Ignore late results from an earlier content_generation (after reload/save)!
        if e.content_generation != expected_generation {
            return;
        }
        e.loading_snapshot = false;
        match result {
            Ok(snap) => {
                if validate_snapshot_against_entry(e, &snap) {
                    e.snapshot = Some(snap);
                } else {
                    // External modification between Phase-1 index and Phase-2 snapshot (Findings 1 & 2)!
                    // Keep draft intact, refuse to bind mismatched snapshot, mark ExternallyModified!
                    e.snapshot = None;
                    e.externally_modified = true;
                }
            }
            Err(FsRestriction::ChangedDuringRead) => {
                e.snapshot = None;
                e.externally_modified = true;
            }
            Err(r) => {
                e.snapshot = None;
                e.fs_restriction = Some(r);
            }
        }
    }

    /// Compatibility helper applying a background snapshot against the entry's current generation.
    pub fn apply_background_snapshot(
        &mut self,
        id: u64,
        result: Result<FileSnapshot, FsRestriction>,
    ) {
        let Some(generation) = self.entry(id).map(|e| e.content_generation) else {
            return;
        };
        self.apply_background_snapshot_for_gen(id, generation, result);
    }

    /// Remove entries from the working list (NEVER deletes files from disk!).
    pub fn remove_entries(&mut self, ids: &[u64]) {
        let set: HashSet<u64> = ids.iter().copied().collect();
        self.entries.retain(|e| !set.contains(&e.id));
    }

    /// Return IDs of entries that have unsaved edits or decisions (for close/remove confirmation).
    pub fn unsaved_ids_in(&self, scope_ids: Option<&[u64]>) -> Vec<u64> {
        let scope: Option<HashSet<u64>> = scope_ids.map(|s| s.iter().copied().collect());
        self.entries
            .iter()
            .filter(|e| {
                scope.as_ref().map(|s| s.contains(&e.id)).unwrap_or(true) && e.has_unsaved_changes()
            })
            .map(|e| e.id)
            .collect()
    }

    /// Re-run analyzer on a single entry.
    pub fn reanalyze(&mut self, id: u64) {
        if let Some(e) = self.entry_mut(id) {
            if let Some(ref sc) = e.scanned {
                let (an, _) = analyze_and_plan(sc, &e.edits, &e.decisions);
                e.analysis = Some(an);
            }
        }
    }

    // ========================================================================
    // Sorting & Manual Reordering
    // ========================================================================

    /// Stable sort by column; numeric columns compare as numbers!
    /// Does not rename files or modify tags.
    pub fn sort_by(&mut self, column: SortColumn, ascending: bool) {
        self.sort_mode = SortMode::Column { column, ascending };
        self.entries.sort_by(|a, b| {
            let ord = match column {
                SortColumn::FileName => a
                    .file_name
                    .to_lowercase()
                    .cmp(&b.file_name.to_lowercase()),
                SortColumn::Title => opt_str_key(a.analysis.as_ref().and_then(|x| x.title.as_deref()))
                    .cmp(&opt_str_key(b.analysis.as_ref().and_then(|x| x.title.as_deref()))),
                SortColumn::Artist => {
                    let aa = a
                        .analysis
                        .as_ref()
                        .map(|x| x.artists.join("; ").to_lowercase())
                        .unwrap_or_default();
                    let bb = b
                        .analysis
                        .as_ref()
                        .map(|x| x.artists.join("; ").to_lowercase())
                        .unwrap_or_default();
                    (aa.is_empty(), aa).cmp(&(bb.is_empty(), bb))
                }
                SortColumn::Album => opt_str_key(a.analysis.as_ref().and_then(|x| x.album.as_deref()))
                    .cmp(&opt_str_key(b.analysis.as_ref().and_then(|x| x.album.as_deref()))),
                SortColumn::Track => track_num_sort_key(
                    a.analysis.as_ref().and_then(|x| x.effective_track.as_ref()),
                )
                .cmp(&track_num_sort_key(
                    b.analysis.as_ref().and_then(|x| x.effective_track.as_ref()),
                )),
                SortColumn::Disc => track_num_sort_key(
                    a.analysis.as_ref().and_then(|x| x.effective_disc.as_ref()),
                )
                .cmp(&track_num_sort_key(
                    b.analysis.as_ref().and_then(|x| x.effective_disc.as_ref()),
                )),
            };
            if ascending { ord } else { ord.reverse() }
        });
    }

    /// Move selected rows up or down by 1 position, switching to Manual order
    /// while preserving relative order of selected rows! Never runs autonumbering.
    pub fn move_selected(&mut self, selected_ids: &[u64], dir: MoveDirection) {
        if selected_ids.is_empty() || self.entries.len() <= 1 {
            return;
        }
        self.sort_mode = SortMode::Manual;
        let sel: HashSet<u64> = selected_ids.iter().copied().collect();
        match dir {
            MoveDirection::Up => {
                for i in 1..self.entries.len() {
                    if sel.contains(&self.entries[i].id) && !sel.contains(&self.entries[i - 1].id) {
                        self.entries.swap(i - 1, i);
                    }
                }
            }
            MoveDirection::Down => {
                for i in (0..self.entries.len() - 1).rev() {
                    if sel.contains(&self.entries[i].id) && !sel.contains(&self.entries[i + 1].id) {
                        self.entries.swap(i, i + 1);
                    }
                }
            }
        }
    }

    // ========================================================================
    // Editing & Autonumbering (T5)
    // ========================================================================

    pub fn is_saving(&self, id: u64) -> bool {
        self.entry(id)
            .map(|e| matches!(e.last_op, LastOperation::Saving))
            .unwrap_or(false)
    }

    pub fn any_saving(&self, ids: &[u64]) -> bool {
        ids.iter().any(|&id| self.is_saving(id))
    }

    /// Commit a user edit or decision, including the effects shared by the old and new forms.
    pub(crate) fn change_draft<'a>(
        &mut self,
        id: u64,
        apply: impl FnOnce(&mut FileEntry, &mut DraftEffects<'a>) -> bool,
    ) {
        let watch_source = self
            .form
            .get_mut()
            .expect("the form state mutex is never poisoned")
            .contains(id);
        let Some(entry) = self.entry_mut(id) else { return };
        if matches!(entry.last_op, LastOperation::Saving) { return; }
        let previous_decisions = watch_source.then(|| entry.decisions.clone());
        let mut effects = DraftEffects::default();
        if !apply(entry, &mut effects) { return; }
        for (key, reset) in effects.resets {
            if matches!(reset, DraftReset::Basic | DraftReset::WholeList | DraftReset::ListRows) {
                for exclusion in basic_flag_exclusions(key) {
                    entry.decisions.explicit_exclusions.remove(&exclusion);
                }
            }
            if matches!(reset, DraftReset::WholeList) {
                entry.edits.list_edits.remove(key);
            }
            if matches!(reset, DraftReset::WholeList | DraftReset::Extra | DraftReset::Split) {
                entry.decisions.slash_splits.remove(key);
            }
            if matches!(reset, DraftReset::WholeList | DraftReset::Extra | DraftReset::Split | DraftReset::ReviewSplit) {
                entry.reload_mismatches.retain(|issue| issue.id != format!("reload_split:{key}"));
            }
            if matches!(reset, DraftReset::ListRows | DraftReset::Extra | DraftReset::Transfer) {
                entry.decisions.extra_transfer.remove(key);
            }
            if matches!(reset, DraftReset::ListRows | DraftReset::Extra) {
                entry.decisions.explicit_exclusions.remove(&format!("readonly:extra:{key}"));
            }
        }
        entry.draft_version = entry.draft_version.saturating_add(1);
        entry.last_edit_seq = next_op_seq();
        if effects.clear_failed_operation
            && matches!(entry.last_op, LastOperation::WriteError(_) | LastOperation::Skipped(_))
        {
            entry.last_op = LastOperation::None;
        }
        let source_changed = effects.artist_layout_changed || previous_decisions.is_some_and(|previous| {
            previous != entry.decisions && entry.scanned.as_ref().is_some_and(|scan| {
                let source = |decisions| {
                    analyze_and_plan(scan, &ManualEdits::default(), decisions)
                        .0.list_views.remove("TPE1").map(|view| view.source)
                };
                source(&previous) != source(&entry.decisions)
            })
        });
        self.reanalyze(id);
        if watch_source && source_changed {
            self.form
                .get_mut()
                .expect("the form state mutex is never poisoned")
                .invalidate();
        }
    }

    /// Change one displayed row or remove it. New empty controls have no disk identity.
    pub fn edit_list_row(&mut self, id: u64, key: &str, row: &str, value: Option<String>) {
        if !matches!(key, "TPE1" | "TCON" | "TCOM") { return; }
        let Some(entry) = self.entry_mut(id) else { return };
        if matches!(entry.last_op, LastOperation::Saving) { return; }
        let Some(analysis) = &entry.analysis else { return };
        // The repair editor for a single malformed value has no decoded row to address.
        // Only that one-component frame can be replaced by typing into the repair control.
        let invalid: Vec<_> = analysis.extras.iter().filter(|item| item.technical_id == key
            && item.id.starts_with("invalid-text:") && !item.read_only).collect();
        if let [item] = invalid.as_slice()
            && row.starts_with("new-")
            && analysis.list_row_ids(key).is_empty()
            && let Some(pos) = item.source_order
            && entry.scanned.as_ref().is_some_and(|scan| scan.id3v2_blocks.iter().flat_map(|b| &b.frames)
                .any(|f| (f.block_offset, f.frame_index) == pos
                    && matches!(&f.content, ParsedFrameContent::Text { values, .. } if values.len()==1)))
            && let Some(text) = value.as_ref().filter(|v| !v.is_empty())
        {
            let values = vec![text.clone()];
            match key {
                "TPE1" => self.edit_single_field(id, |e| e.artists = FieldEdit::Set(values)),
                "TCOM" => self.edit_extra_item(id, key, FieldEdit::Set(ExtraEditValue::Composers(values))),
                "TCON" => self.edit_extra_item(id, key, FieldEdit::Set(ExtraEditValue::Genres(values))),
                _ => unreachable!(),
            }
            return;
        }
        let empty = crate::list_edit::ListView::default();
        let view = analysis.list_views.get(key).unwrap_or(&empty);
        let before = entry.edits.list_edits.get(key);
        let mut draft = before.cloned().unwrap_or_default();
        let removing_value = value.as_ref().is_none_or(String::is_empty);
        draft.update(view, row, value, |value| {
            if value.is_empty() { return None; }
            let nfc = crate::encoding::to_nfc(value);
            if key == "TCON" {
                crate::genres::parse_tcon(4, &[nfc]).into_iter().next().map(|g| g.value)
            } else {
                Some(nfc)
            }
        });
        if before == Some(&draft) || (before.is_none() && draft.is_empty()) { return; }
        if removing_value && matches!(key, "TCON" | "TCOM") && Self::can_cancel_extra(entry, key) {
            // The projection starts with locally added values when the key has no disk source.
            let mut current = crate::list_edit::ListView::new(view.source.clone());
            if current.render(Some(&draft)).0.is_empty() && current.unmatched.is_empty() {
                self.edit_extra_item(id, key, FieldEdit::Clear);
                return;
            }
        }
        self.store_list_draft(id, key, draft);
    }

    fn store_list_draft(&mut self, id: u64, key: &str, draft: crate::list_edit::ListEdit) {
        self.change_draft(id, |entry, effects| {
            Self::set_list_draft(&mut entry.edits, key, draft);
            effects.reset(key, DraftReset::ListRows);
            effects.clear_failed_operation();
            true
        });
    }

    pub(crate) fn set_list_draft(edits: &mut ManualEdits, key: &str, draft: crate::list_edit::ListEdit) {
        if draft.is_empty() { edits.list_edits.remove(key); }
        else { edits.list_edits.insert(key.into(), draft); }
    }

    pub fn resolve_list_rows(&mut self, id: u64, key: &str, append: bool, token: &str) {
        self.change_draft(id, |entry, effects| {
            if entry.externally_modified
                || entry.reload_issue_review_token(&format!("list_rows:{key}")).as_deref() != Some(token)
                || entry.reload_split_review_token(key).is_some()
            {
                return false;
            }
            let Some(view) = entry.analysis.as_ref().and_then(|a| a.list_views.get(key)) else { return false };
            if let Some(edit) = entry.edits.list_edits.get_mut(key) {
                edit.resolve_unmatched(&view.unmatched, append);
                if edit.is_empty() { entry.edits.list_edits.remove(key); }
                effects.artist_layout_changed = key == "TPE1";
            }
            true
        });
    }

    pub fn edit_single_field(&mut self, id: u64, apply: impl FnOnce(&mut ManualEdits)) {
        self.change_draft(id, |entry, effects| {
            let before = entry.edits.clone();
            apply(&mut entry.edits);
            let edits = &mut entry.edits;
            if edits.artists != before.artists {
                effects.reset("TPE1", DraftReset::WholeList);
            }
            if edits.front_cover != before.front_cover {
                effects.reset("APIC_FRONT", DraftReset::Basic);
            }
            if edits.track != before.track {
                edits.auto_track = None;
            }
            let source = entry.scanned.as_ref().filter(|_| FormField::SCALARS.iter().any(|&field| {
                field.has_edit(&before) && field.scalar(edits) != field.scalar(&before)
            })).map(|scan| analyze_and_plan(scan, &ManualEdits::default(), &entry.decisions).0);
            for field in FormField::SCALARS {
                let changed = field.scalar(edits) != field.scalar(&before);
                if changed || (field == FormField::Year && edits.year_keep_only != before.year_keep_only)
                    || (field == FormField::Track && edits.auto_track != before.auto_track)
                {
                    effects.reset(field.key(), DraftReset::Basic);
                }
                if changed && !(field == FormField::Year && edits.year_keep_only) {
                    if field.has_edit(&before) && let Some(source) = &source {
                        Self::restore_scalar(field.scalar_mut(edits), field.shown_scalar(Some(source)));
                    } else {
                        // Legacy callers can explicitly set the shown candidate or clear an
                        // unreadable value. Returning from a draft uses the displayed baseline.
                        Self::restore_legacy_scalar(entry.scanned.as_ref(), field.key(), field.scalar_mut(edits));
                    }
                }
            }
            effects.clear_failed_operation();
            true
        });
    }

    fn restore_scalar(edit: &mut FieldEdit<String>, baseline: &str) {
        let entered = match edit {
            FieldEdit::Clear => "",
            FieldEdit::Set(value) => value.as_str(),
            FieldEdit::Unchanged => return,
        };
        if nfc_eq(entered, baseline) {
            *edit = FieldEdit::Unchanged;
        }
    }

    fn restore_legacy_scalar(scanned: Option<&ScannedFile>, key: &str, edit: &mut FieldEdit<String>) {
        if let Some(baseline) = scanned.and_then(|scan| original_scalar_input(scan, key)) {
            Self::restore_scalar(edit, &baseline);
        }
    }

    pub(crate) fn clear_basic_edit(edits: &mut ManualEdits, fid: &str) {
        edits.list_edits.remove(fid);
        match fid {
            "TIT2" => edits.title = FieldEdit::Unchanged,
            "TPE1" => edits.artists = FieldEdit::Unchanged,
            "TALB" => edits.album = FieldEdit::Unchanged,
            "TDRC" => {
                edits.year = FieldEdit::Unchanged;
                edits.year_keep_only = false;
            }
            "TRCK" => {
                edits.track = FieldEdit::Unchanged;
                edits.auto_track = None;
            }
            "TPOS" => edits.disc = FieldEdit::Unchanged,
            "APIC_FRONT" => edits.front_cover = FieldEdit::Unchanged,
            _ => {}
        }
    }

    /// Offer restoration only for an actual draft whose removal fixes this decision.
    pub fn readonly_revert_target(entry: &FileEntry, decision_id: &str) -> Option<String> {
        let target = decision_id.strip_prefix("readonly:")?;
        let mut edits = entry.edits.clone();
        let mut decisions = entry.decisions.clone();
        if let Some(key) = target.strip_prefix("extra:") {
            edits.extra_edits.remove(key);
            edits.list_edits.remove(key);
            decisions.slash_splits.remove(key);
            decisions.extra_transfer.remove(key);
        } else {
            Self::clear_basic_edit(&mut edits, target);
            decisions.slash_splits.remove(target);
        }
        if edits == entry.edits && decisions.slash_splits == entry.decisions.slash_splits {
            return None;
        }
        decisions.explicit_exclusions.remove(decision_id);
        let (analysis, _) = analyze_and_plan(entry.scanned.as_ref()?, &edits, &decisions);
        (!analysis.decisions.iter().any(|issue| issue.id == decision_id)).then(|| target.into())
    }

    /// Explicitly revert a draft edit on a basic field or front cover (e.g. "Оставить исходное значение"
    /// for a read-only frame per T4, preserving the valid original read-only frame intact!).
    pub fn revert_basic_field_edit(&mut self, id: u64, fid: &str) {
        self.change_draft(id, |entry, effects| {
            Self::clear_basic_edit(&mut entry.edits, fid);
            effects.reset(fid, DraftReset::Basic);
            effects.reset(fid, DraftReset::Split);
            true
        });
    }

    /// Explicitly revert a draft edit on an extra item (preserving the valid original read-only frame!).
    pub fn revert_extra_edit(&mut self, id: u64, logical_key: &str) {
        self.change_draft(id, |entry, effects| {
            Self::discard_extra_value_draft(entry, logical_key);
            effects.reset(logical_key, DraftReset::Extra);
            entry.reload_mismatches.retain(|d| d.id != format!("reload_mismatch:{logical_key}"));
            true
        });
    }

    fn discard_extra_value_draft(entry: &mut FileEntry, key: &str) {
        entry.edits.extra_edits.remove(key);
        entry.edits.list_edits.remove(key);
        entry.edited_extra_existed_in_source.remove(key);
    }

    fn can_cancel_extra(entry: &FileEntry, key: &str) -> bool {
        !entry.externally_modified
            && !entry.original_extra_keys.contains(key)
            && !entry.reload_mismatches.iter().any(|issue| {
                issue.id.strip_prefix("reload_mismatch:") == Some(key)
                    || issue.id.strip_prefix("reload_split:") == Some(key)
            })
            && entry.scanned.as_ref().is_some_and(|scan| extra_key_proven_absent(scan, key))
    }

    /// Explicitly resolve a `ReloadMismatch` decision for an edited extra key:
    /// - `apply_as_new == true`: keep the user's draft edit (dismissing mismatch; matches current disk state)
    /// - `apply_as_new == false`: discard the user's draft edit on that key
    pub fn resolve_reload_mismatch(
        &mut self,
        id: u64,
        logical_key: &str,
        apply_as_new: bool,
    ) -> bool {
        let issue_id = format!("reload_mismatch:{logical_key}");
        let mut applied = false;
        self.change_draft(id, |entry, effects| {
            if entry.externally_modified || !entry.reload_mismatches.iter().any(|issue| issue.id == issue_id) {
                return false;
            }
            // Approval applies to this scan. A later reload must reconsider the original edit.
            if !apply_as_new {
                Self::discard_extra_value_draft(entry, logical_key);
                effects.reset(logical_key, DraftReset::Split);
            }
            entry.reload_mismatches.retain(|issue| issue.id != issue_id);
            applied = true;
            true
        });
        applied
    }

    pub fn discard_reviewed_reload_split(&mut self, id: u64, frame_id: &str, token: &str) -> bool {
        let mut applied = false;
        self.change_draft(id, |entry, effects| {
            if entry.externally_modified || entry.reload_split_review_token(frame_id).as_deref() != Some(token) {
                return false;
            }
            effects.reset(frame_id, DraftReset::Split);
            if let Some(edit) = entry.edits.list_edits.get_mut(frame_id) {
                edit.discard_split_parts();
                if edit.is_empty() {
                    entry.edits.list_edits.remove(frame_id);
                }
            }
            applied = true;
            true
        });
        applied
    }

    /// Apply only the rows changed in the common form. Validate the entire group before
    /// updating drafts so a stale or ambiguous target never changes a subset of files.
    pub fn apply_batch_artist_rows(
        &mut self,
        targets: &[BatchArtistTarget],
        changes: &[BatchArtistRowChange],
        additions: &[BatchArtistAddition],
    ) -> Result<(), String> {
        const KEY: &str = "TPE1";
        let stale = || "Исходные строки исполнителей изменились – проверьте текущий список и повторите правку".to_owned();
        let mut prepared = Vec::new();
        for target in targets {
            let entry = self.entry(target.id).ok_or_else(stale)?;
            if entry.fs_restriction.is_some() || matches!(entry.last_op, LastOperation::Saving)
                || entry.batch_artist_token().as_deref() != Some(target.token.as_str())
            {
                return Err(stale());
            }
            let view = entry.analysis.as_ref().and_then(|a| a.list_views.get(KEY)).ok_or_else(stale)?;
            let before = entry.edits.list_edits.get(KEY);
            let mut draft = before.cloned().unwrap_or_default();
            let normalize = |value: &str| (!value.is_empty()).then(|| crate::encoding::to_nfc(value));
            for change in changes {
                let id = view.ids.get(change.index).filter(|id| !view.unmatched.contains(id))
                    .ok_or_else(stale)?;
                draft.update(view, id, change.value.clone(), normalize);
            }
            for addition in additions.iter().filter(|row| !row.value.trim().is_empty()) {
                if !addition.id.starts_with("new-") || view.ids.contains(&addition.id) {
                    return Err(stale());
                }
                draft.update(view, &addition.id, Some(addition.value.clone()), normalize);
            }
            if before == Some(&draft) || (before.is_none() && draft.is_empty()) {
                continue;
            }
            let mut projection = crate::list_edit::ListView::new(view.source.clone());
            if projection.render(Some(&draft)).0.iter().all(|value| value.trim().is_empty()) {
                return Err("Введите исполнителя для замены или выберите «Очистить» для удаления".into());
            }
            prepared.push((target.id, draft));
        }
        for (id, draft) in prepared {
            self.store_list_draft(id, KEY, draft);
        }
        Ok(())
    }

    /// Validate and apply batch edits to selected files (Title & manual Track excluded by design).
    /// Empty/whitespace `BatchFieldAction::Replace` NEVER silently clears existing values!
    /// Returns `Err` explaining that explicit «Очистить» or a non-empty value is required when any
    /// `Replace` action is empty, while leaving individual values untouched.
    pub fn apply_batch_edit_checked(
        &mut self,
        selected_ids: &[u64],
        req: &BatchEditRequest,
    ) -> Result<(), String> {
        let mut rejected_fields: Vec<&'static str> = Vec::new();
        if let BatchFieldAction::Replace(v) = &req.album {
            if v.trim().is_empty() {
                rejected_fields.push("Альбом");
            }
        }
        if let BatchFieldAction::Replace(v) = &req.year {
            if v.trim().is_empty() {
                rejected_fields.push("Год");
            }
        }
        if let BatchFieldAction::Replace(v) = &req.disc {
            if v.trim().is_empty() {
                rejected_fields.push("Номер диска");
            }
        }
        if let BatchFieldAction::Replace(v) = &req.artists {
            if v.iter().all(|s| s.trim().is_empty()) {
                rejected_fields.push("Исполнитель");
            }
        }

        for &id in selected_ids {
            self.change_draft(id, |entry, effects| {
                if entry.fs_restriction.is_some() { return false; }
                let mut changed = false;
                for (field, action) in [
                    (FormField::Album, &req.album),
                    (FormField::Year, &req.year),
                    (FormField::Disc, &req.disc),
                ] {
                    let edit = match action {
                        BatchFieldAction::Replace(value) if !value.trim().is_empty() => FieldEdit::Set(value.clone()),
                        BatchFieldAction::Clear => FieldEdit::Clear,
                        _ => continue,
                    };
                    *field.scalar_mut(&mut entry.edits) = edit;
                    Self::restore_legacy_scalar(entry.scanned.as_ref(), field.key(), field.scalar_mut(&mut entry.edits));
                    if field == FormField::Year { entry.edits.year_keep_only = false; }
                    effects.reset(field.key(), DraftReset::Basic);
                    changed = true;
                }
                let artists = match &req.artists {
                    BatchFieldAction::Replace(values) => {
                        let values: Vec<_> = values.iter().filter(|s| !s.trim().is_empty()).cloned().collect();
                        (!values.is_empty()).then_some(FieldEdit::Set(values))
                    }
                    BatchFieldAction::Clear => Some(FieldEdit::Clear),
                    BatchFieldAction::Keep => None,
                };
                if let Some(edit) = artists {
                    entry.edits.artists = edit;
                    effects.reset("TPE1", DraftReset::WholeList);
                    changed = true;
                }
                let cover = match &req.front_cover {
                    BatchFieldAction::Replace(picture) => Some(FieldEdit::Set(picture.clone())),
                    BatchFieldAction::Clear => Some(FieldEdit::Clear),
                    BatchFieldAction::Keep => None,
                };
                if let Some(edit) = cover {
                    entry.edits.front_cover = edit;
                    effects.reset("APIC_FRONT", DraftReset::Basic);
                    changed = true;
                }
                changed
            });
        }

        if !rejected_fields.is_empty() {
            Err(format!(
                "Поле «{}» в режиме «Заменить» пустое – индивидуальные значения сохранены; введите текст или выберите «Очистить»",
                rejected_fields.join("», «")
            ))
        } else {
            Ok(())
        }
    }

    /// Apply batch edits to selected files (Title & manual Track are excluded by design!).
    /// Only fields explicitly set to non-empty Replace or Clear are modified; empty Replace & Keep
    /// leave individual values untouched!
    pub fn apply_batch_edit(&mut self, selected_ids: &[u64], req: &BatchEditRequest) {
        let _ = self.apply_batch_edit_checked(selected_ids, req);
    }

    /// Calculate the draft in visible order before modifying any row.
    pub fn preview_autonumber(
        &self,
        selected_ids: &[u64],
        opts: &AutonumberOptions,
    ) -> Result<AutonumberPreview, String> {
        if opts.start == 0 {
            return Err("Начальный номер должен быть положительным целым числом".into());
        }
        if !(1..=6).contains(&opts.min_digits) {
            return Err("Минимальная разрядность должна быть целым числом от 1 до 6".into());
        }
        if opts.set_total && opts.start != 1 {
            return Err("Опция «Всего» доступна только при начальном числе 1".into());
        }

        let selected: HashSet<_> = selected_ids.iter().copied().collect();
        let mut entries = Vec::new();
        let mut group_totals = HashMap::new();
        for entry in self.entries.iter().filter(|entry| selected.contains(&entry.id)) {
            let analysis = entry.analysis.as_ref().filter(|_| {
                entry.fs_restriction.is_none() && !entry.externally_modified
                    && !matches!(entry.last_op, LastOperation::Saving)
            });
            let disc = analysis.and_then(|a| a.effective_disc.as_ref()).and_then(|number| number.number);
            let group = if opts.reset_per_disc { disc } else { None };
            if let Some(analysis) = analysis {
                if opts.reset_per_disc && analysis.disc_group_problem {
                    return Err(format!(
                        "{} – сначала уточните номер диска или выключите сброс по дискам", entry.file_name,
                    ));
                }
                *group_totals.entry(group).or_insert(0u32) += 1;
            }
            entries.push((entry, analysis, disc, group));
        }
        if group_totals.values().any(|&count| opts.start.checked_add(count - 1).is_none()) {
            return Err("Начальный номер слишком велик для выбранной группы".into());
        }

        let mut offsets = HashMap::new();
        let mut rows = Vec::with_capacity(entries.len());
        let mut anchors = Vec::with_capacity(entries.len());
        for (entry, analysis, disc, group) in entries {
            let mut row = AutonumberRow {
                id: entry.id,
                file_name: entry.file_name.clone(),
                disc,
                number: None,
                problem: None,
                pending: None,
            };
            if let Some(analysis) = analysis {
                let offset = offsets.entry(group).or_insert(0);
                let auto = AutonumberTrackEdit {
                    number: opts.start + *offset,
                    keep_leading_zeros: opts.keep_leading_zeros,
                    min_digits: opts.min_digits,
                };
                *offset += 1;
                if !opts.set_total && let Some(problem) = &analysis.autonumber_source.total_problem {
                    row.problem = Some(format!("Номер {} – {problem}", auto.number));
                    row.pending = Some(auto);
                } else {
                    let existing = if opts.set_total {
                        analysis.effective_track.as_ref()
                    } else {
                        analysis.autonumber_source.track.as_ref()
                    };
                    let total = opts.set_total.then(|| group_totals[&group]);
                    let number = auto.format(existing, total);
                    row.number = Some(number.raw);
                    row.problem = number.error;
                }
            } else {
                row.problem = Some(entry.status_badge().detail);
            }
            anchors.push((entry.id, entry.content_generation, entry.draft_version));
            rows.push(row);
        }
        let can_apply = rows.iter().any(|row| row.number.is_some() || row.pending.is_some());
        let fingerprint = sha256_hex(format!("{opts:?}:{anchors:?}:{rows:?}").as_bytes());
        Ok(AutonumberPreview { rows, fingerprint, can_apply })
    }

    pub fn apply_autonumber(
        &mut self,
        selected_ids: &[u64],
        opts: &AutonumberOptions,
    ) -> Result<(), String> {
        self.apply_autonumber_checked(selected_ids, opts, None)
    }

    pub fn apply_autonumber_checked(
        &mut self,
        selected_ids: &[u64],
        opts: &AutonumberOptions,
        fingerprint: Option<&str>,
    ) -> Result<(), String> {
        let plan = self.preview_autonumber(selected_ids, opts)?;
        if fingerprint.is_some_and(|expected| expected != plan.fingerprint) {
            return Err("Список или черновики изменились – проверьте обновлённый предпросмотр".into());
        }
        for row in plan.rows {
            if row.number.is_none() && row.pending.is_none() {
                continue;
            }
            self.change_draft(row.id, |entry, effects| {
                if let Some(number) = row.number {
                    entry.edits.track = FieldEdit::Set(number);
                }
                entry.edits.auto_track = row.pending;
                effects.reset("TRCK", DraftReset::Basic);
                true
            });
        }
        Ok(())
    }

    // ========================================================================
    // Decisions & Group Resolution Actions
    // ========================================================================

    /// Confirm each entry's heuristic suggested encoding for all currently shown unconfirmed
    /// `PendingEncodingItem`s in `file_ids` (does NOT affect files added later!).
    pub fn confirm_suggested_encodings(&mut self, file_ids: &[u64]) -> usize {
        let mut count = 0usize;
        for &id in file_ids {
            let mut to_apply: Vec<(String, String, LegacyEncoding)> = Vec::new();
            if let Some(e) = self.entry(id) {
                if let Some(ref a) = e.analysis {
                    for item in &a.pending_encodings {
                        if item.confirmed.is_none() {
                            to_apply.push((
                                item.id.clone(),
                                item.raw_sha256.clone(),
                                item.analysis.suggested,
                            ));
                        }
                    }
                }
            }
            if !to_apply.is_empty() {
                self.change_draft(id, |entry, _| {
                    for (item_id, sha, enc) in to_apply {
                        entry.decisions.encodings.insert(item_id, (sha, enc));
                        count += 1;
                    }
                    true
                });
            }
        }
        count
    }

    /// Set a specific legacy encoding for specific encoding items across selected files.
    pub fn set_encoding_for_file(
        &mut self,
        file_id: u64,
        item_id: Option<&str>,
        enc: LegacyEncoding,
    ) {
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(e) = self.entry(file_id) {
            if matches!(e.last_op, LastOperation::Saving) {
                return;
            }
            if let Some(ref a) = e.analysis {
                for p in &a.pending_encodings {
                    if item_id.map(|t| t == p.id).unwrap_or(true) {
                        // Only apply Utf8 if valid UTF-8 option exists!
                        if p.analysis.options.iter().any(|o| o.encoding == enc) {
                            pairs.push((p.id.clone(), p.raw_sha256.clone()));
                        }
                    }
                }
            }
        }
        if !pairs.is_empty() {
            self.change_draft(file_id, |entry, _| {
                for (pid, sha) in pairs {
                    entry.decisions.encodings.insert(pid, (sha, enc));
                }
                true
            });
        }
    }

    /// Accept proposed T3 priority (index 0) for blocking ID3v2 / ReplayGain / FrontCover conflicts
    /// in the explicitly shown `file_ids`. Does NOT delete unsupported frames or resolve format errors!
    pub fn accept_proposed_priority_for_conflicts(&mut self, file_ids: &[u64]) -> usize {
        let mut count = 0usize;
        for &id in file_ids {
            let mut to_apply: Vec<(String, String, usize)> = Vec::new();
            if let Some(e) = self.entry(id) {
                if matches!(e.last_op, LastOperation::Saving) {
                    continue;
                }
                if let Some(ref a) = e.analysis {
                    for c in &a.conflicts {
                        if c.can_accept_proposed_priority() {
                            to_apply.push((c.id.clone(), c.fingerprint.clone(), c.proposed_index));
                        }
                    }
                }
            }
            if !to_apply.is_empty() {
                self.change_draft(id, |entry, _| {
                    for (cid, fp, idx) in to_apply {
                        if cid == "conflict:TDRC" {
                            entry.decisions.date_source_explicit = false;
                        }
                        entry.decisions.conflicts.insert(cid, (fp, idx));
                        count += 1;
                    }
                    true
                });
            }
        }
        count
    }

    /// Choose a specific candidate index for a conflict on one file (works for blocking AND non-blocking ID3v1!).
    pub fn resolve_conflict(&mut self, file_id: u64, conflict_id: &str, chosen_index: usize) {
        self.set_conflict_choice(file_id, conflict_id, chosen_index, true);
    }

    fn set_conflict_choice(&mut self, file_id: u64, conflict_id: &str, chosen_index: usize, explicit: bool) {
        let fp_opt = self.entry(file_id).and_then(|e| {
            if matches!(e.last_op, LastOperation::Saving) {
                return None;
            }
            e.analysis.as_ref().and_then(|a| {
                a.conflicts
                    .iter()
                    .find(|c| c.id == conflict_id && chosen_index < c.candidates.len())
                    .map(|c| (c.fingerprint.clone(), c.chosen_index))
            })
        });
        if let Some((fp, previous_choice)) = fp_opt {
            self.change_draft(file_id, |e, effects| {
                if previous_choice != Some(chosen_index)
                    && let Some(key) = conflict_id.strip_prefix("conflict:")
                    && e.analysis.as_ref().is_some_and(|analysis| {
                        analysis.extras.iter().any(|item| {
                            item.logical_key == key && item.transferable && item.explicitly_excluded
                                && e.decisions.extra_transfer.get(key)
                                    .is_some_and(|(fingerprint, _)| fingerprint == &item.content_fingerprint)
                        })
                    })
                {
                    effects.reset(key, DraftReset::Transfer);
                }
                e.decisions
                    .conflicts
                    .insert(conflict_id.to_string(), (fp, chosen_index));
                if conflict_id == "conflict:TDRC" {
                    e.decisions.date_source_explicit = explicit;
                }
                true
            });
        }
    }

    /// Apply the candidate shown in a review, provided the underlying list and file version still match.
    pub fn resolve_reviewed_conflict(
        &mut self, file_id: u64, conflict_id: &str, token: &str, chosen_index: usize,
    ) -> bool {
        self.set_reviewed_conflict_choice(file_id, conflict_id, token, chosen_index, true)
    }

    fn set_reviewed_conflict_choice(
        &mut self, file_id: u64, conflict_id: &str, token: &str, chosen_index: usize, explicit: bool,
    ) -> bool {
        let current = self.entry(file_id).is_some_and(|entry| {
            !entry.externally_modified && !matches!(entry.last_op, LastOperation::Saving)
                && entry.analysis.as_ref().is_some_and(|analysis| {
                analysis.conflicts.iter().any(|conflict| {
                    conflict.id == conflict_id && chosen_index < conflict.candidates.len()
                        && entry.conflict_review_token(conflict) == token
                })
            })
        });
        if current {
            self.set_conflict_choice(file_id, conflict_id, chosen_index, explicit);
        }
        current
    }

    /// Apply a proposed priority to the reviewed source conflict.
    pub fn accept_reviewed_priority(&mut self, file_id: u64, id: &str, token: &str, index: usize) -> bool {
        if !self.entry(file_id).and_then(|entry| entry.analysis.as_ref()).is_some_and(|analysis| {
            analysis.conflicts.iter().any(|conflict| {
                conflict.id == id && conflict.can_accept_proposed_priority() && conflict.proposed_index == index
            })
        }) {
            return false;
        }
        self.set_reviewed_conflict_choice(file_id, id, token, index, false)
    }

    /// Apply the exact exclusion or transfer the user saw, without retargeting an old action.
    pub fn set_reviewed_extra_included(
        &mut self, file_id: u64, extra_id: &str, token: &str, include: bool,
    ) -> bool {
        let current = self.entry(file_id).is_some_and(|entry| {
            !entry.externally_modified && !matches!(entry.last_op, LastOperation::Saving)
                && entry.analysis.as_ref().is_some_and(|analysis| {
                analysis.extras.iter().any(|item| {
                    item.id == extra_id && entry.extra_review_token(item) == token
                })
            })
        });
        if current {
            self.set_extra_included(file_id, extra_id, include);
        }
        current
    }

    /// Toggle transfer checkbox for an extra item (or explicitly exclude an unsupported/alt item).
    /// Returning a transferable item back to its default (`include == true`) clears the decision entry
    /// so `has_unsaved_changes()` stays clean (Finding 9!).
    pub fn set_extra_included(&mut self, file_id: u64, extra_id: &str, include: bool) {
        let meta = self.entry(file_id).and_then(|e| {
            if matches!(e.last_op, LastOperation::Saving) {
                return None;
            }
            e.analysis.as_ref().and_then(|a| {
                a.extras.iter().find(|x| x.id == extra_id).map(|x| {
                    (
                        x.logical_key.clone(),
                        x.content_fingerprint.clone(),
                        x.transferable,
                        x.requires_explicit_exclusion,
                    )
                })
            })
        });
        if let Some((lkey, fp, transferable, req_excl)) = meta {
            self.change_draft(file_id, |entry, _| {
                if transferable {
                    if include {
                        // Default state for transferable items is included=true; remove override!
                        entry.decisions.extra_transfer.remove(&lkey);
                    } else {
                        entry.decisions.extra_transfer.insert(lkey, (fp, false));
                    }
                } else if req_excl {
                    // For unsupported/alt/flag items: `include == false` means explicitly exclude/remove!
                    if !include {
                        entry.decisions.explicit_exclusions.insert(extra_id.to_string(), fp);
                    } else {
                        entry.decisions.explicit_exclusions.remove(extra_id);
                    }
                }
                transferable || req_excl
            });
        }
    }

    /// Explicitly toggle exclusion/deletion for all unsupported/APEv2-remainder/Lyrics3 items matching
    /// a filter across shown `file_ids` (e.g. "Удалить остаток APEv2 у N файлов" or "Удалить Lyrics3 у N файлов").
    pub fn set_explicit_exclusion_by_prefix(
        &mut self,
        file_ids: &[u64],
        id_prefix: &str,
        exclude: bool,
    ) {
        for &fid in file_ids {
            let items: Vec<(String, String)> = self
                .entry(fid)
                .filter(|e| !matches!(e.last_op, LastOperation::Saving))
                .and_then(|e| e.analysis.as_ref())
                .map(|a| {
                    a.extras
                        .iter()
                        .filter(|x| x.requires_explicit_exclusion && x.id.starts_with(id_prefix))
                        .map(|x| (x.id.clone(), x.content_fingerprint.clone()))
                        .collect()
                })
                .unwrap_or_default();
            if !items.is_empty() {
                self.change_draft(fid, |e, _| {
                    for (xid, fp) in items {
                        if exclude {
                            e.decisions.explicit_exclusions.insert(xid, fp);
                        } else {
                            e.decisions.explicit_exclusions.remove(&xid);
                        }
                    }
                    true
                });
            }
        }
    }

    /// Toggle transfer checkbox for an entire category across explicitly shown `file_ids`
    /// without equalizing values across files!
    pub fn set_category_transfer(
        &mut self,
        file_ids: &[u64],
        category: ExtraCategory,
        include: bool,
    ) {
        for &fid in file_ids {
            let items: Vec<(String, String)> = self
                .entry(fid)
                .filter(|e| !matches!(e.last_op, LastOperation::Saving))
                .and_then(|e| e.analysis.as_ref())
                .map(|a| {
                    a.extras
                        .iter()
                        .filter(|x| x.category == category && x.transferable)
                        .map(|x| (x.logical_key.clone(), x.content_fingerprint.clone()))
                        .collect()
                })
                .unwrap_or_default();
            if !items.is_empty() {
                self.change_draft(fid, |e, _| {
                    for (lkey, fp) in items {
                        if include {
                            e.decisions.extra_transfer.remove(&lkey);
                        } else {
                            e.decisions.extra_transfer.insert(lkey, (fp, false));
                        }
                    }
                    true
                });
            }
        }
    }

    /// Explicitly apply "Разделить по /" to the current source.
    pub fn apply_slash_split(&mut self, file_id: u64, frame_id: &str) -> Result<(), String> {
        let token = self.entry(file_id).and_then(|entry| entry.slash_split_review_token(frame_id))
            .ok_or_else(|| "Разделение по «/» недоступно для этого поля".to_string())?;
        self.apply_reviewed_slash_split(file_id, frame_id, &token)
    }

    /// Only apply the action to the source and preview that were shown.
    pub fn apply_reviewed_slash_split(&mut self, file_id: u64, frame_id: &str, token: &str) -> Result<(), String> {
        let entry = self.entry(file_id).ok_or_else(|| "Файл не найден".to_string())?;
        if matches!(entry.last_op, LastOperation::Saving) || entry.externally_modified {
            return Err("Файл изменился – откройте сводку заново".into());
        }
        let (parts, source) = entry.slash_split_preview(frame_id)
            .filter(|_| entry.slash_split_review_token(frame_id).as_deref() == Some(token))
            .ok_or_else(|| "Предпросмотр разделения изменился – проверьте выбранную строку".to_string())?;
        if parts.iter().any(|part| part.trim().is_empty()) {
            return Err("Разделение по «/» создаёт пустые части – исправьте значение вручную".into());
        }
        let source = source.to_owned();
        self.change_draft(file_id, |entry, effects| {
            entry.decisions.slash_splits.insert(frame_id.into(), source);
            effects.reset(frame_id, DraftReset::ReviewSplit);
            true
        });
        Ok(())
    }

    /// Edit an editable extra item (`TCON`, `TCOM`, ordinary `COMM`, ordinary `USLT`) on one file.
    pub fn edit_extra_item(
        &mut self,
        file_id: u64,
        logical_key: &str,
        edit: FieldEdit<ExtraEditValue>,
    ) {
        let normalized_key = logical_key.split_once(':').and_then(|(frame, suffix)| {
            let (language, description) = suffix.split_once(':')?;
            if !matches!(frame, "COMM" | "USLT") { return None; }
            let (language, description) = lang_text_key(language, description);
            Some(format!("{frame}:{language}:{description}"))
        });
        let logical_key = normalized_key.as_deref().unwrap_or(logical_key);
        self.change_draft(file_id, |e, effects| {
            let mismatch_id = format!("reload_mismatch:{logical_key}");
            let had_mismatch = e.reload_mismatches.iter().any(|d| d.id == mismatch_id);
            let entered = match &edit {
                FieldEdit::Set(ExtraEditValue::CommentText(value)) if logical_key.starts_with("COMM:") => Some(value),
                FieldEdit::Set(ExtraEditValue::LyricsText(value)) if logical_key.starts_with("USLT:") => Some(value),
                _ => None,
            };
            let restores_source = !had_mismatch && entered.is_some_and(|value| {
                let item_id = format!("extra:{logical_key}");
                e.analysis.as_ref().is_some_and(|analysis| analysis.extras.iter().any(|item| {
                    item.id == item_id
                        && item.source_order.is_some()
                        && nfc_eq(&item.original_value, value)
                }))
            });
            let cancels_creation = matches!(edit, FieldEdit::Clear) && Self::can_cancel_extra(e, logical_key);
            if (restores_source || cancels_creation)
                && !e.edits.extra_edits.contains_key(logical_key)
                && !e.edits.list_edits.contains_key(logical_key)
            {
                return false;
            }
            let edit = if restores_source || cancels_creation { FieldEdit::Unchanged } else { edit };
            e.edits.list_edits.remove(logical_key);
            if edit.is_changed() {
                if had_mismatch {
                    // Explicit re-edit resolves the mismatch and binds to current disk presence
                    let exists_now = e.original_extra_keys.contains(logical_key);
                    e.edited_extra_existed_in_source
                        .insert(logical_key.to_string(), exists_now);
                } else {
                    // Record whether this key originally existed on disk when first edited (Task 02 §1.2!)
                    let exists_orig = e.original_extra_keys.contains(logical_key);
                    e.edited_extra_existed_in_source
                        .entry(logical_key.to_string())
                        .or_insert(exists_orig);
                }
                e.edits.extra_edits.insert(logical_key.to_string(), edit);
            } else {
                e.edits.extra_edits.remove(logical_key);
                e.edited_extra_existed_in_source.remove(logical_key);
            }
            effects.reset(logical_key, DraftReset::Extra);
            // Dismiss reload mismatch for that key if user explicitly edited it.
            e.reload_mismatches.retain(|d| d.id != mismatch_id);
            true
        });
    }

    // ========================================================================
    // Unified Save Plan (T10) & Saving
    // ========================================================================

    /// Build the unified save plan for `selected_ids` (used in BOTH normal mode and summary!).
    /// In normal mode pass empty `excluded_in_summary` (`E = 0`).
    pub fn build_save_plan(
        &self,
        selected_ids: &[u64],
        excluded_in_summary: &HashSet<u64>,
    ) -> SavePlan {
        let mut requires_summary = false;
        let mut waiting_for_snapshots = Vec::new();
        let mut ready_to_write_ids = Vec::new();
        let mut unchanged_ids = Vec::new();
        let mut not_ready_ids = Vec::new();
        let mut excluded_ids = Vec::new();
        let mut full_clear_ids = Vec::new();
        let mut not_ready_reasons = Vec::new();

        let entry_by_id: HashMap<u64, &FileEntry> =
            self.entries.iter().map(|e| (e.id, e)).collect();

        for &id in selected_ids {
            let Some(&e) = entry_by_id.get(&id) else {
                continue;
            };
            if e.loading_index || (e.loading_snapshot && e.fs_restriction.is_none()) {
                waiting_for_snapshots.push(id);
            }
            // Summary rule is checked across ALL selected files (regardless of M!)
            if e.needs_summary() {
                requires_summary = true;
            }

            if excluded_in_summary.contains(&id) {
                excluded_ids.push(id);
                continue;
            }

            let readiness = e.readiness();
            if readiness != ReadinessKind::Ready {
                not_ready_ids.push(id);
                let badge = e.status_badge();
                not_ready_reasons.push((id, e.file_name.clone(), badge.detail));
            } else if e.needs_write() {
                ready_to_write_ids.push(id);
                if e.analysis
                    .as_ref()
                    .map(|a| a.is_full_clear_of_meaningful_data)
                    .unwrap_or(false)
                {
                    full_clear_ids.push(id);
                }
            } else {
                unchanged_ids.push(id);
            }
        }

        let mut full_clear_set: HashSet<u64> = HashSet::new();
        for &id in &full_clear_ids {
            full_clear_set.insert(id);
        }
        let mut targets = HashMap::new();
        for &id in selected_ids {
            if let Some(e) = self.entry(id) {
                targets.insert(
                    id,
                    FrozenTarget {
                        id,
                        file_name: e.file_name.clone(),
                        path: e.path.clone(),
                        content_generation: e.content_generation,
                        draft_version: e.draft_version,
                        snapshot_full_sha256: e.snapshot.as_ref().map(|s| s.full_sha256.clone()),
                        is_full_clear: full_clear_set.contains(&id),
                    },
                );
            }
        }

        SavePlan {
            selected_ids: selected_ids.to_vec(),
            requires_summary,
            waiting_for_snapshots,
            ready_to_write_ids,
            unchanged_ids,
            not_ready_ids,
            excluded_ids,
            full_clear_ids,
            not_ready_reasons,
            targets,
        }
    }

    /// Freeze an immutable save plan capturing exact selection, exclusions, `content_generation`,
    /// `draft_version`, and snapshot SHA-256 for every selected file!
    pub fn freeze_save_plan(
        &self,
        selected_ids: &[u64],
        excluded_in_summary: &HashSet<u64>,
    ) -> FrozenSavePlan {
        let plan = self.build_save_plan(selected_ids, excluded_in_summary);
        let targets = plan.targets.clone();
        FrozenSavePlan {
            plan,
            excluded_in_summary: excluded_in_summary.clone(),
            targets,
        }
    }

    /// Re-verify that a previously frozen plan still matches the live workspace:
    /// exact selection, exclusions, content generations, draft versions, snapshot hashes (NEVER skipped
    /// for files that were ready or in `full_clear_ids`!), and exact `full_clear_ids` (catching BOTH
    /// growth AND shrinking of a confirmed P0 group!).
    pub fn verify_frozen_plan_current(&self, frozen: &FrozenSavePlan) -> Result<(), String> {
        let live_plan = self.build_save_plan(&frozen.plan.selected_ids, &frozen.excluded_in_summary);
        if live_plan.ready_to_write_ids != frozen.plan.ready_to_write_ids
            || live_plan.full_clear_ids != frozen.plan.full_clear_ids
            || live_plan.unchanged_ids != frozen.plan.unchanged_ids
            || live_plan.excluded_ids != frozen.plan.excluded_ids
        {
            return Err("Состав или состояние файлов изменились – требуется повторная проверка".into());
        }
        let fc_set: HashSet<u64> = frozen.plan.full_clear_ids.iter().copied().collect();
        for (&id, ft) in &frozen.targets {
            let Some(e) = self.entry(id) else {
                return Err("Часть файлов была удалена из списка – требуется повторная проверка".into());
            };
            if e.content_generation != ft.content_generation || e.draft_version != ft.draft_version {
                return Err(format!(
                    "Черновик или содержимое файла «{}» изменились – требуется повторная проверка",
                    e.file_name
                ));
            }
            let live_sha = e.snapshot.as_ref().map(|s| s.full_sha256.as_str());
            match (&ft.snapshot_full_sha256, live_sha) {
                (Some(exp_sha), Some(cur_sha)) if exp_sha.as_str() == cur_sha => {}
                (Some(_), _) => {
                    return Err(format!(
                        "Контрольный снимок файла «{}» изменился – требуется повторная проверка",
                        e.file_name
                    ));
                }
                (None, _) if fc_set.contains(&id) => {
                    // A confirmed P0 full-clear MUST have a verified snapshot hash BEFORE confirmation!
                    return Err(format!(
                        "Контрольный снимок файла «{}» не был зафиксирован до подтверждения – повторите проверку",
                        e.file_name
                    ));
                }
                (None, _) => {}
            }
        }
        Ok(())
    }

    /// Re-verify a frozen plan after waiting for background snapshots before the first write:
    /// - Any draft/generation drift -> Err (abort before first write)
    /// - Any change in `full_clear_ids` (either new P0 OR shrunk confirmed P0!) -> Err (reconfirm!)
    /// - Snapshot hashes present when frozen MUST still match
    /// - Non-P0 files that failed snapshot verification (external mod/restriction) drop out of `ready_to_write_ids`
    ///   cleanly per T8 so remaining valid files still save per T10!
    pub fn revalidate_plan_after_snapshots(
        &self,
        frozen: &FrozenSavePlan,
    ) -> Result<FrozenSavePlan, String> {
        let live_frozen =
            self.freeze_save_plan(&frozen.plan.selected_ids, &frozen.excluded_in_summary);

        if live_frozen.plan.full_clear_ids != frozen.plan.full_clear_ids {
            return Err(
                "Набор файлов для полной очистки изменился до начала записи – требуется повторное подтверждение"
                    .into(),
            );
        }

        for (&id, ft) in &frozen.targets {
            let Some(e) = self.entry(id) else {
                return Err("Часть файлов была удалена до начала записи – проверьте план повторно".into());
            };
            if e.content_generation != ft.content_generation || e.draft_version != ft.draft_version {
                return Err(format!(
                    "Черновик или версия файла «{}» изменились до начала записи – проверьте план повторно",
                    e.file_name
                ));
            }
            if let Some(ref exp_sha) = ft.snapshot_full_sha256 {
                if e.snapshot.as_ref().map(|s| s.full_sha256.as_str()) != Some(exp_sha.as_str()) {
                    return Err(format!(
                        "Контрольный снимок файла «{}» изменился – проверьте план повторно",
                        e.file_name
                    ));
                }
            }
        }
        Ok(live_frozen)
    }

    /// Phase 1 of the unified save pipeline (runs briefly under mutex – ZERO disk I/O!):
    /// validates the frozen target's generation, draft version, readiness, and snapshot consistency,
    /// plans `Vec<OutputFrame>` in memory (without reading cover/opaque blobs from disk!), marks
    /// `LastOperation::Saving`, and returns an owned `PreparedSaveJob` for pure off-mutex execution!
    pub fn prepare_save_job(
        &mut self,
        id: u64,
        frozen_target: Option<&FrozenTarget>,
    ) -> Result<PreparedSaveJob, SaveOneOutcome> {
        let prepared = {
            let Some(e) = self.entry(id) else {
                return Err(SaveOneOutcome::Error("Файл не найден в списке".into()));
            };
            if let Some(ft) = frozen_target {
                if e.content_generation != ft.content_generation
                    || e.draft_version != ft.draft_version
                {
                    return Err(SaveOneOutcome::Skipped(
                        "Черновик или версия файла изменились после формирования плана".into(),
                    ));
                }
                if let Some(ref exp_sha) = ft.snapshot_full_sha256 {
                    if e.snapshot.as_ref().map(|s| s.full_sha256.as_str()) != Some(exp_sha.as_str())
                    {
                        return Err(SaveOneOutcome::Skipped(
                            "Контрольный снимок файла изменился после формирования плана".into(),
                        ));
                    }
                }
            }
            if let Some(ref r) = e.fs_restriction {
                return Err(if r.is_unsupported() {
                    SaveOneOutcome::Unsupported(r.message_ru())
                } else {
                    SaveOneOutcome::Skipped(r.message_ru())
                });
            }
            if e.externally_modified {
                return Err(SaveOneOutcome::Skipped(
                    "Файл был изменён вне редактора перед сохранением".into(),
                ));
            }
            if e.readiness() != ReadinessKind::Ready {
                return Err(SaveOneOutcome::Skipped(e.status_badge().detail));
            }
            if !e.needs_write() {
                return Err(SaveOneOutcome::Unchanged);
            }
            let Some(ref snap) = e.snapshot else {
                return Err(SaveOneOutcome::Error(
                    "Контрольный снимок ещё не готов".into(),
                ));
            };
            if !validate_snapshot_against_entry(e, snap) {
                if let Some(em) = self.entry_mut(id) {
                    em.externally_modified = true;
                    em.snapshot = None;
                    em.last_op = LastOperation::Skipped("Файл изменён извне".into());
                }
                return Err(SaveOneOutcome::Skipped(
                    "Файл был изменён вне редактора перед сохранением".into(),
                ));
            }
            let Some(ref sc) = e.scanned else {
                return Err(SaveOneOutcome::Error(
                    "Метаданные файла не загружены".into(),
                ));
            };
            let (an, out_frames) = analyze_and_plan(sc, &e.edits, &e.decisions);
            if let Some(ft) = frozen_target {
                if an.is_full_clear_of_meaningful_data != ft.is_full_clear {
                    return Err(SaveOneOutcome::Skipped(
                        "Статус полной очистки файла изменился после формирования плана".into(),
                    ));
                }
            }
            let accounting = build_source_accounting_expectations(sc, &an, &e.edits, &e.decisions);
            PreparedSaveJob {
                id,
                file_name: e.file_name.clone(),
                path: e.path.clone(),
                content_generation: e.content_generation,
                draft_version: e.draft_version,
                snapshot: snap.clone(),
                out_frames,
                accounting,
            }
        };

        if let Some(e) = self.entry_mut(id) {
            e.last_op = LastOperation::Saving;
        }
        Ok(prepared)
    }

    /// Phase 2 of the unified save pipeline (PURE OFF-MUTEX DISK I/O & SERIALIZATION!):
    /// Serializes ID3v2.4 frames (reading large cover/opaque slices from disk OFF-MUTEX!),
    /// verifies serialized tag against original source accounting & read-only locks BEFORE touching disk,
    /// writes temp file on same volume, independently verifies exact tag bytes + P0/P4 + opaque
    /// headers/order + read-only locks + source accounting + preserved SHA-256, replaces atomically
    /// under `NSFileCoordinator` keeping a backup until post-replace attribute & full re-read
    /// verification succeeds, and rolls back on error!
    pub fn execute_prepared_save_job(job: PreparedSaveJob) -> ExecutedSaveJob {
        let serialized = match serialize_id3v24(&job.out_frames, Some(&job.path)) {
            Ok(s) => s,
            Err(err) => {
                return ExecutedSaveJob {
                    id: job.id,
                    file_name: job.file_name,
                    content_generation: job.content_generation,
                    draft_version: job.draft_version,
                    result: Err(ReplaceError::Io(err)),
                };
            }
        };
        if let Err(err) = verify_serialized_tag_against_accounting(&serialized.bytes, &job.accounting) {
            return ExecutedSaveJob {
                id: job.id,
                file_name: job.file_name,
                content_generation: job.content_generation,
                draft_version: job.draft_version,
                result: Err(ReplaceError::VerificationFailed(err)),
            };
        }
        let opaque_checks = serialized.opaque_checks;
        let readonly_checks = serialized.readonly_checks;
        let accounting = job.accounting;
        let expected_tag_bytes = serialized.bytes;
        let replace_res = safe_replace_file_and_rescan(
            &job.path,
            &job.snapshot,
            &expected_tag_bytes,
            |temp_path, expected_tag, expected_pres_len, expected_pres_sha| {
                verify_written_temp_file_with_accounting(
                    temp_path,
                    expected_tag,
                    expected_pres_len,
                    Some(expected_pres_sha),
                    &opaque_checks,
                    &readonly_checks,
                    Some(&accounting),
                )
            },
        );
        ExecutedSaveJob {
            id: job.id,
            file_name: job.file_name,
            content_generation: job.content_generation,
            draft_version: job.draft_version,
            result: replace_res,
        }
    }

    /// Phase 3 of the unified save pipeline (runs briefly under mutex):
    /// Atomically commits `(new_snapshot, fresh_scanned)` together (never leaving a new snapshot paired
    /// with an old scan!), increments `content_generation`, and only resets drafts when `draft_version`
    /// matches (never dropping a newer draft!).
    pub fn commit_save_result(&mut self, exec: ExecutedSaveJob) -> SaveOneOutcome {
        match exec.result {
            Ok((new_snap, fresh_scanned)) => {
                if let Some(e) = self.entry_mut(exec.id) {
                    // Reject stale generation if entry was reloaded/replaced concurrently
                    if e.content_generation != exec.content_generation {
                        return SaveOneOutcome::Skipped(
                            "Версия файла изменилась во время сохранения".into(),
                        );
                    }
                    e.identity = Some(new_snap.identity);
                    e.file_size = new_snap.size;
                    e.indexed_mtime_sec = new_snap.mtime_sec;
                    e.indexed_mtime_nsec = new_snap.mtime_nsec;
                    e.content_generation = e.content_generation.saturating_add(1);
                    e.last_content_seq = next_op_seq();
                    e.snapshot = Some(new_snap);
                    e.externally_modified = false;
                    e.fs_restriction = None;
                    e.reload_mismatches.clear();

                    // Only clear edits/decisions if draft_version did NOT advance while saving!
                    if e.draft_version == exec.draft_version {
                        e.edits = ManualEdits::default();
                        e.decisions = UserDecisions::default();
                        e.edited_extra_existed_in_source.clear();
                    }

                    e.original_extra_keys =
                        count_raw_editable_extra_keys(&fresh_scanned).into_keys().collect();

                    let (an, _) = analyze_and_plan(&fresh_scanned, &e.edits, &e.decisions);
                    e.scanned = Some(fresh_scanned);
                    e.analysis = Some(an);
                    e.last_op = LastOperation::Saved;
                }
                SaveOneOutcome::Saved
            }
            Err(ReplaceError::ExternallyModified) => {
                if let Some(e) = self.entry_mut(exec.id) {
                    if e.content_generation == exec.content_generation {
                        e.externally_modified = true;
                        e.last_op = LastOperation::Skipped("Файл изменён извне".into());
                    }
                }
                SaveOneOutcome::Skipped("Файл был изменён вне редактора перед сохранением".into())
            }
            Err(ReplaceError::Unsupported(r)) => {
                let msg = r.message_ru();
                if let Some(e) = self.entry_mut(exec.id) {
                    if e.content_generation == exec.content_generation {
                        e.fs_restriction = Some(r);
                        e.last_op = LastOperation::Skipped(msg.clone());
                    }
                }
                SaveOneOutcome::Unsupported(msg)
            }
            Err(other) => {
                let msg = other.to_string();
                if let Some(e) = self.entry_mut(exec.id) {
                    if e.content_generation == exec.content_generation {
                        // T10: WriteError does NOT turn into InputError and preserves edits!
                        e.last_op = LastOperation::WriteError(msg.clone());
                    }
                }
                SaveOneOutcome::Error(msg)
            }
        }
    }

    /// Record non-written plan categories (`Unchanged`, `Excluded`, `NotReady`) into `LastOperation` & `SaveReport`,
    /// returning the set of file IDs accounted for so cancellation accounting lists EVERY remaining file once!
    pub fn record_non_write_outcomes(
        &mut self,
        plan: &SavePlan,
        report: &mut SaveReport,
    ) -> HashSet<u64> {
        let mut accounted = HashSet::new();
        // Record unchanged files (NEVER written, mtime untouched!)
        for &id in &plan.unchanged_ids {
            if accounted.insert(id) {
                if let Some(e) = self.entry_mut(id) {
                    e.last_op = LastOperation::Unchanged;
                    report.unchanged.push((id, e.file_name.clone()));
                }
            }
        }

        // Record explicitly excluded & non-ready skipped files (drafts preserved!)
        for &id in &plan.excluded_ids {
            if accounted.insert(id) {
                if let Some(e) = self.entry_mut(id) {
                    e.last_op = LastOperation::Skipped("Снята галочка включения в запись".into());
                    report.skipped.push((
                        id,
                        e.file_name.clone(),
                        "Исключён пользователем из текущей операции".into(),
                    ));
                }
            }
        }
        for (id, name, reason) in &plan.not_ready_reasons {
            if accounted.insert(*id) {
                if let Some(e) = self.entry_mut(*id) {
                    if e.readiness() == ReadinessKind::Unsupported {
                        e.last_op = LastOperation::Skipped(reason.clone());
                        report
                            .unsupported
                            .push((*id, name.clone(), reason.clone()));
                    } else {
                        e.last_op = LastOperation::Skipped(reason.clone());
                        report.skipped.push((*id, name.clone(), reason.clone()));
                    }
                }
            }
        }
        accounted
    }

    /// Record every file in `selected_ids` not yet accounted for as skipped due to user cancellation,
    /// preserving all drafts and accounting for every file in the group EXACTLY ONCE (Task 02 §1.3)!
    pub fn record_cancelled_unprocessed(
        &mut self,
        selected_ids: &[u64],
        accounted: &mut HashSet<u64>,
        report: &mut SaveReport,
    ) {
        report.cancelled = true;
        for &id in selected_ids {
            if accounted.insert(id) {
                if let Some(e) = self.entry_mut(id) {
                    let reason = "Остановлено пользователем до начала записи".to_string();
                    e.last_op = LastOperation::Skipped(reason.clone());
                    report.skipped.push((id, e.file_name.clone(), reason));
                }
            }
        }
    }

    /// Save a single ready entry to disk safely per T8 using the unified save pipeline.
    pub fn save_one(&mut self, id: u64) -> SaveOneOutcome {
        let job = match self.prepare_save_job(id, None) {
            Ok(j) => j,
            Err(outcome) => return outcome,
        };
        let exec = Self::execute_prepared_save_job(job);
        self.commit_save_result(exec)
    }

    /// Execute saving for all ready files in a SavePlan (synchronous helper for tests & batch runs)
    /// using the EXACT SAME frozen validation, snapshot preparation, off-mutex execution, and
    /// exact per-file cancellation accounting as the GUI (Task 02 §1.3)!
    pub fn execute_save_plan(
        &mut self,
        plan: &SavePlan,
        cancel: Option<&AtomicBool>,
    ) -> SaveReport {
        let mut report = SaveReport::default();
        let mut accounted: HashSet<u64> = HashSet::new();
        let excluded_set: HashSet<u64> = plan.excluded_ids.iter().copied().collect();
        let frozen_orig = FrozenSavePlan {
            plan: plan.clone(),
            excluded_in_summary: excluded_set,
            targets: plan.targets.clone(),
        };

        // 0. Check immediate cancellation BEFORE doing any work
        if cancel
            .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(false)
        {
            self.record_cancelled_unprocessed(&plan.selected_ids, &mut accounted, &mut report);
            return report;
        }

        // 1. Ensure snapshots are ready for selected files first (validating tags & boundaries!)
        for &id in &plan.waiting_for_snapshots {
            if cancel
                .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or(false)
            {
                self.record_cancelled_unprocessed(&plan.selected_ids, &mut accounted, &mut report);
                return report;
            }
            let _ = self.build_snapshot_for_entry(id, cancel);
        }

        // 2. Revalidate frozen plan against live workspace BEFORE writing a single byte!
        //    Prevents stale non-destructive plans from ever executing mutated drafts or new P0 clears!
        let active_frozen = match self.revalidate_plan_after_snapshots(&frozen_orig) {
            Ok(f) => f,
            Err(reason) => {
                for &id in &plan.selected_ids {
                    if accounted.insert(id) {
                        if let Some(e) = self.entry_mut(id) {
                            e.last_op = LastOperation::Skipped(reason.clone());
                            report.skipped.push((id, e.file_name.clone(), reason.clone()));
                        }
                    }
                }
                return report;
            }
        };

        accounted.extend(self.record_non_write_outcomes(&active_frozen.plan, &mut report));

        // 3. Save ready files one by one (cancellation stops safely after current file, no rollback,
        //    and accounts for every remaining unprocessed file in `report.skipped`!)
        for &id in &active_frozen.plan.ready_to_write_ids {
            if cancel
                .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or(false)
            {
                self.record_cancelled_unprocessed(
                    &active_frozen.plan.selected_ids,
                    &mut accounted,
                    &mut report,
                );
                break;
            }
            accounted.insert(id);
            let name = self
                .entry(id)
                .map(|e| e.file_name.clone())
                .unwrap_or_default();
            let outcome = match self.prepare_save_job(id, active_frozen.targets.get(&id)) {
                Ok(job) => {
                    let exec = Self::execute_prepared_save_job(job);
                    self.commit_save_result(exec)
                }
                Err(o) => o,
            };
            match outcome {
                SaveOneOutcome::Saved => report.saved.push((id, name)),
                SaveOneOutcome::Unchanged => report.unchanged.push((id, name)),
                SaveOneOutcome::Skipped(why) => report.skipped.push((id, name, why)),
                SaveOneOutcome::Unsupported(why) => report.unsupported.push((id, name, why)),
                SaveOneOutcome::Error(why) => report.errors.push((id, name, why)),
            }
        }

        report
    }

    // ========================================================================
    // External Modification Reload Modes (T8 & Spec)
    // ========================================================================

    /// "Перечитать и отбросить мои правки" – also used to re-read after a dataless stub was downloaded!
    pub fn reload_discard_edits(&mut self, id: u64) -> Result<(), String> {
        self.reload_internal(id, false)
    }

    /// "Перечитать и применить мои правки" – load new snapshot and replay ONLY explicit manual edits
    /// (including clears and previously calculated autonumbered track numbers; NEVER re-runs autonumbering,
    /// NEVER auto-accepts old source conflict/exclusion decisions; missing or ambiguous extra key -> summary!).
    pub fn reload_reapply_edits(&mut self, id: u64) -> Result<(), String> {
        self.reload_internal(id, true)
    }

    /// Off-mutex disk read portion of reload (used by GUI background worker AND `reload_internal`).
    /// Captures a monotonic `read_seq` BEFORE reading disk so stale/out-of-order reloads NEVER
    /// overwrite newer drafts, newer reloads, or newer saves!
    pub fn read_file_for_reload(
        path: &Path,
    ) -> Result<(crate::fs_macos::FileStat, ScannedFile, FileSnapshot), FsRestriction> {
        let started_seq = next_op_seq();
        let mut guarded = open_readonly_guarded(path)?;
        let st = guarded.stat;
        let scanned = scan_mp3_file(&mut guarded.file).map_err(|e| {
            if crate::fs_macos::is_deadlk_error(&e) {
                FsRestriction::DatalessStub
            } else {
                FsRestriction::Unavailable(format!("Ошибка чтения файла: {e}"))
            }
        })?;
        drop(guarded);
        let mut snapshot =
            compute_file_snapshot(path, scanned.preserved_start, scanned.preserved_len, None)?;
        if snapshot.identity != st.identity
            || snapshot.size != st.size
            || snapshot.preserved_start != scanned.preserved_start
            || snapshot.preserved_len != scanned.preserved_len
            || snapshot.tag_regions_sha256 != scanned.tag_regions_sha256
            || snapshot.preserved_edges_sha256 != scanned.preserved_edges_sha256
        {
            return Err(FsRestriction::ChangedDuringRead);
        }
        snapshot.read_seq = started_seq;
        Ok((st, scanned, snapshot))
    }

    /// Commit an off-mutex reload read result into `Workspace` with explicit generation & draft checks
    /// (for async GUI workers so even stale `Err(...)` results never overwrite a newer entry state!).
    fn reapply_slash_splits(
        entry: &FileEntry, scanned: &ScannedFile, edits: &ManualEdits,
    ) -> (UserDecisions, Vec<DecisionItem>) {
        let mut fresh = UserDecisions::default();
        let mut mismatches: Vec<_> = entry.reload_mismatches.iter()
            .filter(|issue| issue.id.starts_with("reload_split:")).cloned().collect();
        let Some(previous_scan) = &entry.scanned else {
            return (fresh, mismatches);
        };
        if entry.decisions.slash_splits.is_empty() {
            return (fresh, mismatches);
        }
        // Recover the exact preview behind each still-active operation.
        let mut before_split = entry.decisions.clone();
        before_split.slash_splits.clear();
        let (before, _) = analyze_and_plan(previous_scan, &entry.edits, &before_split);
        for frame_id in ["TPE1", "TCOM"] {
            let Some(confirmed) = entry.decisions.slash_splits.get(frame_id) else { continue };
            let validated = before.slash_split_preview(frame_id).filter(|(_, sha)| sha == confirmed);
            if let Some((parts, _)) = validated
                && let Some(old_frame) = Self::split_source_frame(previous_scan, &before, frame_id)
            {
                let mut fresh_frames = scanned.id3v2_blocks.iter().flat_map(|block| &block.frames)
                    .filter(|frame| frame.target_v24_id.as_deref() == Some(frame_id));
                if let (Some(new_frame), None) = (fresh_frames.next(), fresh_frames.next())
                    && Self::same_split_source(old_frame, new_frame)
                {
                    let mut rebound = fresh.clone();
                    if let (Some(old_id), Some(new_id)) = (slash_source_encoding_id(old_frame), slash_source_encoding_id(new_frame))
                        && let Some(encoding) = entry.decisions.encodings.get(&old_id)
                    {
                        rebound.encodings.insert(new_id, encoding.clone());
                    }
                    let (after, _) = analyze_and_plan(scanned, edits, &rebound);
                    if let Some((new_parts, new_sha)) = after.slash_split_preview(frame_id)
                        && new_parts == parts
                    {
                        rebound.slash_splits.insert(frame_id.into(), new_sha.into());
                        fresh = rebound;
                        continue;
                    }
                }
            }
            mismatches.push(DecisionItem {
                id: format!("reload_split:{frame_id}"),
                category: DecisionCategory::ReloadMismatch,
                label: format!("Разделение по «/» · {frame_id}"),
                reason: if let Some((parts, _)) = validated {
                    format!("Предыдущие части: {}. Исходную строку нельзя однозначно сопоставить – проверьте текущие части или отбросьте разделение и их правки",
                        parts.join(" | "))
                } else {
                    "Прежнее разделение требует проверки – подтвердите текущие части или отбросьте разделение и их правки".into()
                },
            });
        }
        (fresh, mismatches)
    }

    fn split_source_frame<'a>(scan: &'a ScannedFile, analysis: &AnalyzedFile, key: &str) -> Option<&'a RawId3v2Frame> {
        let position = if key == "TPE1" {
            analysis.basic_sources.iter().find(|source| source.id == key)?.position?
        } else {
            analysis.extras.iter().find(|item| item.logical_key == key && item.included)?.source_order?
        };
        scan.id3v2_blocks.iter().flat_map(|block| &block.frames)
            .find(|frame| (frame.block_offset, frame.frame_index) == position)
    }

    fn same_split_source(old: &RawId3v2Frame, new: &RawId3v2Frame) -> bool {
        old.original_id == new.original_id
            && old.source_version == new.source_version
            && old.status_flags == new.status_flags
            && old.format_flags == new.format_flags
            && old.content == new.content
    }

    pub fn commit_reload_result_checked(
        &mut self,
        id: u64,
        expected_content_gen: Option<u64>,
        expected_draft_ver: Option<u64>,
        keep_manual_edits: bool,
        read_res: Result<(crate::fs_macos::FileStat, ScannedFile, FileSnapshot), FsRestriction>,
    ) -> Result<(), String> {
        // Check staleness FIRST (covering BOTH Ok and Err!) before touching entry state!
        {
            let Some(e) = self.entry(id) else {
                return Ok(());
            };
            if matches!(e.last_op, LastOperation::Saving) {
                return Err("Файл сейчас записывается".into());
            }
            if let Some(eg) = expected_content_gen {
                if e.content_generation != eg {
                    return Ok(()); // Stale reload from an older content generation – ignore cleanly!
                }
            }
            if let Some(ed) = expected_draft_ver {
                if e.draft_version != ed {
                    return Ok(()); // Draft changed after reload started – never drop newer draft!
                }
            }
            if let Ok((_, _, ref snap)) = read_res {
                if snap.read_seq > 0 {
                    if snap.read_seq < e.last_content_seq {
                        return Ok(()); // Older reload arrived after a newer reload/save – ignore!
                    }
                    if snap.read_seq < e.last_edit_seq {
                        return Ok(()); // User edited draft after this reload started – preserve draft!
                    }
                }
            }
        }

        let (st, scanned, snapshot) = match read_res {
            Ok(v) => v,
            Err(FsRestriction::ChangedDuringRead) => {
                if let Some(e) = self.entry_mut(id) {
                    e.externally_modified = true;
                }
                return Err("Файл изменился на диске во время перечитывания – повторите попытку".into());
            }
            Err(r) => {
                let msg = r.message_ru();
                if let Some(e) = self.entry_mut(id) {
                    e.fs_restriction = Some(r);
                    e.externally_modified = false;
                }
                return Err(msg);
            }
        };

        if let Some(e) = self.entry_mut(id) {
            if matches!(e.last_op, LastOperation::Saving) {
                return Err("Файл сейчас записывается".into());
            }
            let mut prev_edits = e.edits.clone();
            if prev_edits.auto_track.is_some()
                && let Some(analysis) = &e.analysis
                && analysis.autonumber_source.total_problem.is_none()
                && let Some(number) = &analysis.effective_track
            {
                prev_edits.track = FieldEdit::Set(number.raw.clone());
                prev_edits.auto_track = None;
            }
            let prev_original_extra_keys = e.original_extra_keys.clone();
            let prev_existed_map = e.edited_extra_existed_in_source.clone();
            let (decisions, reload_mismatches) = if keep_manual_edits {
                Self::reapply_slash_splits(e, &scanned, &prev_edits)
            } else {
                (UserDecisions::default(), Vec::new())
            };

            e.identity = Some(st.identity);
            e.file_size = st.size;
            e.indexed_mtime_sec = st.mtime_sec;
            e.indexed_mtime_nsec = st.mtime_nsec;
            e.content_generation = e.content_generation.saturating_add(1);
            e.last_content_seq = next_op_seq();
            e.fs_restriction = None;
            e.externally_modified = false;
            e.loading_index = false;
            e.loading_snapshot = false;
            e.last_op = LastOperation::None;
            e.decisions = decisions;
            e.reload_mismatches = reload_mismatches;

            // Count RAW pre-merge editable extra keys directly from `scanned` BEFORE conflict merging!
            // Catches disappearing TCON/TCOM, duplicate/ambiguous COMM/USLT with same key, and repeated reloads!
            let fresh_raw_counts = count_raw_editable_extra_keys(&scanned);
            let fresh_original_keys: HashSet<String> = fresh_raw_counts.keys().cloned().collect();

            if keep_manual_edits {
                let mut next_existed_map = prev_existed_map;
                for (lkey, ed) in &prev_edits.extra_edits {
                    if !ed.is_changed() {
                        continue;
                    }
                    // Determine whether this key originally existed on disk when the user created the edit
                    // (persisted in `edited_extra_existed_in_source` across repeated reloads until resolved!)
                    let existed_when_edited = next_existed_map
                        .get(lkey)
                        .copied()
                        .unwrap_or_else(|| prev_original_extra_keys.contains(lkey));
                    next_existed_map.insert(lkey.clone(), existed_when_edited);

                    let fresh_count = fresh_raw_counts.get(lkey).copied().unwrap_or(0);

                    let mismatch = if existed_when_edited {
                        // Originally existed on disk: missing (0) or ambiguous (>1)!
                        fresh_count == 0 || fresh_count > 1
                    } else {
                        // Brand-new manual entry (e.g. COMM:und: alongside existing COMM:eng:):
                        // independent languages/descriptions per T6 NEVER collide; only an actual
                        // external appearance of THAT EXACT FULL KEY (`fresh_count > 0`) collides!
                        fresh_count > 0
                    };

                    if mismatch {
                        e.reload_mismatches.push(DecisionItem {
                            id: format!("reload_mismatch:{lkey}"),
                            category: DecisionCategory::ReloadMismatch,
                            label: format!("Сопоставление правки {lkey}"),
                            reason: if fresh_count > 1 {
                                format!(
                                    "После внешнего изменения на диске найдено несколько записей с ключом «{lkey}» ({fresh_count}) – выберите действие в сводке"
                                )
                            } else if existed_when_edited {
                                format!(
                                    "После внешнего изменения исходная запись «{lkey}» исчезла с диска – примените правку как новую запись или отбросьте её"
                                )
                            } else {
                                format!(
                                    "После внешнего изменения на диске появилась запись «{lkey}», конфликтующая с новой ручной правкой – выберите действие в сводке"
                                )
                            },
                        });
                    }
                }
                e.edits = prev_edits;
                e.edited_extra_existed_in_source = next_existed_map;
            } else {
                e.edits = ManualEdits::default();
                e.edited_extra_existed_in_source.clear();
            }

            e.original_extra_keys = fresh_original_keys;
            e.draft_version = e.draft_version.saturating_add(1);
            let (an, _) = analyze_and_plan(&scanned, &e.edits, &e.decisions);
            for (key, draft) in &mut e.edits.list_edits {
                if let Some(view) = an.list_views.get(key) {
                    draft.rebase(view);
                }
            }
            e.scanned = Some(scanned);
            e.snapshot = Some(snapshot);
            e.analysis = Some(an);
        }

        Ok(())
    }

    /// Commit an off-mutex reload read result into `Workspace` (shared by sync `reload_internal` and tests!).
    pub fn commit_reload_result(
        &mut self,
        id: u64,
        keep_manual_edits: bool,
        read_res: Result<(crate::fs_macos::FileStat, ScannedFile, FileSnapshot), FsRestriction>,
    ) -> Result<(), String> {
        self.commit_reload_result_checked(id, None, None, keep_manual_edits, read_res)
    }

    fn reload_internal(&mut self, id: u64, keep_manual_edits: bool) -> Result<(), String> {
        let path = {
            let Some(e) = self.entry(id) else {
                return Err("Файл не найден".into());
            };
            if matches!(e.last_op, LastOperation::Saving) {
                return Err("Файл сейчас записывается".into());
            }
            e.path.clone()
        };
        let read_res = Self::read_file_for_reload(&path);
        self.commit_reload_result(id, keep_manual_edits, read_res)
    }

    // ========================================================================
    // On-Demand Artwork & "Все данные файла" Disk Inspector
    // ========================================================================

    /// Load front cover bytes for preview on demand (zero long-lived RAM cache!).
    pub fn cover_preview_target(&self, file_id: u64, token: &str, index: usize) -> Option<CoverPreviewRead> {
        let entry = self.entry(file_id)?;
        if entry.externally_modified || entry.fs_restriction.is_some() {
            return None;
        }
        let conflict = entry.analysis.as_ref()?.conflicts.iter()
            .find(|conflict| conflict.kind == ConflictKind::FrontCover)?;
        if entry.conflict_review_token(conflict) != token {
            return None;
        }
        let cover = conflict.candidates.get(index)?.cover.as_ref().filter(|cover| cover.can_preview)?;
        let (offset, frame_index) = cover.position?;
        let block = entry.scanned.as_ref()?.id3v2_blocks.iter().find(|block| block.offset == offset)?;
        let frame = block.frames.iter().find(|frame| frame.frame_index == frame_index)?;
        let ParsedFrameContent::Picture { picture_type: 3, mime_type, data, .. } = &frame.content else {
            return None;
        };
        if matches!(data, BlobData::FileSlice { raw_len, .. }
            if *raw_len > crate::cover_image::MAX_PREVIEW_FILE_BYTES * 2)
        {
            return None;
        }
        Some(CoverPreviewRead {
            path: entry.path.clone(),
            identity: entry.identity?,
            size: entry.file_size,
            mtime: (entry.indexed_mtime_sec, entry.indexed_mtime_nsec),
            mime: crate::cover_image::preview_mime(mime_type)?,
            blob: data.clone(),
            sha256: cover.sha256.clone(),
        })
    }

    pub fn load_front_cover_bytes(&self, file_id: u64) -> Option<(String, Vec<u8>)> {
        let e = self.entry(file_id)?;
        let fc = e.analysis.as_ref()?.front_cover.as_ref()?;
        let blob = fc.blob.as_ref()?;
        let bytes = blob.load_logical_bytes(Some(&e.path)).ok()?;
        Some((fc.mime_type.clone(), bytes))
    }

    /// Load an extra picture's bytes on demand.
    pub fn load_extra_blob_bytes(&self, file_id: u64, extra_id: &str) -> Option<(Option<String>, Vec<u8>)> {
        let e = self.entry(file_id)?;
        let item = e.analysis.as_ref()?.extras.iter().find(|x| x.id == extra_id)?;
        let blob = item.picture_blob.as_ref()?;
        let bytes = blob.load_logical_bytes(Some(&e.path)).ok()?;
        Some((item.picture_mime.clone(), bytes))
    }

    /// Inspect ACTUAL ON-DISK contents for the "Все данные файла" window.
    /// NEVER substitutes unsaved drafts! Enforces T8 `DatalessGuard` before any read!
    pub fn inspect_file_from_disk(&self, file_id: u64) -> Result<FileDiskInspection, String> {
        let e = self.entry(file_id).ok_or_else(|| "Файл не найден".to_string())?;
        Self::inspect_path_from_disk_for_id(Some(file_id), &e.path, &e.file_name, e.file_size)
    }

    /// Pure off-mutex disk inspection helper used by both `inspect_file_from_disk` and GUI background worker!
    pub fn inspect_path_from_disk(
        path: &Path,
        file_name: &str,
        known_file_size: u64,
    ) -> Result<FileDiskInspection, String> {
        Self::inspect_path_from_disk_for_id(None, path, file_name, known_file_size)
    }

    /// Pure off-mutex disk inspection helper; when `file_id` is `Some(id)`, picture previews use
    /// on-demand `retagimg://disk/...` URLs instead of reading & base64-encoding full images into JSON!
    pub fn inspect_path_from_disk_for_id(
        file_id: Option<u64>,
        path: &Path,
        file_name: &str,
        known_file_size: u64,
    ) -> Result<FileDiskInspection, String> {
        let file_name = file_name.to_string();
        let path_str = path.display().to_string();

        let mut guarded = match open_readonly_guarded(path) {
            Ok(v) => v,
            Err(r) => {
                return Ok(FileDiskInspection {
                    file_name,
                    path: path_str,
                    file_size: known_file_size,
                    preserved_start: 0,
                    preserved_len: 0,
                    fs_restriction: Some(r.message_ru()),
                    audio_info: None,
                    ambiguous_boundaries: vec![],
                    blocks: vec![],
                    conflicts: vec![],
                    auto_notes: vec![],
                    source: None,
                });
            }
        };
        let st = guarded.stat;

        let mut scanned =
            scan_mp3_file(&mut guarded.file).map_err(|err| format!("Ошибка чтения: {err}"))?;
        // Run clean analysis with EMPTY edits & EMPTY decisions so only actual disk state is shown!
        let (clean_an, _) =
            analyze_and_plan(&scanned, &ManualEdits::default(), &UserDecisions::default());

        let mut blocks = Vec::new();
        let mut sylt_records = HashMap::new();
        const HEX_PREVIEW_LIMIT: usize = 256;

        // 1. ID3v2 blocks
        for blk in &mut scanned.id3v2_blocks {
            let mut flags_parts = Vec::new();
            if blk.has_unsync {
                flags_parts.push("unsync");
            }
            if blk.has_extended_header {
                flags_parts.push("extended header");
            }
            if blk.has_experimental {
                flags_parts.push("experimental");
            }
            if blk.has_footer {
                flags_parts.push("footer");
            }
            if blk.padding_len > 0 {
                flags_parts.push("padding");
            }

            let header_len: u64 = match blk.version {
                crate::tags::id3v2::Id3v2Version::V2_2 => 6,
                _ => 10,
            };

            let mut records = Vec::new();
            for f in &mut blk.frames {
                let mut fflags = Vec::new();
                if f.status_flags.tag_alter_preservation {
                    fflags.push("tag-alter");
                }
                if f.status_flags.file_alter_preservation {
                    fflags.push("file-alter");
                }
                if f.status_flags.read_only {
                    fflags.push("read-only");
                }
                if f.format_flags.unsync {
                    fflags.push("unsync");
                }
                if f.format_flags.dli {
                    fflags.push("DLI");
                }
                if f.format_flags.compression {
                    fflags.push("compressed");
                }
                if f.format_flags.encryption {
                    fflags.push("encrypted");
                }
                if f.format_flags.grouping {
                    fflags.push("grouped");
                }
                if f.format_flags.unknown_bits {
                    fflags.push("unknown-flags");
                }

                let (enc_str, val_str, is_bin, is_unsup, blob_opt, pic_meta) =
                    summarize_raw_frame_for_inspector(&f.content, file_id, &mut guarded);
                let mut sylt_paginated = false;
                if let ParsedFrameContent::SyncLyrics { timestamp_format, description, fragments, .. } = &mut f.content
                    && sylt_requires_pages(description.decoded_initial.len(), fragments)
                {
                    sylt_records.insert(f.raw_frame_offset, PagedSylt {
                        unit: *timestamp_format,
                        description: std::mem::take(&mut description.decoded_initial),
                        fragments: std::mem::take(fragments).into_iter()
                            .map(|fragment| (fragment.text.decoded_initial, fragment.timestamp)).collect(),
                    });
                    sylt_paginated = true;
                }

                // Use exact on-disk payload boundaries AFTER header AND AFTER valid v2.4 4-byte DLI (Task 02 §2)!
                let fallback_po = f
                    .payload_data_offset
                    .unwrap_or_else(|| f.raw_frame_offset.saturating_add(header_len));
                let fallback_prl = f
                    .payload_data_raw_len
                    .unwrap_or_else(|| f.raw_frame_len.saturating_sub(header_len as usize));
                let fallback_unsync = f.payload_strip_unsync;

                let (payload_offset, payload_raw_len, logical_len, payload_unsync) =
                    if let Some(ref blob) = blob_opt {
                        match blob {
                            BlobData::FileSlice {
                                file_offset,
                                raw_len,
                                logical_len,
                                strip_unsync,
                                ..
                            } => (
                                Some(*file_offset),
                                Some(*raw_len),
                                Some(*logical_len),
                                *strip_unsync,
                            ),
                            BlobData::Inline(v) => (
                                Some(fallback_po),
                                Some(fallback_prl),
                                Some(v.len()),
                                fallback_unsync,
                            ),
                        }
                    } else {
                        (
                            Some(fallback_po),
                            Some(fallback_prl),
                            Some(fallback_prl),
                            fallback_unsync,
                        )
                    };

                let (raw_hex_preview, raw_truncated) = if is_bin {
                    if let Some(ref blob) = blob_opt {
                        match blob {
                            BlobData::Inline(v) => {
                                let trunc = v.len() > HEX_PREVIEW_LIMIT;
                                let slice = &v[..v.len().min(HEX_PREVIEW_LIMIT)];
                                (Some(format_hex_dump(slice)), trunc)
                            }
                            BlobData::FileSlice {
                                file_offset,
                                raw_len,
                                logical_len,
                                strip_unsync,
                                ..
                            } => {
                                // Only read preview bytes (never materialize multi-MB blob just for preview!)
                                let read_cap = (*raw_len).min(HEX_PREVIEW_LIMIT * 2);
                                match guarded.read_slice(*file_offset, read_cap) {
                                    Ok(raw) => {
                                        let logical = if *strip_unsync {
                                            undo_unsync(&raw)
                                        } else {
                                            raw
                                        };
                                        let slice = &logical[..logical.len().min(HEX_PREVIEW_LIMIT)];
                                        (
                                            Some(format_hex_dump(slice)),
                                            *logical_len > HEX_PREVIEW_LIMIT,
                                        )
                                    }
                                    Err(_) => (None, *logical_len > HEX_PREVIEW_LIMIT),
                                }
                            }
                        }
                    } else {
                        (None, false)
                    }
                } else {
                    (None, false)
                };

                records.push(InspectedRecord {
                    id: f.original_id.clone(),
                    friendly_name: friendly_frame_name(
                        f.target_v24_id.as_deref().unwrap_or(&f.original_id),
                    ),
                    encoding: enc_str,
                    flags: if fflags.is_empty() {
                        "–".into()
                    } else {
                        fflags.join(", ")
                    },
                    size: f.raw_frame_len,
                    value: val_str,
                    is_binary: is_bin,
                    is_unsupported: is_unsup,
                    raw_offset: Some(f.raw_frame_offset),
                    raw_len: Some(f.raw_frame_len),
                    payload_offset,
                    payload_raw_len,
                    logical_len,
                    payload_unsync,
                    raw_hex_preview,
                    raw_truncated,
                    picture_type: pic_meta.as_ref().map(|(t, _, _)| *t),
                    picture_mime: pic_meta.as_ref().map(|(_, m, _)| m.clone()),
                    picture_data_url: pic_meta.and_then(|(_, _, url)| url),
                    sylt_paginated,
                });
            }

            let raw_preview = if blk.has_structural_error {
                guarded.read_slice(blk.offset, (blk.total_len as usize).min(HEX_PREVIEW_LIMIT))
                    .ok()
                    .map(|bytes| format_hex_dump(&bytes))
            } else {
                None
            };
            blocks.push(InspectedBlock {
                kind: format!("{}.{}", blk.version.label(), blk.revision),
                offset: blk.offset,
                length: blk.total_len,
                location: if blk.is_trailing {
                    "Хвост файла".into()
                } else {
                    "Начало файла".into()
                },
                flags_summary: if flags_parts.is_empty() {
                    "Нет флагов".into()
                } else {
                    flags_parts.join(", ")
                },
                structural_error: blk.structural_error_message.clone(),
                is_reliably_empty: blk.is_reliably_empty,
                frames: records,
                raw_block_hex_preview: raw_preview,
                raw_block_text_preview: None,
                raw_block_truncated: blk.has_structural_error && blk.total_len as usize > HEX_PREVIEW_LIMIT,
                raw_block_offset: blk.offset,
                raw_block_len: blk.total_len,
            });
        }

        // 2. ID3v1 block
        if let Some(ref v1) = scanned.id3v1 {
            let mut records = Vec::new();
            for source in v1.text_fields() {
                let field = source.field;
                let damaged = field.has_internal_nul();
                let hex = if damaged {
                    guarded.read_slice(source.offset, source.width)
                        .ok()
                        .map(|bytes| format_hex_dump_at_offset(&bytes, source.offset))
                } else {
                    None
                };
                records.push(InspectedRecord {
                    id: source.id.into(),
                    friendly_name: source.name.into(),
                    encoding: if damaged {
                        "Не разобрано".into()
                    } else if field.has_non_ascii {
                        "Latin-1 (non-ASCII)".into()
                    } else {
                        "ASCII".into()
                    },
                    flags: if damaged { "Данные после внутреннего 0x00".into() } else { "–".into() },
                    size: field.raw_bytes.len(),
                    value: crate::encoding::decode_latin1(&field.raw_bytes).replace('\0', " ␀ "),
                    is_binary: false,
                    is_unsupported: damaged,
                    raw_offset: Some(source.offset),
                    raw_len: Some(source.width),
                    payload_offset: None,
                    payload_raw_len: None,
                    logical_len: Some(field.raw_bytes.len()),
                    payload_unsync: false,
                    raw_hex_preview: hex,
                    raw_truncated: false,
                    picture_type: None,
                    picture_mime: None,
                    picture_data_url: None,
                    sylt_paginated: false,
                });
            }
            if let Some(tr) = v1.track {
                records.push(InspectedRecord {
                    id: "TRACK".into(),
                    friendly_name: "Номер трека".into(),
                    encoding: "uint8".into(),
                    flags: "–".into(),
                    size: 1,
                    value: tr.to_string(),
                    is_binary: false,
                    is_unsupported: false,
                    raw_offset: None,
                    raw_len: Some(1),
                    payload_offset: None,
                    payload_raw_len: None,
                    logical_len: Some(1),
                    payload_unsync: false,
                    raw_hex_preview: None,
                    raw_truncated: false,
                    picture_type: None,
                    picture_mime: None,
                    picture_data_url: None,
                    sylt_paginated: false,
                });
            }
            if let Some(ref g) = v1.genre {
                records.push(InspectedRecord {
                    id: "GENRE".into(),
                    friendly_name: "Жанр".into(),
                    encoding: "uint8".into(),
                    flags: "–".into(),
                    size: 1,
                    value: format!(
                        "{} (код {}{})",
                        g.value,
                        v1.genre_byte,
                        if g.unknown_code { ", неизвестный код" } else { "" }
                    ),
                    is_binary: false,
                    is_unsupported: false,
                    raw_offset: None,
                    raw_len: Some(1),
                    payload_offset: None,
                    payload_raw_len: None,
                    logical_len: Some(1),
                    payload_unsync: false,
                    raw_hex_preview: None,
                    raw_truncated: false,
                    picture_type: None,
                    picture_mime: None,
                    picture_data_url: None,
                    sylt_paginated: false,
                });
            }
            blocks.push(InspectedBlock {
                kind: if v1.is_v1_1 { "ID3v1.1" } else { "ID3v1" }.into(),
                offset: v1.offset,
                length: v1.len,
                location: "Хвост файла".into(),
                flags_summary: if v1.is_reliably_empty {
                    "Достоверно пустой блок".into()
                } else {
                    "Фиксированный 128-байтный блок".into()
                },
                structural_error: None,
                is_reliably_empty: v1.is_reliably_empty,
                frames: records,
                raw_block_hex_preview: None,
                raw_block_text_preview: None,
                raw_block_truncated: false,
                raw_block_offset: v1.offset,
                raw_block_len: v1.len,
            });
        }

        // 3. APEv2 blocks (whole block + recognized ReplayGain + raw content)
        for ape in &scanned.apev2_blocks {
            let mut records = Vec::new();
            for rg in &ape.replaygain_items {
                records.push(InspectedRecord {
                    id: rg.original_key.clone(),
                    friendly_name: format!("ReplayGain → TXXX [{}]", rg.canonical_key),
                    encoding: "UTF-8 (APEv2)".into(),
                    flags: "Переносится".into(),
                    size: rg.value.len(),
                    value: rg.value.clone(),
                    is_binary: false,
                    is_unsupported: false,
                    raw_offset: None,
                    raw_len: None,
                    payload_offset: None,
                    payload_raw_len: None,
                    logical_len: Some(rg.value.len()),
                    payload_unsync: false,
                    raw_hex_preview: None,
                    raw_truncated: false,
                    picture_type: None,
                    picture_mime: None,
                    picture_data_url: None,
                    sylt_paginated: false,
                });
            }
            for other in &ape.other_items {
                records.push(InspectedRecord {
                    id: other.key.clone(),
                    friendly_name: format!("Элемент APEv2: {}", other.key),
                    encoding: if other.is_binary { "Бинарный".into() } else { "UTF-8 (APEv2)".into() },
                    flags: "Без автопереноса".into(),
                    size: other.value_len,
                    value: other.value_preview.clone(),
                    is_binary: other.is_binary,
                    is_unsupported: true,
                    raw_offset: None,
                    raw_len: None,
                    payload_offset: None,
                    payload_raw_len: None,
                    logical_len: Some(other.value_len),
                    payload_unsync: false,
                    raw_hex_preview: None,
                    raw_truncated: false,
                    picture_type: None,
                    picture_mime: None,
                    picture_data_url: None,
                    sylt_paginated: false,
                });
            }

            let raw_preview_len = (ape.len as usize).min(HEX_PREVIEW_LIMIT);
            let raw_hex = guarded.read_slice(ape.offset, raw_preview_len)
                .ok()
                .map(|b| format_hex_dump(&b));

            blocks.push(InspectedBlock {
                kind: format!("APEv2 (v{})", ape.version),
                offset: ape.offset,
                length: ape.len,
                location: if ape.is_leading {
                    "Начало файла".into()
                } else {
                    "Хвост файла".into()
                },
                flags_summary: format!(
                    "элементов: {}, заголовок: {}, footer: {}",
                    ape.item_count,
                    if ape.has_header { "да" } else { "нет" },
                    if ape.has_footer { "да" } else { "нет" }
                ),
                structural_error: ape.items_parse_error.clone(),
                is_reliably_empty: ape.is_reliably_empty,
                frames: records,
                raw_block_hex_preview: raw_hex,
                raw_block_text_preview: None,
                raw_block_truncated: ape.len as usize > HEX_PREVIEW_LIMIT,
                raw_block_offset: ape.offset,
                raw_block_len: ape.len,
            });
        }

        // 4. Lyrics3 blocks (whole block + raw content)
        for l3 in &scanned.lyrics3_blocks {
            let ver = match l3.version {
                crate::tags::lyrics3::Lyrics3Version::V1 => "Lyrics3v1",
                crate::tags::lyrics3::Lyrics3Version::V2 => "Lyrics3v2",
            };
            let raw_preview_len = (l3.len as usize).min(HEX_PREVIEW_LIMIT);
            let raw_hex = guarded.read_slice(l3.offset, raw_preview_len)
                .ok()
                .map(|b| format_hex_dump(&b));
            blocks.push(InspectedBlock {
                kind: ver.into(),
                offset: l3.offset,
                length: l3.len,
                location: "Хвост файла".into(),
                flags_summary: "Целый блок без автоматического переноса".into(),
                structural_error: None,
                is_reliably_empty: false,
                frames: vec![],
                raw_block_hex_preview: raw_hex,
                raw_block_text_preview: Some(l3.preview_text.clone()),
                raw_block_truncated: l3.is_truncated_preview || l3.len as usize > HEX_PREVIEW_LIMIT,
                raw_block_offset: l3.offset,
                raw_block_len: l3.len,
            });
        }

        guarded.verify_version(path, &st).map_err(inspector_read_error)?;
        Ok(FileDiskInspection {
            file_name,
            path: path_str,
            file_size: st.size,
            preserved_start: scanned.preserved_start,
            preserved_len: scanned.preserved_len,
            fs_restriction: None,
            audio_info: scanned.audio_info,
            ambiguous_boundaries: scanned.ambiguous_boundaries,
            blocks,
            conflicts: clean_an.conflicts,
            auto_notes: clean_an.auto_notes,
            source: Some(Arc::new(InspectionSource {
                path: path.to_owned(), stat: st, records: sylt_records,
            })),
        })
    }

    /// Load a single paginated window of bytes (for responsive UI display of multi-megabyte records
    /// all the way up to the exact last byte!), explicitly distinguishing on-disk raw bytes from
    /// de-unsynchronized logical payload (Finding 15!).
    pub fn load_raw_page_from_path(
        path: &Path,
        mode: RawInspectMode,
        base_offset: u64,
        raw_total_len: usize,
        page_offset: usize,
        page_size: usize,
        strip_unsync: bool,
    ) -> Result<RawPageResult, String> {
        let mut guarded = open_readonly_guarded(path).map_err(|error| error.message_ru())?;
        let result = Self::read_raw_page(&mut guarded.file, mode, base_offset, raw_total_len, page_offset, page_size, strip_unsync);
        guarded.verify_version(path, &guarded.stat).map_err(inspector_read_error)?;
        result
    }

    fn read_raw_page(file: &mut std::fs::File, mode: RawInspectMode, base_offset: u64, raw_total_len: usize,
        page_offset: usize, page_size: usize, strip_unsync: bool) -> Result<RawPageResult, String> {
        let direct = |file: &mut std::fs::File, start, len| -> Result<Vec<u8>, String> {
            file.seek(SeekFrom::Start(start)).map_err(|error| error.to_string())?;
            let mut bytes = vec![0; len];
            file.read_exact(&mut bytes).map_err(|error| error.to_string())?;
            Ok(bytes)
        };
        let page_size = page_size.clamp(256, 256 * 1024);
        match mode {
            RawInspectMode::RawDiskBytes => {
                if raw_total_len == 0 {
                    return Ok(RawPageResult {
                        mode,
                        base_offset,
                        total_len: 0,
                        page_offset: 0,
                        page_len: 0,
                        absolute_start: base_offset,
                        absolute_end: base_offset,
                        has_prev: false,
                        has_next: false,
                        hex: String::new(),
                        text: String::new(),
                    });
                }
                let clamped_off = page_offset.min(raw_total_len.saturating_sub(1));
                let actual_len = page_size.min(raw_total_len.saturating_sub(clamped_off));
                let abs_start = base_offset.saturating_add(clamped_off as u64);
                let bytes = direct(file, abs_start, actual_len)?;
                let hex = format_hex_dump_at_offset(&bytes, abs_start);
                let text = String::from_utf8_lossy(&bytes).into_owned();
                Ok(RawPageResult {
                    mode,
                    base_offset,
                    total_len: raw_total_len,
                    page_offset: clamped_off,
                    page_len: bytes.len(),
                    absolute_start: abs_start,
                    absolute_end: abs_start.saturating_add(bytes.len() as u64),
                    has_prev: clamped_off > 0,
                    has_next: clamped_off.saturating_add(bytes.len()) < raw_total_len,
                    hex,
                    text,
                })
            }
            RawInspectMode::LogicalPayload => {
                if raw_total_len == 0 {
                    return Ok(RawPageResult {
                        mode,
                        base_offset,
                        total_len: 0,
                        page_offset: 0,
                        page_len: 0,
                        absolute_start: 0,
                        absolute_end: 0,
                        has_prev: false,
                        has_next: false,
                        hex: String::new(),
                        text: String::new(),
                    });
                }
                if !strip_unsync {
                    // Direct O(page_size) random-access read – NEVER loads the whole payload!
                    let clamped_off = page_offset.min(raw_total_len.saturating_sub(1));
                    let actual_len = page_size.min(raw_total_len.saturating_sub(clamped_off));
                    let bytes = direct(file, base_offset.saturating_add(clamped_off as u64), actual_len)?;
                    let hex = format_hex_dump_at_offset(&bytes, clamped_off as u64);
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    let end = clamped_off.saturating_add(bytes.len());
                    return Ok(RawPageResult {
                        mode,
                        base_offset,
                        total_len: raw_total_len,
                        page_offset: clamped_off,
                        page_len: bytes.len(),
                        absolute_start: clamped_off as u64,
                        absolute_end: end as u64,
                        has_prev: clamped_off > 0,
                        has_next: end < raw_total_len,
                        hex,
                        text,
                    });
                }

                // Streaming single-pass de-unsync in 64 KiB chunks carrying `prev_was_ff` across chunk
                // boundaries (handles FF 00 00 across chunk edges, O(page_size) RAM for huge frames!).
                let stream_pass =
                    |file: &mut std::fs::File, target_off: usize| -> Result<(usize, Vec<u8>), String> {
                        file.seek(SeekFrom::Start(base_offset))
                            .map_err(|e| format!("Ошибка позиционирования: {e}"))?;
                        let mut buf = [0u8; 65_536];
                        let mut rem = raw_total_len;
                        let mut prev_was_ff = false;
                        let mut logical_pos = 0usize;
                        let mut out = Vec::with_capacity(page_size.min(raw_total_len));
                        while rem > 0 {
                            let want = rem.min(buf.len());
                            let n = file
                                .read(&mut buf[..want])
                                .map_err(|e| format!("Ошибка чтения файла: {e}"))?;
                            if n == 0 {
                                break;
                            }
                            for &b in &buf[..n] {
                                if prev_was_ff && b == 0x00 {
                                    // Skip exactly one inserted unsync zero; second 0x00 in FF 00 00 is preserved!
                                    prev_was_ff = false;
                                    continue;
                                }
                                if logical_pos >= target_off && out.len() < page_size {
                                    out.push(b);
                                }
                                logical_pos += 1;
                                prev_was_ff = b == 0xFF;
                            }
                            rem -= n;
                        }
                        Ok((logical_pos, out))
                    };

                let (total_len, mut page_bytes) = stream_pass(file, page_offset)?;
                if total_len == 0 {
                    return Ok(RawPageResult {
                        mode,
                        base_offset,
                        total_len: 0,
                        page_offset: 0,
                        page_len: 0,
                        absolute_start: 0,
                        absolute_end: 0,
                        has_prev: false,
                        has_next: false,
                        hex: String::new(),
                        text: String::new(),
                    });
                }
                let clamped_off = page_offset.min(total_len.saturating_sub(1));
                if clamped_off != page_offset {
                    let (_, re_bytes) = stream_pass(file, clamped_off)?;
                    page_bytes = re_bytes;
                }
                let end = clamped_off.saturating_add(page_bytes.len());
                let hex = format_hex_dump_at_offset(&page_bytes, clamped_off as u64);
                let text = String::from_utf8_lossy(&page_bytes).into_owned();
                Ok(RawPageResult {
                    mode,
                    base_offset,
                    total_len,
                    page_offset: clamped_off,
                    page_len: page_bytes.len(),
                    absolute_start: clamped_off as u64,
                    absolute_end: end as u64,
                    has_prev: clamped_off > 0,
                    has_next: end < total_len,
                    hex,
                    text,
                })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOneOutcome {
    Saved,
    Unchanged,
    Skipped(String),
    Unsupported(String),
    Error(String),
}

fn opt_str_key(s: Option<&str>) -> (bool, String) {
    match s {
        Some(v) if !v.is_empty() => (false, v.to_lowercase()),
        _ => (true, String::new()),
    }
}

fn track_num_sort_key(td: Option<&TrackDiscNumber>) -> (bool, u32, u32) {
    match td.and_then(|t| t.number) {
        Some(n) => (false, n, td.and_then(|t| t.total).unwrap_or(0)),
        None => (true, u32::MAX, u32::MAX),
    }
}

fn encoding_byte_label(b: u8) -> &'static str {
    match b {
        0 => "ISO-8859-1 (0)",
        1 => "UTF-16 BOM (1)",
        2 => "UTF-16BE (2)",
        3 => "UTF-8 (3)",
        _ => "Неизвестная",
    }
}

/// Count RAW pre-merge editable extra logical keys directly from `ScannedFile` BEFORE conflict merging!
/// Covers `TCON`, `TCOM`, `COMM:{lang}:{desc}`, and `USLT:{lang}:{desc}` (Task 02 §1.2).
fn extra_key_proven_absent(scanned: &ScannedFile, key: &str) -> bool {
    let (kind, language) = if matches!(key, "TCOM" | "TCON") {
        (key, None)
    } else {
        let Some((kind @ ("COMM" | "USLT"), suffix)) = key.split_once(':') else { return false };
        let Some((language, "")) = suffix.split_once(':') else { return false };
        (kind, Some(language))
    };
    if !scanned.ambiguous_boundaries.is_empty()
        || scanned.id3v2_blocks.iter().any(|block| {
            block.has_structural_error || block.has_unsupported_header_flags
                || block.unparsed_extension_block_sha256.is_some()
        })
        || scanned.id3v1.as_ref().is_some_and(|tag| {
            (key == "TCON" && tag.genre.is_some()) || (key == "COMM:und:" && tag.comment.is_some())
        })
    {
        return false;
    }
    // A frame without a reliable key still prevents assuming that it is absent from the tag.
    scanned.id3v2_blocks.iter().flat_map(|block| &block.frames)
        .filter(|frame| frame.target_v24_id.as_deref().unwrap_or(&frame.original_id) == kind)
        .all(|frame| match (&frame.content, language) {
            (ParsedFrameContent::Comment { language, description, .. }
                | ParsedFrameContent::UnsyncLyrics { language, description, .. }, Some(wanted)) => {
                !language.eq_ignore_ascii_case(wanted)
                    || (!description.needs_encoding_confirm && description.unicode_error.is_none()
                        && !description.decoded_initial.is_empty())
            }
            _ => false,
        })
}

fn count_raw_editable_extra_keys(scanned: &ScannedFile) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for blk in &scanned.id3v2_blocks {
        if blk.has_structural_error || blk.is_reliably_empty {
            continue;
        }
        for f in &blk.frames {
            let tid = f.target_v24_id.as_deref().unwrap_or(&f.original_id);
            match &f.content {
                ParsedFrameContent::Text { values, .. } if tid == "TCON" => {
                    if !values.is_empty() {
                        *counts.entry("TCON".into()).or_insert(0) += 1;
                    }
                }
                ParsedFrameContent::Text { values, .. } if tid == "TCOM" => {
                    if !values.is_empty() {
                        *counts.entry("TCOM".into()).or_insert(0) += 1;
                    }
                }
                ParsedFrameContent::Comment { language, description, .. }
                | ParsedFrameContent::UnsyncLyrics { language, description, .. } => {
                    let (lang, desc) = lang_text_key(language, &description.decoded_initial);
                    *counts.entry(format!("{tid}:{lang}:{desc}")).or_insert(0) += 1;
                }
                _ => {}
            }
        }
    }
    if let Some(ref v1) = scanned.id3v1 {
        if !v1.is_reliably_empty {
            if v1.genre.is_some() && !counts.contains_key("TCON") {
                *counts.entry("TCON".into()).or_insert(0) += 1;
            }
            if v1
                .comment
                .as_ref()
                .map(|c| !c.has_internal_nul())
                .unwrap_or(false)
                && !counts.contains_key("COMM:und:")
            {
                *counts.entry("COMM:und:".into()).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn pct_encode_seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[allow(clippy::type_complexity)]
fn sylt_time_prefix(unit: u8, timestamp: u32) -> String {
    if unit == 1 {
        format!("[MPEG-кадр {timestamp}] ")
    } else {
        format!("[{timestamp} мс] ")
    }
}

fn sylt_requires_pages(description_len: usize, fragments: &[SyltFragment]) -> bool {
    description_len > 256
        || fragments.len() > 12
        || fragments.iter().map(|fragment| fragment.text.decoded_initial.len()).sum::<usize>() > 1536
}

fn summarize_raw_frame_for_inspector(
    content: &ParsedFrameContent,
    file_id: Option<u64>,
    guarded: &mut crate::fs_macos::GuardedFile,
) -> (
    String,
    String,
    bool,
    bool,
    Option<BlobData>,
    Option<(u8, String, Option<String>)>,
) {
    use base64::Engine;
    match content {
        ParsedFrameContent::Text {
            encoding_byte,
            values,
        } => (
            encoding_byte_label(*encoding_byte).into(),
            values
                .iter()
                .map(|v| {
                    if let Some(ref e) = v.unicode_error {
                        format!("<ошибка: {e}>")
                    } else {
                        v.decoded_initial.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" | "),
            false,
            false,
            None,
            None,
        ),
        ParsedFrameContent::UserText {
            encoding_byte,
            description,
            values,
        } => (
            encoding_byte_label(*encoding_byte).into(),
            format!(
                "[{}] {}",
                description.decoded_initial,
                values
                    .iter()
                    .map(|v| v.decoded_initial.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ")
            ),
            false,
            false,
            None,
            None,
        ),
        ParsedFrameContent::Url { url } => ("ISO-8859-1 (URL)".into(), url.clone(), false, false, None, None),
        ParsedFrameContent::UserUrl {
            encoding_byte,
            description,
            url,
        } => (
            encoding_byte_label(*encoding_byte).into(),
            format!("[{}] {url}", description.decoded_initial),
            false,
            false,
            None,
            None,
        ),
        ParsedFrameContent::Comment {
            encoding_byte,
            language,
            description,
            text,
        }
        | ParsedFrameContent::UnsyncLyrics {
            encoding_byte,
            language,
            description,
            text,
        } => (
            encoding_byte_label(*encoding_byte).into(),
            format!(
                "({language}) [{}] {}",
                description.decoded_initial, text.decoded_initial
            ),
            false,
            false,
            None,
            None,
        ),
        ParsedFrameContent::SyncLyrics {
            encoding_byte,
            language,
            description,
            fragments,
            timestamp_format,
            content_type,
        } => {
            let description = &description.decoded_initial;
            let desc_end = description.floor_char_boundary(description.len().min(256));
            let desc_preview = &description[..desc_end];
            let omitted = if desc_end < description.len() { "…" } else { "" };
            let kind = ["прочее", "текст песни", "транскрипция", "название части", "события", "аккорды",
                "справочная информация", "ссылки на страницы", "ссылки на изображения"][*content_type as usize];
            let units = if *timestamp_format == 1 { "номера MPEG-кадров" } else { "миллисекунды" };
            let mut value = format!("Язык – {language}\nОписание – {desc_preview}{omitted}\nТип содержимого – {kind} ({content_type:02X})\nВременные метки – {units}\nФрагменты – {}", fragments.len());
            if !sylt_requires_pages(description.len(), fragments) {
                for fragment in fragments {
                    value.push('\n');
                    value.push_str(&sylt_time_prefix(*timestamp_format, fragment.timestamp));
                    value.push_str(&fragment.text.decoded_initial);
                }
            }
            (encoding_byte_label(*encoding_byte).into(), value, false, false, None, None)
        }
        ParsedFrameContent::Picture {
            encoding_byte,
            mime_type,
            picture_type,
            description,
            data,
        } => {
            // Prefer on-demand `retagimg://disk/...` preview URL when `file_id` is known (ZERO eager disk read
            // or base64 bloat in inspector JSON!); fall back to data URL only for tiny inline blobs!
            let preview_url = match (file_id, data) {
                (
                    Some(fid),
                    BlobData::FileSlice {
                        file_offset,
                        raw_len,
                        strip_unsync,
                        ..
                    },
                ) => Some(format!(
                    "retagimg://disk/{fid}/{file_offset}/{raw_len}/{}/{}/{}",
                    if *strip_unsync { 1 } else { 0 },
                    pct_encode_seg(mime_type), guarded.stat.version_token()
                )),
                (_, BlobData::Inline(v)) if v.len() <= 64 * 1024 => {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(v.as_slice());
                    Some(format!("data:{mime_type};base64,{b64}"))
                }
                (None, BlobData::FileSlice { logical_len, file_offset, raw_len, strip_unsync, .. }) if *logical_len <= 256 * 1024 => {
                    guarded.read_slice(*file_offset, *raw_len).ok().map(|raw| {
                        let b = if *strip_unsync { undo_unsync(&raw) } else { raw };
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&b);
                        format!("data:{mime_type};base64,{b64}")
                    })
                }
                _ => None,
            };
            (
                encoding_byte_label(*encoding_byte).into(),
                format!(
                    "{} ({}), {} Б, описание: «{}»",
                    picture_type_label(*picture_type),
                    mime_type,
                    data.logical_len(),
                    description.decoded_initial
                ),
                true,
                false,
                Some(data.clone()),
                Some((*picture_type, mime_type.clone(), preview_url)),
            )
        }
        ParsedFrameContent::InvolvedPeople {
            encoding_byte,
            pairs,
        } => (
            encoding_byte_label(*encoding_byte).into(),
            pairs
                .iter()
                .map(|(r, p)| format!("{}: {}", r.decoded_initial, p.decoded_initial))
                .collect::<Vec<_>>()
                .join("; "),
            false,
            false,
            None,
            None,
        ),
        ParsedFrameContent::Ufid {
            owner,
            identifier,
            raw_payload,
        } => (
            "Бинарный".into(),
            format!("Владелец: {owner}, {} Б", identifier.logical_len()),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::Priv {
            owner,
            data,
            raw_payload,
        } => (
            "Бинарный".into(),
            format!("Владелец: {owner}, {} Б", data.logical_len()),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::Popm {
            email,
            rating,
            counter,
            raw_payload,
        } => (
            "Бинарный".into(),
            format!("{email}: оценка {rating}/255 (счётчик {} Б)", counter.len()),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::Pcnt {
            counter_bytes,
            raw_payload,
        } => (
            "Бинарный".into(),
            format!("Счётчик: 0x{}", bytes_to_hex(counter_bytes)),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::Mcdi { toc } => (
            "Бинарный".into(),
            format!("CD TOC, {} Б", toc.logical_len()),
            true,
            false,
            Some(toc.clone()),
            None,
        ),
        ParsedFrameContent::Geob {
            description_key,
            mime_preview,
            filename_preview,
            raw_payload,
        } => (
            "Непрозрачный объект".into(),
            format!(
                "MIME: {mime_preview}, файл: {filename_preview}, описание: «{}», {} Б",
                description_key.as_deref().unwrap_or(""),
                raw_payload.logical_len()
            ),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::OpaqueCompatible { raw_payload, .. } => (
            "Непрозрачный бинарный".into(),
            format!("{} Б", raw_payload.logical_len()),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::AutoExcludedObsolete {
            reason,
            display_value,
        } => (
            "Устаревший".into(),
            format!("{display_value} ({reason})"),
            false,
            false,
            None,
            None,
        ),
        ParsedFrameContent::DependentFrame {
            reason,
            raw_payload,
            ..
        } => (
            "Зависимый бинарный".into(),
            format!("{} Б – {reason}", raw_payload.logical_len()),
            true,
            false,
            Some(raw_payload.clone()),
            None,
        ),
        ParsedFrameContent::Unsupported {
            reason,
            raw_payload,
        } => (
            "Не поддерживается".into(),
            reason.clone(),
            true,
            true,
            raw_payload.clone(),
            None,
        ),
    }
}

fn format_hex_dump(bytes: &[u8]) -> String {
    format_hex_dump_at_offset(bytes, 0)
}

fn format_hex_dump_at_offset(bytes: &[u8], start_offset: u64) -> String {
    let mut out = String::new();
    for (line_idx, chunk) in bytes.chunks(16).enumerate() {
        let addr = start_offset.saturating_add((line_idx * 16) as u64);
        out.push_str(&format!("{addr:08X}: "));
        for (i, b) in chunk.iter().enumerate() {
            out.push_str(&format!("{b:02X}"));
            if i < 15 {
                out.push(' ');
            }
        }
        for _ in chunk.len()..16 {
            out.push_str("   ");
        }
        out.push_str("  ");
        for &b in chunk {
            let ch = if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            };
            out.push(ch);
        }
        out.push('\n');
    }
    out
}

/// Detect JPEG or PNG by magic bytes (spec: "Ввод поддерживает JPEG и PNG").
pub fn detect_allowed_image_mime(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Ok("image/jpeg")
    } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1A\n" {
        Ok("image/png")
    } else {
        Err("Поддерживаются только изображения JPEG и PNG".into())
    }
}

/// Helper to create `NewPictureData` from raw image file bytes (shared via `Arc` across batch edits!).
pub fn make_new_picture(bytes: Vec<u8>, filename_hint: Option<String>) -> Result<NewPictureData, String> {
    if bytes.len() > MAX_COVER_FILE_BYTES {
        return Err("Файл обложки слишком велик – максимум 64 МиБ".into());
    }
    let mime = detect_allowed_image_mime(&bytes)?;
    if mime == "image/png" {
        crate::cover_image::validate_png(&bytes)?;
    } else {
        crate::cover_image::validate_jpeg(&bytes)?;
    }
    let sha256 = sha256_hex(&bytes);
    Ok(NewPictureData {
        mime_type: mime.into(),
        bytes: Arc::new(bytes),
        sha256,
        filename_hint,
    })
}

pub fn read_new_picture(path: &Path) -> Result<NewPictureData, String> {
    let bytes = crate::fs_macos::read_file_bytes_no_materialize(path, Some(MAX_COVER_FILE_BYTES))
        .map_err(|error| error.message_ru())?;
    let filename = path.file_name().map(|name| name.to_string_lossy().into_owned());
    make_new_picture(bytes, filename)
}

/// Unused helper import guard.
#[allow(dead_code)]
fn _keep_scanned(_: &ScannedFile) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn lang_text_workspace(frame: OutputFrame, key: &str) -> (Workspace, u64) {
        let mut bytes = serialize_id3v24(&[frame], None).expect("test tag").bytes;
        bytes.extend(crate::mpeg::make_valid_mp3_frames(6));
        let scanned = scan_mp3_file(&mut Cursor::new(&bytes)).expect("test file scan");
        let analysis =
            analyze_and_plan(&scanned, &ManualEdits::default(), &UserDecisions::default()).0;
        let mut workspace = Workspace::new();
        let id = workspace
            .commit_staged_entries(
                vec![StagedEntryData {
                    path: "lang-text.mp3".into(),
                    file_name: "lang-text.mp3".into(),
                    identity: None,
                    file_size: bytes.len() as u64,
                    indexed_mtime_sec: 0,
                    indexed_mtime_nsec: 0,
                    fs_restriction: None,
                    scanned: Some(scanned),
                    analysis: Some(analysis),
                    original_extra_keys: HashSet::from([key.into()]),
                }],
                vec![],
                0,
            )
            .added_ids[0];
        (workspace, id)
    }

    #[test]
    fn equivalent_comment_and_lyrics_input_restores_the_original_spelling() {
        for frame_id in ["COMM", "USLT"] {
            let key = format!("{frame_id}:eng:");
            for (source, equivalent) in [("Cafe\u{301}", "Café"), ("Café", "Cafe\u{301}")] {
                let frame = OutputFrame::LangText {
                    id: frame_id.into(),
                    language: "eng".into(),
                    description: String::new(),
                    text: source.into(),
                    status_flags: Default::default(),
                };
                let (mut workspace, id) = lang_text_workspace(frame, &key);
                let edit = |text: &str| {
                    FieldEdit::Set(if frame_id == "COMM" {
                        ExtraEditValue::CommentText(text.into())
                    } else {
                        ExtraEditValue::LyricsText(text.into())
                    })
                };
                workspace.edit_extra_item(id, &key, edit(equivalent));
                assert_eq!(
                    workspace
                        .entry(id)
                        .expect("the test file was added")
                        .draft_version,
                    0
                );

                let changed = format!(" {equivalent}");
                workspace.edit_extra_item(id, &key, edit(&changed));
                let entry = workspace.entry(id).expect("the test file was added");
                assert_eq!(entry.edits.extra_edits[&key], edit(&changed));
                let changed_item = entry
                    .analysis
                    .as_ref()
                    .expect("the test file was analyzed")
                    .extras
                    .iter()
                    .find(|item| item.logical_key == key)
                    .expect("the edited text");
                assert_eq!(
                    changed_item
                        .editable_values
                        .as_deref()
                        .expect("the text is editable"),
                    [" Café"]
                );

                workspace.edit_extra_item(id, &key, edit(equivalent));
                let entry = workspace.entry(id).expect("the test file was added");
                assert!(!entry.has_unsaved_changes());
                let item = entry
                    .analysis
                    .as_ref()
                    .expect("the test file was analyzed")
                    .extras
                    .iter()
                    .find(|item| item.logical_key == key)
                    .expect("the restored text");
                assert_eq!(
                    item.editable_values
                        .as_deref()
                        .expect("the text is editable"),
                    [source]
                );
            }
        }
    }

    #[test]
    fn returning_the_shown_legacy_text_restores_its_reading_question() {
        for frame_id in ["COMM", "USLT"] {
            let key = format!("{frame_id}:eng:");
            let frame = OutputFrame::Opaque {
                id: frame_id.into(),
                status_flags: Default::default(),
                payload: BlobData::Inline(b"\x00eng\x00\xcf\xf0\xe8\xe2\xe5\xf2".to_vec().into()),
                exact_v24_header: None,
            };
            let (mut workspace, id) = lang_text_workspace(frame, &key);
            let edit = |text: &str| {
                FieldEdit::Set(if frame_id == "COMM" {
                    ExtraEditValue::CommentText(text.into())
                } else {
                    ExtraEditValue::LyricsText(text.into())
                })
            };
            let before = workspace
                .entry(id)
                .and_then(|e| e.analysis.as_ref())
                .expect("initial analysis");
            let shown = before
                .extras
                .iter()
                .find(|item| item.logical_key == key)
                .and_then(|item| item.editable_values.as_ref())
                .expect("initial text")[0]
                .clone();
            assert_eq!(shown, "Ïðèâåò");
            let question = before.pending_encodings[0].id.clone();

            workspace.edit_extra_item(id, &key, edit("Different"));
            assert!(
                workspace
                    .entry(id)
                    .expect("edited file")
                    .has_unsaved_changes()
            );
            workspace.edit_extra_item(id, &key, edit(&shown));
            let entry = workspace.entry(id).expect("restored file");
            assert!(!entry.has_unsaved_changes());
            assert_eq!(
                entry
                    .analysis
                    .as_ref()
                    .expect("restored analysis")
                    .pending_encodings[0]
                    .id,
                question
            );

            workspace.set_encoding_for_file(id, Some(&question), LegacyEncoding::Windows1251);
            workspace.edit_extra_item(id, &key, edit("Different"));
            workspace.edit_extra_item(id, &key, edit("Привет"));
            let entry = workspace.entry(id).expect("file with confirmed reading");
            assert!(!entry.edits.extra_edits.contains_key(&key));
            assert_eq!(
                entry.decisions.encodings[&question].1,
                LegacyEncoding::Windows1251
            );
        }
    }
}
