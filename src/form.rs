//! Editing commands for the main form, with one session per active field.
use crate::analyzer::analyze_and_plan;
use crate::encoding::nfc_eq;
use crate::fs_macos::next_op_seq;
use crate::list_edit::ListView;
use crate::model::{
    AnalyzedFile, DecisionItem, FieldEdit, FileEntry, ManualEdits, string_lists_nfc_eq,
};
use crate::workspace::{DraftReset, Workspace, basic_flag_exclusions};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

const ARTISTS: &str = "TPE1";
const EMPTY_REPLACEMENT: &str = "Введите значение для замены или выберите «Очистить» для удаления";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FormField {
    Title,
    Artists,
    Album,
    Year,
    Track,
    Disc,
}

impl FormField {
    const ALL: [Self; 6] = [
        Self::Title,
        Self::Artists,
        Self::Album,
        Self::Year,
        Self::Track,
        Self::Disc,
    ];
    pub(crate) const SCALARS: [Self; 5] = [
        Self::Title,
        Self::Album,
        Self::Year,
        Self::Track,
        Self::Disc,
    ];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Title => "TIT2",
            Self::Artists => ARTISTS,
            Self::Album => "TALB",
            Self::Year => "TDRC",
            Self::Track => "TRCK",
            Self::Disc => "TPOS",
        }
    }

    pub(crate) fn scalar(self, edits: &ManualEdits) -> &FieldEdit<String> {
        match self {
            Self::Title => &edits.title,
            Self::Album => &edits.album,
            Self::Year => &edits.year,
            Self::Track => &edits.track,
            Self::Disc => &edits.disc,
            Self::Artists => unreachable!("artists are a list"),
        }
    }

    pub(crate) fn scalar_mut(self, edits: &mut ManualEdits) -> &mut FieldEdit<String> {
        match self {
            Self::Title => &mut edits.title,
            Self::Album => &mut edits.album,
            Self::Year => &mut edits.year,
            Self::Track => &mut edits.track,
            Self::Disc => &mut edits.disc,
            Self::Artists => unreachable!("artists are a list"),
        }
    }

    pub(crate) fn shown_scalar(self, analysis: Option<&AnalyzedFile>) -> &str {
        analysis
            .and_then(|analysis| match self {
                Self::Title => analysis.title.as_deref(),
                Self::Album => analysis.album.as_deref(),
                Self::Year => analysis.year_display.as_deref(),
                Self::Track => analysis.track_display.as_deref(),
                Self::Disc => analysis.disc_display.as_deref(),
                Self::Artists => unreachable!("artists are a list"),
            })
            .unwrap_or_default()
    }

    fn input(self, edits: &mut ManualEdits, value: FieldEdit<String>) {
        *self.scalar_mut(edits) = value;
        match self {
            Self::Year => edits.year_keep_only = false,
            Self::Track => edits.auto_track = None,
            _ => {}
        }
    }

    fn copy_edit(self, from: &ManualEdits, to: &mut ManualEdits) {
        if self == Self::Artists {
            to.artists.clone_from(&from.artists);
            Workspace::set_list_draft(
                to,
                ARTISTS,
                from.list_edits.get(ARTISTS).cloned().unwrap_or_default(),
            );
        } else {
            self.scalar_mut(to).clone_from(self.scalar(from));
            match self {
                Self::Year => to.year_keep_only = from.year_keep_only,
                Self::Track => to.auto_track = from.auto_track,
                _ => {}
            }
        }
    }

    pub(crate) fn has_edit(self, edits: &ManualEdits) -> bool {
        match self {
            Self::Artists => edits.artists.is_changed() || edits.list_edits.contains_key(ARTISTS),
            Self::Year => edits.year.is_changed() || edits.year_keep_only,
            Self::Track => edits.track.is_changed() || edits.auto_track.is_some(),
            _ => self.scalar(edits).is_changed(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FieldMode {
    Keep,
    Replace,
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormView {
    /// Identifies the selection and the source layout used to build this form.
    pub token: String,
    pub ids: Vec<u64>,
    pub fields: Vec<FieldView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldView {
    pub field: FormField,
    pub mode: FieldMode,
    pub mixed: bool,
    pub editable: bool,
    pub slots: Vec<SlotView>,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotView {
    /// `value` for a scalar, or a source, group, or added row ID for a list.
    pub id: String,
    pub baseline: String,
    pub text: String,
    /// Editing requires resolving an unmatched row first.
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormCommand {
    Input {
        field: FormField,
        slot: String,
        text: String,
    },
    AddRow {
        field: FormField,
    },
    RemoveRow {
        field: FormField,
        slot: String,
    },
    SetMode {
        field: FormField,
        mode: FieldMode,
    },
}

impl FormCommand {
    fn field(&self) -> FormField {
        match *self {
            Self::Input { field, .. }
            | Self::AddRow { field }
            | Self::RemoveRow { field, .. }
            | Self::SetMode { field, .. } => field,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormError {
    StaleToken,
    UnknownSlot,
    FieldUnavailable,
    LockedSlot,
    Saving,
}

impl fmt::Display for FormError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StaleToken => "Форма изменилась – проверьте текущие значения и повторите правку",
            Self::UnknownSlot => "Строка не найдена",
            Self::FieldUnavailable => "Поле недоступно для правки",
            Self::LockedSlot => "Сначала разрешите вопрос о несопоставленной строке",
            Self::Saving => "Файл записывается",
        })
    }
}

impl std::error::Error for FormError {}

#[derive(Debug, PartialEq, Eq)]
struct FormSelection {
    ids: Vec<u64>,
    entries: Vec<(u64, u64, bool, bool)>,
}

#[derive(Default)]
pub(crate) struct FormState {
    selection: Option<FormSelection>,
    token: String,
    fields: HashMap<FormField, FieldSession>,
}

impl FormState {
    pub(crate) fn contains(&self, id: u64) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| selection.ids.contains(&id))
    }

    pub(crate) fn invalidate(&mut self) {
        self.selection = None;
        self.fields.clear();
    }
}

struct SavedField {
    id: u64,
    edits: ManualEdits,
    list: ListView,
    conflict: Option<String>,
    exclusions: Vec<(String, String)>,
    transfer: Option<(String, bool)>,
    split: Option<String>,
    split_issue: Option<DecisionItem>,
}

impl SavedField {
    fn new(entry: &FileEntry, field: FormField) -> Self {
        let mut edits = ManualEdits::default();
        field.copy_edit(&entry.edits, &mut edits);
        let key = field.key();
        let exclusions = basic_flag_exclusions(key)
            .into_iter()
            .chain((field == FormField::Artists).then(|| format!("readonly:extra:{key}")))
            .filter_map(|key| {
                Some((
                    key.clone(),
                    entry.decisions.explicit_exclusions.get(&key)?.clone(),
                ))
            })
            .collect();
        Self {
            id: entry.id,
            edits,
            list: entry
                .analysis
                .as_ref()
                .and_then(|a| a.list_views.get(key))
                .cloned()
                .unwrap_or_default(),
            conflict: entry.analysis.as_ref().and_then(|analysis| {
                analysis
                    .conflicts
                    .iter()
                    .find(|conflict| conflict.frame_id == key)
                    .map(|conflict| conflict.fingerprint.clone())
            }),
            exclusions,
            transfer: entry.decisions.extra_transfer.get(key).cloned(),
            split: entry.decisions.slash_splits.get(key).cloned(),
            split_issue: entry
                .reload_mismatches
                .iter()
                .find(|issue| issue.id == format!("reload_split:{key}"))
                .cloned(),
        }
    }

    fn restore_decisions(&self, entry: &mut FileEntry, key: &str) -> bool {
        let count = |entry: &FileEntry| {
            entry.decisions.explicit_exclusions.len()
                + entry.decisions.extra_transfer.len()
                + entry.decisions.slash_splits.len()
                + entry.reload_mismatches.len()
        };
        let before = count(entry);
        for (id, fingerprint) in &self.exclusions {
            entry
                .decisions
                .explicit_exclusions
                .entry(id.clone())
                .or_insert_with(|| fingerprint.clone());
        }
        if let Some(transfer) = &self.transfer {
            entry
                .decisions
                .extra_transfer
                .entry(key.into())
                .or_insert_with(|| transfer.clone());
        }
        if let Some(split) = &self.split {
            entry
                .decisions
                .slash_splits
                .entry(key.into())
                .or_insert_with(|| split.clone());
        }
        if let Some(issue) = &self.split_issue
            && !entry
                .reload_mismatches
                .iter()
                .any(|current| current.id == issue.id)
        {
            entry.reload_mismatches.push(issue.clone());
        }
        count(entry) != before
    }
}

struct SessionSlot {
    id: String,
    baseline: String,
    initial: Option<String>,
    text: Option<String>,
    locked: bool,
}

impl From<SlotView> for SessionSlot {
    fn from(slot: SlotView) -> Self {
        Self {
            id: slot.id,
            baseline: slot.baseline,
            initial: Some(slot.text.clone()),
            text: Some(slot.text),
            locked: slot.locked,
        }
    }
}

impl SessionSlot {
    fn changed(&self) -> bool {
        match (&self.initial, &self.text) {
            (Some(initial), Some(text)) => !nfc_eq(initial, text),
            (None, Some(text)) => !text.is_empty(),
            (initial, None) => initial.is_some(),
        }
    }
}

struct FieldSession {
    field: FormField,
    mixed: bool,
    earlier: Vec<SavedField>,
    slots: Vec<SessionSlot>,
    explicit: Option<FieldMode>,
    applied: bool,
    id: u64,
}

impl FieldSession {
    fn new<'a>(view: FieldView, entries: impl Iterator<Item = &'a FileEntry>) -> Self {
        Self {
            field: view.field,
            mixed: view.mixed,
            earlier: entries.map(|e| SavedField::new(e, view.field)).collect(),
            slots: view.slots.into_iter().map(SessionSlot::from).collect(),
            explicit: None,
            applied: false,
            id: next_op_seq(),
        }
    }

    fn view(&self) -> FieldView {
        let empty_replacement = self.empty_replacement();
        let mode = self.mode(empty_replacement);
        let warning = empty_replacement.then(|| EMPTY_REPLACEMENT.into());
        FieldView {
            field: self.field,
            mode,
            mixed: self.mixed && (mode == FieldMode::Keep || warning.is_some()),
            editable: true,
            slots: self
                .slots
                .iter()
                .filter_map(|slot| {
                    let text = slot.text.as_ref()?;
                    Some(SlotView {
                        id: slot.id.clone(),
                        baseline: slot.baseline.clone(),
                        text: if mode == FieldMode::Clear {
                            String::new()
                        } else {
                            text.clone()
                        },
                        locked: slot.locked,
                    })
                })
                .collect(),
            warning,
        }
    }

    fn mode(&self, empty_replacement: bool) -> FieldMode {
        self.explicit.unwrap_or_else(|| {
            if empty_replacement
                || self.slots.iter().any(SessionSlot::changed)
                || (self.earlier.len() == 1 && self.field.has_edit(&self.earlier[0].edits))
            {
                FieldMode::Replace
            } else {
                FieldMode::Keep
            }
        })
    }

    fn empty_replacement(&self) -> bool {
        if self.earlier.len() < 2 {
            return false;
        }
        let replacing = match self.explicit {
            Some(FieldMode::Replace) => true,
            None if self.field != FormField::Artists || self.mixed => {
                self.slots.first().is_some_and(SessionSlot::changed)
            }
            _ => false,
        };
        replacing
            && self
                .slots
                .iter()
                .filter_map(|s| s.text.as_deref())
                .all(|s| s.trim().is_empty())
    }

    fn apply_command(&mut self, command: FormCommand) {
        match command {
            FormCommand::Input { slot, text, .. } => {
                if self.explicit == Some(FieldMode::Clear) {
                    self.explicit = None;
                }
                let target = self
                    .slots
                    .iter_mut()
                    .find(|s| s.id == slot)
                    .expect("validate_command accepted only known slots");
                target.text = Some(
                    if self.explicit.is_none() && nfc_eq(&text, &target.baseline) {
                        target.baseline.clone()
                    } else {
                        text
                    },
                );
            }
            FormCommand::AddRow { .. } => {
                if self.explicit == Some(FieldMode::Clear) {
                    self.explicit = None;
                }
                self.slots.push(SessionSlot {
                    id: format!("new-form-{}", next_op_seq()),
                    baseline: String::new(),
                    initial: None,
                    text: Some(String::new()),
                    locked: false,
                });
            }
            FormCommand::RemoveRow { slot, .. } => {
                if self.explicit == Some(FieldMode::Clear) {
                    self.explicit = None;
                }
                let index = self
                    .slots
                    .iter()
                    .position(|s| s.id == slot)
                    .expect("validate_command accepted only known slots");
                let placeholder = index == 0
                    && self.earlier.len() > 1
                    && (self.mixed || self.earlier.iter().all(|saved| saved.list.ids.is_empty()));
                self.slots[index].text = placeholder.then(String::new);
            }
            FormCommand::SetMode { mode, .. } => self.explicit = Some(mode),
        }
    }

    fn apply_to_files(&mut self, workspace: &mut Workspace) {
        let has_input = self.slots.iter().any(SessionSlot::changed);
        let restore = self.explicit == Some(FieldMode::Keep)
            || self.empty_replacement()
            || (self.explicit.is_none() && !has_input);

        for saved in &self.earlier {
            let (draft, reset) = if restore {
                (saved.edits.clone(), None)
            } else {
                self.project(saved)
            };
            workspace.change_draft(saved.id, |entry, effects| {
                let mut current = ManualEdits::default();
                self.field.copy_edit(&entry.edits, &mut current);
                let restored_decisions =
                    restore && self.applied && saved.restore_decisions(entry, self.field.key());
                if current == draft && !(reset.is_some() && self.explicit.is_some()) {
                    return restored_decisions;
                }
                self.field.copy_edit(&draft, &mut entry.edits);
                if let Some(reset) = reset {
                    effects.reset(self.field.key(), reset);
                    effects.clear_failed_operation();
                }
                true
            });
        }
        self.applied = !restore;
    }

    fn project(&self, saved: &SavedField) -> (ManualEdits, Option<DraftReset>) {
        let mut draft = saved.edits.clone();
        if self.field != FormField::Artists {
            let value = if self.explicit == Some(FieldMode::Clear) {
                FieldEdit::Clear
            } else {
                FieldEdit::Set(self.slots[0].text.clone().unwrap_or_default())
            };
            self.field.input(&mut draft, value);
            return (draft, Some(DraftReset::Basic));
        }
        if let Some(mode) = self.explicit {
            draft.artists = if mode == FieldMode::Clear {
                FieldEdit::Clear
            } else {
                FieldEdit::Set(
                    self.slots
                        .iter()
                        .filter_map(|slot| slot.text.as_ref())
                        .filter(|value| !value.trim().is_empty())
                        .cloned()
                        .collect(),
                )
            };
            draft.list_edits.remove(ARTISTS);
            return (draft, Some(DraftReset::WholeList));
        }

        let mut list = draft.list_edits.remove(ARTISTS).unwrap_or_default();
        let normalize = |value: &str| (!value.is_empty()).then(|| crate::encoding::to_nfc(value));
        for (index, slot) in self.slots.iter().enumerate().filter(|(_, s)| s.changed()) {
            if self.mixed && index == 0 {
                for id in &saved.list.ids {
                    list.update(&saved.list, id, None, normalize);
                }
                list.replaced_conflict.clone_from(&saved.conflict);
            }
            let row = if self.mixed && index == 0 {
                format!("new-form-{}-mixed", self.id)
            } else if slot.initial.is_none() {
                slot.id.clone()
            } else {
                saved
                    .list
                    .ids
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("new-form-{}-{index}", self.id))
            };
            list.update(&saved.list, &row, slot.text.clone(), normalize);
        }
        Workspace::set_list_draft(&mut draft, ARTISTS, list);
        (draft, Some(DraftReset::ListRows))
    }
}

impl Workspace {
    fn form_selection(&self, ids: &[u64]) -> FormSelection {
        FormSelection {
            ids: ids.to_vec(),
            entries: self
                .entries
                .iter()
                .filter(|entry| ids.contains(&entry.id))
                .map(|e| {
                    (
                        e.id,
                        e.content_generation,
                        e.externally_modified,
                        e.fs_restriction.is_some(),
                    )
                })
                .collect(),
        }
    }

    /// Observe the new selection and build the form from the drafts and open field sessions.
    pub fn form_view(&self, ids: &[u64]) -> FormView {
        let selection = self.form_selection(ids);
        let entries: Vec<_> = ids.iter().filter_map(|&id| self.entry(id)).collect();
        let mut state = self
            .form
            .lock()
            .expect("the form state mutex is never poisoned");
        if state.selection.as_ref() != Some(&selection) {
            state.invalidate();
            state.token = next_op_seq().to_string();
            state.selection = Some(selection);
        }
        let source = match entries.as_slice() {
            [entry]
                if FormField::SCALARS
                    .iter()
                    .any(|&field| field.has_edit(&entry.edits)) =>
            {
                entry
                    .scanned
                    .as_ref()
                    .map(|scan| analyze_and_plan(scan, &ManualEdits::default(), &entry.decisions).0)
            }
            [..] => None,
        };
        let editable = !entries.is_empty()
            && entries.len() == ids.len()
            && entries
                .iter()
                .all(|e| e.fs_restriction.is_none() && e.analysis.is_some());
        let fields = FormField::ALL
            .into_iter()
            .map(|field| {
                let mut view = match state.fields.get(&field) {
                    Some(session) => session.view(),
                    None => field_view(&entries, field, source.as_ref()),
                };
                view.editable = editable
                    && !(entries.len() > 1 && matches!(field, FormField::Title | FormField::Track));
                view
            })
            .collect();
        FormView {
            token: state.token.clone(),
            ids: ids.to_vec(),
            fields,
        }
    }

    pub fn form_command(
        &mut self,
        ids: &[u64],
        token: &str,
        command: FormCommand,
    ) -> Result<FormView, FormError> {
        self.validate_form(ids, token)?;
        let view = self.form_view(ids);
        let field = command.field();
        let field_view = view
            .fields
            .into_iter()
            .find(|view| view.field == field)
            .expect("form_view contains every field targeted by form commands");
        validate_command(&field_view, ids.len(), &command)?;

        if ids.len() == 1
            && matches!(
                command,
                FormCommand::SetMode {
                    mode: FieldMode::Keep,
                    ..
                }
            )
        {
            self.form
                .get_mut()
                .expect("the form state mutex is never poisoned")
                .fields
                .remove(&field);
            self.revert_basic_field_edit(ids[0], field.key());
        } else if ids.len() == 1 && field != FormField::Artists {
            let FormCommand::Input { text, .. } = command else {
                unreachable!()
            };
            let edit = if nfc_eq(&text, &field_view.slots[0].baseline) {
                FieldEdit::Unchanged
            } else {
                FieldEdit::Set(text)
            };
            self.change_draft(ids[0], |entry, effects| {
                let mut previous = ManualEdits::default();
                field.copy_edit(&entry.edits, &mut previous);
                field.input(&mut entry.edits, edit);
                let mut now = ManualEdits::default();
                field.copy_edit(&entry.edits, &mut now);
                if now == previous {
                    return false;
                }
                effects.reset(field.key(), DraftReset::Basic);
                effects.clear_failed_operation();
                true
            });
        } else {
            let existing = self
                .form
                .get_mut()
                .expect("the form state mutex is never poisoned")
                .fields
                .remove(&field);
            // Keep on a field without a session leaves its individual drafts intact.
            if existing.is_some()
                || !matches!(
                    command,
                    FormCommand::SetMode {
                        mode: FieldMode::Keep,
                        ..
                    }
                )
            {
                let mut session = existing.unwrap_or_else(|| {
                    FieldSession::new(field_view, ids.iter().filter_map(|&id| self.entry(id)))
                });
                session.apply_command(command);
                session.apply_to_files(self);
                let state = self
                    .form
                    .get_mut()
                    .expect("the form state mutex is never poisoned");
                let keep_session = session.explicit != Some(FieldMode::Keep)
                    && !(ids.len() == 1 && session.explicit == Some(FieldMode::Clear));
                if keep_session && state.selection.is_some() {
                    state.fields.insert(field, session);
                }
            }
        }
        Ok(self.form_view(ids))
    }

    /// Close the field sessions and display the drafts they left in the files.
    pub fn form_finish(&mut self, ids: &[u64], token: &str) -> Result<FormView, FormError> {
        self.validate_form(ids, token)?;
        self.form
            .get_mut()
            .expect("the form state mutex is never poisoned")
            .fields
            .clear();
        Ok(self.form_view(ids))
    }

    /// Restore the drafts saved before the changed fields' sessions and close all sessions.
    pub fn form_reset(&mut self, ids: &[u64], token: &str) -> Result<FormView, FormError> {
        self.validate_form(ids, token)?;
        let state = self
            .form
            .get_mut()
            .expect("the form state mutex is never poisoned");
        let mut sessions = std::mem::take(&mut state.fields);
        for field in FormField::ALL {
            if let Some(mut session) = sessions.remove(&field)
                && session.mode(session.empty_replacement()) != FieldMode::Keep
            {
                session.explicit = Some(FieldMode::Keep);
                session.apply_to_files(self);
            }
        }
        Ok(self.form_view(ids))
    }

    fn validate_form(&mut self, ids: &[u64], token: &str) -> Result<(), FormError> {
        let selection = self.form_selection(ids);
        let state = self
            .form
            .get_mut()
            .expect("the form state mutex is never poisoned");
        if state.selection.as_ref() != Some(&selection) || state.token != token {
            return Err(FormError::StaleToken);
        }
        if self.any_saving(ids) {
            return Err(FormError::Saving);
        }
        Ok(())
    }
}

fn validate_command(
    view: &FieldView,
    count: usize,
    command: &FormCommand,
) -> Result<(), FormError> {
    if !view.editable {
        return Err(FormError::FieldUnavailable);
    }
    match command {
        FormCommand::Input { slot, .. } | FormCommand::RemoveRow { slot, .. } => {
            if matches!(command, FormCommand::RemoveRow { .. }) && view.field != FormField::Artists
            {
                return Err(FormError::FieldUnavailable);
            }
            let target = view
                .slots
                .iter()
                .find(|s| s.id == *slot)
                .ok_or(FormError::UnknownSlot)?;
            if target.locked {
                return Err(FormError::LockedSlot);
            }
        }
        FormCommand::AddRow { .. } if view.field != FormField::Artists => {
            return Err(FormError::FieldUnavailable);
        }
        FormCommand::SetMode { mode, .. } if count == 1 => match mode {
            FieldMode::Keep => {}
            FieldMode::Clear if view.field == FormField::Artists => {
                if view.slots.iter().any(|slot| slot.locked) {
                    return Err(FormError::LockedSlot);
                }
            }
            _ => return Err(FormError::FieldUnavailable),
        },
        _ => {}
    }
    Ok(())
}

fn field_view(
    entries: &[&FileEntry],
    field: FormField,
    source: Option<&AnalyzedFile>,
) -> FieldView {
    let single = entries.len() == 1;
    let mode = if single && field.has_edit(&entries[0].edits) {
        FieldMode::Replace
    } else {
        FieldMode::Keep
    };
    let (slots, mixed) = if field == FormField::Artists {
        artist_slots(entries)
    } else {
        let mut values = entries.iter().map(|e| {
            if single {
                edit_text(e, field)
            } else {
                field.shown_scalar(e.analysis.as_ref()).into()
            }
        });
        let first = values.next().unwrap_or_default();
        let mixed = values.any(|value| !nfc_eq(&value, &first));
        let text = if mixed { String::new() } else { first };
        let baseline = source.map_or_else(|| text.clone(), |a| field.shown_scalar(Some(a)).into());
        (
            vec![SlotView {
                id: "value".into(),
                baseline,
                text,
                locked: false,
            }],
            mixed,
        )
    };
    FieldView {
        field,
        mode,
        mixed,
        editable: false,
        slots,
        warning: None,
    }
}

fn edit_text(entry: &FileEntry, field: FormField) -> String {
    let shown = field.shown_scalar(entry.analysis.as_ref());
    match field.scalar(&entry.edits) {
        FieldEdit::Set(entered) => entered.clone(),
        _ => shown.into(),
    }
}

fn artist_slots(entries: &[&FileEntry]) -> (Vec<SlotView>, bool) {
    if let [entry] = entries {
        let Some(analysis) = &entry.analysis else {
            return (Vec::new(), false);
        };
        let Some(view) = analysis
            .list_views
            .get(ARTISTS)
            .filter(|view| !view.ids.is_empty())
        else {
            return (
                vec![SlotView {
                    id: "new-form-empty".into(),
                    baseline: String::new(),
                    text: String::new(),
                    locked: false,
                }],
                false,
            );
        };
        let source: HashMap<_, _> = view.source_ids().into_iter().zip(&view.source).collect();
        let edit = entry.edits.list_edits.get(ARTISTS);
        let slots = view
            .ids
            .iter()
            .zip(&analysis.artists)
            .map(|(id, value)| {
                let locked = view.unmatched.contains(id);
                let entered = edit.filter(|_| !locked).and_then(|e| e.entered_value(id));
                SlotView {
                    id: id.clone(),
                    baseline: source
                        .get(id)
                        .map(|row| row.value.clone())
                        .unwrap_or_default(),
                    text: entered.unwrap_or(value).into(),
                    locked,
                }
            })
            .collect();
        return (slots, false);
    }
    let mut analyses = entries.iter().filter_map(|e| e.analysis.as_ref());
    let first = analyses
        .next()
        .map(|a| a.artists.as_slice())
        .unwrap_or_default();
    let mixed = analyses.any(|a| !string_lists_nfc_eq(&a.artists, first));
    let values = if mixed || first.is_empty() {
        &[String::new()][..]
    } else {
        first
    };
    let slots = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let row_ids = || {
                entries
                    .iter()
                    .filter_map(|e| e.analysis.as_ref())
                    .filter_map(move |a| a.list_row_ids(ARTISTS).get(index).map(|id| (a, id)))
            };
            let common_addition = row_ids().next().map(|(_, id)| id).filter(|id| {
                !mixed
                    && id.starts_with("new-")
                    && row_ids().count() == entries.len()
                    && row_ids().all(|(_, candidate)| candidate == *id)
            });
            SlotView {
                id: common_addition
                    .cloned()
                    .unwrap_or_else(|| format!("row-{index}")),
                baseline: value.clone(),
                text: value.clone(),
                locked: !mixed
                    && row_ids().any(|(a, id)| a.unmatched_list_row_ids(ARTISTS).contains(id)),
            }
        })
        .collect();
    (slots, mixed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::LegacyEncoding;
    use crate::mpeg::make_valid_mp3_frames;
    use crate::tags::id3v2::BlobData;
    use crate::tags::writer::{OutputFrame, serialize_id3v24};
    use std::fs;
    use std::path::PathBuf;

    struct Files {
        directory: PathBuf,
        paths: Vec<PathBuf>,
        ids: Vec<u64>,
        workspace: Workspace,
    }

    impl Files {
        fn new(sources: &[Vec<OutputFrame>]) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "retag-form-{}-{}",
                std::process::id(),
                next_op_seq()
            ));
            fs::create_dir(&directory).expect("the unique fixture directory can be created");
            let paths: Vec<_> = sources
                .iter()
                .enumerate()
                .map(|(index, frames)| {
                    let path = directory.join(format!("{index}.mp3"));
                    fs::write(&path, mp3(frames)).expect("the fixture MP3 can be written");
                    path
                })
                .collect();
            let mut workspace = Workspace::new();
            let ids = workspace.add_files(&paths).added_ids;
            assert_eq!(ids.len(), sources.len());
            Self {
                directory,
                paths,
                ids,
                workspace,
            }
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn mp3(frames: &[OutputFrame]) -> Vec<u8> {
        [
            serialize_id3v24(frames, None)
                .expect("the fixture frames can be serialized")
                .bytes,
            make_valid_mp3_frames(6),
        ]
        .concat()
    }

    fn frame(id: &str, values: &[&str]) -> OutputFrame {
        OutputFrame::Text {
            id: id.into(),
            values: values.iter().map(|value| (*value).into()).collect(),
            status_flags: Default::default(),
        }
    }

    fn artists(values: &[&str]) -> Vec<OutputFrame> {
        vec![frame(ARTISTS, values)]
    }

    fn field(view: &FormView, field: FormField) -> &FieldView {
        view.fields
            .iter()
            .find(|f| f.field == field)
            .expect("the form view contains every field")
    }

    fn input(field: FormField, slot: &str, text: &str) -> FormCommand {
        FormCommand::Input {
            field,
            slot: slot.into(),
            text: text.into(),
        }
    }

    fn send(ws: &mut Workspace, ids: &[u64], command: FormCommand) -> FormView {
        let token = ws.form_view(ids).token;
        ws.form_command(ids, &token, command)
            .expect("the fixture command is valid for the current form")
    }

    fn mode(field: FormField, mode: FieldMode) -> FormCommand {
        FormCommand::SetMode { field, mode }
    }

    #[test]
    fn scalar_input_in_either_unicode_form_restores_the_original_and_its_conflict() {
        let album = FormField::Album;
        for (source, equivalent) in [("Cafe\u{301}", "Café"), ("Café", "Cafe\u{301}")] {
            let mut files =
                Files::new(&[vec![frame("TALB", &[source]), frame("TALB", &["Other"])]]);
            let ws = &mut files.workspace;
            let ids = &files.ids;
            let original = ws.form_view(ids);
            assert_eq!(field(&original, album).slots[0].text, source);

            for changed in ["Different", " Café ", "café", "Ｃafé"] {
                let edited = send(ws, ids, input(album, "value", changed));
                assert_eq!(field(&edited, album).slots[0].text, changed);
                assert_eq!(field(&edited, album).mode, FieldMode::Replace);

                assert_eq!(send(ws, ids, input(album, "value", equivalent)), original);
                let entry = ws.entry(ids[0]).expect("the fixture was added");
                assert!(!entry.has_unsaved_changes());
                assert!(
                    entry
                        .analysis
                        .as_ref()
                        .expect("the fixture was analyzed")
                        .conflicts
                        .iter()
                        .any(|conflict| conflict.frame_id == "TALB"
                            && conflict.chosen_index.is_none())
                );
            }
        }
    }

    #[test]
    fn batch_input_in_either_unicode_form_restores_the_existing_drafts() {
        let album = FormField::Album;
        for (source, equivalent, first_album) in [
            ("Cafe\u{301}", "Café", "Cafe\u{301}"),
            ("Café", "Cafe\u{301}", "Before"),
        ] {
            let mut files = Files::new(&[
                vec![frame("TALB", &[first_album]), frame(ARTISTS, &[source])],
                vec![frame("TALB", &[equivalent]), frame(ARTISTS, &[equivalent])],
            ]);
            let ws = &mut files.workspace;
            let ids = &files.ids;
            send(ws, &ids[..1], input(album, "value", source));
            for (&id, title) in ids.iter().zip(["First draft", "Second draft"]) {
                send(ws, &[id], input(FormField::Title, "value", title));
            }
            let drafts: Vec<_> = ids
                .iter()
                .map(|&id| ws.entry(id).expect("the fixture was added").edits.clone())
                .collect();
            let original = ws.form_view(ids);
            assert_eq!(field(&original, album).slots[0].text, source);
            let artists = FormField::Artists;
            assert_eq!(field(&original, artists).slots[0].text, source);
            let edited = send(ws, ids, input(album, "value", "Different"));
            assert_eq!(field(&edited, album).mode, FieldMode::Replace);
            assert_eq!(send(ws, ids, input(album, "value", equivalent)), original);
            let edited = send(ws, ids, input(artists, "row-0", "Different"));
            assert_eq!(field(&edited, artists).mode, FieldMode::Replace);
            assert_eq!(send(ws, ids, input(artists, "row-0", equivalent)), original);
            for (&id, prior) in ids.iter().zip(&drafts) {
                assert_eq!(&ws.entry(id).expect("the fixture was added").edits, prior);
            }

            send(ws, ids, mode(album, FieldMode::Replace));
            let explicit = send(ws, ids, input(album, "value", equivalent));
            assert_eq!(field(&explicit, album).mode, FieldMode::Replace);
            for &id in ids {
                let entry = ws.entry(id).expect("the fixture was added");
                assert_eq!(entry.edits.album, FieldEdit::Set(equivalent.into()));
                assert_eq!(
                    entry
                        .analysis
                        .as_ref()
                        .expect("the fixture was analyzed")
                        .album
                        .as_deref(),
                    Some("Café")
                );
            }
        }
    }

    #[test]
    fn single_artist_shows_the_original_unicode_form_after_reopening_the_session() {
        let artist_field = FormField::Artists;
        let mut files = Files::new(&[artists(&["Cafe\u{301}"])]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let row = field(&ws.form_view(ids), artist_field).slots[0].id.clone();
        send(ws, ids, input(artist_field, &row, "Different"));
        ws.form_view(&[]);
        let restored = send(ws, ids, input(artist_field, &row, "Café"));
        assert_eq!(field(&restored, artist_field).slots[0].text, "Cafe\u{301}");
        assert!(
            !ws.entry(ids[0])
                .expect("the fixture was added")
                .has_unsaved_changes()
        );
    }

    #[test]
    fn reload_rejects_the_old_token_without_changing_the_draft() {
        let mut files = Files::new(&[vec![frame("TALB", &["Album"])]]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let token = send(ws, ids, input(FormField::Album, "value", "Draft")).token;
        ws.reload_reapply_edits(ids[0])
            .expect("the fixture can be reloaded");
        let before = ws
            .entry(ids[0])
            .expect("the fixture was added")
            .draft_version;
        let view = ws.form_view(ids);
        assert_ne!(view.token, token);
        assert_eq!(
            ws.form_command(ids, &token, input(FormField::Album, "value", "Late")),
            Err(FormError::StaleToken)
        );
        assert_eq!(
            ws.entry(ids[0])
                .expect("the fixture was added")
                .draft_version,
            before
        );
        assert_eq!(
            field(&ws.form_view(ids), FormField::Album).slots[0].text,
            "Draft"
        );
    }

    #[test]
    fn keep_and_return_to_the_mixed_baseline_restore_distinct_drafts() {
        let album = FormField::Album;
        let mut files = Files::new(&[
            vec![frame("TALB", &["Album"])],
            vec![frame("TALB", &["Album"])],
        ]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        for (id, text) in ids.iter().zip(["Draft G", "Draft H"]) {
            send(ws, &[*id], input(album, "value", text));
        }
        let initial = ws.form_view(ids);
        assert!(field(&initial, album).mixed);
        assert_eq!(field(&initial, album).slots[0].baseline, "");
        for undo in [input(album, "value", ""), mode(album, FieldMode::Keep)] {
            let changed = send(ws, ids, input(album, "value", "Group"));
            assert_eq!(changed.token, initial.token);
            for &id in ids {
                assert_eq!(
                    ws.entry(id).expect("the fixture was added").edits.album,
                    FieldEdit::Set("Group".into())
                );
            }
            send(ws, ids, undo);
            for (id, text) in ids.iter().zip(["Draft G", "Draft H"]) {
                assert_eq!(
                    ws.entry(*id).expect("the fixture was added").edits.album,
                    FieldEdit::Set(text.into())
                );
            }
        }
        send(ws, ids, input(album, "value", "Album"));
        for &id in ids {
            assert_eq!(
                ws.entry(id).expect("the fixture was added").edits.album,
                FieldEdit::Set("Album".into())
            );
        }
    }

    #[test]
    fn an_unmatched_row_is_locked_in_both_forms() {
        let mut files = Files::new(&[
            artists(&["Old", "Old", "Keep"]),
            artists(&["Old", "Old", "Keep"]),
        ]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        for ((&id, path), draft) in ids.iter().zip(&files.paths).zip(["Draft G", "Draft H"]) {
            let before = ws.form_view(&[id]);
            let row = &field(&before, FormField::Artists).slots[1].id;
            send(ws, &[id], input(FormField::Artists, row, draft));
            fs::write(path, mp3(&artists(&["Old", "Extra", "Old", "Keep"])))
                .expect("the fixture MP3 can be overwritten");
            ws.reload_reapply_edits(id)
                .expect("the changed fixture can be reloaded");
        }
        let version = ws
            .entry(ids[0])
            .expect("the fixture was added")
            .draft_version;
        for selection in [&ids[..1], &ids[..]] {
            let view = ws.form_view(selection);
            let locked = field(&view, FormField::Artists)
                .slots
                .iter()
                .find(|slot| slot.locked)
                .expect("the unmatched row remains visible and locked");
            assert_eq!(
                ws.form_command(
                    selection,
                    &view.token,
                    input(FormField::Artists, &locked.id, "Late")
                ),
                Err(FormError::LockedSlot)
            );
        }
        assert_eq!(
            ws.entry(ids[0])
                .expect("the fixture was added")
                .draft_version,
            version
        );

        let earlier: Vec<_> = ids
            .iter()
            .map(|&id| {
                ws.entry(id)
                    .expect("the fixture was added")
                    .edits
                    .list_edits[ARTISTS]
                    .clone()
            })
            .collect();
        send(ws, ids, input(FormField::Artists, "row-0", "Edited"));
        send(ws, ids, input(FormField::Artists, "row-0", "Old"));
        for ((&id, draft), expected) in ids.iter().zip(earlier).zip(["Draft G", "Draft H"]) {
            let entry = ws.entry(id).expect("the fixture was added");
            assert_eq!(entry.edits.list_edits[ARTISTS], draft);
            assert!(
                entry
                    .analysis
                    .as_ref()
                    .expect("the fixture was analyzed")
                    .decisions
                    .iter()
                    .any(|issue| {
                        issue.id == "list_rows:TPE1" && issue.reason.contains(expected)
                    })
            );
        }
    }

    #[test]
    fn a_blank_explicit_replacement_warns_and_leaves_the_files_untouched() {
        let mut files = Files::new(&[
            vec![frame(ARTISTS, &["One"]), frame("TALB", &["A"])],
            vec![frame(ARTISTS, &["Two"]), frame("TALB", &["B"])],
        ]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        for (field_id, slot) in [(FormField::Artists, "row-0"), (FormField::Album, "value")] {
            for command in [
                mode(field_id, FieldMode::Replace),
                input(field_id, slot, " \t"),
            ] {
                let view = send(ws, ids, command);
                let view = field(&view, field_id);
                assert_eq!(view.mode, FieldMode::Replace);
                assert!(view.warning.is_some());
                for &id in ids {
                    let entry = ws.entry(id).expect("the fixture was added");
                    assert_eq!(entry.draft_version, 0);
                    assert!(!entry.has_unsaved_changes());
                }
            }
        }
    }

    #[test]
    fn blank_mixed_artist_input_warns_and_preserves_individual_drafts() {
        let mut files = Files::new(&[artists(&["One"]), artists(&["Two"])]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let artists = FormField::Artists;
        for (&id, draft) in ids.iter().zip(["Draft One", "Draft Two"]) {
            let single = ws.form_view(&[id]);
            let slot = &field(&single, artists).slots[0].id;
            send(ws, &[id], input(artists, slot, draft));
        }
        let earlier: Vec<_> = ids
            .iter()
            .map(|&id| ws.entry(id).expect("the fixture was added").edits.clone())
            .collect();
        let before = ws.form_view(ids);
        assert_eq!(field(&before, artists).slots[0].text, "");
        assert_eq!(field(&before, artists).mode, FieldMode::Keep);

        for (blank, expected_mode, warning) in [
            ("", FieldMode::Keep, None),
            (" \t\u{a0}", FieldMode::Replace, Some(EMPTY_REPLACEMENT)),
        ] {
            let warned = send(ws, ids, input(artists, "row-0", blank));
            assert_eq!(warned.token, before.token);
            let view = field(&warned, artists);
            assert_eq!(view.mode, expected_mode);
            assert_eq!(view.warning.as_deref(), warning);
            assert_eq!(view.slots[0].text, blank);
            for (&id, draft) in ids.iter().zip(&earlier) {
                assert_eq!(&ws.entry(id).expect("the fixture was added").edits, draft);
            }

            let changed = send(ws, ids, input(artists, "row-0", " Group "));
            assert_eq!(field(&changed, artists).warning, None);
            for &id in ids {
                let entry = ws.entry(id).expect("the fixture was added");
                assert_eq!(
                    entry
                        .analysis
                        .as_ref()
                        .expect("the fixture was analyzed")
                        .artists,
                    [" Group "]
                );
            }
        }
    }

    #[test]
    fn finishing_a_batch_session_keeps_the_new_album_as_its_baseline() {
        let mut files = Files::new(&[vec![frame("TALB", &["Old"])], vec![frame("TALB", &["Old"])]]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let album = FormField::Album;
        let edited = send(ws, ids, input(album, "value", "New"));
        assert_eq!(field(&edited, album).mode, FieldMode::Replace);
        let finished = ws
            .form_finish(ids, &edited.token)
            .expect("the current form session can be finished");
        let view = field(&finished, album);
        assert_eq!(view.mode, FieldMode::Keep);
        assert_eq!(view.slots[0].text, "New");
        assert_eq!(view.slots[0].baseline, "New");

        let kept = send(ws, ids, mode(album, FieldMode::Keep));
        assert_eq!(field(&kept, album), view);
        for &id in ids {
            assert_eq!(
                ws.entry(id).expect("the fixture was added").edits.album,
                FieldEdit::Set("New".into())
            );
        }
    }

    #[test]
    fn resetting_batch_fields_restores_each_files_earlier_draft() {
        let frames = vec![frame("TALB", &["Old"]), frame("TPOS", &["1/3"])];
        let mut files = Files::new(&[frames.clone(), frames]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        for (&id, text) in ids.iter().zip(["First", "Second"]) {
            send(ws, &[id], input(FormField::Album, "value", text));
        }
        let drafts: Vec<_> = ids
            .iter()
            .map(|&id| ws.entry(id).expect("fixture").edits.clone())
            .collect();
        let before = ws.form_view(ids);
        send(ws, ids, input(FormField::Album, "value", "New"));
        let pending = send(ws, ids, mode(FormField::Disc, FieldMode::Clear));
        assert_eq!(field(&pending, FormField::Album).mode, FieldMode::Replace);
        assert_eq!(field(&pending, FormField::Disc).mode, FieldMode::Clear);
        assert_eq!(ws.form_reset(ids, "expired"), Err(FormError::StaleToken));
        assert_eq!(ws.form_view(ids), pending);

        let reset = ws
            .form_reset(ids, &pending.token)
            .expect("reset current form");
        assert_eq!(reset, before);
        for (&id, draft) in ids.iter().zip(&drafts) {
            assert_eq!(&ws.entry(id).expect("fixture").edits, draft);
        }
        let versions: Vec<_> = ids
            .iter()
            .map(|&id| ws.entry(id).expect("fixture").draft_version)
            .collect();
        assert_eq!(
            ws.form_reset(ids, &reset.token)
                .expect("reset inactive form"),
            before
        );
        for (&id, version) in ids.iter().zip(versions) {
            assert_eq!(ws.entry(id).expect("fixture").draft_version, version);
        }
    }

    #[test]
    fn erasing_the_only_row_in_identical_artist_lists_removes_it() {
        let mut files = Files::new(&[artists(&["One"]), artists(&["One"])]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let artists = FormField::Artists;
        let erased = send(ws, ids, input(artists, "row-0", ""));
        assert_eq!(field(&erased, artists).mode, FieldMode::Replace);
        assert_eq!(field(&erased, artists).warning, None);
        for &id in ids {
            let entry = ws.entry(id).expect("the fixture was added");
            assert!(
                entry
                    .analysis
                    .as_ref()
                    .expect("the fixture was analyzed")
                    .artists
                    .is_empty()
            );
        }
    }

    #[test]
    fn adding_typing_in_and_removing_a_row_restores_the_field() {
        let mut files = Files::new(&[artists(&["One"]), artists(&["One"])]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let artists = FormField::Artists;
        for selection in [&ids[..1], &ids[..]] {
            let initial = ws.form_view(selection);
            let added = send(ws, selection, FormCommand::AddRow { field: artists });
            let row = field(&added, artists)
                .slots
                .last()
                .expect("AddRow appends a slot");
            assert!(row.id.starts_with("new-"));
            assert!(row.text.is_empty());
            assert_eq!(added.token, initial.token);
            let edited = send(ws, selection, input(artists, &row.id, " Café "));
            assert_eq!(edited.token, initial.token);
            for &id in selection {
                assert_eq!(
                    ws.entry(id)
                        .expect("the fixture was added")
                        .analysis
                        .as_ref()
                        .expect("the fixture was analyzed")
                        .artists,
                    ["One", " Café "]
                );
            }
            let removed = send(
                ws,
                selection,
                FormCommand::RemoveRow {
                    field: artists,
                    slot: row.id.clone(),
                },
            );
            assert_eq!(removed, initial);
            assert!(selection.iter().all(|&id| {
                !ws.entry(id)
                    .expect("the fixture was added")
                    .has_unsaved_changes()
            }));
        }
    }

    #[test]
    fn mixed_artist_lists_show_one_empty_cell() {
        let files = Files::new(&[artists(&["One", "Two"]), artists(&["Three"])]);
        let view = files.workspace.form_view(&files.ids);
        let artists = field(&view, FormField::Artists);
        assert!(artists.mixed);
        assert_eq!(artists.slots.len(), 1);
        assert_eq!(artists.slots[0].id, "row-0");
        assert_eq!(artists.slots[0].text, "");
        assert_eq!(artists.slots[0].baseline, "");
        assert!(!field(&view, FormField::Title).editable);
        assert!(!field(&view, FormField::Track).editable);
    }

    #[test]
    fn mixed_artist_input_replaces_the_values_through_list_edits() {
        let mut files = Files::new(&[
            vec![frame(ARTISTS, &["Alpha"]), frame(ARTISTS, &["Beta"])],
            artists(&["Other", "Second"]),
        ]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        send(ws, ids, input(FormField::Artists, "row-0", " Cafe\u{301} "));
        for &id in ids {
            let entry = ws.entry(id).expect("the fixture was added");
            assert_eq!(entry.edits.artists, FieldEdit::Unchanged);
            let analysis = entry.analysis.as_ref().expect("the fixture was analyzed");
            assert_eq!(analysis.artists, [" Café "]);
            assert!(!analysis.conflicts.iter().any(|c| c.frame_id == ARTISTS));
        }
        send(ws, ids, input(FormField::Artists, "row-0", ""));
        assert!(
            !ws.entry(ids[0])
                .expect("the fixture was added")
                .has_unsaved_changes()
        );
        assert_eq!(
            ws.entry(ids[0])
                .expect("the fixture was added")
                .analysis
                .as_ref()
                .expect("the fixture was analyzed")
                .conflicts[0]
                .id,
            "conflict:TPE1"
        );
    }

    #[test]
    fn undoing_a_disc_input_keeps_the_conflict_and_the_token() {
        let mut files = Files::new(&[
            vec![frame("TPOS", &["1/3"]), frame("TPOS", &["2/3"])],
            vec![frame("TPOS", &["1/3"])],
        ]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let before = ws.form_view(ids);
        let changed = send(ws, ids, input(FormField::Disc, "value", "1/31"));
        assert_eq!(before.token, changed.token);
        assert!(
            !ws.entry(ids[0])
                .expect("the fixture was added")
                .analysis
                .as_ref()
                .expect("the fixture was analyzed")
                .conflicts
                .iter()
                .any(|c| c.id == "conflict:TPOS")
        );
        let restored = send(ws, ids, input(FormField::Disc, "value", "1/3"));
        assert_eq!(before, restored);
        assert!(
            ws.entry(ids[0])
                .expect("the fixture was added")
                .analysis
                .as_ref()
                .expect("the fixture was analyzed")
                .conflicts
                .iter()
                .any(|c| c.id == "conflict:TPOS" && c.chosen_index.is_none())
        );
        assert!(ids.iter().all(|&id| {
            !ws.entry(id)
                .expect("the fixture was added")
                .has_unsaved_changes()
        }));
    }

    #[test]
    fn changing_a_common_row_keeps_the_other_rows_reading_question() {
        let legacy = OutputFrame::Opaque {
            id: ARTISTS.into(),
            status_flags: Default::default(),
            payload: BlobData::Inline(vec![0, 0xd2, 0xe5, 0xf1, 0xf2, 0, b'O', b'l', b'd'].into()),
            exact_v24_header: None,
        };
        let mut files = Files::new(&[vec![legacy], artists(&["Òåñò", "Old"])]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let original = ws.form_view(ids);
        assert!(!field(&original, FormField::Artists).mixed);
        let edited = send(ws, ids, input(FormField::Artists, "row-1", " Cafe\u{301} "));
        assert_eq!(edited.token, original.token);
        for &id in ids {
            let entry = ws.entry(id).expect("the fixture was added");
            assert_eq!(entry.edits.artists, FieldEdit::Unchanged);
            assert_eq!(
                entry
                    .analysis
                    .as_ref()
                    .expect("the fixture was analyzed")
                    .artists,
                ["Òåñò", " Café "]
            );
        }
        let reading = &ws
            .entry(ids[0])
            .expect("the fixture was added")
            .analysis
            .as_ref()
            .expect("the fixture was analyzed")
            .pending_encodings[0];
        assert_eq!(reading.confirmed, None);
        ws.set_encoding_for_file(ids[0], None, LegacyEncoding::Windows1251);
        let new_view = ws.form_view(ids);
        assert_ne!(new_view.token, original.token);
        assert_eq!(
            ws.form_command(
                ids,
                &edited.token,
                input(FormField::Artists, "row-1", "Late")
            ),
            Err(FormError::StaleToken)
        );
    }

    #[test]
    fn an_old_selection_token_cannot_be_used_after_returning_to_the_same_files() {
        let mut files = Files::new(&[artists(&["One"]), artists(&["Two"])]);
        let ws = &mut files.workspace;
        let ids = &files.ids;
        let original = ws.form_view(ids).token;
        let reversed = [ids[1], ids[0]];
        let changed = ws.form_view(&reversed).token;
        assert_ne!(changed, original);
        assert_ne!(ws.form_view(ids).token, original);
        assert_eq!(
            ws.form_command(ids, &original, input(FormField::Artists, "row-0", "Late")),
            Err(FormError::StaleToken)
        );
    }
}
