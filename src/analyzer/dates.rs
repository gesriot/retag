use super::*;
use crate::tags::id3v2::Id3v2Block;
use std::collections::BTreeSet;
use std::sync::Arc;

const LABEL: &str = "Год / дата записи";
const LEGACY_IDS: [&str; 3] = ["TYER", "TDAT", "TIME"];
const SOURCE_CONFLICT: &str = "conflict:TDRC";

fn legacy_slot(part: &DatePart) -> usize {
    match part.origin.frame_id.as_str() {
        "TYE" | "TYER" => 0,
        "TDA" | "TDAT" => 1,
        _ => 2,
    }
}

#[derive(Debug)]
struct DatePart {
    origin: SourceOrigin,
    index: usize,
    raw: RawTextComponent,
    flags: FrameStatusFlags,
    value: String,
    encoding: Option<LegacyEncoding>,
}

impl DatePart {
    fn new(
        origin: &SourceOrigin,
        index: usize,
        raw: &RawTextComponent,
        flags: FrameStatusFlags,
        decisions: &UserDecisions,
    ) -> Self {
        Self {
            origin: origin.clone(),
            index,
            raw: raw.clone(),
            flags,
            value: read_component(origin, index, raw, decisions).trim().into(),
            encoding: selected_encoding(origin, index, raw, decisions),
        }
    }

    fn label(&self) -> String {
        format!(
            "{} · блок {} · кадр {} · значение {} «{}»",
            self.origin.label(),
            self.origin.block_offset,
            self.origin.frame_index + 1,
            self.index + 1,
            self.value
        )
    }
}

#[derive(Debug)]
struct PartGroup {
    parts: Vec<DatePart>,
    flags: FrameStatusFlags,
    fingerprint: String,
}

impl PartGroup {
    fn new(parts: Vec<DatePart>) -> Self {
        let mut key = String::new();
        let mut flags = FrameStatusFlags::default();
        for part in &parts {
            use std::fmt::Write;
            let _ = write!(
                key,
                "{:?}:{}:{}:{:?}:{}:{:?}|",
                part.origin,
                part.index,
                part.raw.encoding_byte,
                part.raw.raw_sha256,
                part.flags.to_v24_byte(),
                part.encoding
            );
            flags.tag_alter_preservation |= part.flags.tag_alter_preservation;
            flags.file_alter_preservation |= part.flags.file_alter_preservation;
            flags.read_only |= part.flags.read_only;
        }
        Self {
            parts,
            flags,
            fingerprint: sha256_hex(key.as_bytes()),
        }
    }
}

#[derive(Debug)]
struct DateCandidate {
    origin: SourceOrigin,
    display: String,
    parsed: Result<Vec<DateValue>, String>,
    valid_positions: Vec<(usize, DateValue)>,
    groups: Vec<Arc<PartGroup>>,
    flags: FrameStatusFlags,
    legacy: bool,
}

impl DateCandidate {
    fn new(
        groups: Vec<Arc<PartGroup>>,
        parsed: Result<Vec<DateValue>, String>,
        valid_positions: Vec<(usize, DateValue)>,
        display: String,
        legacy: bool,
    ) -> Self {
        let mut flags = FrameStatusFlags::default();
        for group in &groups {
            flags.tag_alter_preservation |= group.flags.tag_alter_preservation;
            flags.file_alter_preservation |= group.flags.file_alter_preservation;
            flags.read_only |= group.flags.read_only;
        }
        Self {
            origin: groups[0].parts[0].origin.clone(),
            display,
            parsed,
            valid_positions,
            groups,
            flags,
            legacy,
        }
    }

    fn fingerprint(&self) -> String {
        self.groups
            .iter()
            .map(|group| group.fingerprint.as_str())
            .collect()
    }
}

fn iso_candidate(parts: Vec<DatePart>) -> DateCandidate {
    let mut valid_positions = Vec::new();
    let mut descriptions = Vec::new();
    let mut damaged = false;
    for part in &parts {
        let date = match &part.raw.unicode_error {
            Some(error) => Err(format!("{error} ({})", text_bytes_preview(&part.raw))),
            None => DateValue::parse_iso(&part.value)
                .map_err(|error| format!("«{}» – {error}", part.value)),
        };
        match date {
            Ok(date) => {
                descriptions.push(format!("{}: {}", part.index + 1, date.raw));
                valid_positions.push((part.index, date));
            }
            Err(error) => {
                descriptions.push(format!("{}: {error}", part.index + 1));
                damaged = true;
            }
        }
    }
    let (display, parsed) = if damaged {
        let display = descriptions.join(" · ");
        (display.clone(), Err(display))
    } else {
        let dates: Vec<_> = valid_positions.drain(..).map(|(_, date)| date).collect();
        (
            dates
                .iter()
                .map(|date| date.raw.as_str())
                .collect::<Vec<_>>()
                .join("; "),
            Ok(dates),
        )
    };
    DateCandidate::new(
        vec![Arc::new(PartGroup::new(parts))],
        parsed,
        valid_positions,
        display,
        false,
    )
}

