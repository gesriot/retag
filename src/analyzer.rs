//! Complete T1–T7 analyzer and output-frame builder.
//!
//! Resolves source candidates across ID3v2.4 / v2.3 / v2.2 / ID3v1.1 / ID3v1 / APEv2 / Lyrics3,
//! applies T3 priority & compatible refinements, detects real conflicts and legacy non-ASCII
//! encoding confirmations, validates T4/T5/T6/T7 constraints, enforces manual edit priority,
//! and constructs the exact P0/P4 output frames for `tags::writer`.

use crate::encoding::{
    LegacyEncoding, analyze_legacy_encoding, decode_latin1, decode_legacy, nfc_eq, sha256_hex,
    to_nfc,
};
use crate::genres::{is_unknown_numeric_genre_code, parse_tcon};
use crate::model::*;
use crate::tags::ScannedFile;
use crate::tags::apev2::REPLAYGAIN_KEYS;
use crate::tags::id3v1::RawLegacyField;
use crate::tags::id3v2::{
    BlobData, FrameStatusFlags, Id3v2Version, ParsedFrameContent, RawId3v2Frame, RawTextComponent,
};
use crate::tags::writer::{ExpectedContent, OutputFrame, SourceAccountingExpectations};
use std::collections::{BTreeMap, HashMap, HashSet};

mod dates;

// ============================================================================
// Internal candidate helpers
// ============================================================================

#[derive(Debug, Clone)]
struct TextCandidate {
    origin: SourceOrigin,
    raw_parts: Vec<RawTextComponent>,
    is_legacy_slash_source: bool,
    status_flags: FrameStatusFlags,
    read_only_payload: Option<BlobData>,
}

use crate::list_edit::{ListView, SourceRow};

/// Map each displayed position back to its original bytes. Genre expansion and a confirmed
/// slash split can produce several display rows from the same encoding decision.
#[allow(clippy::too_many_arguments)]
fn project_list(
    key: &str, values: Vec<String>, source: Option<(&SourceOrigin, &[RawTextComponent])>,
    genre_version: Option<u8>, split_flags: Option<FrameStatusFlags>, edits: &ManualEdits, decisions: &UserDecisions,
    views: &mut HashMap<String, ListView>, encodings: &mut Vec<PendingEncodingItem>,
    issues: &mut Vec<DecisionItem>,
) -> Vec<String> {
    let mut rows = Vec::new();
    if let Some((origin, parts)) = source {
        for (index, part) in parts.iter().enumerate() {
            let value = read_component(origin, index, part, decisions);
            let count = if split_flags.is_some() { values.len() } else if let Some(v) = genre_version {
                if value.is_empty() { 1 } else { parse_tcon(v, &[value]).len() }
            } else { 1 };
            for sub in 0..count {
                let Some(value) = values.get(rows.len()) else { break };
                rows.push(SourceRow {
                    key: if let Some(flags) = split_flags {
                        format!("split-{:?}-{}-{}-{}-{}-{sub}", origin.kind, origin.frame_id,
                            flags.to_v24_byte(), part.encoding_byte, part.raw_sha256)
                    } else {
                        format!("{:?}-{}-{}-{sub}", origin.kind, part.encoding_byte, part.raw_sha256)
                    },
                    value: value.clone(), component: index,
                });
            }
        }
    }
    // Full manual replacements and ID3v1 genre names have no raw text components.
    for (i, value) in values.iter().enumerate().skip(rows.len()) {
        rows.push(SourceRow { key: format!("value-{}", sha256_hex(value.as_bytes())),
            value: value.clone(), component: i });
    }
    let edit = edits.list_edits.get(key);
    let mut view = ListView::new(rows);
    view.split_applied = split_flags.is_some();
    let (output, kept) = view.render(edit);
    if let Some(edit) = edit {
        if let Some((origin, parts)) = source {
            let replaced: HashSet<_> = parts.iter().enumerate()
                .filter(|(i, _)| !kept.contains(i) && view.source.iter().any(|row| row.component == *i))
                .map(|(i, part)| encoding_item_id(origin, i, &part.raw_sha256)).collect();
            encodings.retain(|e| !replaced.contains(&e.id));
            issues.retain(|d| !replaced.contains(&d.id));
        }
        if !view.unmatched.is_empty() {
            let draft: Vec<_> = view.unmatched.iter().map(|id| edit.unmatched_value(id).unwrap_or("удаление")).collect();
            let recovered: Vec<_> = view.unmatched.iter().filter_map(|id| edit.unmatched_value(id)).collect();
            let preview = if recovered.is_empty() {
                "Удаление без однозначной цели можно отбросить".into()
            } else {
                let after = output.iter().map(String::as_str).chain(recovered).collect::<Vec<_>>();
                format!("После добавления: «{}»", after.join(" | "))
            };
            issues.push(DecisionItem { id: format!("list_rows:{key}"), category: DecisionCategory::ReloadMismatch,
                label: format!("Сопоставление строк {key}"),
                reason: format!("Не удалось однозначно сопоставить правки «{}». Текущий список: «{}». {preview}", draft.join(" | "), output.join(" | ")) });
        }
    }
    views.insert(key.into(), view);
    output
}

type FramePosition = (u64, usize);
type SourceFlags = (FrameStatusFlags, Option<FramePosition>);

struct FrameDecisions<'a> {
    tags_sha256: &'a str,
    frames: &'a HashMap<FramePosition, &'a RawId3v2Frame>,
    decisions: &'a UserDecisions,
}

impl FrameDecisions<'_> {
    fn origin(frame: &RawId3v2Frame) -> SourceOrigin {
        SourceOrigin {
            kind: SourceKind::from_v2(frame.source_version),
            block_offset: frame.block_offset,
            frame_index: frame.frame_index,
            frame_id: frame.original_id.clone(),
        }
    }

    fn fingerprint(
        &self,
        reason_id: &str,
        position: Option<FramePosition>,
        interpretation: impl std::fmt::Debug,
    ) -> String {
        let frame = position.and_then(|pos| self.frames.get(&pos).copied());
        let related_encoding = |key: &str| {
            let mut parts = key.split(':');
            if parts.next() != Some("enc") {
                return false;
            }
            let (Some(_), Some(_), Some(block), Some(index)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return false;
            };
            let (Ok(block), Ok(index)) = (block.parse(), index.parse()) else { return false };
            let Some(candidate) = self.frames.get(&(block, index)).copied() else { return false };
            let Some(frame) = frame else { return false };
            if candidate.target_v24_id != frame.target_v24_id {
                return false;
            }
            let scope = |f: &RawId3v2Frame| {
                keyed_description(&Self::origin(f), &f.content, self.decisions).map(|(key, _)| key)
            };
            scope(candidate) == scope(frame)
        };
        let mut encodings: Vec<_> = self.decisions.encodings.iter()
            .filter(|(key, _)| related_encoding(key))
            .collect();
        encodings.sort_unstable_by_key(|(key, _)| *key);
        // The stored tag-region hash covers the complete source records, flags,
        // and equivalent copies. No picture data is read or copied here.
        sha256_hex(format!(
            "{reason_id}:{:?}:{position:?}:{:?}:{interpretation:?}:{encodings:?}",
            self.tags_sha256,
            frame.map(|f| (f.original_id.as_str(), f.status_flags.to_v24_byte(), f.raw_frame_offset, f.raw_frame_len)),
        ).as_bytes())
    }

    fn label(&self, position: Option<FramePosition>, fallback: &str) -> String {
        let Some((offset, index)) = position else { return fallback.into() };
        let Some(frame) = self.frames.get(&(offset, index)) else { return fallback.into() };
        let origin = Self::origin(frame);
        let value = match &frame.content {
            ParsedFrameContent::Text { values, .. } => values.first().map(|v| read_component(&origin, 0, v, self.decisions)),
            ParsedFrameContent::Comment { text, .. } | ParsedFrameContent::UnsyncLyrics { text, .. } => {
                Some(read_component(&origin, 1, text, self.decisions))
            }
            ParsedFrameContent::Picture { description, .. } => Some(read_component(&origin, 0, description, self.decisions)),
            _ => None,
        };
        let mut label = format!("{} · смещение блока {offset} · кадр {}", origin.label(), index + 1);
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            use std::fmt::Write;
            let mut chars = value.chars();
            let preview: String = chars.by_ref().take(80).collect();
            let omitted = if chars.next().is_some() { "…" } else { "" };
            let _ = write!(label, " · «{preview}{omitted}»");
        }
        label
    }
}

#[derive(Default)]
struct SourceReview {
    encodings: Vec<PendingEncodingItem>,
    conflicts: Vec<ConflictItem>,
    notes: Vec<String>,
    issues: Vec<DecisionItem>,
}

impl SourceReview {
    fn for_edit(
        self,
        source: SourceFlags,
        conflicts: &mut Vec<ConflictItem>,
        issues: &mut Vec<DecisionItem>,
    ) -> SourceFlags {
        let unresolved = self.conflicts.iter().any(|c| c.blocking && c.chosen_index.is_none());
        for conflict in self.conflicts {
            if !conflicts.iter().any(|c| c.id == conflict.id) {
                conflicts.push(conflict);
            }
        }
        for issue in self.issues.into_iter().filter(|d| d.category == DecisionCategory::SourceConflict) {
            if !issues.iter().any(|d| d.id == issue.id) {
                issues.push(issue);
            }
        }
        // An unresolved conflict is itself the blocking reason. Do not offer
        // exclusion for a provisional or unrelated source.
        if unresolved { SourceFlags::default() } else { source }
    }
}

fn review_text_edit(
    frame_id: &str,
    label: &str,
    candidates: &[TextCandidate],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    issues: &mut Vec<DecisionItem>,
) -> SourceFlags {
    if !candidates.iter().any(|c| c.status_flags.read_only) {
        return SourceFlags::default();
    }
    let mut review = SourceReview::default();
    let source = if matches!(frame_id, "TRCK" | "TPOS") {
        let (_, _, _, flags, position) = resolve_track_or_disc_field(
            frame_id, label, frame_id, candidates, &FieldEdit::Unchanged, decisions,
            &mut review.encodings, &mut review.conflicts, &mut review.notes, &mut vec![], &mut review.issues,
        );
        (flags, position)
    } else {
        let (_, _, _, flags, position) = resolve_single_text_field(
            frame_id, label, candidates, &FieldEdit::Unchanged, decisions,
            &mut review.encodings, &mut review.conflicts, &mut review.notes, &mut review.issues,
        );
        (flags, position)
    };
    review.for_edit(source, conflicts, issues)
}

// A copy may absorb another only if it keeps all of the other's status flags.
fn equivalent_preference(old: FrameStatusFlags, new: FrameStatusFlags) -> Option<bool> {
    let old = old.to_v24_byte();
    let new = new.to_v24_byte();
    if new & !old == 0 {
        Some(false)
    } else if old & !new == 0 {
        Some(true)
    } else {
        None
    }
}

fn merge_equivalent<T>(
    distinct: &mut Vec<T>,
    candidate: T,
    equivalent: impl Fn(&T, &T) -> bool,
    flags: impl Fn(&T) -> FrameStatusFlags,
) -> bool {
    for existing in distinct.iter_mut().filter(|existing| equivalent(existing, &candidate)) {
        if let Some(replace) = equivalent_preference(flags(existing), flags(&candidate)) {
            if replace {
                *existing = candidate;
            }
            return true;
        }
    }
    distinct.push(candidate);
    false
}

fn group_equivalent<T, V>(
    members: &[T],
    values: &[V],
    flags: FrameStatusFlags,
    matches: impl Fn(&V) -> bool,
    old_flags: impl Fn(&T) -> FrameStatusFlags,
) -> Option<(usize, bool)> {
    members.iter().zip(values).enumerate()
        .filter(|(_, (_, value))| matches(value))
        .find_map(|(i, (old, _))| equivalent_preference(old_flags(old), flags).map(|replace| (i, replace)))
}

fn text_copy_preference(old: &TextCandidate, new: &TextCandidate) -> Option<bool> {
    if old.status_flags.read_only && new.status_flags.read_only
        && old.read_only_payload.as_ref().map(BlobData::sha256) != new.read_only_payload.as_ref().map(BlobData::sha256)
    {
        return None;
    }
    equivalent_preference(old.status_flags, new.status_flags)
}

fn decl_values_ru(n: usize) -> &'static str {
    let m100 = n % 100;
    let m10 = n % 10;
    if (11..=19).contains(&m100) {
        "значений"
    } else if m10 == 1 {
        "значение"
    } else if (2..=4).contains(&m10) {
        "значения"
    } else {
        "значений"
    }
}

/// Canonical conflict fingerprint component for a text list preserving exact element count & boundaries
/// so `["A / B"]` and `["A", "B"]` NEVER hash to the same fingerprint (Task 03 §2.2)!
fn text_list_conflict_fp_part(vals: &[String]) -> String {
    format!("{vals:?}")
}

/// Format visible conflict previews for text lists: when any candidate has multiple values or when
/// naive joined previews collide (e.g. `"A / B"` vs `["A", "B"]`), show explicit value boundaries
/// and element count so the user can always tell the candidates apart in Summary!
fn format_text_list_conflict_previews(lists: &[Vec<String>], joiner: &str) -> Vec<String> {
    let naive: Vec<String> = lists.iter().map(|v| v.join(joiner)).collect();
    let any_multi = lists.iter().any(|v| v.len() > 1);
    let mut seen_naive = HashSet::new();
    let has_collision = naive.iter().any(|s| !seen_naive.insert(to_nfc(s)));
    if !any_multi && !has_collision {
        return naive;
    }
    lists
        .iter()
        .map(|v| {
            if v.len() == 1 {
                format!("«{}» (1 значение)", v[0])
            } else {
                let parts = v
                    .iter()
                    .map(|p| format!("«{p}»"))
                    .collect::<Vec<_>>()
                    .join(" | ");
                format!("{parts} ({} {})", v.len(), decl_values_ru(v.len()))
            }
        })
        .collect()
}

/// Format a big-endian unsigned PCNT counter value cleanly for display in Summary conflicts.
fn format_pcnt_counter(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "0".into();
    }
    if bytes.len() <= 16 {
        let mut val: u128 = 0;
        for &b in bytes {
            val = (val << 8) | (b as u128);
        }
        format!("{val}")
    } else {
        let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
        format!("0x{hex} ({} Б)", bytes.len())
    }
}

/// True ONLY when a `read-only` source frame's exact logical payload can be emitted verbatim in P4
/// (ID3v2.4 + UTF-8 for parsed text, same v2.4 frame ID, zero Unicode errors) without modifying
/// a single logical payload byte (T4 & Task 03 §2.3)!
fn is_readonly_frame_p4_compatible(f: &RawId3v2Frame) -> bool {
    if !f.status_flags.read_only || f.readonly_logical_payload.is_none() {
        return false;
    }
    if f.target_v24_id.as_deref() != Some(f.original_id.as_str()) {
        return false;
    }
    match &f.content {
        ParsedFrameContent::Text {
            encoding_byte,
            values,
        } => *encoding_byte == 3 && values.iter().all(|v| v.unicode_error.is_none()),
        ParsedFrameContent::UserText {
            encoding_byte,
            description,
            values,
        } => {
            *encoding_byte == 3
                && description.unicode_error.is_none()
                && values.iter().all(|v| v.unicode_error.is_none())
        }
        ParsedFrameContent::Url { .. } => true,
        ParsedFrameContent::UserUrl {
            encoding_byte,
            description,
            ..
        } => *encoding_byte == 3 && description.unicode_error.is_none(),
        ParsedFrameContent::Comment {
            encoding_byte,
            description,
            text,
            ..
        }
        | ParsedFrameContent::UnsyncLyrics {
            encoding_byte,
            description,
            text,
            ..
        } => {
            *encoding_byte == 3
                && description.unicode_error.is_none()
                && text.unicode_error.is_none()
        }
        ParsedFrameContent::SyncLyrics {
            encoding_byte,
            description,
            fragments,
            ..
        } => {
            *encoding_byte == 3
                && description.unicode_error.is_none()
                && fragments.iter().all(|fr| fr.text.unicode_error.is_none())
        }
        ParsedFrameContent::Picture {
            encoding_byte,
            description,
            ..
        } => *encoding_byte == 3 && description.unicode_error.is_none(),
        ParsedFrameContent::InvolvedPeople {
            encoding_byte,
            pairs,
        } => {
            *encoding_byte == 3
                && pairs
                    .iter()
                    .all(|(r, p)| r.unicode_error.is_none() && p.unicode_error.is_none())
        }
        ParsedFrameContent::OpaqueCompatible { .. }
        | ParsedFrameContent::Geob { .. }
        | ParsedFrameContent::Ufid { .. }
        | ParsedFrameContent::Priv { .. }
        | ParsedFrameContent::Popm { .. }
        | ParsedFrameContent::Pcnt { .. }
        | ParsedFrameContent::Mcdi { .. } => true,
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct PictureCandidate {
    origin: SourceOrigin,
    mime_type: String,
    picture_type: u8,
    description: RawTextComponent,
    data: BlobData,
    status_flags: FrameStatusFlags,
}

impl TextCandidate {
    fn from_v1(origin: SourceOrigin, field: &RawLegacyField) -> Self {
        let comp = RawTextComponent::decode(0, &field.raw_bytes);
        Self {
            origin,
            raw_parts: vec![comp],
            is_legacy_slash_source: false,
            status_flags: FrameStatusFlags::default(),
            read_only_payload: None,
        }
    }

    fn resolve_strings(&self, decisions: &UserDecisions) -> Vec<String> {
        self.raw_parts.iter().enumerate()
            .map(|(i, comp)| read_component(&self.origin, i, comp, decisions))
            .collect()
    }
}

fn encoding_item_id(origin: &SourceOrigin, part_idx: usize, raw_sha: &str) -> String {
    format!(
        "enc:{}:{:?}:{}:{}:{}:{}",
        origin.frame_id, origin.kind, origin.block_offset, origin.frame_index, part_idx, raw_sha
    )
}

pub(crate) fn slash_source_encoding_id(frame: &RawId3v2Frame) -> Option<String> {
    let ParsedFrameContent::Text { values, .. } = &frame.content else { return None };
    let [part] = values.as_slice() else { return None };
    part.needs_encoding_confirm.then(|| encoding_item_id(&FrameDecisions::origin(frame), 0, &part.raw_sha256))
}

fn selected_encoding(
    origin: &SourceOrigin,
    part_idx: usize,
    comp: &RawTextComponent,
    decisions: &UserDecisions,
) -> Option<LegacyEncoding> {
    decisions.encodings
        .get(&encoding_item_id(origin, part_idx, &comp.raw_sha256))
        .filter(|(sha, _)| sha == &comp.raw_sha256)
        .map(|(_, enc)| *enc)
}

fn read_component(
    origin: &SourceOrigin,
    part_idx: usize,
    comp: &RawTextComponent,
    decisions: &UserDecisions,
) -> String {
    comp.resolve_with(if comp.needs_encoding_confirm {
        selected_encoding(origin, part_idx, comp, decisions)
    } else {
        None
    })
}

fn decoded_description(
    origin: &SourceOrigin,
    description: &RawTextComponent,
    decisions: &UserDecisions,
) -> String {
    to_nfc(&read_component(origin, 0, description, decisions))
}

pub(crate) fn lang_text_key(language: &str, description: &str) -> (String, String) {
    (language.to_ascii_lowercase(), to_nfc(description))
}

fn user_text_key(description: &str) -> &str {
    REPLAYGAIN_KEYS.iter().copied()
        .find(|key| key.eq_ignore_ascii_case(description))
        .unwrap_or(description)
}

fn picture_key(picture_type: u8, mime: &str, sha: &str, description: &str) -> String {
    let desc_hash = sha256_hex(description.as_bytes());
    format!("APIC:{picture_type}:{sha}:{desc_hash}:{mime}")
}

fn keyed_description<'a>(
    origin: &SourceOrigin,
    content: &'a ParsedFrameContent,
    decisions: &UserDecisions,
) -> Option<(String, &'a RawTextComponent)> {
    use ParsedFrameContent::*;
    let key = |description| decoded_description(origin, description, decisions);
    Some(match content {
        UserText { description, .. } => (format!("TXXX:{}", user_text_key(&key(description))), description),
        UserUrl { description, .. } => (format!("WXXX:{}", key(description)), description),
        Comment { language, description, .. } => (format!("COMM:{}:{}", language.to_ascii_lowercase(), key(description)), description),
        UnsyncLyrics { language, description, .. } => (format!("USLT:{}:{}", language.to_ascii_lowercase(), key(description)), description),
        SyncLyrics { language, description, .. } => (format!("SYLT:{}:{}", language.to_ascii_lowercase(), key(description)), description),
        Picture { picture_type: 3, description, .. } => ("APIC_FRONT".into(), description),
        Picture { picture_type, description, mime_type, data, .. } => (
            picture_key(*picture_type, mime_type, &data.sha256(), &key(description)), description,
        ),
        _ => return None,
    })
}

fn check_component_encoding(
    scope: &str,
    field_label: &str,
    origin: &SourceOrigin,
    part_idx: usize,
    comp: &RawTextComponent,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    decision_items: &mut Vec<DecisionItem>,
) -> String {
    if let Some(ref uerr) = comp.unicode_error {
        decision_items.push(DecisionItem {
            id: format!("baduni:{}:{}:{}:{}", scope, origin.block_offset, origin.frame_index, part_idx),
            category: DecisionCategory::InvalidSourceValue,
            label: field_label.to_string(),
            reason: format!("{field_label} ({}): {uerr}", origin.label()),
        });
        return comp.decoded_initial.clone();
    }

    if comp.needs_encoding_confirm {
        let id = encoding_item_id(origin, part_idx, &comp.raw_sha256);
        let requested = selected_encoding(origin, part_idx, comp, decisions);
        let analysis = analyze_legacy_encoding(&comp.raw_bytes);
        let confirmed = requested.filter(|enc| analysis.options.iter().any(|option| option.encoding == *enc));
        if !pending_encodings.iter().any(|p| p.id == id) {
            pending_encodings.push(PendingEncodingItem {
                id: id.clone(),
                field_label: field_label.to_string(),
                source_label: if origin.kind.is_id3v1() {
                    origin.kind.label().to_string()
                } else {
                    format!("{} · блок {} · кадр {} · значение {} (encoding=0)", origin.label(), origin.block_offset, origin.frame_index + 1, part_idx + 1)
                },
                raw_sha256: comp.raw_sha256.clone(),
                analysis,
                confirmed,
            });
        }
        if confirmed.is_none() && !decision_items.iter().any(|d| d.id == id) {
            decision_items.push(DecisionItem {
                id: id.clone(),
                category: DecisionCategory::Encoding,
                label: field_label.to_string(),
                reason: if let Some(enc) = requested {
                    format!("«{field_label}» ({}) нельзя прочитать в {} – выберите доступную кодировку",
                        origin.label(), enc.display_name())
                } else {
                    format!("Требуется подтвердить кодировку для «{field_label}» ({})", origin.label())
                },
            });
        }
        comp.resolve_with(confirmed)
    } else {
        comp.decoded_initial.clone()
    }
}

struct TextGroup<'a> {
    winner: &'a TextCandidate,
    values: Vec<String>,
    copies: Vec<&'a TextCandidate>,
}

impl TextGroup<'_> {
    fn fingerprint(&self, decisions: &UserDecisions) -> String {
        use std::fmt::Write;

        let mut key = text_list_conflict_fp_part(&self.values);
        for source in std::iter::once(self.winner).chain(self.copies.iter().copied()) {
            let _ = write!(key, "{:?}:{}|", source.origin, source.status_flags.to_v24_byte());
            for (index, part) in source.raw_parts.iter().enumerate() {
                let encoding = selected_encoding(&source.origin, index, part, decisions);
                let _ = write!(key, "{}:{encoding:?}|", part.raw_sha256);
            }
        }
        sha256_hex(key.as_bytes())
    }
}

fn group_text_sources<'a>(
    inputs: impl Iterator<Item = (&'a TextCandidate, Vec<String>)>,
    decisions: &UserDecisions,
) -> Vec<TextGroup<'a>> {
    let mut groups: Vec<TextGroup<'a>> = Vec::new();
    for (candidate, values) in inputs {
        if values.is_empty() && candidate.raw_parts.iter().all(|part| part.unicode_error.is_none()) {
            continue;
        }
        // Leave a provisional ID3v1 reading available as an alternative without
        // making its confirmation a condition for keeping a valid ID3v2 value.
        let provisional_v1 = |source: &TextCandidate| source.origin.kind.is_id3v1()
            && source.raw_parts.iter().enumerate().any(|(index, part)| {
                part.needs_encoding_confirm && selected_encoding(&source.origin, index, part, decisions).is_none()
            });
        let equivalent = groups.iter_mut()
            .filter(|group| string_lists_nfc_eq(&group.values, &values))
            .filter(|group| {
                group.winner.origin.kind.is_id3v2() == candidate.origin.kind.is_id3v2()
                    || !(provisional_v1(group.winner) || provisional_v1(candidate))
            })
            .find_map(|group| text_copy_preference(group.winner, candidate).map(|replace| (group, replace)));
        if let Some((group, replace)) = equivalent {
            if replace {
                group.copies.push(std::mem::replace(&mut group.winner, candidate));
                group.values = values;
            } else {
                group.copies.push(candidate);
            }
        } else {
            groups.push(TextGroup { winner: candidate, values, copies: vec![] });
        }
    }
    groups
}

