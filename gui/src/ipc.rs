//! View-model DTOs and JSON bridge between `retag::workspace::Workspace` and `ui.html`.

use retag::encoding::LegacyEncoding;
use retag::model::*;
use retag::workspace::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Compact row DTO for the main file table (1,000 rows serialize in < 1 ms).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowDto {
    pub id: u64,
    pub file_name: String,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track: String,
    pub disc: String,
    pub modified: bool,
    pub readiness: ReadinessKind,
    pub badge: StatusBadge,
    pub loading_snapshot: bool,
}

/// Inspector state for single or batch selection in the right panel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorDto {
    pub mode: String, // "none" | "single" | "multi"
    pub selected_count: usize,
    pub single: Option<SingleInspectorDto>,
    pub multi: Option<MultiInspectorDto>,
    pub save_plan: SavePlan,
    pub files_with_metadata_issues: usize,
    pub pending_encoding_file_id: Option<u64>,
    pub any_externally_modified: bool,
    pub externally_modified_ids: Vec<u64>,
    pub any_restricted_reloadable: bool,
    pub restricted_reloadable_ids: Vec<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleInspectorDto {
    pub id: u64,
    pub file_name: String,
    pub path: String,
    pub file_size: u64,
    pub duration_secs: Option<f64>,
    pub bitrate_kbps: Option<u32>,
    pub readiness: ReadinessKind,
    pub fs_restriction: Option<String>,
    pub externally_modified: bool,
    pub title: String,
    pub title_from_id3v1: bool,
    pub title_source_line_breaks: bool,
    pub artists: Vec<String>,
    pub artist_row_ids: Vec<String>,
    pub unmatched_artist_row_ids: Vec<String>,
    pub artist_source_line_break_ids: Vec<String>,
    pub artists_from_id3v1: bool,
    pub album: String,
    pub album_from_id3v1: bool,
    pub album_source_line_breaks: bool,
    pub year: String,
    pub full_date: Option<String>,
    pub restricted_source_date: Option<String>,
    pub year_from_id3v1: bool,
    pub track: String,
    pub track_from_id3v1: bool,
    pub disc: String,
    pub front_cover: Option<FrontCoverDto>,
    pub input_errors: Vec<FieldError>,
    pub decision_count: usize,
    pub unsupported_reasons: Vec<String>,
    pub badge: StatusBadge,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontCoverDto {
    pub mime_type: String,
    pub description: String,
    pub byte_len: usize,
    pub sha256: String,
    pub source_label: String,
    pub is_user_replaced: bool,
    pub img_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiFieldDto<T> {
    pub mixed: bool,
    pub common: Option<T>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiInspectorDto {
    pub count: usize,
    pub album: MultiFieldDto<String>,
    pub year: MultiFieldDto<String>,
    pub artists: MultiFieldDto<Vec<String>>,
    pub artist_targets: Option<Vec<BatchArtistTarget>>,
    pub locked_artist_rows: HashSet<usize>,
    pub disc: MultiFieldDto<String>,
    pub front_cover_summary: String,
    pub front_cover_common_url: Option<String>,
}

/// Complete state payload for the Migration Summary / Additional Metadata modal.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryModalDto {
    pub for_save: bool,
    pub save_plan: SavePlan,
    pub files: Vec<SummaryFileRowDto>,
    pub encoding_items: Vec<SummaryEncodingRowDto>,
    pub conflicts: Vec<SummaryConflictRowDto>,
    pub non_blocking_conflicts: Vec<SummaryConflictRowDto>,
    pub ape_remainder_file_ids: Vec<u64>,
    pub lyrics3_file_ids: Vec<u64>,
    pub unsupported_items: Vec<SummaryUnsupportedRowDto>,
    pub picture_issues: Vec<SummaryDecisionRowDto>,
    pub slash_items: Vec<SummarySlashRowDto>,
    pub basic_changes: Vec<SummaryBasicChangeDto>,
    pub extra_categories: Vec<SummaryExtraCategoryDto>,
    pub auto_notes: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryFileRowDto {
    pub id: u64,
    pub file_name: String,
    pub included: bool,
    pub readiness: ReadinessKind,
    pub badge: StatusBadge,
    pub needs_write: bool,
    pub is_full_clear: bool,
    pub decision_count: usize,
    pub input_error_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryEncodingRowDto {
    pub file_id: u64,
    pub file_name: String,
    pub item: PendingEncodingItem,
    pub confidence_label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryConflictRowDto {
    pub file_id: u64,
    pub file_name: String,
    pub conflict: ConflictItem,
    pub review_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_preview_urls: Option<Vec<Option<String>>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryUnsupportedRowDto {
    pub file_id: u64,
    pub file_name: String,
    pub extra_id: String,
    pub review_token: String,
    pub display_name: String,
    pub technical_id: String,
    pub source_label: String,
    pub reason: String,
    pub explicitly_excluded: bool,
    pub can_exclude: bool,
    pub is_ape_remainder: bool,
    pub is_lyrics3: bool,
    pub is_id3_block: bool,
    pub is_id3v1_field: bool,
    pub is_read_only: bool,
    pub revert_target: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryDecisionRowDto {
    pub file_id: u64,
    pub file_name: String,
    pub decision: DecisionItem,
    pub revert_target: Option<String>,
    pub exclude_extra_id: Option<String>,
    pub exclude_review_token: Option<String>,
    pub reload_review_token: Option<String>,
    pub can_restore_list_values: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummarySlashRowDto {
    pub review_token: String,
    pub file_id: u64,
    pub file_name: String,
    pub frame_id: String,
    pub field_label: String,
    pub current_value: String,
    pub preview_parts: Vec<String>,
    pub has_empty_part: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryBasicChangeDto {
    pub file_id: u64,
    pub file_name: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryExtraCategoryDto {
    pub category: ExtraCategory,
    pub label: String,
    pub file_count: usize,
    pub item_count: usize,
    pub all_included: bool,
    pub any_included: bool,
    pub any_transferable: bool,
    pub items: Vec<SummaryExtraItemRowDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryExtraItemRowDto {
    pub file_id: u64,
    pub file_name: String,
    pub item: ExtraItem,
    pub list_row_ids: Vec<String>,
    pub unmatched_list_row_ids: Vec<String>,
    pub list_source_line_break_ids: Vec<String>,
    pub img_url: Option<String>,
    pub review_token: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSyncDto {
    pub total_files: usize,
    pub unsaved_count: usize,
    pub sort_mode: SortMode,
    pub rows: Vec<RowDto>,
    pub selected_ids: Vec<u64>,
    pub inspector: InspectorDto,
    pub snapshot_pending: usize,
    pub snapshot_total: usize,
}

pub fn build_row_dto(e: &FileEntry) -> RowDto {
    let an = e.analysis.as_ref();
    RowDto {
        id: e.id,
        file_name: e.file_name.clone(),
        path: e.path.display().to_string(),
        title: an.and_then(|a| a.title.clone()).unwrap_or_default(),
        artist: an.map(|a| a.artists.join("; ")).unwrap_or_default(),
        album: an.and_then(|a| a.album.clone()).unwrap_or_default(),
        track: an.and_then(|a| a.track_display.clone()).unwrap_or_default(),
        disc: an.and_then(|a| a.disc_display.clone()).unwrap_or_default(),
        modified: e.has_unsaved_changes(),
        readiness: e.readiness(),
        badge: e.status_badge(),
        loading_snapshot: e.loading_snapshot && e.fs_restriction.is_none(),
    }
}

pub fn build_workspace_sync(
    ws: &Workspace,
    selected_ids: &[u64],
    rev: u64,
) -> WorkspaceSyncDto {
    let rows: Vec<RowDto> = ws.entries.iter().map(build_row_dto).collect();

    let snapshot_pending = ws
        .entries
        .iter()
        .filter(|e| e.loading_snapshot && e.fs_restriction.is_none())
        .count();
    let snapshot_total = ws.entries.iter().filter(|e| e.fs_restriction.is_none()).count();
    let unsaved_count = ws.unsaved_ids_in(None).len();
    let inspector = build_inspector(ws, selected_ids, rev);

    WorkspaceSyncDto {
        total_files: ws.entries.len(),
        unsaved_count,
        sort_mode: ws.sort_mode,
        rows,
        selected_ids: selected_ids.to_vec(),
        inspector,
        snapshot_pending,
        snapshot_total,
    }
}

fn scalar_editor_value(edit: &FieldEdit<String>, analyzed: Option<&str>) -> String {
    let shown = analyzed.unwrap_or_default();
    if let FieldEdit::Set(entered) = edit
        && retag::encoding::to_nfc(entered) == shown
    {
        return entered.clone();
    }
    shown.to_owned()
}

fn preserve_list_input(entry: &FileEntry, analysis: &AnalyzedFile, key: &str, values: &mut [String]) {
    let Some(edit) = entry.edits.list_edits.get(key) else { return };
    for (id, value) in analysis.list_row_ids(key).iter().zip(values) {
        if !analysis.unmatched_list_row_ids(key).contains(id)
            && let Some(entered) = edit.entered_value(id)
        {
            *value = entered.to_owned();
        }
    }
}

pub fn build_inspector(ws: &Workspace, selected_ids: &[u64], rev: u64) -> InspectorDto {
    let save_plan = ws.build_save_plan(selected_ids, &HashSet::new());
    let entry_by_id: std::collections::HashMap<u64, &FileEntry> =
        ws.entries.iter().map(|e| (e.id, e)).collect();
    let valid_entries: Vec<&FileEntry> = selected_ids
        .iter()
        .filter_map(|id| entry_by_id.get(id).copied())
        .collect();

    let externally_modified_ids: Vec<u64> = valid_entries
        .iter()
        .filter(|e| e.externally_modified)
        .map(|e| e.id)
        .collect();
    let restricted_reloadable_ids: Vec<u64> = valid_entries
        .iter()
        .filter(|e| e.fs_restriction.is_some())
        .map(|e| e.id)
        .collect();
    let files_with_metadata_issues = valid_entries.iter().filter(|entry| {
        !entry.reload_mismatches.is_empty()
            || entry.analysis.as_ref().is_some_and(|a| !a.decisions.is_empty())
    }).count();

    if valid_entries.is_empty() {
        return InspectorDto {
            mode: "none".into(),
            selected_count: 0,
            single: None,
            multi: None,
            save_plan,
            files_with_metadata_issues,
            pending_encoding_file_id: None,
            any_externally_modified: false,
            externally_modified_ids,
            any_restricted_reloadable: false,
            restricted_reloadable_ids,
        };
    }

    if valid_entries.len() == 1 {
        let e = valid_entries[0];
        let an = e.analysis.as_ref();
        let fc = an.and_then(|a| a.front_cover.as_ref()).map(|c| FrontCoverDto {
            mime_type: c.mime_type.clone(),
            description: c.description.clone(),
            byte_len: c.byte_len,
            sha256: c.sha256.clone(),
            source_label: c.source_label.clone(),
            is_user_replaced: c.is_user_replaced,
            img_url: format!("retagimg://front/{}?r={}&h={}", e.id, rev, &c.sha256[..8.min(c.sha256.len())]),
        });
        let audio = e.audio_info();
        let mut artists = an.map(|a| a.artists.clone()).unwrap_or_default();
        if let Some(an) = an {
            preserve_list_input(e, an, "TPE1", &mut artists);
        }
        let single = SingleInspectorDto {
            id: e.id,
            file_name: e.file_name.clone(),
            path: e.path.display().to_string(),
            file_size: e.file_size,
            duration_secs: audio.map(|a| a.duration_secs),
            bitrate_kbps: audio.map(|a| a.bitrate_kbps),
            readiness: e.readiness(),
            fs_restriction: e.fs_restriction.as_ref().map(|r| r.message_ru()),
            externally_modified: e.externally_modified,
            title: scalar_editor_value(&e.edits.title, an.and_then(|a| a.title.as_deref())),
            title_from_id3v1: an.map(|a| a.title_from_id3v1).unwrap_or(false),
            title_source_line_breaks: e.scalar_source_has_line_breaks("TIT2"),
            artists,
            artist_row_ids: an.map(|a| a.list_row_ids("TPE1").to_vec()).unwrap_or_default(),
            unmatched_artist_row_ids: an.map(|a| a.unmatched_list_row_ids("TPE1").to_vec()).unwrap_or_default(),
            artist_source_line_break_ids: an.map(|a| a.list_source_line_break_ids("TPE1")).unwrap_or_default(),
            artists_from_id3v1: an.map(|a| a.artists_from_id3v1).unwrap_or(false),
            album: scalar_editor_value(&e.edits.album, an.and_then(|a| a.album.as_deref())),
            album_from_id3v1: an.map(|a| a.album_from_id3v1).unwrap_or(false),
            album_source_line_breaks: e.scalar_source_has_line_breaks("TALB"),
            year: an.and_then(|a| a.year_display.clone()).unwrap_or_default(),
            full_date: an.and_then(|a| a.full_date_display.clone()),
            restricted_source_date: an.and_then(|a| a.restricted_source_date.clone()),
            year_from_id3v1: an.map(|a| a.year_from_id3v1).unwrap_or(false),
            track: an.and_then(|a| a.track_display.clone()).unwrap_or_default(),
            track_from_id3v1: an.map(|a| a.track_from_id3v1).unwrap_or(false),
            disc: an.and_then(|a| a.disc_display.clone()).unwrap_or_default(),
            front_cover: fc,
            input_errors: an.map(|a| a.input_errors.clone()).unwrap_or_default(),
            decision_count: an.map(|a| a.decisions.len()).unwrap_or(0) + e.reload_mismatches.len(),
            unsupported_reasons: an.map(|a| a.unsupported_reasons.clone()).unwrap_or_default(),
            badge: e.status_badge(),
        };
        return InspectorDto {
            mode: "single".into(),
            selected_count: 1,
            single: Some(single),
            multi: None,
            save_plan,
            files_with_metadata_issues,
            pending_encoding_file_id: an.filter(|a| a.pending_encodings.iter().any(|item| item.confirmed.is_none()))
                .map(|_| e.id),
            any_externally_modified: !externally_modified_ids.is_empty(),
            externally_modified_ids,
            any_restricted_reloadable: !restricted_reloadable_ids.is_empty(),
            restricted_reloadable_ids,
        };
    }

    // Multi-selection summary (common values vs "Разные значения"!)
    let album = compute_common(valid_entries.iter().map(|e| {
        e.analysis
            .as_ref()
            .and_then(|a| a.album.clone())
            .unwrap_or_default()
    }));
    let year = compute_common(valid_entries.iter().map(|e| {
        e.analysis
            .as_ref()
            .and_then(|a| a.year_display.clone())
            .unwrap_or_default()
    }));
    let artists = compute_common(
        valid_entries
            .iter()
            .map(|e| e.analysis.as_ref().map(|a| a.artists.clone()).unwrap_or_default()),
    );
    let artist_targets = if artists.mixed {
        None
    } else {
        valid_entries.iter().map(|entry| {
            Some(BatchArtistTarget { id: entry.id, token: entry.batch_artist_token()? })
        }).collect()
    };
    let locked_artist_rows = if artists.mixed {
        HashSet::new()
    } else {
        valid_entries.iter().filter_map(|entry| entry.analysis.as_ref()).flat_map(|analysis| {
            let unmatched = analysis.unmatched_list_row_ids("TPE1");
            analysis.list_row_ids("TPE1").iter().enumerate()
                .filter_map(move |(index, id)| unmatched.contains(id).then_some(index))
        }).collect()
    };
    let disc = compute_common(valid_entries.iter().map(|e| {
        e.analysis
            .as_ref()
            .and_then(|a| a.disc_display.clone())
            .unwrap_or_default()
    }));

    let mut cover_hashes: HashSet<Option<String>> = HashSet::new();
    let mut with_cover = 0usize;
    let mut first_cover_url: Option<String> = None;
    for e in &valid_entries {
        if let Some(fc) = e.analysis.as_ref().and_then(|a| a.front_cover.as_ref()) {
            with_cover += 1;
            cover_hashes.insert(Some(fc.sha256.clone()));
            if first_cover_url.is_none() {
                first_cover_url = Some(format!(
                    "retagimg://front/{}?r={}&h={}",
                    e.id,
                    rev,
                    &fc.sha256[..8.min(fc.sha256.len())]
                ));
            }
        } else {
            cover_hashes.insert(None);
        }
    }
    let (front_cover_summary, front_cover_common_url) = if with_cover == 0 {
        ("Нет передней обложки".into(), None)
    } else if cover_hashes.len() == 1 {
        ("Одинаковая обложка у всех выбранных".into(), first_cover_url)
    } else {
        (
            format!("Разные значения (обложка есть у {with_cover} из {})", valid_entries.len()),
            None,
        )
    };

    InspectorDto {
        mode: "multi".into(),
        selected_count: valid_entries.len(),
        single: None,
        multi: Some(MultiInspectorDto {
            count: valid_entries.len(),
            album,
            year,
            artists,
            artist_targets,
            locked_artist_rows,
            disc,
            front_cover_summary,
            front_cover_common_url,
        }),
        save_plan,
        files_with_metadata_issues,
        pending_encoding_file_id: None,
        any_externally_modified: !externally_modified_ids.is_empty(),
        externally_modified_ids,
        any_restricted_reloadable: !restricted_reloadable_ids.is_empty(),
        restricted_reloadable_ids,
    }
}


fn compute_common<T: PartialEq>(mut iter: impl Iterator<Item = T>) -> MultiFieldDto<T> {
    let Some(first) = iter.next() else {
        return MultiFieldDto {
            mixed: false,
            common: None,
        };
    };
    for next in iter {
        if next != first {
            return MultiFieldDto {
                mixed: true,
                common: None,
            };
        }
    }
    MultiFieldDto {
        mixed: false,
        common: Some(first),
    }
}

/// Build the shared Summary / Additional Metadata modal DTO for `file_ids` and `excluded_in_summary`.
pub fn build_summary_modal(
    ws: &Workspace,
    file_ids: &[u64],
    excluded_in_summary: &HashSet<u64>,
    for_save: bool,
    rev: u64,
) -> SummaryModalDto {
    let save_plan = ws.build_save_plan(file_ids, excluded_in_summary);
    let mut files = Vec::new();
    let mut encoding_items = Vec::new();
    let mut conflicts = Vec::new();
    let mut non_blocking_conflicts = Vec::new();
    let mut ape_remainder_file_ids = Vec::new();
    let mut lyrics3_file_ids = Vec::new();
    let mut unsupported_items = Vec::new();
    let mut picture_issues = Vec::new();
    let mut slash_items = Vec::new();
    let mut basic_changes = Vec::new();
    let mut auto_notes = Vec::new();
    let mut cat_map: BTreeMap<u8, (ExtraCategory, HashSet<u64>, Vec<SummaryExtraItemRowDto>)> =
        BTreeMap::new();

    let mut visited = HashSet::new();
    for &id in file_ids {
        if !visited.insert(id) {
            continue;
        }
        let Some(e) = ws.entry(id) else { continue };
        let included = !excluded_in_summary.contains(&id);
        let an = e.analysis.as_ref();

        files.push(SummaryFileRowDto {
            id: e.id,
            file_name: e.file_name.clone(),
            included,
            readiness: e.readiness(),
            badge: e.status_badge(),
            needs_write: e.needs_write(),
            is_full_clear: an.map(|a| a.is_full_clear_of_meaningful_data).unwrap_or(false),
            decision_count: an.into_iter().flat_map(|a| &a.decisions).chain(&e.reload_mismatches)
                .map(|item| item.id.as_str()).collect::<HashSet<_>>().len(),
            input_error_count: an.map(|a| a.input_errors.len()).unwrap_or(0),
        });

        let Some(a) = an else { continue };

        // Encodings
        for p in &a.pending_encodings {
            encoding_items.push(SummaryEncodingRowDto {
                file_id: e.id,
                file_name: e.file_name.clone(),
                confidence_label: p.analysis.confidence.label_ru().into(),
                item: p.clone(),
            });
        }

        // Conflicts
        for c in &a.conflicts {
            let review_token = e.conflict_review_token(c);
            let cover_preview_urls = (c.kind == ConflictKind::FrontCover).then(|| {
                let token = url_encode_seg(&review_token);
                c.candidates.iter().map(|candidate| {
                    candidate.cover.as_ref().filter(|cover| cover.can_preview)
                        .map(|_| format!("retagimg://choice/{}/{}/{token}", e.id, candidate.index))
                }).collect()
            });
            let row = SummaryConflictRowDto {
                file_id: e.id,
                file_name: e.file_name.clone(),
                conflict: c.clone(),
                review_token,
                cover_preview_urls,
            };
            if c.blocking {
                conflicts.push(row);
            } else {
                non_blocking_conflicts.push(row);
            }
        }

        // Alternative blocks counters
        if a.has_ape_remainder {
            ape_remainder_file_ids.push(e.id);
        }
        if a.has_lyrics3 {
            lyrics3_file_ids.push(e.id);
        }

        // The action table owns explicitly excludable decisions. Key the
        // displayed reasons by ID within this file, including reload issues.
        if let Some(scanned) = &e.scanned {
            for (index, reason) in scanned.ambiguous_boundaries.iter().enumerate() {
                picture_issues.push(SummaryDecisionRowDto {
                    file_id: e.id,
                    file_name: e.file_name.clone(),
                    decision: DecisionItem {
                        id: format!("ambiguous_boundary:{index}"),
                        category: DecisionCategory::UnsupportedOrDependent,
                        label: "Не поддерживается".into(),
                        reason: reason.clone(),
                    },
                    revert_target: None,
                    exclude_extra_id: None,
                    exclude_review_token: None,
                    reload_review_token: None,
                    can_restore_list_values: false,
                });
            }
        }
        let mut shown_decisions: HashSet<&str> = a.extras.iter()
            .filter(|item| item.requires_explicit_exclusion)
            .map(|item| item.id.as_str())
            .collect();
        for d in a.decisions.iter().chain(&e.reload_mismatches) {
            if d.id.strip_prefix("list_rows:").is_some_and(|key| e.reload_split_review_token(key).is_some()) {
                continue;
            }
            let flag_extra = d.id.strip_prefix("flag_tap:").or_else(|| d.id.strip_prefix("flag_fap:"))
                .and_then(|id| a.extras.iter().find(|item| item.id == id && item.transferable));
            let is_constraint = matches!(
                d.category,
                DecisionCategory::PictureConflict
                    | DecisionCategory::InvalidSourceValue
                    | DecisionCategory::ReloadMismatch
            ) || d.id == "dep:mcdi_trck" || d.id.starts_with("flag_") || d.id.starts_with("readonly:");
            if is_constraint && shown_decisions.insert(&d.id) {
                picture_issues.push(SummaryDecisionRowDto {
                    file_id: e.id,
                    file_name: e.file_name.clone(),
                    decision: {
                        let mut issue = d.clone();
                        if let Some(key) = d.id.strip_prefix("reload_mismatch:")
                            && let Some(item) = a.extras.iter().find(|it| it.logical_key == key && it.source_order.is_some())
                        {
                            issue.reason.push_str(&format!(". На диске «{}», после применения – «{}»", item.original_value, item.result_value));
                        }
                        issue
                    },
                    revert_target: Workspace::readonly_revert_target(e, &d.id),
                    exclude_extra_id: flag_extra.map(|item| item.id.clone()),
                    exclude_review_token: flag_extra.map(|item| e.extra_review_token(item)),
                    reload_review_token: e.reload_issue_review_token(&d.id),
                    can_restore_list_values: d.id.strip_prefix("list_rows:")
                        .is_some_and(|key| e.can_restore_list_values(key)),
                });
            }
        }

        // Slash split hints (TPE1)
        if a.artists_slash_hint {
            if let (Some(parts), Some(review_token)) = (&a.artists_slash_preview, e.slash_split_review_token("TPE1")) {
                if let Some(value) = a.list_source_value("TPE1") {
                    slash_items.push(SummarySlashRowDto {
                        file_id: e.id,
                        file_name: e.file_name.clone(),
                        frame_id: "TPE1".into(),
                        review_token,
                        field_label: "Исполнитель".into(),
                        current_value: value.to_owned(),
                        has_empty_part: parts.iter().any(|p| p.trim().is_empty()),
                        preview_parts: parts.clone(),
                    });
                }
            }
        }

        // Basic changes summary
        if e.edits.has_any() || a.needs_conversion {
            let mut bits = Vec::new();
            if e.edits.title.is_changed() {
                bits.push(format!(
                    "Название: {}",
                    a.title.as_deref().unwrap_or("очищено")
                ));
            }
            if e.edits.artists.is_changed() || e.edits.list_edits.contains_key("TPE1") {
                bits.push(format!(
                    "Исполнитель: {}",
                    if a.artists.is_empty() {
                        "очищено".into()
                    } else {
                        a.artists.join("; ")
                    }
                ));
            }
            if e.edits.album.is_changed() {
                bits.push(format!("Альбом: {}", a.album.as_deref().unwrap_or("очищено")));
            }
            match &e.edits.year {
                FieldEdit::Clear => bits.push("Год: очистка всей даты".into()),
                FieldEdit::Set(year) => {
                    let pending: Vec<_> = a.conflicts.iter()
                        .filter(|conflict| conflict.frame_id == "TDRC" && conflict.blocking && conflict.chosen_index.is_none())
                        .filter_map(|conflict| conflict.id.strip_prefix("date-component:TDRC:")
                            .and_then(|scope| scope.rsplit_once(':')).map(|(_, part)| part))
                        .collect();
                    let value = if a.input_errors.iter().any(|error| error.field == "year") {
                        format!("{} – ошибка ввода", year.trim())
                    } else if let Some(source) = &a.restricted_source_date {
                        let outcome = if a.extras.iter().any(|item| item.technical_id == "TDRC" && item.explicitly_excluded) {
                            "дата исключена из итогового тега"
                        } else {
                            "требуется решение о переносе даты"
                        };
                        format!("{} – исходная дата {source} · {outcome}", year.trim())
                    } else if !pending.is_empty() {
                        format!("{} – ожидается выбор {}", year.trim(), pending.join(", "))
                    } else if a.conflicts.iter().any(|conflict| {
                        conflict.frame_id == "TDRC" && conflict.blocking && conflict.chosen_index.is_none()
                    }) {
                        format!("{} – ожидается выбор даты", year.trim())
                    } else {
                        a.effective_date.as_ref().map(|date| date.raw.clone()).unwrap_or_else(|| year.trim().into())
                    };
                    bits.push(format!("Год: {value}"));
                }
                FieldEdit::Unchanged => {}
            }
            if e.edits.track.is_changed() || e.edits.auto_track.is_some() {
                let display = if let Some(auto) = e.edits.auto_track
                    && a.decisions.iter().any(|d| d.id == "conflict:TRCK" || d.id == "invalid_src:TRCK" || d.id == "autonumber:TRCK")
                {
                    format!("{} – требуется проверить общее количество", auto.number)
                } else {
                    a.track_display.as_deref().unwrap_or("очищено").into()
                };
                bits.push(format!("Трек: {display}"));
            }
            if e.edits.disc.is_changed() {
                bits.push(format!(
                    "Диск: {}",
                    a.disc_display.as_deref().unwrap_or("очищено")
                ));
            }
            if e.edits.front_cover.is_changed() {
                bits.push(if let Some(cover) = &a.front_cover {
                    format!("Передняя обложка – новое описание «{}»", cover.description)
                } else {
                    "Передняя обложка – удалена".into()
                });
            }
            if bits.is_empty() && a.needs_conversion {
                bits.push(if a.output_is_p0 {
                    "Удаление пустых тегов → без тегов (P0)".into()
                } else {
                    "Преобразование тегов в ID3v2.4 + UTF-8".into()
                });
            }
            if !bits.is_empty() {
                basic_changes.push(SummaryBasicChangeDto {
                    file_id: e.id,
                    file_name: e.file_name.clone(),
                    summary: bits.join(" · "),
                });
            }
        }

        // Auto notes
        for note in &a.auto_notes {
            auto_notes.push((e.file_name.clone(), note.clone()));
        }

        // Extras grouped by category + unsupported/alt items
        let mut exclusions = HashSet::new();
        for x in &a.extras {
            if x.requires_explicit_exclusion && exclusions.insert(&x.id) {
                unsupported_items.push(SummaryUnsupportedRowDto {
                    file_id: e.id,
                    file_name: e.file_name.clone(),
                    extra_id: x.id.clone(),
                    review_token: e.extra_review_token(x),
                    display_name: x.display_name.clone(),
                    technical_id: x.technical_id.clone(),
                    source_label: x.source_label.clone(),
                    reason: x
                        .issue_reason
                        .clone()
                        .unwrap_or_else(|| "Не переносится автоматически".into()),
                    explicitly_excluded: x.explicitly_excluded,
                    can_exclude: true,
                    is_ape_remainder: x.id.starts_with("ape_rem:"),
                    is_lyrics3: x.id.starts_with("lyrics3:"),
                    is_id3_block: x.id.starts_with("id3_block:"),
                    is_id3v1_field: x.id.starts_with("id3v1_field:"),
                    is_read_only: x.id.starts_with("readonly:"),
                    revert_target: Workspace::readonly_revert_target(e, &x.id),
                });
            }
            if let (Some(parts), Some(review_token)) = (&x.slash_split_preview, e.slash_split_review_token("TCOM")) {
                if x.logical_key == "TCOM" {
                    slash_items.push(SummarySlashRowDto {
                        file_id: e.id,
                        file_name: e.file_name.clone(),
                        frame_id: "TCOM".into(),
                        review_token,
                        field_label: "Композитор".into(),
                        current_value: x.original_value.clone(),
                        has_empty_part: parts.iter().any(|p| p.trim().is_empty()),
                        preview_parts: parts.clone(),
                    });
                }
            }

            let ord = category_order(x.category);
            let entry = cat_map
                .entry(ord)
                .or_insert_with(|| (x.category, HashSet::new(), Vec::new()));
            entry.1.insert(e.id);
            let img_url = if x.category == ExtraCategory::Pictures && x.picture_blob.is_some() {
                Some(format!(
                    "retagimg://extra/{}/{}?r={}",
                    e.id,
                    url_encode_seg(&x.id),
                    rev
                ))
            } else {
                None
            };
            let mut item = x.clone();
            if let Some(values) = item.editable_values.as_mut() {
                preserve_list_input(e, a, &x.logical_key, values);
            }
            entry.2.push(SummaryExtraItemRowDto {
                file_id: e.id,
                file_name: e.file_name.clone(),
                item,
                list_row_ids: a.list_row_ids(&x.logical_key).to_vec(),
                unmatched_list_row_ids: a.unmatched_list_row_ids(&x.logical_key).to_vec(),
                list_source_line_break_ids: a.list_source_line_break_ids(&x.logical_key),
                img_url,
                review_token: e.extra_review_token(x),
            });
        }
    }

    let extra_categories: Vec<SummaryExtraCategoryDto> = cat_map
        .into_values()
        .map(|(cat, fset, items)| {
            let transferable_items: Vec<_> = items.iter().filter(|r| r.item.transferable).collect();
            let any_transferable = !transferable_items.is_empty();
            let all_included = any_transferable && transferable_items.iter().all(|r| r.item.included);
            let any_included = transferable_items.iter().any(|r| r.item.included);
            SummaryExtraCategoryDto {
                category: cat,
                label: cat.label_ru().into(),
                file_count: fset.len(),
                item_count: items.len(),
                all_included,
                any_included,
                any_transferable,
                items,
            }
        })
        .collect();

    SummaryModalDto {
        for_save,
        save_plan,
        files,
        encoding_items,
        conflicts,
        non_blocking_conflicts,
        ape_remainder_file_ids,
        lyrics3_file_ids,
        unsupported_items,
        picture_issues,
        slash_items,
        basic_changes,
        extra_categories,
        auto_notes,
    }
}

fn category_order(c: ExtraCategory) -> u8 {
    match c {
        ExtraCategory::GenresAndPeople => 0,
        ExtraCategory::CommentsAndLyrics => 1,
        ExtraCategory::Pictures => 2,
        ExtraCategory::ReplayGain => 3,
        ExtraCategory::UrlsAndTechnical => 4,
        ExtraCategory::OpaqueAndCustom => 5,
        ExtraCategory::UnsupportedOrAlternative => 6,
        ExtraCategory::AutoExcluded => 7,
    }
}

fn url_encode_seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn parse_legacy_encoding(s: &str) -> Option<LegacyEncoding> {
    match s {
        "latin1" => Some(LegacyEncoding::Latin1),
        "windows1251" => Some(LegacyEncoding::Windows1251),
        "utf8" => Some(LegacyEncoding::Utf8),
        _ => None,
    }
}

pub fn parse_extra_category(s: &str) -> Option<ExtraCategory> {
    match s {
        "genresAndPeople" => Some(ExtraCategory::GenresAndPeople),
        "commentsAndLyrics" => Some(ExtraCategory::CommentsAndLyrics),
        "pictures" => Some(ExtraCategory::Pictures),
        "replayGain" => Some(ExtraCategory::ReplayGain),
        "urlsAndTechnical" => Some(ExtraCategory::UrlsAndTechnical),
        "opaqueAndCustom" => Some(ExtraCategory::OpaqueAndCustom),
        "unsupportedOrAlternative" => Some(ExtraCategory::UnsupportedOrAlternative),
        "autoExcluded" => Some(ExtraCategory::AutoExcluded),
        _ => None,
    }
}

/// Incoming JSON command from `ui.html`.
#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum UiCommand {
    Ready,
    PickFiles,
    PickFolder {
        include_subfolders: bool,
    },
    DropPaths {
        paths: Vec<String>,
    },
    ConfirmDropSubfolders {
        request_id: u64,
        include_subfolders: bool,
    },
    CancelDropSubfolders {
        request_id: u64,
    },
    Select {
        ids: Vec<u64>,
        request: Option<u64>,
    },
    Sort {
        column: SortColumn,
        ascending: bool,
    },
    MoveSelected {
        direction: MoveDirection,
    },
    RequestRemove {
        ids: Vec<u64>,
    },
    ConfirmRemoveDiscard {
        ids: Vec<u64>,
    },
    EditListRow {
        file_id: u64,
        logical_key: String,
        row_id: String,
        value: Option<String>,
        sequence: u64,
    },
    EditSingle {
        id: u64,
        field: String,
        action: String, // "set" | "clear" | "keepYearOnly"
        value: Option<String>,
        values: Option<Vec<String>>,
    },
    PickFrontCover {
        ids: Vec<u64>,
    },
    ClearFrontCover {
        ids: Vec<u64>,
    },
    ApplyBatch {
        ids: Vec<u64>,
        field: String,
        action: String, // "keep" | "replace" | "clear"
        value: Option<String>,
        values: Option<Vec<String>>,
    },
    ApplyBatchArtistRows {
        targets: Vec<BatchArtistTarget>,
        changes: Vec<BatchArtistRowChange>,
        additions: Vec<BatchArtistAddition>,
    },
    PreviewAutonumber {
        ids: Vec<u64>,
        options: AutonumberOptions,
        request: u32,
    },
    Autonumber {
        ids: Vec<u64>,
        options: AutonumberOptions,
        fingerprint: Option<String>,
        request: Option<u32>,
    },
    OpenSummary {
        ids: Vec<u64>,
        for_save: bool,
    },
    CloseSummary,
    ToggleSummaryInclude {
        id: u64,
        included: bool,
    },
    ConfirmSuggestedEncodings {
        ids: Vec<u64>,
    },
    SetEncoding {
        file_id: u64,
        item_id: Option<String>,
        encoding: String,
    },
    SetEncodingBulk {
        targets: Vec<(u64, String)>,
        encoding: String,
    },
    AcceptProposedConflicts {
        targets: Vec<(u64, String, String, usize)>,
    },
    ResolveConflict {
        file_id: u64,
        conflict_id: String,
        chosen_index: usize,
        review_token: String,
    },
    SetExtraIncluded {
        file_id: u64,
        extra_id: String,
        included: bool,
        review_token: String,
    },
    SetCategoryTransfer {
        targets: Vec<(u64, String, String)>,
        included: bool,
    },
    SetAltExclusionBulk {
        targets: Vec<(u64, String, String)>,
        included: bool,
    },
    ApplySlashSplit {
        file_id: u64,
        frame_id: String,
        review_token: String,
    },
    EditExtra {
        file_id: u64,
        logical_key: String,
        kind: String,   // "genres" | "composers" | "comment" | "lyrics"
        action: String, // "set" | "clear"
        value: Option<String>,
        values: Option<Vec<String>>,
    },
    RevertFieldEdit {
        file_id: u64,
        target: String, // "TIT2" | "TPE1" | "TALB" | "TDRC" | "TRCK" | "TPOS" | "APIC_FRONT" | "extra:<logicalKey>"
    },
    ResolveReloadMismatch {
        file_id: u64,
        logical_key: String,
        apply_as_new: bool,
        review_token: String,
    },
    DiscardReloadSlashSplit {
        file_id: u64,
        frame_id: String,
        review_token: String,
    },
    StartSave {
        ids: Vec<u64>,
        from_summary: bool,
        confirmed_full_clear: bool,
        after_action: Option<String>, // "closeApp" | "removeFiles"
        after_remove_ids: Option<Vec<u64>>,
    },
    ConfirmFullClearSave {
        token: String,
    },
    CancelFullClearPrompt,
    CancelOperation,
    CancelImport,
    CancelSnapshots,
    CancelSave,
    ReloadFiles {
        ids: Vec<u64>,
        reapply_edits: bool,
    },
    InspectDisk {
        id: u64,
    },
    CloseDiskInspector,
    InspectSyltPage {
        id: u64,
        inspection_id: u64,
        frame_offset: u64,
        cursor: SyltPageCursor,
        request: u64,
    },
    InspectRawSlice {
        id: u64,
        inspection_id: u64,
        request_id: u64,
        offset: u64,
        len: usize,
    },
    InspectRawPage {
        id: u64,
        inspection_id: u64,
        request_id: u64,
        mode: RawInspectMode,
        base_offset: u64,
        raw_total_len: usize,
        page_offset: usize,
        page_size: usize,
        strip_unsync: bool,
    },
    CloseCheckReady,
    ConfirmCloseDiscard,
}