fn legacy_candidate(
    parts: &[Option<&Arc<PartGroup>>; 3],
    manual_year: Option<&str>,
) -> DateCandidate {
    let value = |idx: usize| parts[idx].map(|group| group.parts[0].value.as_str());
    let damaged = parts
        .iter()
        .flatten()
        .find_map(|group| group.parts[0].raw.unicode_error.clone());
    let parse = |year| DateValue::from_legacy_parts(year, value(1), value(2));
    let parsed = match damaged {
        Some(error) => Err(error),
        None => {
            let parsed = if let Some(year) = manual_year {
                // When the draft year rejects February 29, retain the source day
                // so the edit is reported as an input error and can keep only the year.
                parse(Some(year)).or_else(|_| parse(Some("2000")))
            } else {
                parse(value(0))
            };
            parsed.and_then(|date| {
                date.map(|d| vec![d])
                    .ok_or_else(|| "Пустые поля даты".into())
            })
        }
    };
    let display = match (&parsed, manual_year) {
        (Ok(dates), Some(year)) => format!("{year}{}", &dates[0].raw[4..]),
        (Ok(dates), None) => dates[0].raw.clone(),
        (Err(_), _) => LEGACY_IDS
            .iter()
            .enumerate()
            .filter_map(|(i, id)| {
                let part = if i == 0 {
                    manual_year.or_else(|| value(i))
                } else {
                    value(i)
                };
                part.map(|value| format!("{id}={value}"))
            })
            .collect::<Vec<_>>()
            .join(" · "),
    };
    DateCandidate::new(
        parts
            .iter()
            .flatten()
            .map(|group| Arc::clone(group))
            .collect(),
        parsed,
        vec![],
        display,
        true,
    )
}

fn legacy_groups(parts: Vec<DatePart>) -> Vec<Arc<PartGroup>> {
    let mut by_value = HashMap::new();
    let mut groups: Vec<Vec<DatePart>> = Vec::new();
    for part in parts {
        // Damaged values with identical previews may still have different source bytes.
        let key = (
            part.value.clone(),
            part.raw
                .unicode_error
                .as_ref()
                .map(|_| part.raw.raw_sha256.clone()),
        );
        let index = *by_value.entry(key).or_insert_with(|| {
            groups.push(vec![]);
            groups.len() - 1
        });
        groups[index].push(part);
    }
    groups
        .into_iter()
        .map(|parts| Arc::new(PartGroup::new(parts)))
        .collect()
}

fn collect_legacy_block(
    block: &Id3v2Block,
    groups: [Vec<Arc<PartGroup>>; 3],
    manual_year: Option<&str>,
    replaced_year_conflict: bool,
    decisions: &UserDecisions,
    review: &mut SourceReview,
    candidates: &mut Vec<DateCandidate>,
) -> bool {
    let mut selected = groups.each_ref().map(|group| group.first());
    let varying: Vec<_> = (0..3).filter(|&i| groups[i].len() > 1).collect();
    match varying.as_slice() {
        [] if selected.iter().all(Option::is_none) => return true,
        [] => {}
        &[i] if !replaced_year_conflict => {
            // With one varying component, complete previews are linear in the input.
            for group in &groups[i] {
                selected[i] = Some(group);
                candidates.push(legacy_candidate(&selected, manual_year));
            }
            return true;
        }
        _ => {
            let mut complete = true;
            for i in varying {
                let id = LEGACY_IDS[i];
                let conflict_id = format!("date-component:TDRC:{}:{id}", block.offset);
                let options: Vec<_> = groups[i]
                    .iter()
                    .map(|group| {
                        let part = &group.parts[0];
                        (part.origin.clone(), part.label(), group.fingerprint.clone())
                    })
                    .collect();
                let label = format!("{LABEL} · {id} · блок {}", block.offset);
                let index = resolve_candidate_conflict_with_keys(
                    &conflict_id,
                    ConflictKind::DateParts,
                    &label,
                    "TDRC",
                    &options,
                    decisions,
                    &mut review.conflicts,
                    &mut review.notes,
                    &mut review.issues,
                );
                let conflict = review.conflicts.last_mut().unwrap();
                let reason = if let Some(year) = manual_year {
                    format!("Введён год {year} – выберите {id} или пропустите файл")
                } else {
                    "В одном блоке различаются несколько частей даты – выберите значения по отдельности или пропустите файл".into()
                };
                conflict.reason = reason.clone();
                if conflict.chosen_index.is_none() {
                    review.issues.last_mut().unwrap().reason = reason;
                    complete = false;
                }
                selected[i] = Some(&groups[i][index]);
            }
            if !complete {
                return false;
            }
        }
    }
    candidates.push(legacy_candidate(&selected, manual_year));
    true
}