fn text_conflict_options(
    groups: &[TextGroup<'_>], joiner: &str, decisions: &UserDecisions,
) -> Vec<(SourceOrigin, String, String)> {
    let values: Vec<_> = groups.iter().map(|group| group.values.clone()).collect();
    groups.iter().zip(format_text_list_conflict_previews(&values, joiner)).map(|(group, preview)| {
        (group.winner.origin.clone(), preview, group.fingerprint(decisions))
    }).collect()
}

#[allow(clippy::too_many_arguments)]
fn review_text_copies(
    frame_id: &str, label: &str, groups: &[TextGroup<'_>], chosen_index: usize, decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>, decision_items: &mut Vec<DecisionItem>,
    auto_notes: &mut Vec<String>,
) {
    let mut provisional = false;
    for (index, group) in groups.iter().enumerate() {
        for source in std::iter::once(group.winner).chain(group.copies.iter().copied()) {
            if !source.origin.kind.is_id3v2() {
                continue;
            }
            for (part_index, part) in source.raw_parts.iter().enumerate().filter(|(_, part)| part.needs_encoding_confirm) {
                let confirmed = selected_encoding(&source.origin, part_index, part, decisions)
                    .is_some_and(|encoding| decode_legacy(&part.raw_bytes, encoding).is_some());
                let selected_group = index == chosen_index && !group.copies.is_empty();
                if selected_group || confirmed {
                    check_component_encoding(frame_id, label, &source.origin, part_index, part, decisions,
                        pending_encodings, decision_items);
                }
                provisional |= selected_group && !confirmed;
            }
        }
    }
    if let Some(group) = groups.get(chosen_index).filter(|group| !group.copies.is_empty()) {
        if provisional {
            auto_notes.push(format!("{label}: совпадение копий требует подтверждения чтения"));
        } else {
            auto_notes.push(format!("{label}: объединены эквивалентные копии ({})", group.copies.len()));
        }
    }
}

fn invalid_unicode_component(content: &ParsedFrameContent) -> Option<&RawTextComponent> {
    use ParsedFrameContent::*;
    let invalid = |c: &&RawTextComponent| c.unicode_error.is_some();
    match content {
        Text { values, .. } => values.iter().find(invalid),
        UserText { description, values, .. } => {
            std::iter::once(description).chain(values).find(invalid)
        }
        UserUrl { description, .. } | Picture { description, .. } => {
            Some(description).filter(invalid)
        }
        Comment { description, text, .. } | UnsyncLyrics { description, text, .. } => {
            [description, text].into_iter().find(invalid)
        }
        SyncLyrics { description, fragments, .. } => std::iter::once(description)
            .chain(fragments.iter().map(|f| &f.text))
            .find(invalid),
        InvolvedPeople { pairs, .. } => pairs.iter().flat_map(|(r, p)| [r, p]).find(invalid),
        _ => None,
    }
}

fn unrepresentable_list_end(content: &ParsedFrameContent) -> Option<&RawTextComponent> {
    // A final UTF-16 component can contain a BOM and no text. In UTF-8 its
    // boundary would become indistinguishable from a trailing terminator.
    match content {
        ParsedFrameContent::Text { values, .. } | ParsedFrameContent::UserText { values, .. } => {
            values.last()
        }
        ParsedFrameContent::InvolvedPeople { pairs, .. } => pairs.last().map(|(_, person)| person),
        _ => None,
    }.filter(|part| part.decoded_initial.is_empty())
}

/// Text shown by the scalar editor when there is a single readable source.
/// Keep this comparison separate from serialization: returning to this text
/// restores the source frame, including parts that share one input control.
pub(crate) fn original_scalar_input(scanned: &ScannedFile, key: &str) -> Option<String> {
    if !scanned.ambiguous_boundaries.is_empty()
        || scanned.id3v2_blocks.iter().any(|block| block.has_structural_error)
        || scanned.id3v1.as_ref().is_some_and(|tag| match key {
            "TIT2" => tag.title.is_some(),
            "TALB" => tag.album.is_some(),
            "TDRC" => tag.year.is_some(),
            "TRCK" => tag.track.is_some(),
            _ => false,
        })
    {
        return None;
    }

    let mut candidates = scanned.id3v2_blocks.iter().flat_map(|block| &block.frames)
        .filter(|frame| {
            let id = frame.target_v24_id.as_deref().unwrap_or(&frame.original_id);
            id == key || key == "TDRC" && matches!(id, "TYER" | "TDAT" | "TIME")
        });
    let Some(source) = candidates.next() else {
        return Some(String::new());
    };
    if candidates.next().is_some() || source.target_v24_id.as_deref() != Some(key) {
        return None;
    }
    let ParsedFrameContent::Text { values, .. } = &source.content else {
        return None;
    };
    if values.is_empty() || unrepresentable_list_end(&source.content).is_some()
        || values.iter().any(|part| part.unicode_error.is_some() || part.needs_encoding_confirm)
    {
        return None;
    }

    match (key, values.as_slice()) {
        ("TIT2" | "TALB", parts) => Some(parts.iter()
            .map(|part| part.decoded_initial.as_str()).collect::<Vec<_>>().join(" / ")),
        ("TDRC", [part]) => DateValue::parse_iso(&part.decoded_initial).ok()
            .map(|date| date.year_string()),
        ("TRCK" | "TPOS", [part]) => TrackDiscNumber::parse_source(&part.decoded_initial, key)
            .filter(TrackDiscNumber::is_valid).map(|number| number.raw),
        _ => None,
    }
}

fn replaced_by_text_edit(id: &str, content: &ParsedFrameContent, edits: &ManualEdits) -> bool {
    match id {
        "TIT2" => edits.title.is_changed(),
        "TALB" => edits.album.is_changed(),
        "TPE1" => edits.artists.is_changed(),
        "TRCK" => edits.track.is_changed(),
        "TPOS" => edits.disc.is_changed(),
        "TDRC" | "TYER" => edits.year_is_cleared() || edits.year_keep_only,
        "TDAT" | "TIME" => edits.year_is_cleared() || edits.year_keep_only,
        "TCON" | "TCOM" => edits.extra_edits.get(id).is_some_and(FieldEdit::is_changed),
        "APIC" => {
            matches!(content, ParsedFrameContent::Picture { picture_type: 3, .. })
                && edits.front_cover.is_changed()
        }
        "COMM" | "USLT" => match content {
            ParsedFrameContent::Comment { language, description, .. }
            | ParsedFrameContent::UnsyncLyrics { language, description, .. }
                if description.unicode_error.is_none() && description.decoded_initial.is_empty() =>
            {
                edits.extra_edits.get(&format!("{id}:{}:", language.to_ascii_lowercase())).is_some_and(FieldEdit::is_changed)
            }
            _ => false,
        },
        _ => false,
    }
}

fn text_bytes_preview(component: &RawTextComponent) -> String {
    let mut preview = component.raw_bytes.iter().take(16)
        .map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(" ");
    if component.raw_bytes.len() > 16 {
        preview.push('…');
    }
    preview
}

fn invalid_text_item(
    frame_id: &str,
    origin: &SourceOrigin,
    frame: &RawId3v2Frame,
    component: &RawTextComponent,
    problem: &str,
    decisions: &UserDecisions,
) -> ExtraItem {
    let id = format!("invalid-text:{frame_id}:{}:{}", origin.block_offset, origin.frame_index);
    let fp = component.raw_sha256.clone();
    let excluded = decisions.explicit_exclusions.get(&id) == Some(&fp);
    let preview = text_bytes_preview(component);
    let reason = format!(
        "{problem} (байты {preview}) – исправьте значение, исключите кадр или пропустите файл"
    );
    ExtraItem {
        logical_key: id.clone(),
        id,
        content_fingerprint: fp,
        category: ExtraCategory::UnsupportedOrAlternative,
        display_name: friendly_frame_name(frame_id),
        technical_id: frame_id.into(),
        source_label: origin.label(),
        original_value: preview,
        result_value: if excluded { "Исключён" } else { "Требует решения" }.into(),
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: false,
        included: false,
        requires_explicit_exclusion: true,
        explicitly_excluded: excluded,
        read_only: frame.status_flags.read_only,
        accounting: if excluded {
            AccountingStatus::ExplicitlyExcluded
        } else {
            AccountingStatus::RequiresDecision
        },
        issue_reason: Some(reason),
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((origin.block_offset, origin.frame_index)),
        emission: ExtraEmission::None,
    }
}

fn check_source_is_strictly_p4(scanned: &ScannedFile) -> bool {
    if !scanned.ambiguous_boundaries.is_empty()
        || scanned.id3v1.is_some()
        || !scanned.apev2_blocks.is_empty()
        || !scanned.lyrics3_blocks.is_empty()
        || scanned.id3v2_blocks.len() != 1
    {
        return false;
    }
    let blk = &scanned.id3v2_blocks[0];
    if blk.version != Id3v2Version::V2_4
        || blk.revision != 0
        || blk.offset != 0
        || blk.is_trailing
        || blk.has_unsync
        || blk.has_extended_header
        || blk.has_experimental
        || blk.has_footer
        || blk.has_unsupported_header_flags
        || blk.has_structural_error
        || blk.frames.is_empty()
    {
        return false;
    }

    for f in &blk.frames {
        if !f.format_flags.is_zero() {
            return false;
        }
        match &f.content {
            ParsedFrameContent::Text {
                encoding_byte,
                values,
            } => {
                if *encoding_byte != 3 || values.iter().any(|v| v.unicode_error.is_some()) {
                    return false;
                }
            }
            ParsedFrameContent::UserText {
                encoding_byte,
                description,
                values,
            } => {
                if *encoding_byte != 3
                    || description.unicode_error.is_some()
                    || values.iter().any(|v| v.unicode_error.is_some())
                {
                    return false;
                }
            }
            ParsedFrameContent::UserUrl {
                encoding_byte,
                description,
                ..
            } => {
                if *encoding_byte != 3 || description.unicode_error.is_some() {
                    return false;
                }
            }
            ParsedFrameContent::Comment {
                encoding_byte,
                description,
                text,
                ..
            }
            | ParsedFrameContent::UnsyncLyrics {
                encoding_byte,
                description,
                text,
                ..
            } => {
                if *encoding_byte != 3
                    || description.unicode_error.is_some()
                    || text.unicode_error.is_some()
                {
                    return false;
                }
            }
            ParsedFrameContent::SyncLyrics {
                encoding_byte,
                description,
                fragments,
                ..
            } => {
                if *encoding_byte != 3
                    || description.unicode_error.is_some()
                    || fragments.iter().any(|fr| fr.text.unicode_error.is_some())
                {
                    return false;
                }
            }
            ParsedFrameContent::Picture {
                encoding_byte,
                description,
                ..
            } => {
                if *encoding_byte != 3 || description.unicode_error.is_some() {
                    return false;
                }
            }
            ParsedFrameContent::InvolvedPeople {
                encoding_byte,
                pairs,
            } => {
                if *encoding_byte != 3
                    || pairs
                        .iter()
                        .any(|(r, p)| r.unicode_error.is_some() || p.unicode_error.is_some())
                {
                    return false;
                }
            }
            ParsedFrameContent::Url { .. }
            | ParsedFrameContent::Ufid { .. }
            | ParsedFrameContent::Priv { .. }
            | ParsedFrameContent::Popm { .. }
            | ParsedFrameContent::Pcnt { .. }
            | ParsedFrameContent::Mcdi { .. }
            | ParsedFrameContent::Geob { .. }
            | ParsedFrameContent::OpaqueCompatible { .. }
            | ParsedFrameContent::DependentFrame { .. } => {}
            ParsedFrameContent::AutoExcludedObsolete { .. }
            | ParsedFrameContent::Unsupported { .. } => return false,
        }
    }

    true
}

fn check_source_is_strictly_p0(scanned: &ScannedFile) -> bool {
    !scanned.has_any_blocks() && scanned.ambiguous_boundaries.is_empty()
}

fn has_legacy_or_alt_non_empty(scanned: &ScannedFile) -> bool {
    if let Some(ref v1) = scanned.id3v1 {
        if !v1.is_reliably_empty {
            return true;
        }
    }
    if scanned.apev2_blocks.iter().any(|a| !a.is_reliably_empty) {
        return true;
    }
    if !scanned.lyrics3_blocks.is_empty() {
        return true;
    }
    let non_empty_v2: Vec<_> = scanned
        .id3v2_blocks
        .iter()
        .filter(|b| !b.is_reliably_empty)
        .collect();
    if non_empty_v2.len() > 1 {
        return true;
    }
    if non_empty_v2
        .iter()
        .any(|b| b.version != Id3v2Version::V2_4)
    {
        return true;
    }
    false
}

/// Analyze a scanned MP3 file with current manual edits and user decisions,
/// producing both `AnalyzedFile` (for UI & state machine) and the list of `OutputFrame`s
/// (for serialization when ready).
pub fn analyze_and_plan(
    scanned: &ScannedFile,
    edits: &ManualEdits,
    decisions: &UserDecisions,
) -> (AnalyzedFile, Vec<OutputFrame>) {
    let mut pending_encodings: Vec<PendingEncodingItem> = Vec::new();
    let mut conflicts: Vec<ConflictItem> = Vec::new();
    let mut auto_notes: Vec<String> = Vec::new();
    let mut input_errors: Vec<FieldError> = Vec::new();
    let mut decision_items: Vec<DecisionItem> = Vec::new();
    let mut unsupported_reasons: Vec<String> = Vec::new();
    let mut extras: Vec<ExtraItem> = Vec::new();
    let mut output_frames: Vec<OutputFrame> = Vec::new();

    let has_ambiguous_boundary = !scanned.ambiguous_boundaries.is_empty();
    if scanned.audio_info.is_none() {
        unsupported_reasons.push("В файле не обнаружено корректного MP3-аудио".into());
    }
    for blk in &scanned.id3v2_blocks {
        if let Some(ref msg) = blk.structural_error_message
            && blk.unparsed_extension_block_sha256.is_none()
        {
            unsupported_reasons.push(msg.clone());
        }
    }

    let source_strictly_p0 = check_source_is_strictly_p0(scanned);
    let source_strictly_p4 = check_source_is_strictly_p4(scanned);
    let has_legacy_or_alt = has_legacy_or_alt_non_empty(scanned);
    let has_source_meaningful =
        scanned.has_any_blocks() && !scanned.has_only_reliably_empty_blocks();

    // Check if the tag will need rebuilding (before evaluating dependent frames per T1!)
    // Notice: if there are no edits, no decisions changing content, AND source is strictly P0 or P4,
    // we still check if there are any intrinsic conflicts/invalid values inside that single P4 block!
    // We'll first resolve all basic & extra fields, then finalize `is_already_compliant_unchanged`
    // and evaluate rebuild-only rules (`SEEK`/`ASPI`/`SIGN`, `tag_alter_preservation`, `file_alter_preservation`).

    // ========================================================================
    // 1. Gather basic field candidates
    // ========================================================================
    let mut title_cands: Vec<TextCandidate> = Vec::new();
    let mut artist_cands: Vec<TextCandidate> = Vec::new();
    let mut album_cands: Vec<TextCandidate> = Vec::new();
    let mut track_cands: Vec<TextCandidate> = Vec::new();
    let mut damaged_track = false;
    let mut damaged_disc = false;
    let mut disc_cands: Vec<TextCandidate> = Vec::new();

    // Picture candidates (front covers vs other pictures)
    let mut front_pic_cands: Vec<PictureCandidate> = Vec::new();
    let mut other_pic_cands: Vec<PictureCandidate> = Vec::new();

    // Extra frames collected for section 3
    let mut extra_v2_frames: Vec<(SourceOrigin, &RawId3v2Frame)> = Vec::new();
    // Exact lookup of every source RawId3v2Frame by `(block_offset, frame_index)` for universal T4 read-only checks
    let mut raw_frame_by_pos: HashMap<(u64, usize), &RawId3v2Frame> = HashMap::new();

    for blk in &scanned.id3v2_blocks {
        let skind = SourceKind::from_v2(blk.version);
        for f in &blk.frames {
            raw_frame_by_pos.insert((blk.offset, f.frame_index), f);
            let origin = SourceOrigin {
                kind: skind,
                block_offset: blk.offset,
                frame_index: f.frame_index,
                frame_id: f.original_id.clone(),
            };
            // Keep malformed text out of conflict resolution. A priority choice may discard
            // a competing value, but it cannot stand in for a decision on invalid source bytes.
            let invalid = invalid_unicode_component(&f.content)
                .map(|component| (component, component.unicode_error.as_deref().unwrap()))
                .or_else(|| unrepresentable_list_end(&f.content).map(|component| (
                    component,
                    "Пустое последнее значение списка нельзя отличить от завершающего нуля в UTF-8",
                )));
            let target = f.target_v24_id.as_deref();
            if let ParsedFrameContent::Unsupported { reason, raw_payload } = &f.content {
                if matches!(target, Some("TRCK" | "TPOS")) {
                    let id = format!("unsup:{}:{}:{}", f.original_id, origin.block_offset, origin.frame_index);
                    let fp = raw_payload.as_ref().map(BlobData::sha256).unwrap_or_else(|| sha256_hex(reason.as_bytes()));
                    if decisions.explicit_exclusions.get(&id) != Some(&fp) {
                        damaged_track |= target == Some("TRCK");
                        damaged_disc |= target == Some("TPOS");
                    }
                }
            }
            let direct_date = f.target_v24_id.as_deref() == Some("TDRC")
                && matches!(f.content, ParsedFrameContent::Text { .. });
            if let Some((component, problem)) = invalid.filter(|_| !direct_date) {
                let id = f.target_v24_id.as_deref().unwrap_or(&f.original_id);
                if f.status_flags.read_only || !replaced_by_text_edit(id, &f.content, edits) {
                    let item = invalid_text_item(id, &origin, f, component, problem, decisions);
                    if !item.explicitly_excluded {
                        damaged_track |= id == "TRCK";
                        damaged_disc |= id == "TPOS";
                        decision_items.push(DecisionItem {
                            id: item.id.clone(),
                            category: DecisionCategory::InvalidSourceValue,
                            label: item.display_name.clone(),
                            reason: item.issue_reason.clone().unwrap(),
                        });
                    }
                    extras.push(item);
                }
                continue;
            }

            match (f.target_v24_id.as_deref(), &f.content) {
                (Some("TIT2"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                    title_cands.push(TextCandidate {
                        origin,
                        raw_parts: values.clone(),
                        is_legacy_slash_source: false,
                        status_flags: f.status_flags,
                        read_only_payload: f.readonly_logical_payload.clone(),
                    });
                }
                (Some("TPE1"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                    artist_cands.push(TextCandidate {
                        origin,
                        raw_parts: values.clone(),
                        is_legacy_slash_source: blk.version != Id3v2Version::V2_4
                            && values.len() == 1,
                        status_flags: f.status_flags,
                        read_only_payload: f.readonly_logical_payload.clone(),
                    });
                }
                (Some("TALB"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                    album_cands.push(TextCandidate {
                        origin,
                        raw_parts: values.clone(),
                        is_legacy_slash_source: false,
                        status_flags: f.status_flags,
                        read_only_payload: f.readonly_logical_payload.clone(),
                    });
                }
                (Some("TRCK"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                    track_cands.push(TextCandidate {
                        origin,
                        raw_parts: values.clone(),
                        is_legacy_slash_source: false,
                        status_flags: f.status_flags,
                        read_only_payload: f.readonly_logical_payload.clone(),
                    });
                }
                (Some("TPOS"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                    disc_cands.push(TextCandidate {
                        origin,
                        raw_parts: values.clone(),
                        is_legacy_slash_source: false,
                        status_flags: f.status_flags,
                        read_only_payload: f.readonly_logical_payload.clone(),
                    });
                }
                (Some("TDRC" | "TYER" | "TDAT" | "TIME"), ParsedFrameContent::Text { values, .. })
                    if !values.is_empty() => {}
                (
                    Some("APIC"),
                    ParsedFrameContent::Picture {
                        mime_type,
                        picture_type,
                        description,
                        data,
                        ..
                    },
                ) => {
                    let pc = PictureCandidate {
                        origin,
                        mime_type: mime_type.clone(),
                        picture_type: *picture_type,
                        description: description.clone(),
                        data: data.clone(),
                        status_flags: f.status_flags,
                    };
                    if *picture_type == 3 {
                        front_pic_cands.push(pc);
                    } else {
                        other_pic_cands.push(pc);
                    }
                }
                _ => {
                    extra_v2_frames.push((origin, f));
                }
            }
        }

    }

    // Add ID3v1 candidates (lowest priority per T3)
    if let Some(ref v1) = scanned.id3v1 {
        if !v1.is_reliably_empty {
            let v1_kind = if v1.is_v1_1 {
                SourceKind::Id3v1_1
            } else {
                SourceKind::Id3v1
            };
            if let Some(f) = v1.title.as_ref().filter(|field| !field.has_internal_nul()) {
                title_cands.push(TextCandidate::from_v1(
                    SourceOrigin {
                        kind: v1_kind,
                        block_offset: v1.offset,
                        frame_index: 0,
                        frame_id: "Title".into(),
                    },
                    f,
                ));
            }
            if let Some(f) = v1.artist.as_ref().filter(|field| !field.has_internal_nul()) {
                artist_cands.push(TextCandidate::from_v1(
                    SourceOrigin {
                        kind: v1_kind,
                        block_offset: v1.offset,
                        frame_index: 1,
                        frame_id: "Artist".into(),
                    },
                    f,
                ));
            }
            if let Some(f) = v1.album.as_ref().filter(|field| !field.has_internal_nul()) {
                album_cands.push(TextCandidate::from_v1(
                    SourceOrigin {
                        kind: v1_kind,
                        block_offset: v1.offset,
                        frame_index: 2,
                        frame_id: "Album".into(),
                    },
                    f,
                ));
            }
            if let Some(tr) = v1.track {
                let s = tr.to_string();
                let comp = RawTextComponent::decode(0, s.as_bytes());
                track_cands.push(TextCandidate {
                    origin: SourceOrigin {
                        kind: v1_kind,
                        block_offset: v1.offset,
                        frame_index: 4,
                        frame_id: "Track".into(),
                    },
                    raw_parts: vec![comp],
                    is_legacy_slash_source: false,
                    status_flags: FrameStatusFlags::default(),
                    read_only_payload: None,
                });
            }
        }
    }

    // Sort all candidate lists by T3 priority
    title_cands.sort_by_key(|c| c.origin.priority_key());
    artist_cands.sort_by_key(|c| c.origin.priority_key());
    album_cands.sort_by_key(|c| c.origin.priority_key());
    track_cands.sort_by_key(|c| c.origin.priority_key());
    disc_cands.sort_by_key(|c| c.origin.priority_key());
    front_pic_cands.sort_by_key(|c| c.origin.priority_key());
    other_pic_cands.sort_by_key(|c| c.origin.priority_key());

    // ========================================================================
    // 2. Resolve each basic field (with manual edit priority & T4 status flag checks!)
    // ========================================================================
    let mut basic_flag_checks: Vec<(
        &'static str,
        &'static str,
        FrameStatusFlags,
        bool,
        Option<(u64, usize)>,
    )> = Vec::new();

    // --- Title (TIT2) ---
    let (mut title, mut title_values, title_from_id3v1, title_status, title_win_pos) =
        resolve_single_text_field(
            "TIT2",
            "Название трека",
            &title_cands,
            &edits.title,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
        );
    let (checked_flags, checked_position) = if edits.title.is_changed() {
        review_text_edit("TIT2", "Название трека", &title_cands, decisions, &mut conflicts, &mut decision_items)
    } else {
        (title_status, title_win_pos)
    };
    basic_flag_checks.push(("TIT2", "Название трека", checked_flags, edits.title.is_changed(), checked_position));
    if !title_values.is_empty() {
        output_frames.push(OutputFrame::Text {
            id: "TIT2".into(),
            values: title_values.clone(),
            status_flags: title_status,
        });
    }

    let other_blocks_removed = changes_outside_id3_block(scanned);

    let mut list_views = HashMap::new();
    // --- Artists (TPE1, multi-value + optional legacy slash split) ---
    let (
        mut artists,
        artists_from_id3v1,
        artists_slash_hint,
        artists_slash_preview,
        artists_slash_source_sha,
        artists_status,
        artists_win_pos,
        artist_split,
        _,
    ) = resolve_multi_text_field(
        "TPE1",
        "Исполнитель",
        &artist_cands,
        &edits.artists,
        decisions,
        other_blocks_removed,
        &mut pending_encodings,
        &mut conflicts,
        &mut auto_notes,
        &mut decision_items,
    );
    let artist_source = artist_cands.iter().find(|s| !edits.artists.is_changed() && (
        artists_win_pos == Some((s.origin.block_offset, s.origin.frame_index))
        || (artists_from_id3v1 && s.origin.kind.is_id3v1())));
    artists = project_list("TPE1", artists, artist_source.map(|s| (&s.origin, s.raw_parts.as_slice())),
        None, artist_split.then_some(artists_status), edits, decisions, &mut list_views, &mut pending_encodings, &mut decision_items);
    if !artist_cands.iter().any(|candidate| candidate.status_flags.read_only)
        && let Some(edit) = edits.list_edits.get("TPE1")
        && conflicts.iter().any(|conflict| {
            conflict.frame_id == "TPE1" && edit.replaces_conflict(&list_views["TPE1"], &conflict.fingerprint)
        })
    {
        conflicts.retain(|conflict| conflict.frame_id != "TPE1");
        decision_items.retain(|issue| issue.id != "conflict:TPE1");
    }

    let (checked_flags, checked_position) = if edits.artists.is_changed() {
        review_text_edit("TPE1", "Исполнитель", &artist_cands, decisions, &mut conflicts, &mut decision_items)
    } else {
        (artists_status, artists_win_pos)
    };
    basic_flag_checks.push(("TPE1", "Исполнитель", checked_flags, edits.artists.is_changed(), checked_position));
    if !artists.is_empty() {
        output_frames.push(OutputFrame::Text {
            id: "TPE1".into(),
            values: artists.clone(),
            status_flags: artists_status,
        });
    }

    // --- Album (TALB) ---
    let (mut album, mut album_values, album_from_id3v1, album_status, album_win_pos) =
        resolve_single_text_field(
            "TALB",
            "Альбом",
            &album_cands,
            &edits.album,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
        );
    let (checked_flags, checked_position) = if edits.album.is_changed() {
        review_text_edit("TALB", "Альбом", &album_cands, decisions, &mut conflicts, &mut decision_items)
    } else {
        (album_status, album_win_pos)
    };
    basic_flag_checks.push(("TALB", "Альбом", checked_flags, edits.album.is_changed(), checked_position));
    if !album_values.is_empty() {
        output_frames.push(OutputFrame::Text {
            id: "TALB".into(),
            values: album_values.clone(),
            status_flags: album_status,
        });
    }

    // --- Track number (TRCK) ---
    let track_decisions_start = decision_items.len();
    let track_conflicts_start = conflicts.len();
    let track_input_errors_start = input_errors.len();
    let (mut track_display, mut effective_track, mut track_from_id3v1, mut track_status, mut track_win_pos) =
        resolve_track_or_disc_field(
            "TRCK", "Номер трека", "track", &track_cands, &edits.track, decisions,
            &mut pending_encodings, &mut conflicts, &mut auto_notes, &mut input_errors, &mut decision_items,
        );
    let pending_track_encoding = decision_items[track_decisions_start..].iter()
        .any(|item| item.category == DecisionCategory::Encoding);
    let chosen_track = conflicts[track_conflicts_start..].iter().any(|c| c.chosen_index.is_some());
    let mut autonumber_source = track_autonumber_source(
        &track_cands, effective_track.as_ref(), track_win_pos, chosen_track, &edits.track, decisions,
    );
    if !edits.track.is_changed() && (damaged_track || pending_track_encoding) {
        autonumber_source.total_problem = Some(
            "Общее количество в TRCK требует проверки исходного кадра или кодировки".into(),
        );
    }
    let mut track_modified = edits.track.is_changed();
    if let Some(auto) = edits.auto_track {
        if let Some(reason) = &autonumber_source.total_problem {
            if decision_items.len() == track_decisions_start && input_errors.len() == track_input_errors_start {
                decision_items.push(DecisionItem {
                    id: "autonumber:TRCK".into(),
                    category: DecisionCategory::InvalidSourceValue,
                    label: "Автонумерация".into(),
                    reason: reason.clone(),
                });
            }
        } else {
            let number = auto.format(autonumber_source.track.as_ref(), None);
            track_modified = true;
            track_display = Some(number.raw.clone());
            effective_track = Some(number);
            track_from_id3v1 = false;
            track_status = FrameStatusFlags::default();
            track_win_pos = None;
            if !chosen_track {
                conflicts.truncate(track_conflicts_start);
            }
            decision_items.truncate(track_decisions_start);
            input_errors.truncate(track_input_errors_start);
            if let Some(message) = effective_track.as_ref().and_then(|number| number.error.clone()) {
                input_errors.push(FieldError { field: "track".into(), message, can_keep_year_only: false });
            }
        }
    }
    let (checked_flags, checked_position) = if track_modified {
        review_text_edit("TRCK", "Номер трека", &track_cands, decisions, &mut conflicts, &mut decision_items)
    } else {
        (track_status, track_win_pos)
    };
    basic_flag_checks.push(("TRCK", "Номер трека", checked_flags, track_modified, checked_position));
    if let Some(ref tr) = effective_track {
        if tr.is_valid() {
            output_frames.push(OutputFrame::Text {
                id: "TRCK".into(),
                values: vec![tr.raw.clone()],
                status_flags: track_status,
            });
        }
    }

    // --- Disc number (TPOS) ---
    let disc_decisions_start = decision_items.len();
    let (mut disc_display, mut effective_disc, _disc_from_v1, disc_status, disc_win_pos) =
        resolve_track_or_disc_field(
            "TPOS",
            "Номер диска",
            "disc",
            &disc_cands,
            &edits.disc,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut input_errors,
            &mut decision_items,
        );
    let (checked_flags, checked_position) = if edits.disc.is_changed() {
        review_text_edit("TPOS", "Номер диска", &disc_cands, decisions, &mut conflicts, &mut decision_items)
    } else {
        (disc_status, disc_win_pos)
    };
    basic_flag_checks.push(("TPOS", "Номер диска", checked_flags, edits.disc.is_changed(), checked_position));
    if let Some(ref dc) = effective_disc {
        if dc.is_valid() {
            output_frames.push(OutputFrame::Text {
                id: "TPOS".into(),
                values: vec![dc.raw.clone()],
                status_flags: disc_status,
            });
        }
    }

    let disc_group_problem = damaged_disc || decision_items.len() > disc_decisions_start
        || effective_disc.as_ref().is_some_and(|disc| !disc.is_valid());

    let date_output_index = output_frames.len();

    // ========================================================================
    // 3. Process Additional Metadata (Genres, Composers, COMM, USLT, SYLT,
    //    TXXX, ReplayGain, W*, TIPL/TMCL, UFID, PRIV, POPM, PCNT, MCDI, GEOB,
    //    other T*/GRP1, opaque frames, TSIZ, SEEK/ASPI/SIGN, unsupported, APEv2, Lyrics3)
    // ========================================================================

    // Build extra items!
    let mut replaygain_v2_map: BTreeMap<
        String,
        Vec<(SourceOrigin, RawTextComponent, Vec<RawTextComponent>, FrameStatusFlags)>,
    > = BTreeMap::new();
    let mut genre_v2_cands: Vec<(SourceOrigin, Id3v2Version, Vec<RawTextComponent>, FrameStatusFlags)> =
        Vec::new();
    let mut composer_cands: Vec<TextCandidate> = Vec::new();
    let mut comm_groups: BTreeMap<(String, String), Vec<LangTextSource>> = BTreeMap::new();
    let mut uslt_groups: BTreeMap<(String, String), Vec<LangTextSource>> = BTreeMap::new();
    let mut txxx_groups: BTreeMap<String, Vec<(SourceOrigin, RawTextComponent, Vec<RawTextComponent>, FrameStatusFlags)>> =
        BTreeMap::new();
    let mut generic_text_groups: BTreeMap<String, Vec<TextCandidate>> = BTreeMap::new();
    let mut url_groups: BTreeMap<String, Vec<(SourceOrigin, String, FrameStatusFlags)>> = BTreeMap::new();
    let mut wxxx_groups: BTreeMap<String, Vec<(SourceOrigin, RawTextComponent, String, FrameStatusFlags)>> =
        BTreeMap::new();
    let mut sylt_groups: BTreeMap<(String, String), Vec<(SourceOrigin, &RawId3v2Frame)>> = BTreeMap::new();
    let mut ufid_groups: BTreeMap<String, Vec<(SourceOrigin, &RawId3v2Frame)>> = BTreeMap::new();
    let mut priv_groups: BTreeMap<String, Vec<(SourceOrigin, &RawId3v2Frame)>> = BTreeMap::new();
    let mut popm_groups: BTreeMap<String, Vec<(SourceOrigin, &RawId3v2Frame)>> = BTreeMap::new();
    let mut geob_groups: BTreeMap<String, Vec<(SourceOrigin, &RawId3v2Frame)>> = BTreeMap::new();
    let mut tipl_groups: BTreeMap<String, Vec<(SourceOrigin, &RawId3v2Frame)>> = BTreeMap::new();
    let mut pcnt_group: Vec<(SourceOrigin, &RawId3v2Frame)> = Vec::new();
    let mut mcdi_group: Vec<(SourceOrigin, &RawId3v2Frame)> = Vec::new();
    let mut other_single_frames: Vec<(SourceOrigin, &RawId3v2Frame)> = Vec::new();

    for (origin, f) in &extra_v2_frames {
        match (f.target_v24_id.as_deref(), &f.content) {
            (Some("TCON"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                genre_v2_cands.push((origin.clone(), f.source_version, values.clone(), f.status_flags));
            }
            (Some("TCOM"), ParsedFrameContent::Text { values, .. }) if !values.is_empty() => {
                composer_cands.push(TextCandidate {
                    origin: origin.clone(),
                    raw_parts: values.clone(),
                    is_legacy_slash_source: f.source_version != Id3v2Version::V2_4 && values.len() == 1,
                    status_flags: f.status_flags,
                    read_only_payload: f.readonly_logical_payload.clone(),
                });
            }
            (Some("TRDA"), ParsedFrameContent::Text { values, .. }) => {
                // T5: TRDA is legacy free-form recording dates -> requires decision (exclude or skip)
                let val_str = values
                    .iter()
                    .map(|v| v.decoded_initial.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                let id = format!("trda:{}:{}", origin.block_offset, origin.frame_index);
                let fp = sha256_hex(format!("TRDA:{val_str}").as_bytes());
                let excluded = decisions.explicit_exclusions.get(&id).map(|s| s == &fp).unwrap_or(false);
                if !excluded {
                    decision_items.push(DecisionItem {
                        id: id.clone(),
                        category: DecisionCategory::InvalidSourceValue,
                        label: "Даты записи (TRDA)".into(),
                        reason: format!(
                            "Устаревший кадр TRDA («{val_str}») не может быть автоматически преобразован в ISO-дату TDRC"
                        ),
                    });
                }
                extras.push(ExtraItem {
                    id,
                    logical_key: "TRDA".into(),
                    content_fingerprint: fp,
                    category: ExtraCategory::UnsupportedOrAlternative,
                    display_name: "Даты записи (TRDA)".into(),
                    technical_id: f.original_id.clone(),
                    source_label: origin.label(),
                    original_value: val_str,
                    result_value: if excluded { "Исключён".into() } else { "Требует решения".into() },
                    language: None,
                    description: None,
                    editable_kind: None,
                    editable_values: None,
                    unknown_genre_codes: vec![],
                    transferable: false,
                    included: false,
                    requires_explicit_exclusion: true,
                    explicitly_excluded: excluded,
                    read_only: f.status_flags.read_only,
                    accounting: if excluded {
                        AccountingStatus::ExplicitlyExcluded
                    } else {
                        AccountingStatus::RequiresDecision
                    },
                    issue_reason: Some("Неразбираемая устаревшая дата TRDA".into()),
                    slash_split_preview: None,
                    slash_split_source_sha: None,
                    picture_type: None,
                    picture_mime: None,
                    picture_blob: None,
                    source_order: Some((origin.block_offset, origin.frame_index)),
                    emission: ExtraEmission::None,
                });
            }
            (Some("COMM"), ParsedFrameContent::Comment { language, description, text, .. }) => {
                let description_key = read_component(&origin, 0, description, decisions);
                comm_groups
                    .entry(lang_text_key(language, &description_key))
                    .or_default()
                    .push(LangTextSource { origin: origin.clone(), description: description.clone(), text: text.clone(),
                        language: language.clone(), flags: f.status_flags, readonly: f.readonly_logical_payload.clone() });
            }
            (Some("USLT"), ParsedFrameContent::UnsyncLyrics { language, description, text, .. }) => {
                let description_key = read_component(&origin, 0, description, decisions);
                uslt_groups
                    .entry(lang_text_key(language, &description_key))
                    .or_default()
                    .push(LangTextSource { origin: origin.clone(), description: description.clone(), text: text.clone(),
                        language: language.clone(), flags: f.status_flags, readonly: f.readonly_logical_payload.clone() });
            }
            (Some("TXXX"), ParsedFrameContent::UserText { description, values, .. }) => {
                let desc_nfc = decoded_description(&origin, description, decisions);
                let key = user_text_key(&desc_nfc);
                let group = if REPLAYGAIN_KEYS.contains(&key) {
                    replaygain_v2_map.entry(key.into()).or_default()
                } else {
                    txxx_groups.entry(desc_nfc).or_default()
                };
                group.push((origin.clone(), description.clone(), values.clone(), f.status_flags));
            }
            (Some(id), ParsedFrameContent::Text { values, .. }) => {
                generic_text_groups
                    .entry(id.to_string())
                    .or_default()
                    .push(TextCandidate {
                        origin: origin.clone(),
                        raw_parts: values.clone(),
                        is_legacy_slash_source: false,
                        status_flags: f.status_flags,
                        read_only_payload: f.readonly_logical_payload.clone(),
                    });
            }
            (Some(id), ParsedFrameContent::Url { url }) => {
                url_groups
                    .entry(id.to_string())
                    .or_default()
                    .push((origin.clone(), url.clone(), f.status_flags));
            }
            (Some("WXXX"), ParsedFrameContent::UserUrl { description, url, .. }) => {
                let desc_nfc = decoded_description(&origin, description, decisions);
                wxxx_groups
                    .entry(desc_nfc)
                    .or_default()
                    .push((origin.clone(), description.clone(), url.clone(), f.status_flags));
            }
            (Some("SYLT"), ParsedFrameContent::SyncLyrics { language, description, .. }) => {
                let desc_nfc = decoded_description(&origin, description, decisions);
                sylt_groups
                    .entry((language.to_ascii_lowercase(), desc_nfc))
                    .or_default()
                    .push((origin.clone(), *f));
            }
            (Some("UFID"), ParsedFrameContent::Ufid { owner, .. }) => {
                ufid_groups
                    .entry(owner.clone())
                    .or_default()
                    .push((origin.clone(), *f));
            }
            (Some("PRIV"), ParsedFrameContent::Priv { owner, .. }) => {
                priv_groups
                    .entry(owner.clone())
                    .or_default()
                    .push((origin.clone(), *f));
            }
            (Some("POPM"), ParsedFrameContent::Popm { email, .. }) => {
                popm_groups
                    .entry(email.clone())
                    .or_default()
                    .push((origin.clone(), *f));
            }
            (Some("GEOB"), ParsedFrameContent::Geob { description_key, .. }) => {
                let k = description_key.clone().unwrap_or_default();
                geob_groups
                    .entry(to_nfc(&k))
                    .or_default()
                    .push((origin.clone(), *f));
            }
            (Some(id @ ("TIPL" | "TMCL" | "IPLS")), ParsedFrameContent::InvolvedPeople { .. }) => {
                let target = if id == "IPLS" { "TIPL" } else { id };
                tipl_groups
                    .entry(target.to_string())
                    .or_default()
                    .push((origin.clone(), *f));
            }
            (Some("PCNT"), ParsedFrameContent::Pcnt { .. }) => {
                pcnt_group.push((origin.clone(), *f));
            }
            (Some("MCDI"), ParsedFrameContent::Mcdi { .. }) => {
                mcdi_group.push((origin.clone(), *f));
            }
            _ => {
                other_single_frames.push((origin.clone(), *f));
            }
        }
    }

    // Add ID3v1 comment if present
    if let Some(ref v1) = scanned.id3v1 {
        if !v1.is_reliably_empty {
            let v1_kind = if v1.is_v1_1 {
                SourceKind::Id3v1_1
            } else {
                SourceKind::Id3v1
            };
            if let Some(c) = v1.comment.as_ref().filter(|field| !field.has_internal_nul()) {
                let empty_desc = RawTextComponent::decode(3, &[]);
                let text_comp = RawTextComponent::decode(0, &c.raw_bytes);
                comm_groups
                    .entry(("und".to_string(), String::new()))
                    .or_default()
                    .push(LangTextSource {
                        origin: SourceOrigin {
                            kind: v1_kind,
                            block_offset: v1.offset,
                            frame_index: 5,
                            frame_id: "Comment".into(),
                        },
                        description: empty_desc,
                        text: text_comp,
                        language: "und".into(), flags: FrameStatusFlags::default(), readonly: None,
                    });
            }
        }
    }

    // --- 3a. Genres (TCON + ID3v1 genre) ---
    build_genre_extra(
        &genre_v2_cands,
        scanned.id3v1.as_ref(),
        &mut list_views,
        edits,
        decisions,
        &mut pending_encodings,
        &mut conflicts,
        &mut auto_notes,
        &mut decision_items,
        &mut extras,
    );

    // --- 3b. Composers (TCOM) ---
    composer_cands.sort_by_key(|c| c.origin.priority_key());
    build_composer_extra(
        &composer_cands,
        &mut list_views,
        edits,
        decisions,
        other_blocks_removed,
        &mut pending_encodings,
        &mut conflicts,
        &mut auto_notes,
        &mut decision_items,
        &mut extras,
    );

    for key in decisions.slash_splits.keys() {
        if !list_views.get(key).is_some_and(|view| view.split_applied) {
            decision_items.push(DecisionItem {
                id: format!("reload_split:{key}"),
                category: DecisionCategory::ReloadMismatch,
                label: format!("Разделение по «/» · {key}"),
                reason: "Источник или чтение строки изменились – проверьте актуальные части или отбросьте разделение и правки его частей".into(),
            });
        }
    }

    // --- 3c. Comments (COMM) ---
    let mut handled_comm_keys: HashSet<String> = HashSet::new();
    for ((lang, desc_key), mut group) in comm_groups {
        handled_comm_keys.insert(format!("COMM:{lang}:{desc_key}"));
        group.sort_by_key(|item| item.origin.priority_key());
        build_lang_text_extra(
            "COMM",
            &lang,
            &desc_key,
            &group,
            edits,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }
    // User-added brand-new ordinary COMM entries not present in source
    for (k, ed) in &edits.extra_edits {
        if let Some(rest) = k.strip_prefix("COMM:") {
            if !handled_comm_keys.contains(k) {
                if let Some((lang, desc)) = rest.split_once(':') {
                    if desc.is_empty() {
                        if let FieldEdit::Set(ExtraEditValue::CommentText(txt)) = ed {
                            let norm = to_nfc(txt);
                            if !norm.is_empty() {
                                let fp = sha256_hex(norm.as_bytes());
                                let included = decisions
                                    .extra_transfer
                                    .get(k)
                                    .filter(|(s, _)| s == &fp)
                                    .map(|(_, inc)| *inc)
                                    .unwrap_or(true);
                                extras.push(ExtraItem {
                                    id: format!("extra:{k}"),
                                    logical_key: k.clone(),
                                    content_fingerprint: fp,
                                    category: ExtraCategory::CommentsAndLyrics,
                                    display_name: format!("Комментарий ({lang})"),
                                    technical_id: format!("COMM ({lang})"),
                                    source_label: "Вручную".into(),
                                    original_value: "–".into(),
                                    result_value: if included { norm.clone() } else { "Исключён".into() },
                                    language: Some(lang.to_string()),
                                    description: Some(String::new()),
                                    editable_kind: Some(ExtraEditableKind::OrdinaryComment),
                                    editable_values: Some(vec![norm.clone()]),
                                    unknown_genre_codes: vec![],
                                    transferable: true,
                                    included,
                                    requires_explicit_exclusion: false,
                                    explicitly_excluded: !included,
                                    read_only: false,
                                    accounting: if included {
                                        AccountingStatus::ReplacedByManual
                                    } else {
                                        AccountingStatus::ExplicitlyExcluded
                                    },
                                    issue_reason: None,
                                    slash_split_preview: None,
                                    slash_split_source_sha: None,
                                    picture_type: None,
                                    picture_mime: None,
                                    picture_blob: None,
                                    source_order: None,
                                    emission: if included {
                                        ExtraEmission::LangText {
                                            id: "COMM".into(),
                                            language: lang.to_string(),
                                            description: String::new(),
                                            text: norm,
                                            status_flags: FrameStatusFlags::default(),
                                        }
                                    } else {
                                        ExtraEmission::None
                                    },
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // --- 3d. Unsync Lyrics (USLT) ---
    let mut handled_uslt_keys: HashSet<String> = HashSet::new();
    for ((lang, desc_key), mut group) in uslt_groups {
        handled_uslt_keys.insert(format!("USLT:{lang}:{desc_key}"));
        group.sort_by_key(|item| item.origin.priority_key());
        build_lang_text_extra(
            "USLT",
            &lang,
            &desc_key,
            &group,
            edits,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }
    // User-added brand-new ordinary USLT entries not present in source
    for (k, ed) in &edits.extra_edits {
        if let Some(rest) = k.strip_prefix("USLT:") {
            if !handled_uslt_keys.contains(k) {
                if let Some((lang, desc)) = rest.split_once(':') {
                    if desc.is_empty() {
                        if let FieldEdit::Set(ExtraEditValue::LyricsText(txt)) = ed {
                            let norm = to_nfc(txt);
                            if !norm.is_empty() {
                                let fp = sha256_hex(norm.as_bytes());
                                let included = decisions
                                    .extra_transfer
                                    .get(k)
                                    .filter(|(s, _)| s == &fp)
                                    .map(|(_, inc)| *inc)
                                    .unwrap_or(true);
                                extras.push(ExtraItem {
                                    id: format!("extra:{k}"),
                                    logical_key: k.clone(),
                                    content_fingerprint: fp,
                                    category: ExtraCategory::CommentsAndLyrics,
                                    display_name: format!("Текст песни ({lang})"),
                                    technical_id: format!("USLT ({lang})"),
                                    source_label: "Вручную".into(),
                                    original_value: "–".into(),
                                    result_value: if included { norm.clone() } else { "Исключён".into() },
                                    language: Some(lang.to_string()),
                                    description: Some(String::new()),
                                    editable_kind: Some(ExtraEditableKind::OrdinaryLyrics),
                                    editable_values: Some(vec![norm.clone()]),
                                    unknown_genre_codes: vec![],
                                    transferable: true,
                                    included,
                                    requires_explicit_exclusion: false,
                                    explicitly_excluded: !included,
                                    read_only: false,
                                    accounting: if included {
                                        AccountingStatus::ReplacedByManual
                                    } else {
                                        AccountingStatus::ExplicitlyExcluded
                                    },
                                    issue_reason: None,
                                    slash_split_preview: None,
                                    slash_split_source_sha: None,
                                    picture_type: None,
                                    picture_mime: None,
                                    picture_blob: None,
                                    source_order: None,
                                    emission: if included {
                                        ExtraEmission::LangText {
                                            id: "USLT".into(),
                                            language: lang.to_string(),
                                            description: String::new(),
                                            text: norm,
                                            status_flags: FrameStatusFlags::default(),
                                        }
                                    } else {
                                        ExtraEmission::None
                                    },
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // --- 3e. ReplayGain (ID3v2 TXXX + APEv2) ---
    let mut ape_rg_map: BTreeMap<String, Vec<(SourceOrigin, String)>> = BTreeMap::new();
    for ape in &scanned.apev2_blocks {
        for (idx, item) in ape.replaygain_items.iter().enumerate() {
            ape_rg_map
                .entry(item.canonical_key.clone())
                .or_default()
                .push((
                    SourceOrigin {
                        kind: SourceKind::ApeV2,
                        block_offset: ape.offset,
                        frame_index: idx,
                        frame_id: item.original_key.clone(),
                    },
                    item.value.clone(),
                ));
        }
    }
    let has_replaygain_from_ape = !ape_rg_map.is_empty();
    let all_rg_keys: HashSet<String> = replaygain_v2_map
        .keys()
        .chain(ape_rg_map.keys())
        .cloned()
        .collect();
    let mut sorted_rg_keys: Vec<String> = all_rg_keys.into_iter().collect();
    sorted_rg_keys.sort();
    for rg_key in sorted_rg_keys {
        build_replaygain_extra(
            &rg_key,
            replaygain_v2_map.get(&rg_key),
            ape_rg_map.get(&rg_key),
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }

    // --- 3f. Other TXXX ---
    for (desc_key, mut group) in txxx_groups {
        group.sort_by_key(|(o, _, _, _)| o.priority_key());
        build_txxx_extra(
            &desc_key,
            &group,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }

    // --- 3g. Other T* / GRP1 (TIT1, TIT3, TSSE, TLAN, TMED, TOAL, TDOR, TCMP, GRP1, etc.) ---
    for (frame_id, mut group) in generic_text_groups {
        group.sort_by_key(|c| c.origin.priority_key());
        build_generic_text_extra(
            &frame_id,
            &group,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }

    // --- 3h. URL frames (W* & WXXX) ---
    for (frame_id, mut group) in url_groups {
        group.sort_by_key(|(o, _, _)| o.priority_key());
        build_url_extra(&frame_id, &group, decisions, &mut conflicts, &mut auto_notes, &mut decision_items, &mut extras);
    }
    for (desc_key, mut group) in wxxx_groups {
        group.sort_by_key(|(o, _, _, _)| o.priority_key());
        build_wxxx_extra(
            &desc_key,
            &group,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }

    // --- 3i. SYLT ---
    for ((lang, desc_key), mut group) in sylt_groups {
        group.sort_by_key(|(o, _)| o.priority_key());
        build_sylt_extra(
            &lang,
            &desc_key,
            &group,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }

    // --- 3j. TIPL / TMCL ---
    for (target_id, mut group) in tipl_groups {
        group.sort_by_key(|(o, _)| o.priority_key());
        build_tipl_extra(
            &target_id,
            &group,
            decisions,
            &mut pending_encodings,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }

    // --- 3j2. Singleton binary frames: PCNT & MCDI (ID3v2.4 allows at most one each!) ---
    let mut mcdi_item_index: Option<usize> = None;
    if !pcnt_group.is_empty() {
        pcnt_group.sort_by_key(|(o, _)| o.priority_key());
        build_pcnt_extra(
            &pcnt_group,
            decisions,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
    }
    if !mcdi_group.is_empty() {
        mcdi_group.sort_by_key(|(o, _)| o.priority_key());
        let (_, idx_opt) = build_mcdi_extra(
            &mcdi_group,
            decisions,
            &mut conflicts,
            &mut auto_notes,
            &mut decision_items,
            &mut extras,
        );
        mcdi_item_index = idx_opt;
    }

    // --- 3k. UFID, PRIV, POPM, GEOB (keyed binary/opaque frames per T4/T6) ---
    for (owner, mut group) in ufid_groups {
        group.sort_by_key(|(o, _)| o.priority_key());
        build_keyed_opaque_extra("UFID", "Уникальный идентификатор (UFID)", &owner, &group, decisions, &mut conflicts, &mut auto_notes, &mut decision_items, &mut extras);
    }
    for (owner, mut group) in priv_groups {
        group.sort_by_key(|(o, _)| o.priority_key());
        build_keyed_opaque_extra("PRIV", "Приватные данные (PRIV)", &owner, &group, decisions, &mut conflicts, &mut auto_notes, &mut decision_items, &mut extras);
    }
    for (email, mut group) in popm_groups {
        group.sort_by_key(|(o, _)| o.priority_key());
        build_keyed_opaque_extra("POPM", "Рейтинг (POPM)", &email, &group, decisions, &mut conflicts, &mut auto_notes, &mut decision_items, &mut extras);
    }
    for (desc_key, mut group) in geob_groups {
        group.sort_by_key(|(o, _)| o.priority_key());
        build_keyed_opaque_extra("GEOB", "Вложенный объект (GEOB)", &desc_key, &group, decisions, &mut conflicts, &mut auto_notes, &mut decision_items, &mut extras);
    }

    // --- 3l. Other frames (OpaqueCompatible, AutoExcluded TSIZ, Dependent SEEK/ASPI/SIGN, Unsupported) ---
    let mut dependent_frames_raw: Vec<(SourceOrigin, &RawId3v2Frame)> = Vec::new();

    for (origin, f) in other_single_frames {
        match &f.content {
            ParsedFrameContent::AutoExcludedObsolete {
                reason,
                display_value,
            } => {
                extras.push(ExtraItem {
                    id: format!("autoexcl:{}:{}:{}", f.original_id, origin.block_offset, origin.frame_index),
                    logical_key: format!("AUTOEXCL:{}", f.original_id),
                    content_fingerprint: sha256_hex(display_value.as_bytes()),
                    category: ExtraCategory::AutoExcluded,
                    display_name: format!("Устаревший кадр {}", f.original_id),
                    technical_id: f.original_id.clone(),
                    source_label: origin.label(),
                    original_value: display_value.clone(),
                    result_value: "Не переносится".into(),
                    language: None,
                    description: None,
                    editable_kind: None,
                    editable_values: None,
                    unknown_genre_codes: vec![],
                    transferable: false,
                    included: false,
                    requires_explicit_exclusion: false,
                    explicitly_excluded: false,
                    read_only: true,
                    accounting: AccountingStatus::AutoExcluded,
                    issue_reason: Some(reason.clone()),
                    slash_split_preview: None,
                    slash_split_source_sha: None,
                    picture_type: None,
                    picture_mime: None,
                    picture_blob: None,
                    source_order: Some((origin.block_offset, origin.frame_index)),
                    emission: ExtraEmission::None,
                });
            }
            ParsedFrameContent::DependentFrame { .. } => {
                dependent_frames_raw.push((origin, f));
            }
            ParsedFrameContent::Unsupported { reason, raw_payload } => {
                let source_label = if matches!(f.original_id.as_str(), "COM" | "ULT" | "COMM" | "USLT" | "SLT" | "SYLT") {
                    format!("{} · блок на смещении {} · кадр {}", origin.label(), origin.block_offset, origin.frame_index + 1)
                } else {
                    origin.label()
                };
                let reason = if matches!(f.original_id.as_str(), "COM" | "ULT" | "COMM" | "USLT" | "SLT" | "SYLT") {
                    format!("{reason} – {source_label}")
                } else {
                    reason.clone()
                };
                let id = format!("unsup:{}:{}:{}", f.original_id, origin.block_offset, origin.frame_index);
                let fp = raw_payload
                    .as_ref()
                    .map(|b| b.sha256())
                    .unwrap_or_else(|| sha256_hex(reason.as_bytes()));
                let excluded = decisions.explicit_exclusions.get(&id).map(|s| s == &fp).unwrap_or(false);
                if !excluded {
                    decision_items.push(DecisionItem {
                        id: id.clone(),
                        category: DecisionCategory::UnsupportedOrDependent,
                        label: format!("Неподдерживаемый кадр {}", f.original_id),
                        reason: reason.clone(),
                    });
                }
                let size_txt = raw_payload
                    .as_ref()
                    .map(|b| format!("{} Б", b.logical_len()))
                    .unwrap_or_else(|| "–".into());
                extras.push(ExtraItem {
                    id,
                    logical_key: format!("UNSUP:{}:{}", f.original_id, origin.frame_index),
                    content_fingerprint: fp,
                    category: ExtraCategory::UnsupportedOrAlternative,
                    display_name: format!("Неподдерживаемый кадр {}", f.original_id),
                    technical_id: f.original_id.clone(),
                    source_label,
                    original_value: size_txt,
                    result_value: if excluded { "Исключён".into() } else { "Требует решения".into() },
                    language: None,
                    description: None,
                    editable_kind: None,
                    editable_values: None,
                    unknown_genre_codes: vec![],
                    transferable: false,
                    included: false,
                    requires_explicit_exclusion: true,
                    explicitly_excluded: excluded,
                    read_only: f.status_flags.read_only,
                    accounting: if excluded {
                        AccountingStatus::ExplicitlyExcluded
                    } else {
                        AccountingStatus::RequiresDecision
                    },
                    issue_reason: Some(reason.clone()),
                    slash_split_preview: None,
                    slash_split_source_sha: None,
                    picture_type: None,
                    picture_mime: None,
                    picture_blob: raw_payload.clone(),
                    source_order: Some((origin.block_offset, origin.frame_index)),
                    emission: ExtraEmission::None,
                });
            }
            ParsedFrameContent::OpaqueCompatible {
                raw_payload,
                exact_v24_header,
            } => {
                let tid = f.target_v24_id.clone().unwrap_or_else(|| f.original_id.clone());
                let id = format!("opaque:{}:{}:{}", tid, origin.block_offset, origin.frame_index);
                let lkey = format!("OPAQUE:{}:{}:{}", tid, origin.block_offset, origin.frame_index);
                let fp = raw_payload.sha256();
                let included = transfer_included(decisions, &lkey, &fp);
                extras.push(ExtraItem {
                    id,
                    logical_key: lkey,
                    content_fingerprint: fp,
                    category: ExtraCategory::OpaqueAndCustom,
                    display_name: friendly_frame_name(&tid),
                    technical_id: tid.clone(),
                    source_label: origin.label(),
                    original_value: format!("Непрозрачный кадр, {} Б", raw_payload.logical_len()),
                    result_value: if included {
                        if exact_v24_header.is_some() {
                            "Сохраняется побайтово".into()
                        } else {
                            "Пересборка заголовка v2.4 (данные без изменений)".into()
                        }
                    } else {
                        "Исключён".into()
                    },
                    language: None,
                    description: None,
                    editable_kind: None,
                    editable_values: None,
                    unknown_genre_codes: vec![],
                    transferable: true,
                    included,
                    requires_explicit_exclusion: false,
                    explicitly_excluded: !included,
                    read_only: f.status_flags.read_only,
                    accounting: if included {
                        AccountingStatus::Transferred
                    } else {
                        AccountingStatus::ExplicitlyExcluded
                    },
                    issue_reason: None,
                    slash_split_preview: None,
                    slash_split_source_sha: None,
                    picture_type: None,
                    picture_mime: None,
                    picture_blob: Some(raw_payload.clone()),
                    source_order: Some((origin.block_offset, origin.frame_index)),
                    emission: if included {
                        ExtraEmission::Opaque {
                            id: tid,
                            status_flags: f.status_flags,
                            payload: raw_payload.clone(),
                            exact_v24_header: *exact_v24_header,
                        }
                    } else {
                        ExtraEmission::None
                    },
                });
            }
            _ => {}
        }
    }

    // --- 3m. Unparsed ID3 data and alternative blocks (T2, T3 & T7) ---
    if let Some(v1) = &scanned.id3v1 {
        let version = if v1.is_v1_1 { "ID3v1.1" } else { "ID3v1" };
        for source in v1.text_fields().filter(|source| source.field.has_internal_nul()) {
            let fingerprint = &scanned.tag_regions_sha256;
            let id = format!("id3v1_field:{}:{}:{fingerprint}", source.offset, source.id);
            let excluded = decisions.explicit_exclusions.get(&id) == Some(fingerprint);
            let label = format!("{} ({version})", source.name);
            let len = source.field.raw_bytes.len();
            let reason = format!(
                "После внутреннего 0x00 есть данные. Исключение удалит исходное поле «{}» целиком ({len} Б без заполнения)",
                source.name,
            );
            if !excluded {
                decision_items.push(DecisionItem {
                    id: id.clone(),
                    category: DecisionCategory::UnsupportedOrDependent,
                    label: label.clone(),
                    reason: reason.clone(),
                });
            }
            extras.push(ExtraItem {
                id,
                logical_key: format!("ID3V1_FIELD:{}", source.id),
                content_fingerprint: fingerprint.clone(),
                category: ExtraCategory::UnsupportedOrAlternative,
                display_name: label,
                technical_id: version.into(),
                source_label: format!("Смещение {} · {} Б", source.offset, source.width),
                original_value: format!("Исходное поле ({len} Б без заполнения)"),
                result_value: if excluded { "Исключить исходное поле".into() } else { "Требует решения".into() },
                language: None,
                description: None,
                editable_kind: None,
                editable_values: None,
                unknown_genre_codes: vec![],
                transferable: false,
                included: false,
                requires_explicit_exclusion: true,
                explicitly_excluded: excluded,
                read_only: true,
                accounting: if excluded { AccountingStatus::ExplicitlyExcluded } else { AccountingStatus::RequiresDecision },
                issue_reason: Some(reason),
                slash_split_preview: None,
                slash_split_source_sha: None,
                picture_type: None,
                picture_mime: None,
                picture_blob: None,
                source_order: None,
                emission: ExtraEmission::None,
            });
        }
    }

    for block in &scanned.id3v2_blocks {
        let (Some(fingerprint), Some(issue)) = (
            &block.unparsed_extension_block_sha256,
            &block.structural_error_message,
        ) else {
            continue;
        };
        let version = block.version.label();
        let id = format!("id3_block:{}:{fingerprint}", block.offset);
        let excluded = decisions.explicit_exclusions.get(&id) == Some(fingerprint);
        let label = format!("Блок {version} с повреждённым или неподдерживаемым расширением");
        let reason = format!(
            "{issue}. При исключении будет удалён весь блок ({} Б)",
            block.total_len
        );
        if !excluded {
            decision_items.push(DecisionItem {
                id: id.clone(),
                category: DecisionCategory::UnsupportedOrDependent,
                label: label.clone(),
                reason: reason.clone(),
            });
        }
        extras.push(ExtraItem {
            id,
            logical_key: format!("ID3_BLOCK:{}", block.offset),
            content_fingerprint: fingerprint.clone(),
            category: ExtraCategory::UnsupportedOrAlternative,
            display_name: label,
            technical_id: format!("{version} ({} Б)", block.total_len),
            source_label: format!("{} · смещение {}", if block.is_trailing { "Хвост файла" } else { "Начало файла" }, block.offset),
            original_value: format!("Целый блок ({} Б)", block.total_len),
            result_value: if excluded { "Удалить блок".into() } else { "Требует решения".into() },
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: false,
            included: false,
            requires_explicit_exclusion: true,
            explicitly_excluded: excluded,
            read_only: true,
            accounting: if excluded { AccountingStatus::ExplicitlyExcluded } else { AccountingStatus::RequiresDecision },
            issue_reason: Some(reason),
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: None,
            emission: ExtraEmission::None,
        });
    }

    let mut has_ape_remainder = false;
    for (idx, ape) in scanned.apev2_blocks.iter().enumerate() {
        if ape.is_reliably_empty || ape.only_replaygain_and_structural {
            if ape.only_replaygain_and_structural {
                auto_notes.push(format!(
                    "Контейнер APEv2 ({} Б) содержит только ReplayGain и будет автоматически удалён после переноса",
                    ape.len
                ));
            }
            continue;
        }
        has_ape_remainder = true;
        let fp = ape.raw_sha256.clone();
        let id = format!("ape_rem:{}:{idx}:{fp}", ape.offset);
        let excluded = decisions
            .explicit_exclusions
            .get(&id)
            .map(|s| s == &fp)
            .unwrap_or(false);
        let reason = if let Some(ref pe) = ape.items_parse_error {
            format!("Неразобранный блок APEv2 ({} Б): {pe}. При исключении будет удалён весь блок", ape.len)
        } else {
            let names: Vec<&str> = ape.other_items.iter().take(4).map(|i| i.key.as_str()).collect();
            format!(
                "Остаток APEv2 ({} эл.: {}{}) не переносится в первой версии. Удалите остаток явно или пропустите файл.",
                ape.other_items.len(),
                names.join(", "),
                if ape.other_items.len() > 4 { "…" } else { "" }
            )
        };
        if !excluded {
            decision_items.push(DecisionItem {
                id: id.clone(),
                category: DecisionCategory::AlternativeBlock,
                label: "Остаток блока APEv2".into(),
                reason: reason.clone(),
            });
        }
        extras.push(ExtraItem {
            id,
            logical_key: format!("APE_REM:{}:{}", ape.offset, idx),
            content_fingerprint: fp,
            category: ExtraCategory::UnsupportedOrAlternative,
            display_name: "Остаток APEv2".into(),
            technical_id: format!("APEv2 ({} Б)", ape.len),
            source_label: format!("APEv2 @ {}", ape.offset),
            original_value: if ape.items_parse_error.is_some() {
                format!("Целый блок ({} Б)", ape.len)
            } else {
                format!("{} доп. полей ({} Б)", ape.other_items.len(), ape.len)
            },
            result_value: if excluded {
                "Удалить остаток APEv2".into()
            } else {
                "Требует решения".into()
            },
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: false,
            included: false,
            requires_explicit_exclusion: true,
            explicitly_excluded: excluded,
            read_only: true,
            accounting: if excluded {
                AccountingStatus::ExplicitlyExcluded
            } else {
                AccountingStatus::RequiresDecision
            },
            issue_reason: Some(reason),
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: None,
            emission: ExtraEmission::None,
        });
    }

    let has_lyrics3 = !scanned.lyrics3_blocks.is_empty();
    for (idx, l3) in scanned.lyrics3_blocks.iter().enumerate() {
        let ver_str = match l3.version {
            crate::tags::lyrics3::Lyrics3Version::V1 => "Lyrics3v1",
            crate::tags::lyrics3::Lyrics3Version::V2 => "Lyrics3v2",
        };
        let fp = l3.raw_sha256.clone();
        let id = format!("lyrics3:{}:{idx}:{fp}", l3.offset);
        let excluded = decisions
            .explicit_exclusions
            .get(&id)
            .map(|s| s == &fp)
            .unwrap_or(false);
        let reason = format!(
            "Блок {ver_str} ({} Б) не переносится автоматически в первой версии. Удалите его явно или пропустите файл.",
            l3.len
        );
        if !excluded {
            decision_items.push(DecisionItem {
                id: id.clone(),
                category: DecisionCategory::AlternativeBlock,
                label: format!("Блок {ver_str}"),
                reason: reason.clone(),
            });
        }
        extras.push(ExtraItem {
            id,
            logical_key: format!("LYRICS3:{}:{}", l3.offset, idx),
            content_fingerprint: fp,
            category: ExtraCategory::UnsupportedOrAlternative,
            display_name: format!("Блок {ver_str}"),
            technical_id: format!("{ver_str} ({} Б)", l3.len),
            source_label: format!("{ver_str} @ {}", l3.offset),
            original_value: format!("{} Б", l3.len),
            result_value: if excluded {
                format!("Удалить {ver_str}")
            } else {
                "Требует решения".into()
            },
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: false,
            included: false,
            requires_explicit_exclusion: true,
            explicitly_excluded: excluded,
            read_only: true,
            accounting: if excluded {
                AccountingStatus::ExplicitlyExcluded
            } else {
                AccountingStatus::RequiresDecision
            },
            issue_reason: Some(reason),
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: None,
            emission: ExtraEmission::None,
        });
    }

    // ========================================================================
    // 4. Pictures: Front cover (type 3) + Other pictures (type != 3) & T6 constraints
    // ========================================================================
    let (mut front_cover, front_cover_win_pos) = resolve_pictures(
        &front_pic_cands,
        &other_pic_cands,
        &edits.front_cover,
        decisions,
        &mut pending_encodings,
        &mut conflicts,
        &mut auto_notes,
        &mut decision_items,
        &mut extras,
    );
    let front_modified = edits.front_cover.is_changed();
    let (checked_flags, checked_position) = if front_modified && front_pic_cands.iter().any(|c| c.status_flags.read_only) {
        let mut review = SourceReview::default();
        let (cover, position) = resolve_pictures(
            &front_pic_cands, &[], &FieldEdit::Unchanged, decisions, &mut review.encodings,
            &mut review.conflicts, &mut review.notes, &mut review.issues, &mut vec![],
        );
        review.for_edit((cover.map(|cover| cover.status_flags).unwrap_or_default(), position), &mut conflicts, &mut decision_items)
    } else {
        (front_cover.as_ref().map(|cover| cover.status_flags).unwrap_or_default(), front_cover_win_pos)
    };
    basic_flag_checks.push(("APIC_FRONT", "Передняя обложка", checked_flags, front_modified, checked_position));

    if let Some(ref fc) = front_cover {
        if let Some(ref blob) = fc.blob {
            output_frames.push(OutputFrame::Picture {
                mime_type: fc.mime_type.clone(),
                picture_type: 3,
                description: fc.description.clone(),
                data: blob.clone(),
                status_flags: fc.status_flags,
            });
        }
    }

    let extra_by_key: HashMap<_, _> = extras.iter()
        .map(|item| (item.logical_key.as_str(), item))
        .collect();
    for block in &scanned.id3v2_blocks {
        for frame in &block.frames {
            let origin = source_origin_for_frame(block, frame);
            let Some((key, description)) = keyed_description(&origin, &frame.content, decisions) else { continue };
            let item = extra_by_key.get(key.as_str()).copied().or_else(|| {
                // Only incomparable APIC flags can produce separate switches for one identity.
                matches!(frame.content, ParsedFrameContent::Picture { .. }).then(|| {
                    extras.iter().find(|item| item.source_order == Some((block.offset, frame.frame_index)))
                }).flatten()
            });
            if (key == "APIC_FRONT" && edits.front_cover.is_changed())
                || item.is_some_and(|item| !item.included)
                || replaced_by_text_edit(frame.target_v24_id.as_deref().unwrap_or(""), &frame.content, edits)
                || invalid_unicode_component(&frame.content).is_some()
                || unrepresentable_list_end(&frame.content).is_some()
            {
                continue;
            }
            if description.needs_encoding_confirm {
                let label = format!("Описание {}", frame.original_id);
                check_component_encoding(
                    &frame.original_id, &label, &origin, 0, description, decisions,
                    &mut pending_encodings, &mut decision_items,
                );
            }
            // The selected record validates its values in its builder. If an
            // apparent copy is about to disappear in the same group, validate
            // its provisional values before treating the two readings as equal.
            let Some(winner) = item.and_then(|item| item.source_order)
                .filter(|pos| *pos != (block.offset, frame.frame_index))
                .and_then(|pos| raw_frame_by_pos.get(&pos))
            else { continue };
            if !same_keyed_value(frame, winner, decisions) {
                continue;
            }
            let mut confirm = |idx, part: &RawTextComponent| {
                if part.needs_encoding_confirm {
                    check_component_encoding(
                        &frame.original_id, &frame.original_id, &origin, idx, part, decisions,
                        &mut pending_encodings, &mut decision_items,
                    );
                }
            };
            match &frame.content {
                ParsedFrameContent::UserText { values, .. } => {
                    for (i, part) in values.iter().enumerate() {
                        confirm(i + 1, part);
                    }
                }
                ParsedFrameContent::Comment { text, .. } | ParsedFrameContent::UnsyncLyrics { text, .. } => confirm(1, text),
                ParsedFrameContent::SyncLyrics { fragments, .. } => {
                    for (i, fragment) in fragments.iter().enumerate() {
                        confirm(i + 1, &fragment.text);
                    }
                }
                _ => {}
            }
        }
    }

    // Track basic fields & front cover explicitly excluded (or forbidden due to read-only) so their
    // output frames are genuinely omitted and never overwritten!
    let frame_decisions = FrameDecisions {
        tags_sha256: &scanned.tag_regions_sha256,
        frames: &raw_frame_by_pos,
        decisions,
    };
    let mut excluded_basic_fids: HashSet<&'static str> = HashSet::new();

    // Universal T4 read-only logical-payload control for basic fields & front cover (Task 03 §2.3):
    // - If untouched AND source frame is already P4-compatible UTF-8/binary -> upgrade output frame to
    //   `VerbatimReadOnly` preserving exact logical payload (incl. trailing NUL) & status flags!
    // - If edited, slash-split, OR incompatible with P4 UTF-8 (e.g. v2.3 UTF-16/Latin-1, TYER->TDRC) ->
    //   NEVER emit a modified/transcoded payload and NEVER strip read-only; require explicit exclusion
    //   (or revert edit / skip file)!
    for (fid, label, sf, was_modified, win_pos) in &basic_flag_checks {
        if !sf.read_only {
            continue;
        }
        let mut can_preserve_verbatim: Option<&RawId3v2Frame> = None;
        if !*was_modified && !edits.list_edits.contains_key(*fid) {
            if let Some(pos) = win_pos {
                if let Some(raw_f) = raw_frame_by_pos.get(pos).copied() {
                    if is_readonly_frame_p4_compatible(raw_f) {
                        can_preserve_verbatim = Some(raw_f);
                    }
                }
            }
        }
        if let Some(raw_f) = can_preserve_verbatim {
            if let Some(ro_blob) = raw_f.readonly_logical_payload.clone() {
                let target_of_id = if *fid == "APIC_FRONT" { "APIC" } else { *fid };
                for of in &mut output_frames {
                    let is_match = match of {
                        OutputFrame::Text { id, .. } => id == target_of_id,
                        OutputFrame::Picture {
                            picture_type: 3, ..
                        } => *fid == "APIC_FRONT",
                        _ => false,
                    };
                    if is_match {
                        *of = OutputFrame::VerbatimReadOnly {
                            id: raw_f.original_id.clone(),
                            status_flags: raw_f.status_flags,
                            payload: ro_blob,
                            exact_v24_header: raw_f.exact_v24_header,
                        };
                        break;
                    }
                }
            }
            continue;
        }

        // Cannot preserve exact logical payload (user edit, slash split, or legacy encoding/format != P4)!
        let ro_id = format!("readonly:{fid}");
        let ro_fp = frame_decisions.fingerprint(&ro_id, *win_pos, (*was_modified, sf.to_v24_byte()));
        let excluded = decisions
            .explicit_exclusions
            .get(&ro_id)
            .map(|s| s == &ro_fp)
            .unwrap_or(false);
        // NEVER emit a modified or transcoded value over a read-only frame!
        excluded_basic_fids.insert(*fid);
        let reason = if *was_modified {
            format!(
                "Кадр {fid} ({label}) помечен флагом read-only – правка содержимого запрещена; оставьте исходное значение, исключите кадр или пропустите файл"
            )
        } else {
            format!(
                "Кадр {fid} ({label}) помечен флагом read-only, а перенос в ID3v2.4 + UTF-8 изменил бы его байты – исключите кадр или пропустите файл"
            )
        };
        if !excluded {
            decision_items.push(DecisionItem {
                id: ro_id.clone(),
                category: DecisionCategory::UnsupportedOrDependent,
                label: format!("{label} (только чтение)"),
                reason: reason.clone(),
            });
        }
        extras.push(ExtraItem {
            id: ro_id,
            logical_key: format!("READONLY:{fid}"),
            content_fingerprint: ro_fp,
            category: ExtraCategory::UnsupportedOrAlternative,
            display_name: format!("{label} (read-only)"),
            technical_id: fid.to_string(),
            source_label: frame_decisions.label(*win_pos, "Флаг статуса ID3v2"),
            original_value: "Только чтение (read-only)".into(),
            result_value: if excluded {
                "Исключён из итогового тега".into()
            } else {
                "Требует решения".into()
            },
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: false,
            included: false,
            requires_explicit_exclusion: true,
            explicitly_excluded: excluded,
            read_only: true,
            accounting: if excluded {
                AccountingStatus::ExplicitlyExcluded
            } else {
                AccountingStatus::RequiresDecision
            },
            issue_reason: Some(reason),
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: *win_pos,
            emission: ExtraEmission::None,
        });
    }

    // Universal T4 read-only logical-payload control for ALL extra items (TCON, TCOM, COMM, USLT,
    // TSSE, TXXX, W*, WXXX, SYLT, TIPL, TMCL, non-front APIC, etc.)!
    for item in &mut extras {
        if !item.read_only
            || matches!(
                item.category,
                ExtraCategory::AutoExcluded | ExtraCategory::UnsupportedOrAlternative
            )
        {
            continue;
        }
        let was_edited = edits
            .extra_edits
            .get(&item.logical_key)
            .map(|e| e.is_changed())
            .unwrap_or(false)
            || edits.list_edits.contains_key(&item.logical_key)
            || (item.logical_key == "TCOM" && item.accounting == AccountingStatus::ReplacedByManual);

        if !was_edited {
            if !item.included {
                // Explicitly excluded by user checkbox (`extra_transfer == false`) – allowed!
                continue;
            }
            if matches!(
                item.emission,
                ExtraEmission::Opaque { .. } | ExtraEmission::VerbatimReadOnly { .. }
            ) {
                // Already emitted with exact logical payload & preserved status flags!
                continue;
            }
            if let Some(pos) = item.source_order {
                if let Some(raw_f) = raw_frame_by_pos.get(&pos).copied() {
                    if is_readonly_frame_p4_compatible(raw_f) {
                        if let Some(ro_blob) = raw_f.readonly_logical_payload.clone() {
                            item.emission = ExtraEmission::VerbatimReadOnly {
                                id: raw_f.original_id.clone(),
                                status_flags: raw_f.status_flags,
                                payload: ro_blob,
                                exact_v24_header: raw_f.exact_v24_header,
                            };
                            continue;
                        }
                    }
                }
            }
        }

        // Either modified by edit/slash-split OR incompatible with P4 UTF-8 -> block & require explicit exclusion!
        let ro_id = format!("readonly:extra:{}", item.logical_key);
        let ro_fp = frame_decisions.fingerprint(
            &ro_id, item.source_order, (was_edited, &item.content_fingerprint),
        );
        let reason = if was_edited {
            format!(
                "Кадр {} ({}) помечен флагом read-only – правка содержимого запрещена; оставьте исходное значение, исключите кадр или пропустите файл",
                item.technical_id, item.display_name
            )
        } else {
            format!(
                "Кадр {} ({}) помечен флагом read-only, а перенос в ID3v2.4 + UTF-8 изменил бы его байты – исключите кадр или пропустите файл",
                item.technical_id, item.display_name
            )
        };
        let label = format!("{} (только чтение)", item.display_name);
        apply_frame_exclusion(item, ro_id, ro_fp, label, reason, &frame_decisions, &mut decision_items);
    }

    // ========================================================================
    // 6. Check whether the file is already P0/P4 unchanged BEFORE evaluating
    //    rebuild-only dependent frame constraints (T1: SEEK/ASPI/SIGN & flags!)
    // ========================================================================
    let has_user_edits = edits.has_any();
    let any_extra_excluded_by_user = extras
        .iter()
        .any(|e| e.transferable && !e.included);
    let any_blocking_conflict = conflicts.iter().any(|c| c.blocking);
    let any_decision_changing_content = any_extra_excluded_by_user
        || any_blocking_conflict
        || !decisions.conflicts.is_empty()
        || !decisions.picture_selections.is_empty()
        || !decisions.slash_splits.is_empty()
        || !decisions.explicit_exclusions.is_empty();

    let unchanged_except_date = !edits.has_non_date_edits()
        && !any_decision_changing_content
        && (source_strictly_p0 || source_strictly_p4)
        && input_errors.is_empty()
        && decision_items.is_empty()
        && unsupported_reasons.is_empty()
        && !has_ambiguous_boundary;

    // Now evaluate rebuild-only rules (T4):
    // - SEEK / ASPI / SIGN cannot be blindly copied on rebuild!
    // - tag_alter_preservation == 1 on any included frame during rebuild!
    // - file_alter_preservation == 1 when bytes outside its containing ID3v2 block change!
    let mut date = dates::resolve(
        scanned, edits, decisions, &raw_frame_by_pos, !unchanged_except_date, other_blocks_removed,
    );
    let is_already_compliant_unchanged = unchanged_except_date
        && (!(edits.year.is_changed() || edits.year_keep_only) || date.same_source_date)
        && date.source_review.issues.is_empty()
        && date.source_review.conflicts.iter().all(|conflict| !conflict.blocking)
        && date.errors.is_empty();
    if let Some(frame) = date.add_output(edits.year.is_changed(), &raw_frame_by_pos, &mut extras, &mut decision_items) {
        output_frames.insert(date_output_index, frame);
    }
    let is_already_compliant_unchanged = is_already_compliant_unchanged && decision_items.is_empty();
    pending_encodings.append(&mut date.source_review.encodings);
    conflicts.append(&mut date.source_review.conflicts);
    auto_notes.append(&mut date.source_review.notes);
    input_errors.append(&mut date.errors);
    decision_items.append(&mut date.source_review.issues);

    for (origin, f) in dependent_frames_raw {
        let tid = f.target_v24_id.clone().unwrap_or_else(|| f.original_id.clone());
        let (raw_payload, reason) = match &f.content {
            ParsedFrameContent::DependentFrame {
                raw_payload,
                reason,
                ..
            } => (raw_payload.clone(), reason.clone()),
            _ => continue,
        };
        let id = format!("depframe:{}:{}:{}", tid, origin.block_offset, origin.frame_index);
        let fp = raw_payload.sha256();
        let excluded = decisions
            .explicit_exclusions
            .get(&id)
            .map(|s| s == &fp)
            .unwrap_or(false);

        if is_already_compliant_unchanged {
            // T1: untouched in unchanged P4 – NO decision required!
            extras.push(ExtraItem {
                id,
                logical_key: format!("DEP:{}:{}", tid, origin.frame_index),
                content_fingerprint: fp,
                category: ExtraCategory::OpaqueAndCustom,
                display_name: format!("Зависимый кадр {tid}"),
                technical_id: tid,
                source_label: origin.label(),
                original_value: format!("{} Б (сохраняется без перезаписи)", raw_payload.logical_len()),
                result_value: "Без изменений".into(),
                language: None,
                description: None,
                editable_kind: None,
                editable_values: None,
                unknown_genre_codes: vec![],
                transferable: false,
                included: true,
                requires_explicit_exclusion: false,
                explicitly_excluded: false,
                read_only: true,
                accounting: AccountingStatus::Transferred,
                issue_reason: None,
                slash_split_preview: None,
                slash_split_source_sha: None,
                picture_type: None,
                picture_mime: None,
                picture_blob: Some(raw_payload),
                source_order: Some((origin.block_offset, origin.frame_index)),
                emission: ExtraEmission::None,
            });
        } else {
            if !excluded {
                decision_items.push(DecisionItem {
                    id: id.clone(),
                    category: DecisionCategory::UnsupportedOrDependent,
                    label: format!("Зависимый кадр {tid}"),
                    reason: reason.clone(),
                });
            }
            extras.push(ExtraItem {
                id,
                logical_key: format!("DEP:{}:{}", tid, origin.frame_index),
                content_fingerprint: fp,
                category: ExtraCategory::UnsupportedOrAlternative,
                display_name: format!("Зависимый кадр {tid}"),
                technical_id: tid,
                source_label: origin.label(),
                original_value: format!("{} Б", raw_payload.logical_len()),
                result_value: if excluded {
                    "Исключён".into()
                } else {
                    "Требует решения при пересборке".into()
                },
                language: None,
                description: None,
                editable_kind: None,
                editable_values: None,
                unknown_genre_codes: vec![],
                transferable: false,
                included: false,
                requires_explicit_exclusion: true,
                explicitly_excluded: excluded,
                read_only: true,
                accounting: if excluded {
                    AccountingStatus::ExplicitlyExcluded
                } else {
                    AccountingStatus::RequiresDecision
                },
                issue_reason: Some(reason),
                slash_split_preview: None,
                slash_split_source_sha: None,
                picture_type: None,
                picture_mime: None,
                picture_blob: Some(raw_payload),
                source_order: Some((origin.block_offset, origin.frame_index)),
                emission: ExtraEmission::None,
            });
        }
    }

    // Check status flag constraints (`tag_alter_preservation=1` and `file_alter_preservation=1`) on rebuild (T4!)
    // Applies to BOTH basic fields / front cover AND additional metadata frames!
    // Explicit exclusion GENUINELY removes the frame from output_frames (never silently keeping it!).
    if !is_already_compliant_unchanged {
        for (fid, label, sf, was_edited, position) in &basic_flag_checks {
            // If already excluded (e.g. read-only) or edited/cleared by user (old source frame replaced/dropped),
            // there is no unedited source frame with tag-alter/file-alter being carried forward!
            if *was_edited || excluded_basic_fids.contains(*fid) {
                continue;
            }
            let frame_present = output_frames.iter().any(|of| match of {
                OutputFrame::Text { id, .. } => id == *fid,
                OutputFrame::Picture { picture_type: 3, .. } => *fid == "APIC_FRONT",
                OutputFrame::VerbatimReadOnly { id, .. } => {
                    if *fid == "APIC_FRONT" {
                        id == "APIC"
                    } else {
                        id == *fid
                    }
                }
                _ => false,
            });
            if !frame_present {
                continue;
            }
            let restriction = match transfer_restriction(*sf, other_blocks_removed) {
                Some(TransferRestriction::TagAlter) => Some(("flag_tap", "FLAG_TAP", "tag-alter",
                    format!("Кадр {fid} ({label}) имеет флаг tag-alter-preservation=1 – при пересборке тега его нужно явно исключить или пропустить файл"))),
                Some(TransferRestriction::FileAlter) => Some(("flag_fap", "FLAG_FAP", "file-alter",
                    format!("Кадр {fid} ({label}) имеет флаг file-alter-preservation=1, а вне его ID3v2-блока удаляются другие теги – исключите кадр или пропустите файл"))),
                None => None,
            };
            let Some((prefix, key, flag, reason)) = restriction else { continue };
            let id = format!("{prefix}:basic:{fid}");
            let fp = frame_decisions.fingerprint(&id, *position, sf.to_v24_byte());
            let excluded = decisions.explicit_exclusions.get(&id) == Some(&fp);
            if excluded {
                excluded_basic_fids.insert(*fid);
            }
            let mut item = ExtraItem {
                id: id.clone(),
                logical_key: format!("{key}:{fid}"),
                content_fingerprint: fp.clone(),
                category: ExtraCategory::UnsupportedOrAlternative,
                display_name: format!("{label} ({flag})"),
                technical_id: fid.to_string(),
                source_label: "Флаг статуса ID3v2".into(),
                original_value: format!("{flag}-preservation=1"),
                result_value: String::new(),
                language: None,
                description: None,
                editable_kind: None,
                editable_values: None,
                unknown_genre_codes: vec![],
                transferable: false,
                included: false,
                requires_explicit_exclusion: true,
                explicitly_excluded: false,
                read_only: sf.read_only,
                accounting: AccountingStatus::RequiresDecision,
                issue_reason: None,
                slash_split_preview: None,
                slash_split_source_sha: None,
                picture_type: None,
                picture_mime: None,
                picture_blob: None,
                source_order: *position,
                emission: ExtraEmission::None,
            };
            let label = item.display_name.clone();
            apply_frame_exclusion(&mut item, id, fp, label, reason, &frame_decisions, &mut decision_items);
            extras.push(item);
        }

        // Apply all basic-field & front-cover exclusions to output_frames and AnalyzedFile!
        if !excluded_basic_fids.is_empty() {
            output_frames.retain(|of| match of {
                OutputFrame::Text { id, .. } => !excluded_basic_fids.contains(id.as_str()),
                OutputFrame::Picture {
                    picture_type: 3, ..
                } => !excluded_basic_fids.contains("APIC_FRONT"),
                OutputFrame::VerbatimReadOnly { id, .. } => {
                    if id == "APIC" {
                        !excluded_basic_fids.contains("APIC_FRONT")
                    } else {
                        !excluded_basic_fids.contains(id.as_str())
                    }
                }
                _ => true,
            });
            if excluded_basic_fids.contains("TIT2") {
                title = None;
                title_values.clear();
            }
            if excluded_basic_fids.contains("TPE1") {
                artists.clear();
                if let Some(view) = list_views.get_mut("TPE1") {
                    view.ids.clear();
                }
            }
            if excluded_basic_fids.contains("TALB") {
                album = None;
                album_values.clear();
            }
            if excluded_basic_fids.contains("TRCK") {
                track_display = None;
                effective_track = None;

            }
            if excluded_basic_fids.contains("TPOS") {
                disc_display = None;
                effective_disc = None;
            }
            if excluded_basic_fids.contains("APIC_FRONT") {
                front_cover = None;
            }
        }

        for item in &mut extras {
            if !item.included {
                continue;
            }
            let sf = match &item.emission {
                ExtraEmission::Text { status_flags, .. }
                | ExtraEmission::UserText { status_flags, .. }
                | ExtraEmission::Url { status_flags, .. }
                | ExtraEmission::UserUrl { status_flags, .. }
                | ExtraEmission::LangText { status_flags, .. }
                | ExtraEmission::SyncLyrics { status_flags, .. }
                | ExtraEmission::Picture { status_flags, .. }
                | ExtraEmission::InvolvedPeople { status_flags, .. }
                | ExtraEmission::Opaque { status_flags, .. }
                | ExtraEmission::VerbatimReadOnly { status_flags, .. } => *status_flags,
                ExtraEmission::None => FrameStatusFlags::default(),
            };
            let restriction = match transfer_restriction(sf, other_blocks_removed) {
                Some(TransferRestriction::TagAlter) => Some(("flag_tap", format!(
                    "Кадр {} имеет флаг tag-alter-preservation=1 – при изменении тега исключите кадр или пропустите файл",
                    item.technical_id
                ))),
                Some(TransferRestriction::FileAlter) => Some(("flag_fap", format!(
                    "Кадр {} имеет флаг file-alter-preservation=1, а вне его ID3v2-блока удаляются другие теги",
                    item.technical_id
                ))),
                None => None,
            };
            if let Some((prefix, reason)) = restriction {
                let id = format!("{prefix}:{}", item.id);
                let fp = frame_decisions.fingerprint(&id, item.source_order, &item.content_fingerprint);
                let label = item.display_name.clone();
                apply_frame_exclusion(item, id, fp, label, reason, &frame_decisions, &mut decision_items);
            }
        }
    }

    if let Some(index) = mcdi_item_index
        && extras[index].included
        && !effective_track.as_ref().is_some_and(TrackDiscNumber::is_valid)
    {
        let reason = "Кадр MCDI требует допустимого номера трека (TRCK) – укажите его или исключите MCDI".to_string();
        extras[index].accounting = AccountingStatus::RequiresDecision;
        extras[index].issue_reason = Some(reason.clone());
        decision_items.push(DecisionItem {
            id: "dep:mcdi_trck".into(),
            category: DecisionCategory::UnsupportedOrDependent,
            label: "Зависимость MCDI → TRCK".into(),
            reason,
        });
    }
    let excluded_sources: HashSet<_> = extras.iter().filter(|item| item.explicitly_excluded)
        .filter_map(|item| item.source_order).collect();
    if !excluded_sources.is_empty() {
        let mut removed_items = HashSet::new();
        pending_encodings.retain(|item| {
            let mut parts = item.id.split(':').skip(3);
            let position = parts.next().and_then(|block| block.parse().ok())
                .zip(parts.next().and_then(|index| index.parse().ok()));
            let keep = !position.is_some_and(|pos| excluded_sources.contains(&pos));
            if !keep {
                removed_items.insert(item.id.clone());
            }
            keep
        });
        decision_items.retain(|issue| !removed_items.contains(&issue.id));
    }
    add_picture_constraints(front_cover.as_mut(), &extras, &mut decision_items);
    if let Some(cover) = front_cover.as_ref().filter(|cover| cover.is_user_replaced)
        && let Some(OutputFrame::Picture { description, .. }) = output_frames.iter_mut()
            .find(|frame| matches!(frame, OutputFrame::Picture { picture_type: 3, .. }))
    {
        description.clone_from(&cover.description);
    }

    // Offer the same editor used for valid genres/composers. When a valid value
    // already has an editor, editing it explicitly replaces the malformed copies too.
    for (key, kind) in [
        ("TCON", ExtraEditableKind::Genres),
        ("TCOM", ExtraEditableKind::Composers),
    ] {
        if !extras.iter().any(|item| item.logical_key == key) {
            if let Some(item) = extras.iter_mut().find(|item| {
                item.id.starts_with("invalid-text:") && item.technical_id == key && !item.read_only
            }) {
                item.logical_key = key.into();
                item.editable_kind = Some(kind);
                item.editable_values = Some(vec![]);
            }
        }
    }

    // Collect output frames from all included extras sorted by original (block_offset, frame_index)
    // so relative order of opaque & custom frames (e.g. XABC, PRIV(z), PRIV(a)) is preserved (Finding 6!)
    let mut emit_indices: Vec<usize> = extras
        .iter()
        .enumerate()
        .filter(|(_, item)| item.included && !matches!(item.emission, ExtraEmission::None))
        .map(|(idx, _)| idx)
        .collect();
    emit_indices.sort_by_key(|&idx| {
        let ord = extras[idx].source_order;
        (ord.is_none(), ord.unwrap_or((u64::MAX, usize::MAX)), idx)
    });

    for idx in emit_indices {
        let item = &extras[idx];
        match &item.emission {
            ExtraEmission::None => {}
            ExtraEmission::Text {
                id,
                values,
                status_flags,
            } => output_frames.push(OutputFrame::Text {
                id: id.clone(),
                values: values.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::UserText {
                description,
                values,
                status_flags,
            } => output_frames.push(OutputFrame::UserText {
                description: description.clone(),
                values: values.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::Url {
                id,
                url,
                status_flags,
            } => output_frames.push(OutputFrame::Url {
                id: id.clone(),
                url: url.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::UserUrl {
                description,
                url,
                status_flags,
            } => output_frames.push(OutputFrame::UserUrl {
                description: description.clone(),
                url: url.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::LangText {
                id,
                language,
                description,
                text,
                status_flags,
            } => output_frames.push(OutputFrame::LangText {
                id: id.clone(),
                language: language.clone(),
                description: description.clone(),
                text: text.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::SyncLyrics {
                language,
                timestamp_format,
                content_type,
                description,
                fragments,
                status_flags,
            } => output_frames.push(OutputFrame::SyncLyrics {
                language: language.clone(),
                timestamp_format: *timestamp_format,
                content_type: *content_type,
                description: description.clone(),
                fragments: fragments.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::Picture {
                mime_type,
                picture_type,
                description,
                data,
                status_flags,
            } => output_frames.push(OutputFrame::Picture {
                mime_type: mime_type.clone(),
                picture_type: *picture_type,
                description: description.clone(),
                data: data.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::InvolvedPeople {
                id,
                pairs,
                status_flags,
            } => output_frames.push(OutputFrame::InvolvedPeople {
                id: id.clone(),
                pairs: pairs.clone(),
                status_flags: *status_flags,
            }),
            ExtraEmission::Opaque {
                id,
                status_flags,
                payload,
                exact_v24_header,
            } => output_frames.push(OutputFrame::Opaque {
                id: id.clone(),
                status_flags: *status_flags,
                payload: payload.clone(),
                exact_v24_header: *exact_v24_header,
            }),
            ExtraEmission::VerbatimReadOnly {
                id,
                status_flags,
                payload,
                exact_v24_header,
            } => output_frames.push(OutputFrame::VerbatimReadOnly {
                id: id.clone(),
                status_flags: *status_flags,
                payload: payload.clone(),
                exact_v24_header: *exact_v24_header,
            }),
        }
    }

    let output_is_p0 = output_frames.is_empty();
    let is_full_clear_of_meaningful_data =
        has_source_meaningful && output_is_p0 && !is_already_compliant_unchanged;
    let needs_conversion = !source_strictly_p0 && !source_strictly_p4;

    let analyzed = AnalyzedFile {
        list_views,
        title,
        title_from_id3v1,
        title_values,
        album_values,
        basic_sources: [
            ("TIT2", title_win_pos, title_status),
            ("TALB", album_win_pos, album_status),
            ("TPE1", artists_win_pos, artists_status),
            ("TRCK", track_win_pos, track_status),
            ("TPOS", disc_win_pos, disc_status),
            ("APIC_FRONT", front_cover_win_pos, front_cover.as_ref().map(|pic| pic.status_flags).unwrap_or_default()),
        ].into_iter()
            .filter(|(id, ..)| !excluded_basic_fids.contains(id))
            .map(|(id, position, flags)| BasicFrameSource { id, position, flags })
            .collect(),
        artists,
        artists_from_id3v1,
        artists_slash_hint,
        artists_slash_preview,
        artists_slash_source_sha,
        album,
        album_from_id3v1,
        year_display: date.year,
        full_date_display: date.full,
        restricted_source_date: date.restricted_source,
        effective_date: date.effective,
        year_from_id3v1: date.from_v1,
        track_display,
        autonumber_source,
        disc_group_problem,
        effective_track,
        track_from_id3v1,
        disc_display,
        effective_disc,
        front_cover,
        extras,
        pending_encodings,
        conflicts,
        auto_notes,
        input_errors,
        decisions: decision_items,
        unsupported_reasons,
        has_legacy_or_alt_non_empty_blocks: has_legacy_or_alt,
        has_source_meaningful_metadata: has_source_meaningful,
        output_is_p0,
        is_full_clear_of_meaningful_data,
        is_already_compliant_unchanged,
        needs_conversion,
        has_user_edits,
        has_replaygain_from_ape,
        has_ape_remainder,
        has_lyrics3,
        has_ambiguous_boundary,
    };

    (analyzed, output_frames)
}

fn apply_frame_exclusion(
    item: &mut ExtraItem,
    id: String,
    fingerprint: String,
    label: String,
    reason: String,
    source: &FrameDecisions<'_>,
    issues: &mut Vec<DecisionItem>,
) {
    let excluded = source.decisions.explicit_exclusions.get(&id) == Some(&fingerprint);
    item.source_label = source.label(item.source_order, &item.source_label);
    item.id = id.clone();
    item.content_fingerprint = fingerprint;
    item.category = ExtraCategory::UnsupportedOrAlternative;
    item.transferable = false;
    item.included = false;
    item.requires_explicit_exclusion = true;
    item.explicitly_excluded = excluded;
    item.emission = ExtraEmission::None;
    item.issue_reason = Some(reason.clone());
    if excluded {
        item.result_value = "Исключён из итогового тега".into();
        item.accounting = AccountingStatus::ExplicitlyExcluded;
    } else {
        item.result_value = "Требует решения".into();
        item.accounting = AccountingStatus::RequiresDecision;
        issues.push(DecisionItem { id, category: DecisionCategory::UnsupportedOrDependent, label, reason });
    }
}

// ============================================================================
// Basic Field Resolution Helpers
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn resolve_single_text_field(
    frame_id: &str,
    label: &str,
    cands: &[TextCandidate],
    edit: &FieldEdit<String>,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
) -> (
    Option<String>,
    Vec<String>,
    bool,
    FrameStatusFlags,
    Option<(u64, usize)>,
) {
    match edit {
        FieldEdit::Clear => return (None, vec![], false, FrameStatusFlags::default(), None),
        FieldEdit::Set(val) => {
            let norm = to_nfc(val);
            if norm.is_empty() {
                return (None, vec![], false, FrameStatusFlags::default(), None);
            }
            return (
                Some(norm.clone()),
                vec![norm],
                false,
                FrameStatusFlags::default(),
                None,
            );
        }
        FieldEdit::Unchanged => {}
    }

    if cands.is_empty() {
        return (None, vec![], false, FrameStatusFlags::default(), None);
    }

    let groups = group_text_sources(cands.iter().map(|source| (source, source.resolve_strings(decisions))), decisions);
    if groups.is_empty() {
        return (None, vec![], false, FrameStatusFlags::default(), None);
    }
    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{frame_id}"), ConflictKind::Id3v2Sources, label, frame_id,
        &text_conflict_options(&groups, " / ", decisions), decisions, conflicts, auto_notes, decision_items,
    );
    review_text_copies(frame_id, label, &groups, chosen_idx, decisions, pending_encodings, decision_items, auto_notes);
    let sel = groups[chosen_idx].winner;
    let resolved_parts: Vec<String> = sel
        .raw_parts
        .iter()
        .enumerate()
        .map(|(i, comp)| {
            check_component_encoding(
                frame_id,
                label,
                &sel.origin,
                i,
                comp,
                decisions,
                pending_encodings,
                decision_items,
            )
        })
        .collect();
    let win_pos = if sel.origin.kind.is_id3v2() {
        Some((sel.origin.block_offset, sel.origin.frame_index))
    } else {
        None
    };
    if resolved_parts.is_empty() {
        (None, vec![], false, FrameStatusFlags::default(), None)
    } else {
        // Keep exact multi-value count on untouched fields while showing combined display string in single-line input!
        let display = resolved_parts.join(" / ");
        (
            Some(display),
            resolved_parts,
            sel.origin.kind.is_id3v1(),
            sel.status_flags,
            win_pos,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_multi_text_field(
    frame_id: &str,
    label: &str,
    cands: &[TextCandidate],
    edit: &FieldEdit<Vec<String>>,
    decisions: &UserDecisions,
    other_blocks_removed: bool,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
) -> (
    Vec<String>,
    bool,
    bool,
    Option<Vec<String>>,
    Option<String>,
    FrameStatusFlags,
    Option<(u64, usize)>,
    bool,
    Option<String>,
) {
    match edit {
        FieldEdit::Clear => {
            return (
                vec![],
                false,
                false,
                None,
                None,
                FrameStatusFlags::default(),
                None,
                false,
                None,
            );
        }
        FieldEdit::Set(vals) => {
            let norm = normalize_user_string_list(vals);
            return (
                norm,
                false,
                false,
                None,
                None,
                FrameStatusFlags::default(),
                None,
                false,
                None,
            );
        }
        FieldEdit::Unchanged => {}
    }

    if cands.is_empty() {
        return (
            vec![],
            false,
            false,
            None,
            None,
            FrameStatusFlags::default(),
            None,
            false,
            None,
        );
    }

    let groups = group_text_sources(cands.iter().map(|source| (source, source.resolve_strings(decisions))), decisions);
    if groups.is_empty() {
        return (
            vec![],
            false,
            false,
            None,
            None,
            FrameStatusFlags::default(),
            None,
            false,
            None,
        );
    }
    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{frame_id}"), ConflictKind::Id3v2Sources, label, frame_id,
        &text_conflict_options(&groups, "; ", decisions), decisions, conflicts, auto_notes, decision_items,
    );
    review_text_copies(frame_id, label, &groups, chosen_idx, decisions, pending_encodings, decision_items, auto_notes);
    let sel = groups[chosen_idx].winner;
    let mut final_vals: Vec<String> = sel
        .raw_parts
        .iter()
        .enumerate()
        .map(|(i, comp)| {
            check_component_encoding(
                frame_id,
                label,
                &sel.origin,
                i,
                comp,
                decisions,
                pending_encodings,
                decision_items,
            )
        })
        .collect();

    let mut slash_hint = false;
    let mut slash_preview = None;
    let mut slash_sha = None;
    let mut slash_applied = false;
    let unresolved = conflicts.last().is_some_and(|conflict| {
        conflict.frame_id == frame_id && conflict.blocking && conflict.chosen_index.is_none()
    });
    let group = &groups[chosen_idx];
    let source_fingerprint = group.fingerprint(decisions);
    let selected_reading_pending = std::iter::once(sel).chain(group.copies.iter().copied().filter(|copy| copy.origin.kind.is_id3v2()))
        .any(|source| source.raw_parts.iter().enumerate().any(|(index, part)| {
            part.needs_encoding_confirm && !selected_encoding(&source.origin, index, part, decisions)
                .is_some_and(|encoding| decode_legacy(&part.raw_bytes, encoding).is_some())
        }));
    if !unresolved && !selected_reading_pending && sel.is_legacy_slash_source && final_vals.len() == 1 && final_vals[0].contains('/')
        && transfer_restriction(sel.status_flags, other_blocks_removed).is_none()
        && !cands.iter().filter(|candidate| candidate.status_flags.read_only).any(|candidate| {
            string_lists_nfc_eq(&candidate.resolve_strings(decisions), &final_vals)
        })
    {
        let (parts, has_empty) = preview_slash_split(&final_vals[0]);
        let source_sha = sha256_hex(format!("{source_fingerprint}:{parts:?}").as_bytes());
        if !has_empty && decisions.slash_splits.get(frame_id) == Some(&source_sha) {
            slash_applied = true;
            final_vals = parts.into_iter().map(|p| to_nfc(&p)).collect();
        } else {
            slash_hint = true;
            slash_preview = Some(parts);
            slash_sha = Some(source_sha);
        }
    }

    let win_pos = if sel.origin.kind.is_id3v2() {
        Some((sel.origin.block_offset, sel.origin.frame_index))
    } else {
        None
    };

    (
        final_vals,
        sel.origin.kind.is_id3v1(),
        slash_hint,
        slash_preview,
        slash_sha,
        sel.status_flags,
        win_pos,
        slash_applied,
        Some(source_fingerprint),
    )
}

fn track_autonumber_source(
    candidates: &[TextCandidate],
    effective: Option<&TrackDiscNumber>,
    winner: Option<(u64, usize)>,
    chosen: bool,
    edit: &FieldEdit<String>,
    decisions: &UserDecisions,
) -> AutonumberSource {
    let mut source = AutonumberSource { track: effective.cloned(), total_problem: None };
    let mut problem = |reason: &str| {
        source.total_problem = Some(format!("{reason} – выберите источник или исправьте TRCK вручную"));
    };
    let invalid_total = |number: &TrackDiscNumber| {
        number.total_width.is_some() && number.total.is_none_or(|total| total == 0)
    };
    if edit.is_changed() {
        if effective.is_some_and(invalid_total) {
            problem("Общее количество в номере трека недопустимо");
        }
        return source;
    }
    let mut total_source: Option<TrackDiscNumber> = None;
    for candidate in candidates {
        if !candidate.origin.kind.is_id3v2()
            || (chosen && winner != Some((candidate.origin.block_offset, candidate.origin.frame_index)))
        {
            continue;
        }
        let values = candidate.resolve_strings(decisions);
        if values.len() != 1 {
            problem("Кадр TRCK содержит несколько значений");
            return source;
        }
        let Some(parsed) = TrackDiscNumber::parse_source(&values[0], "Номер трека") else { continue };
        if invalid_total(&parsed) {
            problem("Исходный знаменатель TRCK недопустим");
            return source;
        }
        if let Some(total) = parsed.total {
            if total_source.as_ref().and_then(|number| number.total).is_some_and(|old| old != total) {
                problem("В источниках TRCK указано разное общее количество");
                return source;
            }
            if total_source.is_none() || winner == Some((candidate.origin.block_offset, candidate.origin.frame_index)) {
                total_source = Some(parsed);
            }
        }
    }
    if let Some(total) = total_source {
        if let Some(track) = &mut source.track {
            track.total = total.total;
            track.total_width = total.total_width;
        } else {
            source.track = Some(total);
        }
    }
    source
}

#[allow(clippy::too_many_arguments)]
fn resolve_track_or_disc_field(
    frame_id: &str,
    label: &str,
    field_key: &str,
    cands: &[TextCandidate],
    edit: &FieldEdit<String>,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    input_errors: &mut Vec<FieldError>,
    decision_items: &mut Vec<DecisionItem>,
) -> (
    Option<String>,
    Option<TrackDiscNumber>,
    bool,
    FrameStatusFlags,
    Option<(u64, usize)>,
) {
    match edit {
        FieldEdit::Clear => return (None, None, false, FrameStatusFlags::default(), None),
        FieldEdit::Set(raw) => {
            if raw.trim().is_empty() {
                return (None, None, false, FrameStatusFlags::default(), None);
            }
            let parsed = TrackDiscNumber::parse_manual(raw, label).unwrap();
            if let Some(ref err) = parsed.error {
                input_errors.push(FieldError {
                    field: field_key.to_string(),
                    message: err.clone(),
                    can_keep_year_only: false,
                });
            }
            return (
                Some(parsed.raw.clone()),
                Some(parsed),
                false,
                FrameStatusFlags::default(),
                None,
            );
        }
        FieldEdit::Unchanged => {}
    }

    if cands.is_empty() {
        return (None, None, false, FrameStatusFlags::default(), None);
    }

    // Parse all source candidates; zero/empty means absent (T4), non-zero invalid OR multi-value is preserved as error!
    let mut parsed_cands: Vec<(&TextCandidate, TrackDiscNumber)> = Vec::new();
    for c in cands {
        let parts = c.resolve_strings(decisions);
        if parts.is_empty() {
            continue;
        }
        if parts.len() > 1 {
            let joined = parts.join("; ");
            parsed_cands.push((
                c,
                TrackDiscNumber {
                    raw: joined.clone(),
                    number: None,
                    total: None,
                    num_width: 0,
                    total_width: None,
                    error: Some(format!(
                        "{label}: кадр {frame_id} содержит несколько значений ({joined}) – введите одно допустимое значение или очистите поле"
                    )),
                },
            ));
        } else if let Some(td) = TrackDiscNumber::parse_source(&parts[0], label) {
            parsed_cands.push((c, td));
        }
    }
    if parsed_cands.is_empty() {
        return (None, None, false, FrameStatusFlags::default(), None);
    }

    // Collapse compatible refinements per T3 (03 == 3; 3 vs 3/12 -> 3/12!)
    let mut distinct: Vec<(&TextCandidate, TrackDiscNumber)> = Vec::new();
    for (c, td) in parsed_cands {
        let mut merged = false;
        for slot in &mut distinct {
            if let Some(prefer_new) = TrackDiscNumber::compare_compatible(&slot.1, &td) {
                let Some(flag_prefers_new) = text_copy_preference(slot.0, c) else { continue };
                if flag_prefers_new && slot.1.total.is_some() && td.total.is_none() {
                    continue;
                }
                if prefer_new && !flag_prefers_new && slot.0.status_flags != c.status_flags {
                    continue;
                }
                let prefer_new = prefer_new || flag_prefers_new;
                if prefer_new {
                    auto_notes.push(format!(
                        "{label}: выбрано более точное согласованное значение «{}» вместо «{}»",
                        td.raw, slot.1.raw
                    ));
                    *slot = (c, td.clone());
                } else {
                    auto_notes.push(format!(
                        "{label}: объединены согласованные значения «{}» и «{}»",
                        slot.1.raw, td.raw
                    ));
                }
                merged = true;
                break;
            }
        }
        if !merged {
            distinct.push((c, td));
        }
    }

    let chosen_idx = resolve_candidate_conflict(
        &format!("conflict:{frame_id}"),
        ConflictKind::Id3v2Sources,
        label,
        frame_id,
        &distinct
            .iter()
            .map(|(c, td)| (c.origin.clone(), td.raw.clone()))
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    let (sel_c, sel_td) = &distinct[chosen_idx];
    for (i, comp) in sel_c.raw_parts.iter().enumerate() {
        let _ = check_component_encoding(
            frame_id,
            label,
            &sel_c.origin,
            i,
            comp,
            decisions,
            pending_encodings,
            decision_items,
        );
    }

    if let Some(ref err) = sel_td.error {
        decision_items.push(DecisionItem {
            id: format!("invalid_src:{frame_id}"),
            category: DecisionCategory::InvalidSourceValue,
            label: label.to_string(),
            reason: format!("Некорректное исходное значение ({}): {err}", sel_c.origin.label()),
        });
    }

    let win_pos = if sel_c.origin.kind.is_id3v2() {
        Some((sel_c.origin.block_offset, sel_c.origin.frame_index))
    } else {
        None
    };

    (
        Some(sel_td.raw.clone()),
        Some(sel_td.clone()),
        sel_c.origin.kind.is_id3v1(),
        sel_c.status_flags,
        win_pos,
    )
}

/// Shared T3 candidate conflict resolver.
/// - Single candidate => returns 0, no conflict.
/// - Valid ID3v2 exists + differing ID3v1 => non-blocking conflict (ID3v2 chosen, ID3v1 accessible in details!).
/// - Multiple differing ID3v2 candidates => blocking conflict unless resolved in `decisions.conflicts`!
#[allow(clippy::too_many_arguments)]
fn resolve_candidate_conflict(
    conflict_id: &str,
    kind: ConflictKind,
    field_label: &str,
    frame_id: &str,
    candidates: &[(SourceOrigin, String)],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
) -> usize {
    let keyed: Vec<(SourceOrigin, String, String)> = candidates
        .iter()
        .map(|(o, v)| (o.clone(), v.clone(), v.clone()))
        .collect();
    resolve_candidate_conflict_with_keys(
        conflict_id,
        kind,
        field_label,
        frame_id,
        &keyed,
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_candidate_conflict_with_keys(
    conflict_id: &str,
    kind: ConflictKind,
    field_label: &str,
    frame_id: &str,
    candidates: &[(SourceOrigin, String, String)],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
) -> usize {
    if candidates.len() <= 1 && kind != ConflictKind::DateParts {
        return 0;
    }

    let v2_count = candidates.iter().filter(|(o, _, _)| o.kind.is_id3v2()).count();
    let has_v1 = candidates.iter().any(|(o, _, _)| o.kind.is_id3v1());
    let has_ape = candidates.iter().any(|(o, _, _)| o.kind == SourceKind::ApeV2);

    let is_blocking = match kind {
        ConflictKind::ReplayGain => true,
        ConflictKind::FrontCover | ConflictKind::PictureConstraint | ConflictKind::DateParts => true,
        ConflictKind::Id3v2Sources => v2_count >= 2 || (v2_count == 0 && candidates.len() >= 2),
    };

    let fp = candidate_conflict_fingerprint(candidates);

    let chosen_opt = decisions
        .conflicts
        .get(conflict_id)
        .filter(|(stored_fp, idx)| stored_fp == &fp && *idx < candidates.len())
        .map(|(_, idx)| *idx);

    let views: Vec<ConflictCandidateView> = candidates
        .iter()
        .enumerate()
        .map(|(i, (o, prev, _))| ConflictCandidateView {
            index: i,
            source_label: if o.kind.is_id3v2() && matches!(frame_id, "TIT2" | "TALB" | "TPE1" | "TCOM" | "TCON" | "TPUB") {
                format!("{} · блок {} · кадр {}", o.label(), o.block_offset, o.frame_index + 1)
            } else {
                o.label()
            },
            value_preview: prev.clone(),
            is_id3v1: o.kind.is_id3v1(),
            is_proposed: i == 0 && kind != ConflictKind::DateParts,
            cover: None,
        })
        .collect();

    let reason = if kind == ConflictKind::DateParts {
        if conflict_id.starts_with("date-parts:") {
            "Выберите сохраняемую дату – остальные позиции этого кадра будут удалены".into()
        } else {
            "Выберите источник даты – среди вариантов есть повреждённые данные".into()
        }
    } else if !is_blocking && has_v1 {
        auto_notes.push(format!(
            "{field_label}: выбрано значение из {} по приоритету; вариант ID3v1 не выбран, но доступен в подробностях",
            candidates[0].0.label()
        ));
        "Выбрано значение ID3v2 по приоритету; вариант ID3v1 не блокирует сохранение".into()
    } else if kind == ConflictKind::ReplayGain && has_ape {
        "Различающиеся значения ReplayGain в ID3v2 и APEv2 – предложен вариант ID3v2, требуется подтверждение".into()
    } else {
        format!(
            "Найдены различающиеся значения в нескольких источниках ID3v2 (варианты: {}) – предложен источник {}",
            candidates.len(),
            candidates[0].0.label()
        )
    };

    if is_blocking && chosen_opt.is_none() {
        decision_items.push(DecisionItem {
            id: conflict_id.to_string(),
            category: DecisionCategory::SourceConflict,
            label: field_label.to_string(),
            reason: reason.clone(),
        });
    }

    conflicts.push(ConflictItem {
        id: conflict_id.to_string(),
        kind,
        field_label: field_label.to_string(),
        frame_id: frame_id.to_string(),
        fingerprint: fp,
        proposed_index: 0,
        chosen_index: chosen_opt,
        candidates: views,
        blocking: is_blocking,
        reason,
    });

    chosen_opt.unwrap_or(0)
}

fn candidate_conflict_fingerprint(candidates: &[(SourceOrigin, String, String)]) -> String {
    let source: String = candidates.iter()
        .map(|(o, _, key)| format!("{:?}:{}:{}:{:?}={key:?}|", o.kind, o.block_offset, o.frame_index, o.frame_id))
        .collect();
    sha256_hex(source.as_bytes())
}

// ============================================================================
// Additional Metadata Builders (T4, T6, T7)
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn build_genre_extra(
    v2_cands: &[(SourceOrigin, Id3v2Version, Vec<RawTextComponent>, FrameStatusFlags)],
    v1_tag: Option<&crate::tags::id3v1::Id3v1Tag>,
    views: &mut HashMap<String, ListView>,
    edits: &ManualEdits,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = "TCON".to_string();
    let manual_edit = edits.extra_edits.get(&lkey);

    // Collect parsed genre candidates (T4: genres parsed BEFORE comparison!)
    let mut candidates = Vec::new();
    for (origin, version, parts, flags) in v2_cands {
        let source = TextCandidate {
            origin: origin.clone(), raw_parts: parts.clone(), is_legacy_slash_source: false,
            status_flags: *flags, read_only_payload: None,
        };
        let parsed = parse_tcon(version.major(), &source.resolve_strings(decisions));
        if !parsed.is_empty() {
            candidates.push((source, parsed.into_iter().map(|genre| genre.value).collect()));
        }
    }
    if let Some(v1) = v1_tag.filter(|tag| !tag.is_reliably_empty)
        && let Some(genre) = &v1.genre
    {
        candidates.push((TextCandidate {
            origin: SourceOrigin {
                kind: if v1.is_v1_1 { SourceKind::Id3v1_1 } else { SourceKind::Id3v1 },
                block_offset: v1.offset, frame_index: 6, frame_id: "Genre".into(),
            },
            raw_parts: vec![], is_legacy_slash_source: false,
            status_flags: FrameStatusFlags::default(), read_only_payload: None,
        }, vec![genre.value.clone()]));
    }
    candidates.sort_by_key(|(source, _)| source.origin.priority_key());
    let has_protected_source = candidates.iter().any(|(source, _)| source.status_flags.read_only);
    let groups = group_text_sources(candidates.iter().map(|(source, values)| (source, values.clone())), decisions);

    let manual_values = match manual_edit {
        Some(FieldEdit::Set(ExtraEditValue::Genres(values))) => Some(parse_tcon(4, &values.iter().filter(|v| !v.is_empty()).map(|v| to_nfc(v)).collect::<Vec<_>>()).into_iter().map(|genre| genre.value).collect()),
        Some(FieldEdit::Clear) => Some(vec![]),
        _ => None,
    };
    let partial = edits.list_edits.contains_key(&lkey);
    if !partial && groups.is_empty() && manual_values.as_ref().is_none_or(Vec::is_empty) {
        return;
    }
    let mut review = SourceReview::default();
    let index = resolve_candidate_conflict_with_keys(
        "conflict:TCON", ConflictKind::Id3v2Sources, "Жанр", "TCON",
        &text_conflict_options(&groups, "; ", decisions),
        decisions, &mut review.conflicts, &mut review.notes, &mut review.issues,
    );
    let group = groups.get(index);
    let source = group.map(|group| group.winner);
    let origin = source.map(|source| &source.origin);
    let position = origin.map(|o| (o.block_offset, o.frame_index));
    let flags = source.map(|source| source.status_flags).unwrap_or_default();
    let originals = group.map(|group| group.values.as_slice()).unwrap_or_default();
    let manual = manual_values.is_some();
    let values = manual_values.unwrap_or_else(|| originals.to_vec());
    let mut encoding_issues = Vec::new();
    let mut readings = Vec::new();
    let mut reading_notes = Vec::new();
    if let Some(s) = source.filter(|_| !manual) {
        review_text_copies("TCON", "Жанр", &groups, index, decisions, &mut readings, &mut encoding_issues, &mut reading_notes);
        for (i, part) in s.raw_parts.iter().enumerate() {
            check_component_encoding("TCON", "Жанр", &s.origin, i, part, decisions, &mut readings, &mut encoding_issues);
        }
    }
    let version = v2_cands.iter().find(|(o, ..)| Some(o) == origin).map(|(_,v,..)| v.major());
    let values = project_list(&lkey, values, source.filter(|_| !manual).map(|s| (&s.origin, s.raw_parts.as_slice())),
        version, None, edits, decisions, views, &mut readings, &mut encoding_issues);
    let source_fp = group.map(|group| group.fingerprint(decisions));
    let fp = sha256_hex(format!("{source_fp:?}:{manual}:{values:?}").as_bytes());
    let cleared = (manual || partial) && values.is_empty();
    let included = !cleared && transfer_included(decisions, &lkey, &fp);

    let read_only = if !manual {
        conflicts.extend(review.conflicts);
        auto_notes.extend(review.notes);
        decision_items.extend(review.issues);
        flags.read_only
    } else if has_protected_source {
        review.for_edit((flags, position), conflicts, decision_items).0.read_only
    } else {
        false
    };
    if included {
        pending_encodings.extend(readings);
        auto_notes.extend(reading_notes);
        decision_items.extend(encoding_issues);
    } else {
        decision_items.extend(encoding_issues.into_iter().filter(|d| d.id.starts_with("list_rows:")));
    }
    let unknown_genre_codes = values.iter().filter(|value| is_unknown_numeric_genre_code(value)).cloned().collect();
    let disp = values.join("; ");
    extras.push(ExtraItem {
        id: "extra:TCON".into(),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::GenresAndPeople,
        display_name: "Жанр".into(),
        technical_id: "TCON".into(),
        source_label: origin.map(SourceOrigin::label).unwrap_or_else(|| "Вручную".into()),
        original_value: if originals.is_empty() { "–".into() } else { originals.join("; ") },
        result_value: if included { disp } else if cleared { "Очищено".into() } else { "Исключён".into() },
        language: None,
        description: None,
        editable_kind: (!read_only).then_some(ExtraEditableKind::Genres),
        editable_values: Some(values.clone()),
        unknown_genre_codes,
        transferable: true,
        included,
        requires_explicit_exclusion: false,
        explicitly_excluded: !included,
        read_only,
        accounting: if !included && !cleared {
            AccountingStatus::ExplicitlyExcluded
        } else if manual || partial {
            AccountingStatus::ReplacedByManual
        } else {
            AccountingStatus::Transferred
        },
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: position,
        emission: if included {
            ExtraEmission::Text {
                id: "TCON".into(), values,
                status_flags: if manual { FrameStatusFlags::default() } else { flags },
            }
        } else {
            ExtraEmission::None
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_composer_extra(
    cands: &[TextCandidate],
    views: &mut HashMap<String, ListView>,
    edits: &ManualEdits,
    decisions: &UserDecisions,
    other_blocks_removed: bool,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = "TCOM".to_string();
    let manual_vec_edit = match edits.extra_edits.get(&lkey) {
        Some(FieldEdit::Clear) => FieldEdit::Clear,
        Some(FieldEdit::Set(ExtraEditValue::Composers(v))) => FieldEdit::Set(v.clone()),
        _ => FieldEdit::Unchanged,
    };

    let partial = edits.list_edits.contains_key(&lkey);
    if !partial && cands.is_empty() && !manual_vec_edit.is_changed() {
        return;
    }

    // Resolve originals even with a draft so an explicit source choice governs
    // protection. Keep the source questions local until we know it will be used.
    let mut review = SourceReview::default();
    let (source_values, _, _, slash_preview, slash_sha, source_flags, winner, slash_applied, source_fp) =
        resolve_multi_text_field(
            "TCOM", "Композитор", cands, &FieldEdit::Unchanged, decisions, other_blocks_removed,
            &mut review.encodings, &mut review.conflicts, &mut review.notes, &mut review.issues,
        );
    let source = winner.and_then(|(offset, index)| {
        cands.iter().find(|c| c.origin.block_offset == offset && c.origin.frame_index == index)
    });
    let manual = manual_vec_edit.is_changed();
    let orig_disp = if source.is_some() {
        source_values.join("; ")
    } else {
        "–".into()
    };
    let values = match &manual_vec_edit {
        FieldEdit::Set(values) => values.iter().filter(|v| !v.is_empty()).map(|v| to_nfc(v)).collect(),
        FieldEdit::Clear => vec![],
        FieldEdit::Unchanged => source_values,
    };
    let values = project_list(&lkey, values, source.filter(|_| !manual).map(|s| (&s.origin, s.raw_parts.as_slice())),
        None, slash_applied.then_some(source_flags), edits, decisions, views, &mut review.encodings, &mut review.issues);
    let display = values.join("; ");
    let fp = sha256_hex(format!("{source_fp:?}:{values:?}:{manual}").as_bytes());
    let cleared = values.is_empty() && (partial || matches!(manual_vec_edit, FieldEdit::Clear));
    let included = !cleared && transfer_included(decisions, &lkey, &fp);
    let read_only = if manual && cands.iter().any(|candidate| candidate.status_flags.read_only) {
        review.for_edit((source_flags, winner), conflicts, decision_items).0.read_only
    } else {
        if !included || manual {
            let (row_issues, rest) = review.issues.into_iter().partition::<Vec<_>,_>(|d| d.id.starts_with("list_rows:"));
            decision_items.extend(row_issues);
            review.issues = rest;
        }
        if included && !manual {
            pending_encodings.extend(review.encodings);
            conflicts.extend(review.conflicts);
            auto_notes.extend(review.notes);
            decision_items.extend(review.issues);
        }
        !manual && source_flags.read_only
    };
    if values.is_empty() && included {
        return;
    }

    extras.push(ExtraItem {
        id: "extra:TCOM".into(),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::GenresAndPeople,
        display_name: "Композитор".into(),
        technical_id: "TCOM".into(),
        source_label: source.map(|c| c.origin.label()).unwrap_or_else(|| "Вручную".into()),
        original_value: orig_disp,
        result_value: if included {
            display
        } else if cleared {
            "Очищено".into()
        } else {
            "Исключён".into()
        },
        language: None,
        description: None,
        editable_kind: (!read_only).then_some(ExtraEditableKind::Composers),
        editable_values: Some(values.clone()),
        unknown_genre_codes: vec![],
        transferable: true,
        included,
        requires_explicit_exclusion: false,
        explicitly_excluded: !included,
        read_only,
        accounting: if !included && !cleared {
            AccountingStatus::ExplicitlyExcluded
        } else if manual || partial || slash_applied {
            AccountingStatus::ReplacedByManual
        } else {
            AccountingStatus::Transferred
        },
        issue_reason: None,
        slash_split_preview: if included && !manual { slash_preview } else { None },
        slash_split_source_sha: if included && !manual { slash_sha } else { None },
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: winner,
        emission: if included {
            ExtraEmission::Text {
                id: "TCOM".into(),
                values,
                status_flags: if manual { FrameStatusFlags::default() } else { source_flags },
            }
        } else {
            ExtraEmission::None
        },
    });
}

fn transfer_included(decisions: &UserDecisions, key: &str, fingerprint: &str) -> bool {
    decisions.extra_transfer.get(key)
        .filter(|(sha, _)| sha == fingerprint)
        .map(|(_, include)| *include)
        .unwrap_or(true)
}

fn fingerprint_keyed_sources<'a>(
    key: &str,
    members: impl IntoIterator<Item = (&'a SourceOrigin, &'a RawTextComponent)>,
) -> String {
    let mut source = format!("{key:?}");
    for (origin, desc) in members {
        use std::fmt::Write;
        let _ = write!(
            source, "|{:?}:{}:{}:{:?}:{}",
            origin.kind, origin.block_offset, origin.frame_index, origin.frame_id, desc.raw_sha256,
        );
    }
    sha256_hex(source.as_bytes())
}

struct LangTextSource {
    origin: SourceOrigin,
    description: RawTextComponent,
    text: RawTextComponent,
    flags: FrameStatusFlags,
    language: String,
    readonly: Option<BlobData>,
}

#[allow(clippy::too_many_arguments)]
fn build_lang_text_extra(
    frame_id: &str,
    lang: &str,
    desc_key: &str,
    group: &[LangTextSource],
    edits: &ManualEdits,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let is_ordinary = desc_key.is_empty();
    let lkey = format!("{frame_id}:{lang}:{desc_key}");
    let Some(first) = group.first() else { return };
    let shown_language = &first.language;
    let display_name = if frame_id == "COMM" {
        if is_ordinary {
            format!("Комментарий ({shown_language})")
        } else {
            format!("Служебный комментарий «{desc_key}» ({shown_language})")
        }
    } else if is_ordinary {
        format!("Текст песни ({shown_language})")
    } else {
        format!("Текст песни «{desc_key}» ({shown_language})")
    };

    // Deduplicate NFC-equal texts
    let mut distinct: Vec<&LangTextSource> =
        Vec::new();
    let mut distinct_texts: Vec<String> = Vec::new();
    for item in group {
        let id = encoding_item_id(&item.origin, 1, &item.text.raw_sha256);
        let chosen = decisions
            .encodings
            .get(&id)
            .filter(|(s, _)| s == &item.text.raw_sha256)
            .map(|(_, e)| *e);
        let t = item.text.resolve_with(chosen);
        let equivalent = distinct.iter().enumerate().find_map(|(i, other)| {
            if !nfc_eq(&distinct_texts[i], &t) || (item.flags.read_only && other.flags.read_only
                && item.readonly.as_ref().map(BlobData::sha256) != other.readonly.as_ref().map(BlobData::sha256)) {
                return None;
            }
            equivalent_preference(other.flags, item.flags).map(|replace| (i, replace))
        });
        if let Some((i, replace)) = equivalent {
            if replace {
                distinct[i] = item;
                distinct_texts[i] = t;
            }
            auto_notes.push(format!("{display_name}: объединены эквивалентные копии"));
        } else {
            distinct.push(item);
            distinct_texts.push(t);
        }
    }

    if distinct.is_empty() {
        return;
    }

    let manual_text = if is_ordinary {
        match edits.extra_edits.get(&lkey) {
            Some(FieldEdit::Clear) => Some(""),
            Some(FieldEdit::Set(ExtraEditValue::CommentText(value) | ExtraEditValue::LyricsText(value))) => Some(value.as_str()),
            _ => None,
        }
    } else {
        None
    };
    let manual = manual_text.is_some();
    let mut review = SourceReview::default();
    let chosen_idx = resolve_candidate_conflict(
        &format!("conflict:{lkey}"), ConflictKind::Id3v2Sources, &display_name, frame_id,
        &distinct.iter().zip(&distinct_texts).map(|(item, text)| (item.origin.clone(), text.clone())).collect::<Vec<_>>(),
        decisions, &mut review.conflicts, &mut review.notes, &mut review.issues,
    );

    let LangTextSource { origin, description: desc_comp, text: text_comp, flags: sf, language, .. } = distinct[chosen_idx];
    let position = Some((origin.block_offset, origin.frame_index));
    let original = &distinct_texts[chosen_idx];
    let text = manual_text.map(to_nfc).unwrap_or_else(|| original.clone());
    let group_fp = fingerprint_keyed_sources(&lkey, group.iter().map(|s| (&s.origin, &s.description)));
    let fp = sha256_hex(format!("{group_fp}:{position:?}:{:?}:{original:?}:{manual}:{text:?}", sf.to_v24_byte()).as_bytes());
    let cleared = manual && text.is_empty();
    let included = !cleared && transfer_included(decisions, &lkey, &fp);

    let read_only = if !manual {
        if included {
            conflicts.extend(review.conflicts);
            auto_notes.extend(review.notes);
            decision_items.extend(review.issues);
        } else {
            conflicts.extend(review.conflicts.into_iter().filter(|c| c.chosen_index.is_some()));
        }
        sf.read_only
    } else if group.iter().any(|s| s.flags.read_only) {
        review.for_edit((*sf, position), conflicts, decision_items).0.read_only
    } else {
        false
    };
    if included && !manual {
        for item in group.iter().filter(|item| item.text.needs_encoding_confirm && item.origin != *origin) {
            let reading = read_component(&item.origin, 1, &item.text, decisions);
            if nfc_eq(original, &reading) || selected_encoding(&item.origin, 1, &item.text, decisions).is_some() {
                check_component_encoding(&lkey, &display_name, &item.origin, 1, &item.text,
                    decisions, pending_encodings, decision_items);
            }
        }
    }
    let description = if included && !manual {
        let description = check_component_encoding(
            &lkey, &format!("{display_name} (описание)"), origin, 0, desc_comp,
            decisions, pending_encodings, decision_items,
        );
        check_component_encoding(&lkey, &display_name, origin, 1, text_comp, decisions, pending_encodings, decision_items);
        description
    } else {
        desc_key.to_string()
    };

    extras.push(ExtraItem {
        id: format!("extra:{lkey}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::CommentsAndLyrics,
        display_name,
        technical_id: if desc_key.is_empty() { format!("{frame_id} ({language})") } else { format!("{frame_id} [{desc_key}] ({language})") },
        source_label: origin.label(),
        original_value: original.clone(),
        result_value: if included { text.clone() } else if cleared { "Очищено".into() } else { "Исключён".into() },
        language: Some(language.clone()),
        description: Some(description.clone()),
        editable_kind: (is_ordinary && !read_only).then_some(if frame_id == "COMM" {
            ExtraEditableKind::OrdinaryComment
        } else {
            ExtraEditableKind::OrdinaryLyrics
        }),
        editable_values: is_ordinary.then(|| vec![text.clone()]),
        unknown_genre_codes: vec![],
        transferable: true,
        included,
        requires_explicit_exclusion: false,
        explicitly_excluded: !included,
        read_only,
        accounting: if !included && !cleared {
            AccountingStatus::ExplicitlyExcluded
        } else if manual {
            AccountingStatus::ReplacedByManual
        } else {
            AccountingStatus::Transferred
        },
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: position,
        emission: if included {
            ExtraEmission::LangText {
                id: frame_id.to_string(), language: language.clone(), description, text,
                status_flags: if manual { FrameStatusFlags::default() } else { *sf },
            }
        } else {
            ExtraEmission::None
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_replaygain_extra(
    canon_key: &str,
    v2_items: Option<&Vec<(SourceOrigin, RawTextComponent, Vec<RawTextComponent>, FrameStatusFlags)>>,
    ape_items: Option<&Vec<(SourceOrigin, String)>>,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = format!("TXXX:{canon_key}");
    // Preserve ALL values in every ReplayGain TXXX frame (never silently truncating to `.first()`, Task 03 §2.1!)
    struct RgCand {
        origin: SourceOrigin,
        resolved_vals: Vec<String>,
        desc_comp: Option<RawTextComponent>,
        val_comps: Option<Vec<RawTextComponent>>,
        status_flags: FrameStatusFlags,
    }
    let mut cands: Vec<RgCand> = Vec::new();
    if let Some(v2) = v2_items {
        for (o, desc_c, val_cs, sf) in v2 {
            let resolved_vals: Vec<String> = val_cs
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let id = encoding_item_id(o, i + 1, &c.raw_sha256);
                    let chosen = decisions
                        .encodings
                        .get(&id)
                        .filter(|(s, _)| s == &c.raw_sha256)
                        .map(|(_, e)| *e);
                    c.resolve_with(chosen)
                })
                .collect();
            cands.push(RgCand {
                origin: o.clone(), resolved_vals, desc_comp: Some(desc_c.clone()),
                val_comps: Some(val_cs.clone()), status_flags: *sf,
            });
        }
    }
    if let Some(ape) = ape_items {
        for (o, val) in ape {
            cands.push(RgCand {
                origin: o.clone(),
                resolved_vals: vec![val.trim().to_string()],
                desc_comp: None,
                val_comps: None,
                status_flags: FrameStatusFlags::default(),
            });
        }
    }
    cands.sort_by_key(|c| c.origin.priority_key());

    // Deduplicate ONLY element-by-element identical value lists (T7: identical ID3v2 + APEv2 merged without conflict,
    // while multi-value `["-6.00 dB", "-8.00 dB"]` is NEVER merged with `["-6.00 dB"]`!)
    let mut distinct: Vec<RgCand> = Vec::new();
    for item in cands {
        if merge_equivalent(&mut distinct, item,
            |a, b| string_lists_nfc_eq(&a.resolved_vals, &b.resolved_vals), |item| item.status_flags)
        {
            auto_notes.push(format!("ReplayGain {canon_key}: объединены одинаковые значения"));
        }
    }
    if distinct.is_empty() {
        return;
    }

    let fp = sha256_hex(
        distinct
            .iter()
            .map(|c| {
                format!(
                    "{}:{}|",
                    c.origin.label(),
                    text_list_conflict_fp_part(&c.resolved_vals)
                )
            })
            .collect::<String>()
            .as_bytes(),
    );
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        extras.push(ExtraItem {
            id: format!("extra:{lkey}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::ReplayGain,
            display_name: canon_key.to_string(),
            technical_id: format!("TXXX [{canon_key}]"),
            source_label: distinct[0].origin.label(),
            original_value: distinct[0].resolved_vals.join("; "),
            result_value: "Исключён".into(),
            language: None,
            description: Some(canon_key.to_string()),
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: distinct[0].status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((distinct[0].origin.block_offset, distinct[0].origin.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    let all_lists: Vec<Vec<String>> = distinct.iter().map(|c| c.resolved_vals.clone()).collect();
    let previews = format_text_list_conflict_previews(&all_lists, "; ");
    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{lkey}"),
        ConflictKind::ReplayGain,
        canon_key,
        "TXXX",
        &distinct
            .iter()
            .zip(previews.iter())
            .map(|(c, prev)| {
                (
                    c.origin.clone(),
                    prev.clone(),
                    text_list_conflict_fp_part(&c.resolved_vals),
                )
            })
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    let sel = &distinct[chosen_idx];
    let out_desc = if let Some(ref desc_c) = sel.desc_comp {
        let resolved_desc = check_component_encoding(
            &lkey,
            &format!("{canon_key} (описание)"),
            &sel.origin,
            0,
            desc_c,
            decisions,
            pending_encodings,
            decision_items,
        );
        resolved_desc
    } else {
        canon_key.to_string()
    };

    let final_vals: Vec<String> = if let Some(ref val_cs) = sel.val_comps {
        val_cs
            .iter()
            .enumerate()
            .map(|(i, comp)| {
                check_component_encoding(
                    &lkey,
                    canon_key,
                    &sel.origin,
                    i + 1,
                    comp,
                    decisions,
                    pending_encodings,
                    decision_items,
                )
            })
            .collect()
    } else {
        sel.resolved_vals.clone()
    };
    let disp = final_vals.join("; ");

    extras.push(ExtraItem {
        id: format!("extra:{lkey}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::ReplayGain,
        display_name: canon_key.to_string(),
        technical_id: format!("TXXX [{out_desc}]"),
        source_label: sel.origin.label(),
        original_value: disp.clone(),
        result_value: disp,
        language: None,
        description: Some(out_desc.clone()),
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sel.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: if sel.origin.kind.is_id3v2() {
            Some((sel.origin.block_offset, sel.origin.frame_index))
        } else {
            None
        },
        emission: ExtraEmission::UserText {
            description: out_desc,
            values: final_vals,
            status_flags: sel.status_flags,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_txxx_extra(
    desc_key: &str,
    group: &[(SourceOrigin, RawTextComponent, Vec<RawTextComponent>, FrameStatusFlags)],
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = format!("TXXX:{desc_key}");
    let display_name = if desc_key.is_empty() {
        "Пользовательский текст (TXXX)".to_string()
    } else {
        format!("TXXX: {desc_key}")
    };
    let mut distinct: Vec<&(SourceOrigin, RawTextComponent, Vec<RawTextComponent>, FrameStatusFlags)> = Vec::new();
    let mut distinct_vals: Vec<Vec<String>> = Vec::new();
    for item in group {
        let vals: Vec<String> = item
            .2
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let id = encoding_item_id(&item.0, i + 1, &c.raw_sha256);
                let chosen = decisions
                    .encodings
                    .get(&id)
                    .filter(|(s, _)| s == &c.raw_sha256)
                    .map(|(_, e)| *e);
                c.resolve_with(chosen)
            })
            .collect();
        let equivalent = group_equivalent(&distinct, &distinct_vals, item.3, |value| string_lists_nfc_eq(value, &vals), |old| old.3);
        if let Some((i, replace)) = equivalent {
            if replace {
                distinct[i] = item;
                distinct_vals[i] = vals;
            }
            auto_notes.push(format!("{display_name}: объединены эквивалентные копии"));
        } else {
            distinct.push(item);
            distinct_vals.push(vals);
        }
    }
    if distinct.is_empty() {
        return;
    }
    let fp = fingerprint_keyed_sources(&lkey, group.iter().map(|(o, d, ..)| (o, d)));
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        extras.push(ExtraItem {
            id: format!("extra:{lkey}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::UrlsAndTechnical,
            display_name,
            technical_id: format!("TXXX [{desc_key}]"),
            source_label: distinct[0].0.label(),
            original_value: distinct_vals[0].join("; "),
            result_value: "Исключён".into(),
            language: None,
            description: Some(desc_key.to_string()),
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: distinct[0].3.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((distinct[0].0.block_offset, distinct[0].0.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    let previews = format_text_list_conflict_previews(&distinct_vals, "; ");
    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{lkey}"),
        ConflictKind::Id3v2Sources,
        &display_name,
        "TXXX",
        &distinct
            .iter()
            .zip(previews.iter())
            .zip(distinct_vals.iter())
            .map(|((it, prev), v)| (it.0.clone(), prev.clone(), text_list_conflict_fp_part(v)))
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    let (origin, desc_comp, val_comps, sf) = distinct[chosen_idx];
    let resolved_desc = check_component_encoding(
        &lkey,
        &format!("{display_name} (описание)"),
        origin,
        0,
        desc_comp,
        decisions,
        pending_encodings,
        decision_items,
    );
    let resolved_vals: Vec<String> = val_comps
        .iter()
        .enumerate()
        .map(|(i, c)| {
            check_component_encoding(
                &lkey,
                &display_name,
                origin,
                i + 1,
                c,
                decisions,
                pending_encodings,
                decision_items,
            )
        })
        .collect();
    let disp = resolved_vals.join("; ");
    extras.push(ExtraItem {
        id: format!("extra:{lkey}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::UrlsAndTechnical,
        display_name,
        technical_id: format!("TXXX [{resolved_desc}]"),
        source_label: origin.label(),
        original_value: disp.clone(),
        result_value: disp,
        language: None,
        description: Some(resolved_desc.clone()),
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sf.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((origin.block_offset, origin.frame_index)),
        emission: ExtraEmission::UserText {
            description: resolved_desc,
            values: resolved_vals,
            status_flags: *sf,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_generic_text_extra(
    frame_id: &str,
    group: &[TextCandidate],
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = frame_id.to_string();
    let display_name = friendly_frame_name(frame_id);
    let groups = group_text_sources(group.iter().map(|source| (source, source.resolve_strings(decisions))), decisions);
    if groups.is_empty() {
        return;
    }
    let mut review = SourceReview::default();
    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{frame_id}"), ConflictKind::Id3v2Sources, &display_name, frame_id,
        &text_conflict_options(&groups, "; ", decisions), decisions,
        &mut review.conflicts, &mut review.notes, &mut review.issues,
    );
    let selected = &groups[chosen_idx];
    let sel = selected.winner;
    let fp = selected.fingerprint(decisions);
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        extras.push(ExtraItem {
            id: format!("extra:{frame_id}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::UrlsAndTechnical,
            display_name,
            technical_id: frame_id.to_string(),
            source_label: sel.origin.label(),
            original_value: selected.values.join("; "),
            result_value: "Исключён".into(),
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: sel.status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((sel.origin.block_offset, sel.origin.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    conflicts.extend(review.conflicts);
    auto_notes.extend(review.notes);
    decision_items.extend(review.issues);
    review_text_copies(frame_id, &display_name, &groups, chosen_idx, decisions, pending_encodings, decision_items, auto_notes);
    let resolved_vals: Vec<String> = sel
        .raw_parts
        .iter()
        .enumerate()
        .map(|(i, comp)| {
            check_component_encoding(
                frame_id,
                &display_name,
                &sel.origin,
                i,
                comp,
                decisions,
                pending_encodings,
                decision_items,
            )
        })
        .collect();
    let disp = resolved_vals.join("; ");
    extras.push(ExtraItem {
        id: format!("extra:{frame_id}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::UrlsAndTechnical,
        display_name,
        technical_id: frame_id.to_string(),
        source_label: sel.origin.label(),
        original_value: disp.clone(),
        result_value: disp,
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sel.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((sel.origin.block_offset, sel.origin.frame_index)),
        emission: ExtraEmission::Text {
            id: frame_id.to_string(),
            values: resolved_vals,
            status_flags: sel.status_flags,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_url_extra(
    frame_id: &str,
    group: &[(SourceOrigin, String, FrameStatusFlags)],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let display_name = friendly_frame_name(frame_id);
    // Note: WOAR/WCOM allow multiple URLs in ID3v2.4; deduplicate identical URIs (exact byte/string match, NO Unicode NFC per T3!).
    let allows_multiple = matches!(frame_id, "WOAR" | "WCOM");
    let mut distinct: Vec<&(SourceOrigin, String, FrameStatusFlags)> = Vec::new();
    for item in group {
        if merge_equivalent(&mut distinct, item, |a, b| a.1 == b.1, |d| d.2) {
            auto_notes.push(format!("{display_name}: объединены одинаковые URL"));
        }
    }
    if distinct.is_empty() {
        return;
    }

    if allows_multiple {
        for (idx, (origin, url, sf)) in distinct.iter().enumerate() {
            let lkey = format!("{frame_id}:{url}");
            let fp = sha256_hex(url.as_bytes());
            let included = transfer_included(decisions, &lkey, &fp);
            extras.push(ExtraItem {
                id: format!("extra:{frame_id}:{idx}"),
                logical_key: lkey,
                content_fingerprint: fp,
                category: ExtraCategory::UrlsAndTechnical,
                display_name: display_name.clone(),
                technical_id: frame_id.to_string(),
                source_label: origin.label(),
                original_value: url.clone(),
                result_value: if included { url.clone() } else { "Исключён".into() },
                language: None,
                description: None,
                editable_kind: None,
                editable_values: None,
                unknown_genre_codes: vec![],
                transferable: true,
                included,
                requires_explicit_exclusion: false,
                explicitly_excluded: !included,
                read_only: sf.read_only,
                accounting: if included {
                    AccountingStatus::Transferred
                } else {
                    AccountingStatus::ExplicitlyExcluded
                },
                issue_reason: None,
                slash_split_preview: None,
                slash_split_source_sha: None,
                picture_type: None,
                picture_mime: None,
                picture_blob: None,
                source_order: Some((origin.block_offset, origin.frame_index)),
                emission: if included {
                    ExtraEmission::Url {
                        id: frame_id.to_string(),
                        url: url.clone(),
                        status_flags: *sf,
                    }
                } else {
                    ExtraEmission::None
                },
            });
        }
        return;
    }

    let lkey = frame_id.to_string();
    let fp = sha256_hex(distinct[0].1.as_bytes());
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        extras.push(ExtraItem {
            id: format!("extra:{frame_id}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::UrlsAndTechnical,
            display_name,
            technical_id: frame_id.to_string(),
            source_label: distinct[0].0.label(),
            original_value: distinct[0].1.clone(),
            result_value: "Исключён".into(),
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: distinct[0].2.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((distinct[0].0.block_offset, distinct[0].0.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    let chosen_idx = resolve_candidate_conflict(
        &format!("conflict:{frame_id}"),
        ConflictKind::Id3v2Sources,
        &display_name,
        frame_id,
        &distinct
            .iter()
            .map(|(o, u, _)| (o.clone(), u.clone()))
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );
    let (origin, url, sf) = distinct[chosen_idx];
    extras.push(ExtraItem {
        id: format!("extra:{frame_id}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::UrlsAndTechnical,
        display_name,
        technical_id: frame_id.to_string(),
        source_label: origin.label(),
        original_value: url.clone(),
        result_value: url.clone(),
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sf.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((origin.block_offset, origin.frame_index)),
        emission: ExtraEmission::Url {
            id: frame_id.to_string(),
            url: url.clone(),
            status_flags: *sf,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_wxxx_extra(
    desc_key: &str,
    group: &[(SourceOrigin, RawTextComponent, String, FrameStatusFlags)],
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = format!("WXXX:{desc_key}");
    let display_name = if desc_key.is_empty() {
        "Пользовательский URL (WXXX)".into()
    } else {
        format!("URL: {desc_key}")
    };
    let mut distinct = Vec::new();
    for item in group {
        if merge_equivalent(&mut distinct, item, |a, b| a.2 == b.2, |d| d.3) {
            auto_notes.push(format!("{display_name}: объединены одинаковые копии"));
        }
    }
    if distinct.is_empty() {
        return;
    }
    let fp = fingerprint_keyed_sources(&lkey, group.iter().map(|(o, d, ..)| (o, d)));
    let included = transfer_included(decisions, &lkey, &fp);
    if !included {
        extras.push(ExtraItem {
            id: format!("extra:{lkey}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::UrlsAndTechnical,
            display_name,
            technical_id: format!("WXXX [{desc_key}]"),
            source_label: distinct[0].0.label(),
            original_value: distinct[0].2.clone(),
            result_value: "Исключён".into(),
            language: None,
            description: Some(desc_key.to_string()),
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: distinct[0].3.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((distinct[0].0.block_offset, distinct[0].0.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }
    let chosen_idx = resolve_candidate_conflict(
        &format!("conflict:{lkey}"),
        ConflictKind::Id3v2Sources,
        &display_name,
        "WXXX",
        &distinct
            .iter()
            .map(|(o, _, u, _)| (o.clone(), u.clone()))
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );
    let (origin, desc_comp, url, sf) = distinct[chosen_idx];
    let resolved_desc = check_component_encoding(
        &lkey,
        &format!("{display_name} (описание)"),
        origin,
        0,
        desc_comp,
        decisions,
        pending_encodings,
        decision_items,
    );
    extras.push(ExtraItem {
        id: format!("extra:{lkey}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::UrlsAndTechnical,
        display_name,
        technical_id: format!("WXXX [{resolved_desc}]"),
        source_label: origin.label(),
        original_value: url.clone(),
        result_value: url.clone(),
        language: None,
        description: Some(resolved_desc.clone()),
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sf.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((origin.block_offset, origin.frame_index)),
        emission: ExtraEmission::UserUrl {
            description: resolved_desc,
            url: url.clone(),
            status_flags: *sf,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_sylt_extra(
    lang: &str,
    desc_key: &str,
    group: &[(SourceOrigin, &RawId3v2Frame)],
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = format!("SYLT:{lang}:{desc_key}");
    let display_name = if desc_key.is_empty() {
        format!("Синхронизированный текст ({lang})")
    } else {
        format!("Синхронизированный текст «{desc_key}» ({lang})")
    };

    struct SyltCand<'a> {
        origin: SourceOrigin,
        frame: &'a RawId3v2Frame,
        timestamp_format: u8,
        content_type: u8,
        resolved_frags: Vec<(String, u32)>,
        canonical_key: String,
        copies: Vec<(SourceOrigin, &'a RawId3v2Frame)>,
    }

    let mut distinct: Vec<SyltCand<'_>> = Vec::new();
    let mut merged_count = 0usize;

    for (origin, f) in group {
        let ParsedFrameContent::SyncLyrics {
            timestamp_format,
            content_type,
            description,
            fragments,
            ..
        } = &f.content
        else {
            continue;
        };
        let resolved_desc = read_component(origin, 0, description, decisions);
        let resolved_frags: Vec<_> = fragments.iter().enumerate()
            .map(|(idx, fragment)| (read_component(origin, idx + 1, &fragment.text, decisions), fragment.timestamp))
            .collect();
        let canonical_frags: Vec<_> = resolved_frags.iter().map(|(text, time)| (to_nfc(text), time)).collect();
        let canonical_key = format!("{timestamp_format}:{content_type}:{:?}:{canonical_frags:?}", to_nfc(&resolved_desc));
        let candidate = SyltCand {
            origin: origin.clone(), frame: f, timestamp_format: *timestamp_format,
            content_type: *content_type, resolved_frags, canonical_key, copies: Vec::new(),
        };
        let equivalent = distinct.iter_mut().find_map(|existing| {
            if existing.canonical_key != candidate.canonical_key
                || (existing.frame.status_flags.read_only && f.status_flags.read_only
                    && existing.frame.readonly_logical_payload.as_ref().map(BlobData::sha256)
                        != f.readonly_logical_payload.as_ref().map(BlobData::sha256))
            {
                return None;
            }
            equivalent_preference(existing.frame.status_flags, f.status_flags)
                .map(|replace| (existing, replace))
        });
        if let Some((existing, replace)) = equivalent {
            if replace {
                let mut old = std::mem::replace(existing, candidate);
                existing.copies = std::mem::take(&mut old.copies);
                existing.copies.push((old.origin, old.frame));
            } else {
                existing.copies.push((candidate.origin, candidate.frame));
            }
            merged_count += 1;
        } else {
            distinct.push(candidate);
        }
    }

    if distinct.is_empty() {
        return;
    }
    if merged_count > 0 {
        auto_notes.push(format!("{display_name}: объединены эквивалентные копии ({merged_count})"));
    }

    let fingerprints: Vec<_> = distinct.iter().map(|candidate| {
        use std::fmt::Write;
        let mut key = candidate.canonical_key.clone();
        for (origin, frame) in std::iter::once((&candidate.origin, candidate.frame))
            .chain(candidate.copies.iter().map(|(origin, frame)| (origin, *frame)))
        {
            if let ParsedFrameContent::SyncLyrics { language, description, fragments, .. } = &frame.content {
                let _ = write!(key, "{origin:?}:{language}:{}|", frame.status_flags.to_v24_byte());
                for (idx, part) in std::iter::once(description).chain(fragments.iter().map(|fragment| &fragment.text)).enumerate() {
                    let encoding = selected_encoding(origin, idx, part, decisions);
                    let _ = write!(key, "{}:{}:{encoding:?}|", part.encoding_byte, part.raw_sha256);
                }
            }
        }
        sha256_hex(key.as_bytes())
    }).collect();
    let fp = sha256_hex(fingerprints.concat().as_bytes());
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        let first = &distinct[0];
        extras.push(ExtraItem {
            id: format!("extra:{lkey}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::CommentsAndLyrics,
            display_name,
            technical_id: format!("SYLT ({lang})"),
            source_label: first.origin.label(),
            original_value: format!("Фрагменты – {}", first.resolved_frags.len()),
            result_value: "Исключён".into(),
            language: Some(lang.to_string()),
            description: Some(desc_key.to_string()),
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: first.frame.status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((first.origin.block_offset, first.origin.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    // Build informative previews highlighting fragment timestamps, format, and first difference!
    let fmt_unit = |tf: u8| if tf == 2 { "мс" } else { "MPEG-кадры" };
    let first_diff_idx = if distinct.len() > 1 {
        let max_len = distinct.iter().map(|d| d.resolved_frags.len()).max().unwrap_or(0);
        (0..max_len).find(|&i| {
            let base = distinct[0].resolved_frags.get(i);
            distinct[1..].iter().any(|d| {
                match (base, d.resolved_frags.get(i)) {
                    (Some((ta, ma)), Some((tb, mb))) => ma != mb || !nfc_eq(ta, tb),
                    (None, None) => false,
                    _ => true,
                }
            })
        })
    } else {
        None
    };

    let cand_views: Vec<(SourceOrigin, String, String)> = distinct
        .iter()
        .zip(fingerprints)
        .map(|(d, fingerprint)| {
            let unit = fmt_unit(d.timestamp_format);
            let sample = if let Some(di) = first_diff_idx {
                if let Some((txt, ts)) = d.resolved_frags.get(di) {
                    format!("Фрагмент {} – «{txt}», {ts} {unit}", di + 1)
                } else {
                    format!("нет фр. #{}", di + 1)
                }
            } else {
                d.resolved_frags
                    .iter()
                    .take(2)
                    .map(|(t, ts)| format!("«{t}», {ts} {unit}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let prev = format!(
                "Фрагменты – {} · тип {} · {unit} · {sample}",
                d.resolved_frags.len(),
                d.content_type
            );
            (d.origin.clone(), prev, fingerprint)
        })
        .collect();

    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{lkey}"),
        ConflictKind::Id3v2Sources,
        &display_name,
        "SYLT",
        &cand_views,
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    let sel = &distinct[chosen_idx];
    for candidate in &distinct {
        for (origin, frame) in std::iter::once((&candidate.origin, candidate.frame))
            .chain(candidate.copies.iter().map(|(origin, frame)| (origin, *frame)))
        {
            if let ParsedFrameContent::SyncLyrics { description, fragments, .. } = &frame.content {
                for (idx, part) in std::iter::once(description).chain(fragments.iter().map(|fragment| &fragment.text)).enumerate() {
                    if part.needs_encoding_confirm
                        && (!candidate.copies.is_empty() || selected_encoding(origin, idx, part, decisions).is_some())
                    {
                        check_component_encoding(&lkey, &format!("{display_name} · часть {idx}"),
                            origin, idx, part, decisions, pending_encodings, decision_items);
                    }
                }
            }
        }
    }
    let ParsedFrameContent::SyncLyrics {
        language,
        timestamp_format,
        content_type,
        description,
        fragments,
        ..
    } = &sel.frame.content
    else {
        return;
    };

    let resolved_desc = check_component_encoding(
        &lkey,
        &format!("{display_name} (описание)"),
        &sel.origin,
        0,
        description,
        decisions,
        pending_encodings,
        decision_items,
    );
    let mut out_frags = Vec::with_capacity(fragments.len());
    for (idx, fr) in fragments.iter().enumerate() {
        let t = check_component_encoding(
            &lkey,
            &format!("{display_name} #{}", idx + 1),
            &sel.origin,
            idx + 1,
            &fr.text,
            decisions,
            pending_encodings,
            decision_items,
        );
        out_frags.push((t, fr.timestamp));
    }
    let summary = format!("Фрагменты с временными метками – {}", out_frags.len());
    extras.push(ExtraItem {
        id: format!("extra:{lkey}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::CommentsAndLyrics,
        display_name,
        technical_id: format!("SYLT ({lang})"),
        source_label: sel.origin.label(),
        original_value: summary.clone(),
        result_value: summary,
        language: Some(language.clone()),
        description: Some(resolved_desc.clone()),
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sel.frame.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((sel.origin.block_offset, sel.origin.frame_index)),
        emission: ExtraEmission::SyncLyrics {
            language: language.clone(),
            timestamp_format: *timestamp_format,
            content_type: *content_type,
            description: resolved_desc,
            fragments: out_frags,
            status_flags: sel.frame.status_flags,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_tipl_extra(
    target_id: &str,
    group: &[(SourceOrigin, &RawId3v2Frame)],
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = target_id.to_string();
    let display_name = if target_id == "TMCL" {
        "Музыканты и инструменты (TMCL)".to_string()
    } else {
        "Участники записи (TIPL)".to_string()
    };

    struct TiplCand<'a> {
        origin: &'a SourceOrigin,
        frame: &'a RawId3v2Frame,
        pairs: &'a [(RawTextComponent, RawTextComponent)],
        resolved_pairs: Vec<(String, String)>,
    }

    let mut distinct: Vec<Vec<TiplCand<'_>>> = Vec::new();

    for (origin, f) in group {
        let ParsedFrameContent::InvolvedPeople { pairs, .. } = &f.content else {
            continue;
        };
        let resolved_pairs: Vec<_> = pairs.iter().enumerate().map(|(idx, (role, name))| {
            (read_component(origin, idx * 2, role, decisions),
             read_component(origin, idx * 2 + 1, name, decisions))
        }).collect();
        let equivalent = distinct.iter_mut().find_map(|sources| {
            let winner = &sources[0];
            if winner.frame.status_flags.read_only && f.status_flags.read_only
                && winner.frame.readonly_logical_payload.as_ref().map(BlobData::sha256)
                    != f.readonly_logical_payload.as_ref().map(BlobData::sha256)
            {
                return None;
            }
            let same_pairs = winner.resolved_pairs.len() == resolved_pairs.len()
                && winner.resolved_pairs
                    .iter()
                    .zip(&resolved_pairs)
                    .all(|((ra, pa), (rb, pb))| nfc_eq(ra, rb) && nfc_eq(pa, pb));
            if same_pairs {
                equivalent_preference(winner.frame.status_flags, f.status_flags)
                    .map(|replace| (sources, replace))
            } else {
                None
            }
        });
        let candidate = TiplCand { origin, frame: f, pairs, resolved_pairs };
        if let Some((sources, replace)) = equivalent {
            let copy = if replace { std::mem::replace(&mut sources[0], candidate) } else { candidate };
            sources.push(copy);
        } else {
            distinct.push(vec![candidate]);
        }
    }

    if distinct.is_empty() {
        return;
    }
    let fingerprints: Vec<_> = distinct.iter().map(|sources| {
        use std::fmt::Write;

        let pairs: Vec<_> = sources[0].resolved_pairs.iter()
            .map(|(role, name)| (to_nfc(role), to_nfc(name))).collect();
        let mut key = format!("{pairs:?}");
        for source in sources {
            let _ = write!(key, "{:?}:{}|", source.origin, source.frame.status_flags.to_v24_byte());
            for (idx, part) in source.pairs.iter().flat_map(|(role, name)| [role, name]).enumerate() {
                let encoding = selected_encoding(source.origin, idx, part, decisions);
                let _ = write!(key, "{}:{}:{encoding:?}|", part.encoding_byte, part.raw_sha256);
            }
        }
        sha256_hex(key.as_bytes())
    }).collect();
    let fp = sha256_hex(fingerprints.concat().as_bytes());
    let included = transfer_included(decisions, &lkey, &fp);

    let format_pairs = |pairs: &[(String, String)]| -> String {
        pairs
            .iter()
            .map(|(r, p)| format!("{r}: {p}"))
            .collect::<Vec<_>>()
            .join("; ")
    };

    if !included {
        let first = &distinct[0][0];
        extras.push(ExtraItem {
            id: format!("extra:{target_id}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::GenresAndPeople,
            display_name,
            technical_id: target_id.to_string(),
            source_label: first.origin.label(),
            original_value: format_pairs(&first.resolved_pairs),
            result_value: "Исключён".into(),
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: first.frame.status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: None,
            source_order: Some((first.origin.block_offset, first.origin.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    let naive_previews: Vec<String> = distinct
        .iter()
        .map(|sources| format_pairs(&sources[0].resolved_pairs))
        .collect();
    let mut seen_naive = HashSet::new();
    let has_collision = naive_previews.iter().any(|s| !seen_naive.insert(to_nfc(s)));
    let cand_views: Vec<(SourceOrigin, String, String)> = distinct
        .iter()
        .zip(naive_previews.iter())
        .zip(fingerprints)
        .map(|((sources, naive), fingerprint)| {
            let d = &sources[0];
            let prev = if has_collision {
                let explicit = d
                    .resolved_pairs
                    .iter()
                    .map(|(r, p)| format!("{r:?} → {p:?}"))
                    .collect::<Vec<_>>()
                    .join(" | ");
                format!("{explicit} ({} пар)", d.resolved_pairs.len())
            } else {
                naive.clone()
            };
            (d.origin.clone(), prev, fingerprint)
        })
        .collect();

    let chosen_idx = resolve_candidate_conflict_with_keys(
        &format!("conflict:{target_id}"),
        ConflictKind::Id3v2Sources,
        &display_name,
        target_id,
        &cand_views,
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    for (index, sources) in distinct.iter().enumerate() {
        let mut provisional = false;
        for source in sources {
            for (idx, (role, name)) in source.pairs.iter().enumerate() {
                for (offset, label, part) in [(0, "роль", role), (1, "имя", name)] {
                    let part_index = idx * 2 + offset;
                    let confirmed = selected_encoding(source.origin, part_index, part, decisions)
                        .is_some_and(|encoding| decode_legacy(&part.raw_bytes, encoding).is_some());
                    if (part.needs_encoding_confirm && (sources.len() > 1 || confirmed)) || index == chosen_idx {
                        check_component_encoding(target_id, &format!("{display_name} · пара {} · {label}", idx + 1),
                            source.origin, part_index, part, decisions, pending_encodings, decision_items);
                    }
                    provisional |= part.needs_encoding_confirm && !confirmed;
                }
            }
        }
        if sources.len() > 1 {
            let note = if provisional {
                format!("{display_name}: совпадение пар зависит от чтения – после подтверждения сравнение повторится")
            } else {
                format!("{display_name}: объединены эквивалентные копии ({})", sources.len() - 1)
            };
            auto_notes.push(note);
        }
    }
    let sel = &distinct[chosen_idx][0];
    let out_pairs = sel.resolved_pairs.clone();
    let res_summary = format_pairs(&out_pairs);
    extras.push(ExtraItem {
        id: format!("extra:{target_id}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::GenresAndPeople,
        display_name,
        technical_id: target_id.to_string(),
        source_label: sel.origin.label(),
        original_value: res_summary.clone(),
        result_value: res_summary,
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sel.frame.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: None,
        source_order: Some((sel.origin.block_offset, sel.origin.frame_index)),
        emission: ExtraEmission::InvolvedPeople {
            id: target_id.to_string(),
            pairs: out_pairs,
            status_flags: sel.frame.status_flags,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_pcnt_extra(
    group: &[(SourceOrigin, &RawId3v2Frame)],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = "PCNT".to_string();
    let display_name = "Счётчик воспроизведений (PCNT)".to_string();

    struct PcntCand<'a> {
        origin: SourceOrigin,
        frame: &'a RawId3v2Frame,
        payload: BlobData,
        counter_str: String,
        canonical_key: String,
    }

    let mut distinct: Vec<PcntCand<'_>> = Vec::new();
    let mut merged_count = 0usize;

    for (origin, f) in group {
        let ParsedFrameContent::Pcnt {
            counter_bytes,
            raw_payload,
        } = &f.content
        else {
            continue;
        };
        let sha = raw_payload.sha256();
        let counter_str = format_pcnt_counter(counter_bytes);
        let candidate = PcntCand {
            origin: origin.clone(),
            frame: *f,
            payload: raw_payload.clone(),
            counter_str,
            canonical_key: sha,
        };
        if merge_equivalent(&mut distinct, candidate,
            |a, b| a.canonical_key == b.canonical_key, |item| item.frame.status_flags)
        {
            merged_count += 1;
        }
    }
    if distinct.is_empty() {
        return;
    }
    if merged_count > 0 {
        auto_notes.push(format!(
            "{display_name}: объединены совпадающие копии ({merged_count})"
        ));
    }

    let fp = sha256_hex(
        distinct
            .iter()
            .map(|d| format!("{}:{}|", d.origin.label(), d.canonical_key))
            .collect::<String>()
            .as_bytes(),
    );
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        let first = &distinct[0];
        extras.push(ExtraItem {
            id: "extra:PCNT".into(),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::OpaqueAndCustom,
            display_name,
            technical_id: "PCNT".into(),
            source_label: first.origin.label(),
            original_value: first.counter_str.clone(),
            result_value: "Исключён".into(),
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: first.frame.status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: Some(first.payload.clone()),
            source_order: Some((first.origin.block_offset, first.origin.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    let mut seen_num = HashSet::new();
    let num_collision = distinct
        .iter()
        .any(|d| !seen_num.insert(d.counter_str.clone()));
    let cand_views: Vec<(SourceOrigin, String, String)> = distinct
        .iter()
        .map(|d| {
            let prev = if num_collision {
                format!("{} ({} Б)", d.counter_str, d.payload.logical_len())
            } else {
                d.counter_str.clone()
            };
            (d.origin.clone(), prev, d.canonical_key.clone())
        })
        .collect();

    let chosen_idx = resolve_candidate_conflict_with_keys(
        "conflict:PCNT",
        ConflictKind::Id3v2Sources,
        &display_name,
        "PCNT",
        &cand_views,
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    let sel = &distinct[chosen_idx];
    extras.push(ExtraItem {
        id: "extra:PCNT".into(),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::OpaqueAndCustom,
        display_name,
        technical_id: "PCNT".into(),
        source_label: sel.origin.label(),
        original_value: sel.counter_str.clone(),
        result_value: sel.counter_str.clone(),
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: sel.frame.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: Some(sel.payload.clone()),
        source_order: Some((sel.origin.block_offset, sel.origin.frame_index)),
        emission: ExtraEmission::Opaque {
            id: "PCNT".into(),
            status_flags: sel.frame.status_flags,
            payload: sel.payload.clone(),
            exact_v24_header: sel.frame.exact_v24_header,
        },
    });
}

#[allow(clippy::too_many_arguments)]
fn build_mcdi_extra(
    group: &[(SourceOrigin, &RawId3v2Frame)],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) -> (bool, Option<usize>) {
    let lkey = "MCDI".to_string();
    let display_name = "Идентификатор CD (MCDI)".to_string();
    let mut distinct: Vec<(SourceOrigin, &RawId3v2Frame, BlobData)> = Vec::new();
    let mut merged_count = 0usize;
    for (origin, f) in group {
        let ParsedFrameContent::Mcdi { toc } = &f.content else {
            continue;
        };
        let sha = toc.sha256();
        if merge_equivalent(&mut distinct, (origin.clone(), *f, toc.clone()),
            |d, _| d.2.sha256() == sha, |d| d.1.status_flags)
        {
            merged_count += 1;
        }
    }
    if distinct.is_empty() {
        return (false, None);
    }
    if merged_count > 0 {
        auto_notes.push(format!(
            "{display_name}: объединены совпадающие копии ({merged_count})"
        ));
    }

    let fp = distinct[0].2.sha256();
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        let (origin, f, toc) = &distinct[0];
        extras.push(ExtraItem {
            id: format!("mcdi:{}:{}", origin.block_offset, origin.frame_index),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::OpaqueAndCustom,
            display_name,
            technical_id: "MCDI".into(),
            source_label: origin.label(),
            original_value: format!("Бинарные данные, {} Б", toc.logical_len()),
            result_value: "Исключён".into(),
            language: None,
            description: None,
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: f.status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: Some(toc.clone()),
            source_order: Some((origin.block_offset, origin.frame_index)),
            emission: ExtraEmission::None,
        });
        return (false, None);
    }

    let chosen_idx = resolve_candidate_conflict_with_keys(
        "conflict:MCDI",
        ConflictKind::Id3v2Sources,
        &display_name,
        "MCDI",
        &distinct
            .iter()
            .map(|(o, _, toc)| {
                let sha = toc.sha256();
                (
                    o.clone(),
                    format!("{} Б (SHA {})", toc.logical_len(), &sha[..8]),
                    sha,
                )
            })
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );

    let (origin, f, toc) = &distinct[chosen_idx];
    let idx = extras.len();
    extras.push(ExtraItem {
        id: format!("mcdi:{}:{}", origin.block_offset, origin.frame_index),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::OpaqueAndCustom,
        display_name,
        technical_id: "MCDI".into(),
        source_label: origin.label(),
        original_value: format!("Бинарные данные, {} Б", toc.logical_len()),
        result_value: format!("Переносится ({} Б)", toc.logical_len()),
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: f.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: Some(toc.clone()),
        source_order: Some((origin.block_offset, origin.frame_index)),
        emission: ExtraEmission::Opaque {
            id: "MCDI".into(),
            status_flags: f.status_flags,
            payload: toc.clone(),
            exact_v24_header: f.exact_v24_header,
        },
    });
    (true, Some(idx))
}

#[allow(clippy::too_many_arguments)]
fn build_keyed_opaque_extra(
    frame_id: &str,
    base_name: &str,
    key: &str,
    group: &[(SourceOrigin, &RawId3v2Frame)],
    decisions: &UserDecisions,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) {
    let lkey = format!("{frame_id}:{key}");
    let display_name = if key.is_empty() {
        base_name.to_string()
    } else {
        format!("{base_name}: {key}")
    };

    // Extract raw logical payload for each candidate and deduplicate identical payloads!
    let mut distinct: Vec<(SourceOrigin, &RawId3v2Frame, BlobData, Option<[u8; 10]>, String)> =
        Vec::new();
    for (origin, f) in group {
        let (blob, preview) = match &f.content {
            ParsedFrameContent::Ufid { raw_payload, identifier, .. } => {
                (raw_payload.clone(), format!("{} Б", identifier.logical_len()))
            }
            ParsedFrameContent::Priv { raw_payload, data, .. } => {
                (raw_payload.clone(), format!("{} Б", data.logical_len()))
            }
            ParsedFrameContent::Popm { raw_payload, rating, .. } => {
                (raw_payload.clone(), format!("Оценка {rating}/255"))
            }
            ParsedFrameContent::Geob {
                raw_payload,
                mime_preview,
                filename_preview,
                ..
            } => (
                raw_payload.clone(),
                format!(
                    "{} {} ({} Б)",
                    mime_preview,
                    filename_preview,
                    raw_payload.logical_len()
                )
                .trim()
                .to_string(),
            ),
            _ => continue,
        };
        let exact_hdr = f.exact_v24_header;
        let sha = blob.sha256();
        if merge_equivalent(&mut distinct, (origin.clone(), *f, blob, exact_hdr, preview),
            |d, _| d.2.sha256() == sha, |d| d.1.status_flags)
        {
            auto_notes.push(format!("{display_name}: объединены идентичные записи"));
        }
    }
    if distinct.is_empty() {
        return;
    }

    let fp = distinct[0].2.sha256();
    let included = transfer_included(decisions, &lkey, &fp);

    if !included {
        extras.push(ExtraItem {
            id: format!("extra:{lkey}"),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::OpaqueAndCustom,
            display_name,
            technical_id: format!("{frame_id} [{key}]"),
            source_label: distinct[0].0.label(),
            original_value: distinct[0].4.clone(),
            result_value: "Исключён".into(),
            language: None,
            description: Some(key.to_string()),
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included: false,
            requires_explicit_exclusion: false,
            explicitly_excluded: true,
            read_only: distinct[0].1.status_flags.read_only,
            accounting: AccountingStatus::ExplicitlyExcluded,
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: None,
            picture_mime: None,
            picture_blob: Some(distinct[0].2.clone()),
            source_order: Some((distinct[0].0.block_offset, distinct[0].0.frame_index)),
            emission: ExtraEmission::None,
        });
        return;
    }

    // Note: PRIV allows multiple frames with same owner if data differs per ID3v2.4 spec?
    // Wait: T6 says "UFID/PRIV – по владельцу, POPM – по адресу. Две разные записи с одинаковым
    // ключом, если формат не допускает их совместно, образуют конфликт; идентичные объединяются".
    // In ID3v2.4: UFID, POPM, GEOB require unique owner/email/description; PRIV technically allows
    // multiple with different contents, whereas UFID/POPM/GEOB do NOT!
    if frame_id == "PRIV" {
        for (origin, f, blob, exact_hdr, preview) in distinct {
            let sub_fp = blob.sha256();
            let sub_lkey = format!("PRIV:{key}:{sub_fp}");
            let sub_inc = transfer_included(decisions, &sub_lkey, &sub_fp);
            extras.push(ExtraItem {
                id: format!("extra:{sub_lkey}"),
                logical_key: sub_lkey,
                content_fingerprint: sub_fp,
                category: ExtraCategory::OpaqueAndCustom,
                display_name: display_name.clone(),
                technical_id: format!("PRIV [{key}]"),
                source_label: origin.label(),
                original_value: preview.clone(),
                result_value: if sub_inc { preview } else { "Исключён".into() },
                language: None,
                description: Some(key.to_string()),
                editable_kind: None,
                editable_values: None,
                unknown_genre_codes: vec![],
                transferable: true,
                included: sub_inc,
                requires_explicit_exclusion: false,
                explicitly_excluded: !sub_inc,
                read_only: f.status_flags.read_only,
                accounting: if sub_inc {
                    AccountingStatus::Transferred
                } else {
                    AccountingStatus::ExplicitlyExcluded
                },
                issue_reason: None,
                slash_split_preview: None,
                slash_split_source_sha: None,
                picture_type: None,
                picture_mime: None,
                picture_blob: Some(blob.clone()),
                source_order: Some((origin.block_offset, origin.frame_index)),
                emission: if sub_inc {
                    ExtraEmission::Opaque {
                        id: "PRIV".into(),
                        status_flags: f.status_flags,
                        payload: blob,
                        exact_v24_header: exact_hdr,
                    }
                } else {
                    ExtraEmission::None
                },
            });
        }
        return;
    }

    let chosen_idx = resolve_candidate_conflict(
        &format!("conflict:{lkey}"),
        ConflictKind::Id3v2Sources,
        &display_name,
        frame_id,
        &distinct
            .iter()
            .map(|(o, _, _, _, prev)| (o.clone(), prev.clone()))
            .collect::<Vec<_>>(),
        decisions,
        conflicts,
        auto_notes,
        decision_items,
    );
    let (origin, f, blob, exact_hdr, preview) = &distinct[chosen_idx];
    extras.push(ExtraItem {
        id: format!("extra:{lkey}"),
        logical_key: lkey,
        content_fingerprint: fp,
        category: ExtraCategory::OpaqueAndCustom,
        display_name,
        technical_id: format!("{frame_id} [{key}]"),
        source_label: origin.label(),
        original_value: preview.clone(),
        result_value: preview.clone(),
        language: None,
        description: Some(key.to_string()),
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: true,
        included: true,
        requires_explicit_exclusion: false,
        explicitly_excluded: false,
        read_only: f.status_flags.read_only,
        accounting: AccountingStatus::Transferred,
        issue_reason: None,
        slash_split_preview: None,
        slash_split_source_sha: None,
        picture_type: None,
        picture_mime: None,
        picture_blob: Some(blob.clone()),
        source_order: Some((origin.block_offset, origin.frame_index)),
        emission: ExtraEmission::Opaque {
            id: frame_id.to_string(),
            status_flags: f.status_flags,
            payload: blob.clone(),
            exact_v24_header: *exact_hdr,
        },
    });
}

// ============================================================================
// Picture Resolution & T6 Constraints
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn resolve_pictures(
    front_cands: &[PictureCandidate],
    other_cands: &[PictureCandidate],
    front_edit: &FieldEdit<NewPictureData>,
    decisions: &UserDecisions,
    pending_encodings: &mut Vec<PendingEncodingItem>,
    conflicts: &mut Vec<ConflictItem>,
    auto_notes: &mut Vec<String>,
    decision_items: &mut Vec<DecisionItem>,
    extras: &mut Vec<ExtraItem>,
) -> (Option<FrontCoverView>, Option<FramePosition>) {
    // 1. Deduplicate identical other pictures (same picture_type, same NFC description, same image sha256)
    let mut distinct_others: Vec<&PictureCandidate> = Vec::new();
    for p in other_cands {
        let sha = p.data.sha256();
        let desc = decoded_description(&p.origin, &p.description, decisions);
        if merge_equivalent(&mut distinct_others, p, |d, _| {
            d.picture_type == p.picture_type && d.mime_type == p.mime_type
                && decoded_description(&d.origin, &d.description, decisions) == desc
                && d.data.sha256() == sha
        }, |d| d.status_flags) {
            auto_notes.push(format!(
                "Изображение ({}): объединены идентичные копии",
                picture_type_label(p.picture_type)
            ));
        }
    }

    // Add other pictures to `extras` (managed ONLY in Additional Metadata per T6!)
    for (idx, p) in distinct_others.iter().enumerate() {
        let sha = p.data.sha256();
        let desc_nfc = decoded_description(&p.origin, &p.description, decisions);
        let desc_hash = sha256_hex(desc_nfc.as_bytes());
        // Include NFC description hash in key & fingerprint so identical images with distinct descriptions
        // (e.g. "A" and "B") toggle independently (Finding 11!)
        let base_key = picture_key(p.picture_type, &p.mime_type, &sha, &desc_nfc);
        let multiple = distinct_others.iter().filter(|other| {
            other.picture_type == p.picture_type && other.mime_type == p.mime_type
                && other.data.sha256() == sha
                && decoded_description(&other.origin, &other.description, decisions) == desc_nfc
        }).count() > 1;
        let lkey = if multiple {
            format!("{base_key}:{}:{}", p.origin.block_offset, p.origin.frame_index)
        } else {
            base_key
        };
        let fp = fingerprint_keyed_sources(&lkey, other_cands.iter().filter(|other| {
            other.picture_type == p.picture_type && other.mime_type == p.mime_type
                && other.data.sha256() == sha
                && decoded_description(&other.origin, &other.description, decisions) == desc_nfc
        }).map(|other| (&other.origin, &other.description)));
        let included = transfer_included(decisions, &lkey, &fp);

        let desc_resolved = if included {
            check_component_encoding(
                &lkey,
                &format!("Описание изображения ({})", picture_type_label(p.picture_type)),
                &p.origin,
                0,
                &p.description,
                decisions,
                pending_encodings,
                decision_items,
            )
        } else {
            read_component(&p.origin, 0, &p.description, decisions)
        };

        extras.push(ExtraItem {
            id: format!(
                "pic_other:{idx}:{}:{}",
                &sha[..8.min(sha.len())],
                &desc_hash[..8.min(desc_hash.len())]
            ),
            logical_key: lkey,
            content_fingerprint: fp,
            category: ExtraCategory::Pictures,
            display_name: picture_type_label(p.picture_type).to_string(),
            technical_id: format!("APIC (type {})", p.picture_type),
            source_label: p.origin.label(),
            original_value: format!(
                "{}, {} Б{}",
                p.mime_type,
                p.data.logical_len(),
                if desc_resolved.is_empty() {
                    String::new()
                } else {
                    format!(", «{desc_resolved}»")
                }
            ),
            result_value: if included {
                "Переносится".into()
            } else {
                "Исключено".into()
            },
            language: None,
            description: Some(desc_resolved.clone()),
            editable_kind: None,
            editable_values: None,
            unknown_genre_codes: vec![],
            transferable: true,
            included,
            requires_explicit_exclusion: false,
            explicitly_excluded: !included,
            read_only: p.status_flags.read_only,
            accounting: if included {
                AccountingStatus::Transferred
            } else {
                AccountingStatus::ExplicitlyExcluded
            },
            issue_reason: None,
            slash_split_preview: None,
            slash_split_source_sha: None,
            picture_type: Some(p.picture_type),
            picture_mime: Some(p.mime_type.clone()),
            picture_blob: Some(p.data.clone()),
            source_order: Some((p.origin.block_offset, p.origin.frame_index)),
            emission: if included {
                ExtraEmission::Picture {
                    mime_type: p.mime_type.clone(),
                    picture_type: p.picture_type,
                    description: desc_resolved,
                    data: p.data.clone(),
                    status_flags: p.status_flags,
                }
            } else {
                ExtraEmission::None
            },
        });
    }

    // 2. Resolve front cover (type 3, managed ONLY in main form per T6!)
    let mut front_win_pos: Option<(u64, usize)> = None;
    let front_cover = match front_edit {
        FieldEdit::Clear => None,
        FieldEdit::Set(new_pic) => {
            Some(FrontCoverView {
                present: true,
                mime_type: new_pic.mime_type.clone(),
                description: String::new(), // Assigned once the final set of pictures is known.
                byte_len: new_pic.bytes.len(),
                sha256: new_pic.sha256.clone(),
                source_label: new_pic
                    .filename_hint
                    .clone()
                    .unwrap_or_else(|| "Новая обложка".into()),
                is_user_replaced: true,
                blob: Some(BlobData::from_arc(new_pic.bytes.clone())),
                status_flags: FrameStatusFlags::default(),
            })
        }
        FieldEdit::Unchanged => {
            // Deduplicate identical front covers
            let mut distinct_fronts: Vec<&PictureCandidate> = Vec::new();
            for p in front_cands {
                let sha = p.data.sha256();
                let description = decoded_description(&p.origin, &p.description, decisions);
                if merge_equivalent(&mut distinct_fronts, p, |d, _| {
                    d.mime_type == p.mime_type && d.data.sha256() == sha
                        && decoded_description(&d.origin, &d.description, decisions) == description
                }, |d| d.status_flags) {
                    auto_notes.push("Передняя обложка: объединены идентичные копии".into());
                }
            }
            if distinct_fronts.is_empty() {
                None
            } else {
                let chosen_idx = if distinct_fronts.len() > 1 {
                    let chosen = resolve_candidate_conflict_with_keys(
                        "conflict:APIC_FRONT",
                        ConflictKind::FrontCover,
                        "Передняя обложка",
                        "APIC",
                        &distinct_fronts
                            .iter()
                            .map(|p| {
                                (
                                    p.origin.clone(),
                                    format!(
                                        "{}, {} Б{}",
                                        p.mime_type,
                                        p.data.logical_len(),
                                        if p.description.decoded_initial.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" («{}»)", read_component(&p.origin, 0, &p.description, decisions))
                                        }
                                    ),
                                    format!("{:?}", (&p.mime_type, p.data.sha256(),
                                        decoded_description(&p.origin, &p.description, decisions),
                                        p.status_flags.to_v24_byte())),
                                )
                            })
                            .collect::<Vec<_>>(),
                        decisions,
                        conflicts,
                        auto_notes,
                        decision_items,
                    );
                    let conflict = conflicts.last_mut().expect("multiple front covers create a conflict");
                    for (candidate, picture) in conflict.candidates.iter_mut().zip(&distinct_fronts) {
                        let origin = &picture.origin;
                        candidate.source_label = format!("{} · блок {} · кадр {}", origin.label(),
                            origin.block_offset, origin.frame_index + 1);
                        candidate.cover = Some(CoverChoiceView {
                            sha256: picture.data.sha256(),
                            can_preview: crate::cover_image::preview_mime(&picture.mime_type).is_some()
                                && (1..=crate::cover_image::MAX_PREVIEW_FILE_BYTES).contains(&picture.data.logical_len()),
                            position: Some((origin.block_offset, origin.frame_index)),
                        });
                    }
                    chosen
                } else {
                    0
                };
                let sel = distinct_fronts[chosen_idx];
                if sel.origin.kind.is_id3v2() {
                    front_win_pos = Some((sel.origin.block_offset, sel.origin.frame_index));
                }
                let desc = check_component_encoding(
                    "APIC_FRONT",
                    "Описание передней обложки",
                    &sel.origin,
                    0,
                    &sel.description,
                    decisions,
                    pending_encodings,
                    decision_items,
                );
                Some(FrontCoverView {
                    present: true,
                    mime_type: sel.mime_type.clone(),
                    description: desc,
                    byte_len: sel.data.logical_len(),
                    sha256: sel.data.sha256(),
                    source_label: sel.origin.label(),
                    is_user_replaced: false,
                    blob: Some(sel.data.clone()),
                    status_flags: sel.status_flags,
                })
            }
        }
    };

    (front_cover, front_win_pos)
}

fn add_picture_constraints(
    front_cover: Option<&mut FrontCoverView>,
    extras: &[ExtraItem],
    decision_items: &mut Vec<DecisionItem>,
) {
    // Check the pictures left after all explicit frame exclusions.
    let kept_other_descs: Vec<_> = extras.iter().enumerate()
        .filter(|(_, item)| item.included)
        .filter_map(|(idx, item)| item.picture_type.zip(item.description.as_deref())
            .map(|(kind, description)| (idx, description, kind)))
        .collect();
    //    - At most one type 1 (32x32 PNG icon)
    //    - At most one type 2 (other file icon)
    //    - All kept pictures must have distinct NFC descriptions!
    let type1_count = kept_other_descs.iter().filter(|(_, _, t)| *t == 1).count();
    if type1_count > 1 {
        decision_items.push(DecisionItem {
            id: "pic_constraint:type1".into(),
            category: DecisionCategory::PictureConflict,
            label: "Несколько иконок (type 1)".into(),
            reason: format!(
                "В теге присутствует {type1_count} изображений типа 1 (иконка 32×32). ID3v2.4 допускает не более одного – исключите лишние в дополнительных данных."
            ),
        });
    }
    let type2_count = kept_other_descs.iter().filter(|(_, _, t)| *t == 2).count();
    if type2_count > 1 {
        decision_items.push(DecisionItem {
            id: "pic_constraint:type2".into(),
            category: DecisionCategory::PictureConflict,
            label: "Несколько иконок (type 2)".into(),
            reason: format!(
                "В теге присутствует {type2_count} изображений типа 2 (прочая иконка). ID3v2.4 допускает не более одного – исключите лишние в дополнительных данных."
            ),
        });
    }

    // Check duplicate NFC descriptions across ALL kept pictures (front cover + kept other pictures)
    let mut desc_owners: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(fc) = front_cover {
        if fc.is_user_replaced {
            let occupied: HashSet<_> = kept_other_descs.iter().map(|(_, desc, _)| to_nfc(desc)).collect();
            fc.description = std::iter::once("Front cover".to_owned())
                .chain((2..).map(|n| format!("Front cover ({n})")))
                .find(|description| !occupied.contains(description))
                .expect("a finite set of descriptions leaves a free number");
        }
        desc_owners
            .entry(to_nfc(&fc.description))
            .or_default()
            .push("Передняя обложка".into());
    }
    for (ex_idx, desc, pt) in &kept_other_descs {
        desc_owners
            .entry(to_nfc(desc))
            .or_default()
            .push(format!("{} (#{})", picture_type_label(*pt), ex_idx + 1));
    }
    for (desc_nfc, owners) in desc_owners {
        if owners.len() > 1 {
            let desc_label = if desc_nfc.is_empty() {
                "<пустое описание>".to_string()
            } else {
                format!("«{desc_nfc}»")
            };
            decision_items.push(DecisionItem {
                id: format!("pic_constraint:desc:{}", &sha256_hex(desc_nfc.as_bytes())[..8]),
                category: DecisionCategory::PictureConflict,
                label: "Одинаковое описание изображений".into(),
                reason: format!(
                    "Разные изображения ({}) имеют одинаковое описание {desc_label}. ID3v2.4 требует уникального описания для каждой картинки – исключите лишние или замените переднюю обложку.",
                    owners.join(", ")
                ),
            });
        }
    }

}

pub fn picture_type_label(t: u8) -> &'static str {
    match t {
        0 => "Прочее изображение",
        1 => "Иконка 32×32 PNG (type 1)",
        2 => "Прочая иконка (type 2)",
        3 => "Передняя обложка",
        4 => "Задняя обложка",
        5 => "Страница буклета",
        6 => "Носитель (диск)",
        7 => "Ведущий исполнитель",
        8 => "Исполнитель",
        9 => "Дирижёр",
        10 => "Группа / оркестр",
        11 => "Композитор",
        12 => "Автор текста",
        13 => "Место записи",
        14 => "Во время записи",
        15 => "Во время выступления",
        16 => "Кадр из видео",
        17 => "Яркая цветная рыба",
        18 => "Иллюстрация",
        19 => "Логотип исполнителя",
        20 => "Логотип издателя",
        _ => "Изображение",
    }
}

pub fn friendly_frame_name(id: &str) -> String {
    match id {
        "TIT1" => "Группа / раздел (TIT1)".into(),
        "TIT2" => "Название трека (TIT2)".into(),
        "TIT3" => "Подзаголовок / уточнение (TIT3)".into(),
        "TPE1" => "Исполнитель (TPE1)".into(),
        "TPE2" => "Исполнитель альбома (TPE2)".into(),
        "TPE3" => "Дирижёр (TPE3)".into(),
        "TPE4" => "Ремикс / обработка (TPE4)".into(),
        "TALB" => "Альбом (TALB)".into(),
        "TOAL" => "Исходный альбом (TOAL)".into(),
        "TOPE" => "Исходный исполнитель (TOPE)".into(),
        "TDOR" => "Исходный год выпуска (TDOR)".into(),
        "TDRL" => "Дата релиза (TDRL)".into(),
        "TDRC" => "Дата записи (TDRC)".into(),
        "TLAN" => "Язык (TLAN)".into(),
        "TMED" => "Тип носителя (TMED)".into(),
        "TSSE" => "Кодировщик (TSSE)".into(),
        "TENC" => "Кем закодировано (TENC)".into(),
        "TPUB" => "Издатель / лейбл (TPUB)".into(),
        "TCOP" => "Авторские права (TCOP)".into(),
        "TBPM" => "Темп BPM (TBPM)".into(),
        "TKEY" => "Тональность (TKEY)".into(),
        "TLEN" => "Длительность в теге (TLEN)".into(),
        "TSRC" => "Код ISRC (TSRC)".into(),
        "TCMP" => "Сборник iTunes (TCMP)".into(),
        "GRP1" => "Группировка iTunes (GRP1)".into(),
        "WOAF" => "URL аудиофайла (WOAF)".into(),
        "WOAR" => "URL исполнителя (WOAR)".into(),
        "WOAS" => "URL источника (WOAS)".into(),
        "WCOM" => "Коммерческая ссылка (WCOM)".into(),
        "WCOP" => "Ссылка на права (WCOP)".into(),
        "WPUB" => "URL издателя (WPUB)".into(),
        "WORS" => "URL интернет-радио (WORS)".into(),
        "WPAY" => "URL оплаты (WPAY)".into(),
        "RVA2" => "Регулировка громкости (RVA2)".into(),
        "ETCO" => "Временные коды событий (ETCO)".into(),
        "MLLT" => "Таблица поиска MPEG (MLLT)".into(),
        "SYTC" => "Коды темпа (SYTC)".into(),
        "RVRB" => "Реверберация (RVRB)".into(),
        "POSS" => "Синхронизация позиции (POSS)".into(),
        other => format!("Кадр {other}"),
    }
}

enum TransferRestriction {
    TagAlter,
    FileAlter,
}

fn transfer_restriction(flags: FrameStatusFlags, other_blocks_removed: bool) -> Option<TransferRestriction> {
    if flags.tag_alter_preservation {
        Some(TransferRestriction::TagAlter)
    } else if flags.file_alter_preservation && other_blocks_removed {
        Some(TransferRestriction::FileAlter)
    } else {
        None
    }
}

fn changes_outside_id3_block(scanned: &ScannedFile) -> bool {
    scanned.id3v1.is_some() || !scanned.apev2_blocks.is_empty()
        || !scanned.lyrics3_blocks.is_empty() || scanned.id3v2_blocks.len() > 1
}

/// Account for the resolved source records, without reading the array sent to the writer.
pub fn build_source_accounting_expectations(
    scanned: &ScannedFile,
    analyzed: &AnalyzedFile,
    edits: &ManualEdits,
    decisions: &UserDecisions,
) -> SourceAccountingExpectations {
    let mut acc = SourceAccountingExpectations::default();
    let source_frames: HashMap<_, _> = scanned.id3v2_blocks.iter()
        .flat_map(|block| block.frames.iter().map(move |frame| ((block.offset, frame.frame_index), frame)))
        .collect();

    let other_blocks_removed = changes_outside_id3_block(scanned);
    let restricted = |frame: &RawId3v2Frame| {
        !analyzed.is_already_compliant_unchanged
            && transfer_restriction(frame.status_flags, other_blocks_removed).is_some()
    };
    dates::resolve(
        scanned, edits, decisions, &source_frames, !analyzed.is_already_compliant_unchanged,
        other_blocks_removed,
    ).account(&source_frames, &mut acc);

    for basic in &analyzed.basic_sources {
        let flags = basic.flags;
        let source = basic.position.and_then(|pos| source_frames.get(&pos).copied());
        let id = if basic.id == "APIC_FRONT" { "APIC" } else { basic.id };
        if id == "TPE1" && source.is_some_and(restricted) {
            acc.unaccounted_source(id.into());
            continue;
        }
        if flags.read_only {
            if !source.is_some_and(|frame| acc.require_source_bytes(frame, id)) {
                acc.unaccounted_source(id.into());
            }
            continue;
        }
        let content = match basic.id {
            "TIT2" => ExpectedContent::Text(analyzed.title_values.clone()),
            "TALB" => ExpectedContent::Text(analyzed.album_values.clone()),
            "TPE1" => ExpectedContent::Text(analyzed.artists.clone()),
            "TRCK" | "TPOS" => {
                let number = if basic.id == "TRCK" { &analyzed.effective_track } else { &analyzed.effective_disc };
                let Some(number) = number.as_ref().filter(|n| n.is_valid()) else { continue };
                ExpectedContent::Text(vec![number.raw.clone()])
            }
            "APIC_FRONT" => {
                let Some(cover) = &analyzed.front_cover else { continue };
                let Some(blob) = &cover.blob else { continue };
                ExpectedContent::Picture(3, cover.mime_type.clone(), cover.description.clone(), blob.sha256())
            }
            _ => unreachable!("unknown basic frame"),
        };
        if !matches!(&content, ExpectedContent::Text(values) if values.is_empty()) {
            let source_flags = source.filter(|f| f.target_v24_id.as_deref() == Some(id))
                .map(|frame| frame.status_flags).unwrap_or(flags);
            acc.require(id, source_flags, content);
        }
    }

    let items_by_key: HashMap<_, _> = analyzed.extras.iter()
        .map(|item| (item.logical_key.as_str(), item))
        .collect();
    let explicitly_excluded: HashSet<_> = analyzed.extras.iter()
        .filter(|item| item.explicitly_excluded)
        .filter_map(|item| item.source_order)
        .collect();
    let chosen_conflicts: HashSet<_> = analyzed.conflicts.iter()
        .filter(|conflict| conflict.chosen_index.is_some())
        .map(|conflict| conflict.id.as_str())
        .collect();
    // Re-read every original description against the decisions. A result with
    // a different key cannot cover this source, and only an explicit choice
    // can account for a different value under the same key.
    for block in &scanned.id3v2_blocks {
        for frame in &block.frames {
            let origin = source_origin_for_frame(block, frame);
            let pos = (block.offset, frame.frame_index);
            let Some((key, _)) = keyed_description(&origin, &frame.content, decisions) else { continue };
            if explicitly_excluded.contains(&pos)
                || replaced_by_text_edit(frame.target_v24_id.as_deref().unwrap_or(""), &frame.content, edits)
            {
                continue;
            }
            if key == "APIC_FRONT" {
                // Its explicit replacement and exclusion use the separate basic field.
                let Some(basic) = analyzed.basic_sources.iter().find(|source| source.id == key) else { continue };
                if basic.position == Some(pos)
                    || chosen_conflicts.contains("conflict:APIC_FRONT")
                    || basic.position.and_then(|p| source_frames.get(&p))
                        .is_some_and(|winner| same_keyed_copy(frame, winner, decisions))
                {
                    continue;
                }
            } else if let Some(item) = items_by_key.get(key.as_str()).copied().or_else(|| {
                matches!(frame.content, ParsedFrameContent::Picture { .. }).then(|| {
                    analyzed.extras.iter().find(|item| item.source_order == Some(pos))
                }).flatten()
            }) {
                if item.explicitly_excluded || item.source_order == Some(pos)
                    || chosen_conflicts.contains(format!("conflict:{key}").as_str())
                    || item.source_order.and_then(|p| source_frames.get(&p))
                        .is_some_and(|winner| same_keyed_copy(frame, winner, decisions))
                    || (item.category == ExtraCategory::ReplayGain
                        && item.source_order.is_some_and(|p| !source_frames.contains_key(&p)))
                {
                    continue;
                }
            }
            acc.unaccounted_source(format!("{key} ({})", origin.label()));
        }
    }

    // The extra records carry the results of per-source transfer, deduplication,
    // explicit replacement/exclusion and conflict selection, including APE and ID3v1.
    for item in analyzed.extras.iter().filter(|item| item.included) {
        let source = item.source_order.and_then(|pos| source_frames.get(&pos).copied());
        let explicit_replacement = edits.extra_edits.get(&item.logical_key).is_some_and(FieldEdit::is_changed);
        if item.logical_key == "TCOM" && !explicit_replacement && source.is_some_and(restricted) {
            acc.unaccounted_source("TCOM".into());
            continue;
        }
        let bytes_from_source = match &item.emission {
            ExtraEmission::Opaque { id, .. } | ExtraEmission::VerbatimReadOnly { id, .. } => Some(id),
            _ => None,
        };
        if let Some(id) = bytes_from_source {
            if !source.is_some_and(|frame| acc.require_source_bytes(frame, id)) {
                acc.unaccounted_source(id.clone());
            }
            continue;
        }
        let untouched = item.accounting == AccountingStatus::Transferred
            && !edits.extra_edits.get(&item.logical_key).is_some_and(FieldEdit::is_changed)
            && !decisions.slash_splits.contains_key(&item.logical_key);
        if let Some(frame) = source.filter(|_| untouched) {
            if let Some((id, content)) = keyed_source_content(frame, decisions) {
                acc.require(&id, frame.status_flags, content);
                continue;
            }
        }
        let (id, content): (&str, _) = match &item.emission {
            ExtraEmission::None => continue,
            ExtraEmission::Text { id, values, .. } => {
                (id.as_str(), ExpectedContent::Text(values.clone()))
            }
            ExtraEmission::UserText { description, values, .. } => {
                ("TXXX", ExpectedContent::UserText(description.clone(), values.clone()))
            }
            ExtraEmission::Url { id, url, .. } => (id, ExpectedContent::Url(url.clone())),
            ExtraEmission::UserUrl { description, url, .. } => {
                ("WXXX", ExpectedContent::UserUrl(description.clone(), url.clone()))
            }
            ExtraEmission::LangText { id, language, description, text, .. } => (
                id, ExpectedContent::LangText(language.clone(), description.clone(), text.clone()),
            ),
            ExtraEmission::SyncLyrics { language, timestamp_format, content_type, description, fragments, .. } => (
                "SYLT", ExpectedContent::SyncLyrics(
                    language.clone(), *timestamp_format, *content_type, description.clone(), fragments.clone(),
                ),
            ),
            ExtraEmission::InvolvedPeople { id, pairs, .. } => (id, ExpectedContent::InvolvedPeople(pairs.clone())),
            ExtraEmission::Picture { picture_type, mime_type, description, data, .. } => (
                "APIC", ExpectedContent::Picture(*picture_type, mime_type.clone(), description.clone(), data.sha256()),
            ),
            ExtraEmission::Opaque { .. } | ExtraEmission::VerbatimReadOnly { .. } => unreachable!(),
        };
        let flags = source.filter(|_| untouched || ((decisions.slash_splits.contains_key(&item.logical_key)
            || edits.list_edits.contains_key(&item.logical_key)) && !explicit_replacement)).map(|frame| frame.status_flags).unwrap_or_default();
        acc.require(id, flags, content);
    }
    acc
}

fn source_origin_for_frame(block: &crate::tags::id3v2::Id3v2Block, frame: &RawId3v2Frame) -> SourceOrigin {
    SourceOrigin {
        kind: SourceKind::from_v2(block.version),
        block_offset: block.offset,
        frame_index: frame.frame_index,
        frame_id: frame.original_id.clone(),
    }
}

fn same_keyed_copy(frame: &RawId3v2Frame, winner: &RawId3v2Frame, decisions: &UserDecisions) -> bool {
    equivalent_preference(frame.status_flags, winner.status_flags).is_some_and(|replace| {
        (replace || frame.status_flags == winner.status_flags)
            && same_keyed_value(frame, winner, decisions)
    })
}

fn same_keyed_value(frame: &RawId3v2Frame, winner: &RawId3v2Frame, decisions: &UserDecisions) -> bool {
    use ExpectedContent::*;
    let Some((id, value)) = keyed_source_content(frame, decisions) else { return false };
    let Some((winner_id, winner_value)) = keyed_source_content(winner, decisions) else { return false };
    if id != winner_id {
        return false;
    }
    // The descriptions already produced the same key. Compare the remaining
    // components using the rules of that metadata type.
    match (value, winner_value) {
        (UserText(_, a), UserText(_, b)) => string_lists_nfc_eq(&a, &b),
        (UserUrl(_, a), UserUrl(_, b)) => a == b,
        (LangText(a_lang, _, a), LangText(b_lang, _, b)) => a_lang.eq_ignore_ascii_case(&b_lang) && nfc_eq(&a, &b),
        (SyncLyrics(a_lang, a_unit, a_kind, _, a), SyncLyrics(b_lang, b_unit, b_kind, _, b)) => {
            a_lang.eq_ignore_ascii_case(&b_lang) && a_unit == b_unit && a_kind == b_kind && a.len() == b.len()
                && a.iter().zip(&b).all(|((a, at), (b, bt))| at == bt && nfc_eq(a, b))
        }
        (Picture(a_type, a_mime, a_desc, a_sha), Picture(b_type, b_mime, b_desc, b_sha)) => {
            a_type == b_type && a_mime == b_mime && nfc_eq(&a_desc, &b_desc) && a_sha == b_sha
        }
        _ => false,
    }
}

fn keyed_source_content(
    frame: &RawId3v2Frame,
    decisions: &UserDecisions,
) -> Option<(String, ExpectedContent)> {
    use ParsedFrameContent::*;
    let id = frame.target_v24_id.clone()?;
    let origin = SourceOrigin {
        kind: SourceKind::from_v2(frame.source_version),
        block_offset: frame.block_offset,
        frame_index: frame.frame_index,
        frame_id: frame.original_id.clone(),
    };
    let read = |idx, c| read_component(&origin, idx, c, decisions);
    let content = match &frame.content {
        UserText { description, values, .. } => ExpectedContent::UserText(
            read(0, description), values.iter().enumerate().map(|(i, c)| read(i + 1, c)).collect(),
        ),
        UserUrl { description, url, .. } => ExpectedContent::UserUrl(read(0, description), url.clone()),
        Comment { language, description, text, .. } | UnsyncLyrics { language, description, text, .. } => {
            ExpectedContent::LangText(language.clone(), read(0, description), read(1, text))
        }
        SyncLyrics { language, timestamp_format, content_type, description, fragments, .. } => {
            ExpectedContent::SyncLyrics(
                language.clone(), *timestamp_format, *content_type, read(0, description),
                fragments.iter().enumerate().map(|(i, f)| (read(i + 1, &f.text), f.timestamp)).collect(),
            )
        }
        Picture { mime_type, picture_type, description, data, .. } => {
            ExpectedContent::Picture(*picture_type, mime_type.clone(), read(0, description), data.sha256())
        }
        _ => return None,
    };
    Some((id, content))
}

/// Unused helper import guard.
#[allow(dead_code)]
fn _unused_helpers() {
    let _ = decode_latin1(&[]);
    let _ = decode_legacy(&[], LegacyEncoding::Latin1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mpeg::make_valid_mp3_frames;
    use crate::tags::{scan_mp3_file, writer::serialize_id3v24};
    use std::io::Cursor;

    #[test]
    fn edited_comments_and_lyrics_display_the_emitted_nfc_text() {
        let source = ["COMM", "USLT"].map(|id| OutputFrame::LangText {
            id: id.into(),
            language: "eng".into(),
            description: String::new(),
            text: "Old".into(),
            status_flags: FrameStatusFlags::default(),
        });
        let mut bytes = serialize_id3v24(&source, None).expect("test tag").bytes;
        bytes.extend(make_valid_mp3_frames(6));
        let scanned = scan_mp3_file(&mut Cursor::new(bytes)).expect("test file scan");
        let mut edits = ManualEdits::default();
        for lang in ["eng", "und"] {
            edits.extra_edits.insert(
                format!("COMM:{lang}:"),
                FieldEdit::Set(ExtraEditValue::CommentText(" Cafe\u{301} ".into())),
            );
            edits.extra_edits.insert(
                format!("USLT:{lang}:"),
                FieldEdit::Set(ExtraEditValue::LyricsText(" Cafe\u{301} ".into())),
            );
        }
        let (analysis, _) = analyze_and_plan(&scanned, &edits, &UserDecisions::default());
        for key in edits.extra_edits.keys() {
            let item = analysis
                .extras
                .iter()
                .find(|item| &item.logical_key == key)
                .expect("edited text");
            assert_eq!(
                item.editable_values.as_ref().expect("editable text"),
                &[" Café "]
            );
            assert_eq!(item.result_value, " Café ");
            assert!(
                matches!(&item.emission, ExtraEmission::LangText { text, .. } if text == " Café ")
            );
        }
    }
}