fn collect_dates(
    scanned: &ScannedFile,
    edits: &ManualEdits,
    manual_year: Option<&str>,
    other_blocks_removed: bool,
    decisions: &UserDecisions,
    review: &mut SourceReview,
) -> (Vec<DateCandidate>, bool) {
    let mut candidates = Vec::new();
    let mut complete = true;
    for block in &scanned.id3v2_blocks {
        let mut legacy: [Vec<DatePart>; 3] = Default::default();
        for frame in &block.frames {
            let Some(id) = frame.target_v24_id.as_deref() else {
                continue;
            };
            if id != "TDRC" && !LEGACY_IDS.contains(&id) {
                continue;
            }
            let ParsedFrameContent::Text { values, .. } = &frame.content else {
                continue;
            };
            if values.is_empty() {
                continue;
            }
            let origin = FrameDecisions::origin(frame);
            let parts = values
                .iter()
                .enumerate()
                .map(|(i, raw)| DatePart::new(&origin, i, raw, frame.status_flags, decisions));
            if let Some(index) = LEGACY_IDS.iter().position(|legacy_id| *legacy_id == id) {
                legacy[index].extend(parts);
            } else {
                candidates.push(iso_candidate(parts.collect()));
            }
        }
        let protected = |part: &DatePart| {
            part.flags.read_only || transfer_restriction(part.flags, other_blocks_removed).is_some()
        };
        // A complete replacement only needs a review of protected sources.
        if (matches!(edits.year, FieldEdit::Clear) || edits.year_keep_only)
            && !legacy.iter().flatten().any(protected)
        {
            continue;
        }

        // Apply the draft year before calendar validation. Damaged Unicode and
        // unresolved encodings still require review of their original sources.
        let draft_year = manual_year.filter(|_| {
            !edits.year_keep_only
                && legacy[0].iter().all(|part| {
                    part.raw.unicode_error.is_none() && !part.raw.needs_encoding_confirm
                })
        });
        let replaced_year_conflict = draft_year.is_some()
            && legacy[0].first().is_some_and(|first| {
                legacy[0].iter().any(|part| part.value != first.value)
                    && !legacy[0].iter().any(protected)
            });
        let replaced_years = replaced_year_conflict.then(|| std::mem::take(&mut legacy[0]));
        let mut groups = legacy.map(legacy_groups);
        if let Some(parts) = replaced_years {
            groups[0].push(Arc::new(PartGroup::new(parts)));
        }
        complete &= collect_legacy_block(
            block,
            groups,
            draft_year,
            replaced_year_conflict,
            decisions,
            review,
            &mut candidates,
        );
    }
    if let Some(tag) = scanned.id3v1.as_ref().filter(|tag| !tag.is_reliably_empty) {
        if let Some(field) = tag.year.as_ref().filter(|field| !field.has_internal_nul()) {
            let origin = SourceOrigin {
                kind: if tag.is_v1_1 {
                    SourceKind::Id3v1_1
                } else {
                    SourceKind::Id3v1
                },
                block_offset: tag.offset,
                frame_index: 3,
                frame_id: "Year".into(),
            };
            candidates.push(iso_candidate(vec![DatePart::new(
                &origin,
                0,
                &RawTextComponent::decode(0, &field.raw_bytes),
                Default::default(),
                decisions,
            )]));
        }
    }
    candidates.sort_by_key(|candidate| candidate.origin.priority_key());
    (candidates, complete)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DateKey {
    Single([u16; 6]),
    List(Vec<String>),
}

impl DateKey {
    fn new(dates: &[DateValue]) -> Self {
        if let [date] = dates {
            Self::Single([
                date.year,
                date.month.map_or(0, u16::from),
                date.day.map_or(0, u16::from),
                date.hour.map_or(0, |n| u16::from(n) + 1),
                date.minute.map_or(0, |n| u16::from(n) + 1),
                date.second.map_or(0, |n| u16::from(n) + 1),
            ])
        } else {
            Self::List(dates.iter().map(|date| date.raw.clone()).collect())
        }
    }

    fn shorter_keys(&self) -> impl Iterator<Item = DateKey> + '_ {
        (1..6).filter_map(|len| match self {
            Self::Single(parts) if parts[len] != 0 => {
                let mut prefix = *parts;
                prefix[len..].fill(0);
                Some(Self::Single(prefix))
            }
            _ => None,
        })
    }
}

#[derive(Default)]
struct DateIndex {
    exact: HashMap<(DateKey, u8), BTreeSet<usize>>,
    longer: HashMap<(DateKey, u8), BTreeSet<usize>>,
}

impl DateIndex {
    fn update(&mut self, key: &DateKey, flags: u8, slot: usize, insert: bool) {
        let update = |slots: &mut BTreeSet<usize>| {
            if insert {
                slots.insert(slot);
            } else {
                slots.remove(&slot);
            }
        };
        update(self.exact.entry((key.clone(), flags)).or_default());
        for shorter in key.shorter_keys() {
            update(self.longer.entry((shorter, flags)).or_default());
        }
    }

    fn first_compatible(&self, key: &DateKey, flags: u8) -> Option<(usize, bool)> {
        let first = |index: &HashMap<_, BTreeSet<usize>>, key, flags| {
            index.get(&(key, flags)).and_then(BTreeSet::first).copied()
        };
        let mut found = None;
        let mut consider = |slot: Option<usize>, replace| {
            if let Some(slot) = slot {
                if found.is_none_or(|(previous, _)| slot < previous) {
                    found = Some((slot, replace));
                }
            }
        };
        // Three status bits give eight possible flag sets, regardless of tag size.
        for old in (0..8).map(|bits| bits << 4) {
            let old_can_absorb = flags & !old == 0;
            let new_can_absorb = old & !flags == 0;
            if old_can_absorb || new_can_absorb {
                consider(first(&self.exact, key.clone(), old), !old_can_absorb);
            }
            if old_can_absorb {
                consider(first(&self.longer, key.clone(), old), false);
            }
            if new_can_absorb {
                for shorter in key.shorter_keys() {
                    consider(first(&self.exact, shorter, old), true);
                }
            }
        }
        found
    }
}

struct DateChoice<'a> {
    winner: &'a DateCandidate,
    copies: Vec<&'a DateCandidate>,
    key: Option<DateKey>,
}

impl DateChoice<'_> {
    fn fingerprint(&self) -> String {
        let mut key = self.winner.fingerprint();
        for copy in &self.copies {
            key.push_str(&copy.fingerprint());
        }
        sha256_hex(key.as_bytes())
    }
}

fn distinct_dates<'a>(
    candidates: &'a [DateCandidate],
    notes: &mut Vec<String>,
) -> Vec<DateChoice<'a>> {
    let mut index = DateIndex::default();
    let mut choices: Vec<DateChoice<'_>> = Vec::new();
    for candidate in candidates {
        let key = candidate
            .parsed
            .as_ref()
            .ok()
            .map(|dates| DateKey::new(dates));
        let flags = candidate.flags.to_v24_byte();
        if let Some((slot, replace)) = key
            .as_ref()
            .and_then(|key| index.first_compatible(key, flags))
        {
            let choice = &mut choices[slot];
            if replace {
                index.update(
                    choice.key.as_ref().unwrap(),
                    choice.winner.flags.to_v24_byte(),
                    slot,
                    false,
                );
                index.update(key.as_ref().unwrap(), flags, slot, true);
                choice.copies.push(choice.winner);
                choice.winner = candidate;
                choice.key = key;
            } else {
                choice.copies.push(candidate);
            }
        } else {
            if let Some(key) = &key {
                index.update(key, flags, choices.len(), true);
            }
            choices.push(DateChoice {
                winner: candidate,
                copies: vec![],
                key,
            });
        }
    }
    let merged: usize = choices
        .iter()
        .map(|choice| {
            choice.copies.len()
                + choice
                    .winner
                    .groups
                    .iter()
                    .map(|group| {
                        group.parts.len()
                            - if choice.winner.legacy {
                                1
                            } else {
                                group.parts.len()
                            }
                    })
                    .sum::<usize>()
        })
        .sum();
    if merged > 0 {
        notes.push(format!(
            "Дата: объединены согласованные исходные записи ({merged})"
        ));
    }
    choices
}

fn date_conflict_options(choices: &[DateChoice<'_>]) -> Vec<(SourceOrigin, String, String)> {
    let lists: Vec<_> = choices.iter().map(|choice| match &choice.winner.parsed {
        Ok(dates) if !choice.winner.legacy => dates.iter().map(|date| date.raw.clone()).collect(),
        _ => vec![choice.winner.display.clone()],
    }).collect();
    choices.iter().zip(format_text_list_conflict_previews(&lists, "; "))
        .map(|(choice, preview)| (choice.winner.origin.clone(), preview, choice.fingerprint()))
        .collect()
}

// A replacement year can make otherwise different dates compatible. Keep
// the most precise complete source, with source priority breaking ties.
fn compatible_remainder(choices: &[DateChoice<'_>]) -> Option<usize> {
    let mut best: Option<(usize, DateValue)> = None;
    for (index, choice) in choices
        .iter()
        .enumerate()
        .filter(|(_, c)| c.winner.origin.kind.is_id3v2())
    {
        let [date] = choice.winner.parsed.as_deref().ok()? else {
            return None;
        };
        let mut remainder = date.clone();
        remainder.year = 1;
        if let Some((_, best_date)) = &best {
            if !DateValue::compare_compatible(best_date, &remainder)? {
                continue;
            }
        }
        best = Some((index, remainder));
    }
    best.map(|(index, _)| index)
}

struct Selection<'a> {
    choice: &'a DateChoice<'a>,
    kept_position: Option<usize>,
}

impl Selection<'_> {
    fn parts(&self) -> impl Iterator<Item = &DatePart> {
        std::iter::once(self.choice.winner)
            .chain(self.choice.copies.iter().copied())
            .flat_map(|candidate| candidate.groups.iter())
            .flat_map(|group| group.parts.iter())
    }
}

#[derive(Default)]
pub(super) struct DateReview {
    pub(super) source_review: SourceReview,
    pub(super) errors: Vec<FieldError>,
    pub(super) year: Option<String>,
    pub(super) full: Option<String>,
    pub(super) restricted_source: Option<String>,
    pub(super) same_source_date: bool,
    pub(super) effective: Option<DateValue>,
    pub(super) from_v1: bool,
    output: DateOutput,
}

#[derive(Default)]
enum DateOutput {
    #[default]
    Empty,
    Values(Vec<String>, FrameStatusFlags),
    ReadOnly(FramePosition),
    Restricted(Box<ExtraItem>),
}

impl DateReview {
    pub(super) fn add_output(
        &mut self,
        has_year_edit: bool,
        frames: &HashMap<FramePosition, &RawId3v2Frame>,
        extras: &mut Vec<ExtraItem>,
        issues: &mut Vec<DecisionItem>,
    ) -> Option<OutputFrame> {
        match std::mem::take(&mut self.output) {
            DateOutput::Empty => None,
            DateOutput::Values(values, status_flags) => Some(OutputFrame::Text {
                id: "TDRC".into(),
                values,
                status_flags,
            }),
            DateOutput::ReadOnly(pos) => {
                let frame = frames[&pos];
                Some(OutputFrame::VerbatimReadOnly {
                    id: "TDRC".into(),
                    status_flags: frame.status_flags,
                    payload: frame.readonly_logical_payload.clone().unwrap(),
                    exact_v24_header: frame.exact_v24_header,
                })
            }
            DateOutput::Restricted(item) => {
                if !item.explicitly_excluded {
                    issues.push(DecisionItem {
                        id: item.id.clone(),
                        category: DecisionCategory::UnsupportedOrDependent,
                        label: item.display_name.clone(),
                        reason: item.issue_reason.clone().unwrap(),
                    });
                }
                self.restricted_source = Some(item.original_value.clone());
                if item.explicitly_excluded && !has_year_edit {
                    self.year = None;
                }
                self.full = None;
                self.effective = None;
                extras.push(*item);
                None
            }
        }
    }

    pub(super) fn account(
        &self,
        frames: &HashMap<FramePosition, &RawId3v2Frame>,
        accounting: &mut SourceAccountingExpectations,
    ) {
        if !self.source_review.issues.is_empty() || !self.errors.is_empty() {
            accounting.unaccounted_source("TDRC".into());
            return;
        }
        match &self.output {
            DateOutput::Values(values, flags) => {
                accounting.require("TDRC", *flags, ExpectedContent::Text(values.clone()))
            }
            DateOutput::ReadOnly(pos) => {
                if !frames
                    .get(pos)
                    .is_some_and(|frame| accounting.require_source_bytes(frame, "TDRC"))
                {
                    accounting.unaccounted_source("TDRC".into());
                }
            }
            DateOutput::Restricted(item) if !item.explicitly_excluded => {
                accounting.unaccounted_source(item.source_label.clone())
            }
            DateOutput::Empty | DateOutput::Restricted(_) => {}
        }
    }
}

pub(super) fn resolve(
    scanned: &ScannedFile,
    edits: &ManualEdits,
    decisions: &UserDecisions,
    frames: &HashMap<FramePosition, &RawId3v2Frame>,
    rebuild: bool,
    other_blocks_removed: bool,
) -> DateReview {
    let mut result = DateReview::default();
    let mut manual_year = None;
    if let FieldEdit::Set(year) = &edits.year {
        let year = year.trim();
        if !year.is_empty() {
            result.year = Some(year.into());
            match DateValue::parse_year_input(year) {
                Ok(_) => manual_year = Some(year),
                Err(message) => result.errors.push(FieldError {
                    field: "year".into(),
                    message,
                    can_keep_year_only: false,
                }),
            }
        }
    }
    // Validate an explicit choice against the original candidates. Applying the
    // year first can otherwise fold a rejected time or status flag into that choice.
    let original = if manual_year.is_some() && !edits.year_keep_only && decisions.date_source_explicit
        && let Some((fingerprint, index)) = decisions.conflicts.get(SOURCE_CONFLICT)
    {
        let mut review = SourceReview::default();
        let (candidates, complete) = collect_dates(scanned, edits, None, other_blocks_removed, decisions, &mut review);
        let choices = distinct_dates(&candidates, &mut Vec::new());
        (complete && choices.len() > 1 && *index < choices.len()
            && candidate_conflict_fingerprint(&date_conflict_options(&choices)) == *fingerprint)
            .then_some((candidates, review))
    } else {
        None
    };
    let use_original_choice = original.is_some();
    let (candidates, complete) = if let Some((candidates, review)) = original {
        result.source_review = review;
        (candidates, true)
    } else {
        collect_dates(scanned, edits, manual_year, other_blocks_removed, decisions, &mut result.source_review)
    };
    if !complete {
        return result;
    }
    let choices = distinct_dates(&candidates, &mut result.source_review.notes);
    let year_changed = edits.year.is_changed() || edits.year_keep_only;
    let replaces_entire_date = matches!(edits.year, FieldEdit::Clear) || edits.year_keep_only;
    let has_restrictions = |candidate: &DateCandidate| {
        candidate.flags.read_only
            || (candidate.legacy
                && (candidate.flags.tag_alter_preservation
                    || (candidate.flags.file_alter_preservation && other_blocks_removed)))
    };

    let review = &mut result.source_review;
    let mut selection = None;
    let mut dates = None;
    let mut raw_invalid = None;
    if !choices.is_empty() && (!replaces_entire_date || candidates.iter().any(has_restrictions)) {
        let options = date_conflict_options(&choices);
        let valid_v2 = choices
            .iter()
            .any(|choice| choice.winner.origin.kind.is_id3v2() && choice.winner.parsed.is_ok());
        let damaged_source_choice = choices.len() > 1
            && choices.iter().any(|choice| {
                choice.winner.parsed.is_err() && (choice.winner.origin.kind.is_id3v2() || !valid_v2)
            });
        let protected_review = manual_year.is_some() && !use_original_choice && choices.len() > 1
            && candidates.iter().any(has_restrictions);
        let kind = if damaged_source_choice || protected_review {
            ConflictKind::DateParts
        } else {
            ConflictKind::Id3v2Sources
        };
        let replacement_choice =
            if manual_year.is_some() && !use_original_choice && !candidates.iter().any(has_restrictions) {
                compatible_remainder(&choices)
            } else {
                None
            };
        let index = review.conflicts.len();
        let issue_index = review.issues.len();
        let no_proposed_choice = UserDecisions::default();
        let mut chosen = resolve_candidate_conflict_with_keys(
            SOURCE_CONFLICT,
            kind,
            LABEL,
            "TDRC",
            &options,
            if protected_review && !decisions.date_source_explicit { &no_proposed_choice } else { decisions },
            &mut review.conflicts,
            &mut review.notes,
            &mut review.issues,
        );
        if protected_review && !damaged_source_choice {
            let reason = "Выберите источник даты – среди вариантов есть защищённые части";
            review.conflicts[index].reason = reason.into();
            if let Some(issue) = review.issues.get_mut(issue_index) {
                issue.reason = reason.into();
            }
        }
        if let Some(replacement) = replacement_choice
            && review
                .conflicts
                .get(index)
                .is_some_and(|conflict| conflict.blocking && conflict.chosen_index.is_none())
        {
            chosen = replacement;
            review.conflicts.truncate(index);
            review.issues.truncate(issue_index);
        }
        if review
            .conflicts
            .get(index)
            .is_some_and(|conflict| conflict.blocking && conflict.chosen_index.is_none())
        {
            return result;
        }
        let choice = &choices[chosen];
        let winner = choice.winner;
        let mut kept_position = None;
        result.from_v1 = !year_changed && winner.origin.kind.is_id3v1();
        if !replaces_entire_date {
            let repaired = if use_original_choice && winner.legacy && winner.parsed.is_err() {
                let mut parts = [None; 3];
                for group in &winner.groups {
                    parts[legacy_slot(&group.parts[0])] = Some(group);
                }
                let usable_year = parts[0].is_none_or(|group| group.parts.iter().all(|part| {
                    part.raw.unicode_error.is_none() && !part.raw.needs_encoding_confirm
                }));
                usable_year.then(|| legacy_candidate(&parts, manual_year)).and_then(|source| source.parsed.ok())
            } else {
                None
            };
            match repaired.as_ref().map_or(winner.parsed.as_ref(), Ok) {
                Ok(source_dates) => dates = Some(source_dates.clone()),
                Err(_) if winner.origin.kind.is_id3v1() && manual_year.is_some() => {}
                Err(error) if winner.valid_positions.is_empty() => {
                    raw_invalid = Some(winner.display.clone());
                    review.issues.push(DecisionItem {
                        id: "invalid_src:TDRC".into(),
                        category: DecisionCategory::InvalidSourceValue,
                        label: LABEL.into(),
                        reason: format!(
                            "Некорректная исходная дата ({}) · {error} – исправьте год, очистите поле или пропустите файл",
                            winner.origin.label()
                        ),
                    });
                }
                Err(error) => {
                    raw_invalid = Some(winner.display.clone());
                    let id = format!(
                        "date-parts:TDRC:{}:{}",
                        winner.origin.block_offset, winner.origin.frame_index
                    );
                    let fingerprint = choice.fingerprint();
                    let options: Vec<_> = winner
                        .valid_positions
                        .iter()
                        .map(|(position, date)| {
                            (
                                winner.origin.clone(),
                                format!("Сохранить значение {}: {}", position + 1, date.raw),
                                format!("{fingerprint}:{position}"),
                            )
                        })
                        .collect();
                    resolve_candidate_conflict_with_keys(
                        &id,
                        ConflictKind::DateParts,
                        &format!("Дата записи · {error}"),
                        "TDRC",
                        &options,
                        decisions,
                        &mut review.conflicts,
                        &mut review.notes,
                        &mut review.issues,
                    );
                    if let Some(index) = review
                        .conflicts
                        .last()
                        .and_then(|conflict| conflict.chosen_index)
                    {
                        let (position, date) = &winner.valid_positions[index];
                        kept_position = Some(*position);
                        dates = Some(vec![date.clone()]);
                        raw_invalid = None;
                    }
                }
            }
            for part in winner.groups.iter().flat_map(|group| group.parts.iter()) {
                if !kept_position.is_some_and(|index| index != part.index)
                    && part.raw.unicode_error.is_none()
                    && part.raw.needs_encoding_confirm
                    && (!year_changed || part.origin.kind.is_id3v2())
                {
                    check_component_encoding(
                        "TDRC",
                        LABEL,
                        &part.origin,
                        part.index,
                        &part.raw,
                        decisions,
                        &mut review.encodings,
                        &mut review.issues,
                    );
                }
            }
        }
        if !review
            .conflicts
            .iter()
            .any(|c| c.blocking && c.chosen_index.is_none())
        {
            selection = Some(Selection {
                choice,
                kept_position,
            });
        }
    }

    match &edits.year {
        FieldEdit::Clear => dates = None,
        FieldEdit::Set(_) if manual_year.is_none() => dates = None,
        FieldEdit::Set(_) => {
            let year = manual_year.unwrap();
            let replacement = match (&raw_invalid, dates.as_deref()) {
                (Some(raw), _) => {
                    result.full = Some(raw.clone());
                    if review.conflicts.iter().any(|conflict| {
                        conflict.frame_id == "TDRC"
                            && conflict.blocking
                            && conflict.chosen_index.is_none()
                    }) {
                        Err("Выберите сохраняемую дату в сводке, оставьте только год или очистите поле".into())
                    } else {
                        Err("Исходные части даты нельзя сохранить – оставьте только год или очистите поле".into())
                    }
                }
                (_, Some(source)) if source.len() > 1 => {
                    let all = source
                        .iter()
                        .map(|d| d.raw.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    result.full = Some(all.clone());
                    Err(format!(
                        "В кадре TDRC несколько дат ({all}) – очистите поле «Год» или явно оставьте только год"
                    ))
                }
                (_, Some([source])) => {
                    result.full = source.has_more_than_year().then(|| source.raw.clone());
                    source.with_replaced_year(year, false)
                }
                _ => DateValue::parse_iso(year),
            };
            dates = match replacement {
                Ok(date) => Some(vec![date]),
                Err(message) => {
                    result.errors.push(FieldError {
                        field: "year".into(),
                        message,
                        can_keep_year_only: true,
                    });
                    None
                }
            };
        }
        FieldEdit::Unchanged => result.year = raw_invalid,
    }

    let values: Vec<String> = dates
        .as_ref()
        .into_iter()
        .flatten()
        .map(|date| date.raw.clone())
        .collect();
    if let Some(dates) = dates {
        result.year = Some(
            dates
                .iter()
                .map(DateValue::year_string)
                .collect::<Vec<_>>()
                .join("; "),
        );
        result.full = (dates.len() > 1 || dates[0].has_more_than_year()).then(|| values.join("; "));
        result.effective = dates.into_iter().next();
    }

    result.same_source_date = selection.as_ref().is_some_and(|selected| {
        let candidate = selected.choice.winner;
        !candidate.legacy
            && candidate.origin.kind.is_id3v2()
            && selected.kept_position.is_none()
            && !values.is_empty()
            && candidate.groups[0]
                .parts
                .iter()
                .map(|part| part.raw.decoded_initial.as_str())
                .eq(values.iter().map(String::as_str))
    });
    let rebuild = rebuild || (year_changed && !result.same_source_date);
    result.output = if let Some(selection) = selection {
        resolve_output(
            scanned,
            edits,
            decisions,
            frames,
            rebuild,
            other_blocks_removed,
            result.same_source_date,
            selection,
            values,
        )
    } else if values.is_empty() {
        DateOutput::Empty
    } else {
        DateOutput::Values(values, Default::default())
    };
    if !result.source_review.issues.is_empty() && matches!(result.output, DateOutput::Values(_, _))
    {
        result.output = DateOutput::Empty;
    }
    result
}

fn legacy_source_display(candidate: &DateCandidate) -> String {
    // The components listed here are the source values before applying a draft year.
    let mut parts: [Option<&str>; 3] = [None; 3];
    let mut ambiguous_year = false;
    for group in &candidate.groups {
        let part = &group.parts[0];
        let slot = legacy_slot(part);
        parts[slot] = Some(&part.value);
        ambiguous_year |= slot == 0 && group.parts.iter().any(|copy| copy.value != part.value);
    }
    if ambiguous_year {
        parts[0] = Some("несколько значений");
    } else if let Ok(Some(date)) = DateValue::from_legacy_parts(parts[0], parts[1], parts[2]) {
        return date.raw;
    }
    LEGACY_IDS
        .iter()
        .zip(parts)
        .filter_map(|(id, part)| part.map(|value| format!("{id}={value}")))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn resolve_output(
    scanned: &ScannedFile,
    edits: &ManualEdits,
    decisions: &UserDecisions,
    frames: &HashMap<FramePosition, &RawId3v2Frame>,
    rebuild: bool,
    other_blocks_removed: bool,
    same_source_date: bool,
    selection: Selection<'_>,
    values: Vec<String>,
) -> DateOutput {
    let winner = selection.choice.winner;
    let flags = winner.flags;
    let replaced_entire_date = matches!(edits.year, FieldEdit::Clear) || edits.year_keep_only;
    let pos = (winner.origin.block_offset, winner.origin.frame_index);
    let readonly_source = frames.get(&pos).filter(|frame| {
        frame.target_v24_id.as_deref() == Some("TDRC")
            && frame.original_id == "TDRC"
            && is_readonly_frame_p4_compatible(frame)
            && frame.readonly_logical_payload.is_some()
    });
    let preserve_bytes = flags.read_only
        && (!(edits.year.is_changed() || edits.year_keep_only) || same_source_date)
        && selection.kept_position.is_none()
        && !values.is_empty()
        && readonly_source.is_some_and(|source| {
            let payload = source.readonly_logical_payload.as_ref().unwrap().sha256();
            selection
                .parts()
                .filter(|part| part.flags.read_only)
                .all(|part| {
                    frames
                        .get(&(part.origin.block_offset, part.origin.frame_index))
                        .is_some_and(|frame| {
                            frame.original_id == "TDRC"
                                && frame
                                    .readonly_logical_payload
                                    .as_ref()
                                    .is_some_and(|blob| blob.sha256() == payload)
                        })
                })
        });
    let file_alter = flags.file_alter_preservation && other_blocks_removed;
    let uses_legacy_parts = std::iter::once(winner)
        .chain(selection.choice.copies.iter().copied())
        .any(|candidate| candidate.legacy);
    let carries_source = !replaced_entire_date || uses_legacy_parts || same_source_date;
    let status_applies = rebuild && carries_source;
    let id = if flags.read_only && !preserve_bytes {
        "readonly:TDRC"
    } else if status_applies && flags.tag_alter_preservation {
        "flag_tap:basic:TDRC"
    } else if status_applies && file_alter {
        "flag_fap:basic:TDRC"
    } else {
        return if preserve_bytes {
            DateOutput::ReadOnly(pos)
        } else if values.is_empty() {
            DateOutput::Empty
        } else {
            DateOutput::Values(
                values,
                if carries_source {
                    flags
                } else {
                    Default::default()
                },
            )
        };
    };

    let restrictions = |flags: FrameStatusFlags| {
        let mut names = Vec::new();
        if flags.read_only && !preserve_bytes {
            names.push("read-only");
        }
        if status_applies && flags.tag_alter_preservation {
            names.push("tag-alter");
        }
        if status_applies && flags.file_alter_preservation && other_blocks_removed {
            names.push("file-alter");
        }
        names
    };
    let sources = selection
        .parts()
        .filter_map(|part| {
            let names = restrictions(part.flags);
            (!names.is_empty()).then(|| format!("{} ({})", part.label(), names.join(", ")))
        })
        .collect::<Vec<_>>();
    let date = if let Some(index) = selection.kept_position {
        winner
            .valid_positions
            .iter()
            .find(|(position, _)| *position == index)
            .unwrap()
            .1
            .raw
            .clone()
    } else if winner.legacy && edits.year.is_changed() {
        legacy_source_display(winner)
    } else {
        winner.display.clone()
    };
    let source_label = sources.join(" · ");
    let reason = format!(
        "Дата «{date}» · {source_label} – при исключении дата целиком удаляется из итогового тега"
    );
    let fingerprint = sha256_hex(
        format!(
            "{id}:{:?}:{}:{:?}:{:?}:{}:{file_alter}",
            scanned.tag_regions_sha256,
            selection.choice.fingerprint(),
            selection.kept_position,
            edits.year,
            edits.year_keep_only,
        )
        .as_bytes(),
    );
    let excluded = decisions.explicit_exclusions.get(id) == Some(&fingerprint);
    DateOutput::Restricted(Box::new(ExtraItem {
        id: id.into(),
        logical_key: id.into(),
        content_fingerprint: fingerprint,
        category: ExtraCategory::UnsupportedOrAlternative,
        display_name: LABEL.into(),
        technical_id: "TDRC".into(),
        source_label,
        original_value: date,
        result_value: if excluded {
            "Исключён из итогового тега"
        } else {
            "Требует решения"
        }
        .into(),
        language: None,
        description: None,
        editable_kind: None,
        editable_values: None,
        unknown_genre_codes: vec![],
        transferable: false,
        included: false,
        requires_explicit_exclusion: true,
        explicitly_excluded: excluded,
        read_only: flags.read_only,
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
        source_order: Some(pos),
        emission: ExtraEmission::None,
    }))
}
