// Drop-in replacement for `mod driver` in tests/invariants.rs once the core has
// the form commands of docs/edit-model.md. Cargo does not compile this file:
// it lives in a subfolder of tests/ without main.rs.
//
// Edits of single files (`Type`, `TypeRow`, `AddRow`, `RemoveRow`, `Revert`)
// are sent to each file's own form, as the old driver applied them one file at
// a time. Batch edits are sent to the form of the whole selection.

/// The only code that knows how the edit API is called.
mod driver {
    use super::{Field, Mode, Op};
    use retag::form::{FieldMode, FormCommand, FormField, FormView};
    use retag::workspace::Workspace;

    pub const ARTISTS: &str = "TPE1";

    pub fn row_ids(ws: &Workspace, id: u64) -> Vec<String> {
        ws.entry(id)
            .and_then(|e| e.analysis.as_ref())
            .map(|a| a.list_row_ids(ARTISTS).to_vec())
            .unwrap_or_default()
    }

    fn form_field(field: Option<Field>) -> FormField {
        match field {
            Some(Field::Title) => FormField::Title,
            Some(Field::Album) => FormField::Album,
            Some(Field::Year) => FormField::Year,
            Some(Field::Track) => FormField::Track,
            Some(Field::Disc) => FormField::Disc,
            None => FormField::Artists,
        }
    }

    fn field_mode(mode: Mode) -> FieldMode {
        match mode {
            Mode::Keep => FieldMode::Keep,
            Mode::Replace => FieldMode::Replace,
            Mode::Clear => FieldMode::Clear,
        }
    }

    fn send(ws: &mut Workspace, ids: &[u64], command: FormCommand) -> Result<FormView, String> {
        let token = ws.form_view(ids).token;
        ws.form_command(ids, &token, command).map_err(|e| e.to_string())
    }

    fn slot(ws: &Workspace, ids: &[u64], field: FormField, index: usize) -> Result<String, String> {
        ws.form_view(ids)
            .fields
            .iter()
            .find(|f| f.field == field)
            .and_then(|f| f.slots.get(index))
            .map(|s| s.id.clone())
            .ok_or_else(|| format!("the form has no slot {index} in {field:?}"))
    }

    fn added_slot(view: &FormView) -> Option<String> {
        view.fields
            .iter()
            .find(|f| f.field == FormField::Artists)?
            .slots
            .iter()
            .find(|s| s.id.starts_with("new-"))
            .map(|s| s.id.clone())
    }

    fn input(ws: &mut Workspace, ids: &[u64], field: FormField, slot: String, text: &str) -> Result<(), String> {
        send(ws, ids, FormCommand::Input { field, slot, text: text.to_string() }).map(drop)
    }

    /// Applies one edit the way the GUI sends it.
    pub fn apply(ws: &mut Workspace, ids: &[u64], op: &Op) -> Result<(), String> {
        match op {
            Op::Only(index, op) => apply(ws, &ids[*index..=*index], op),
            Op::BatchType(field, text) => {
                let field = form_field(*field);
                let slot = slot(ws, ids, field, 0)?;
                input(ws, ids, field, slot, text)
            }
            Op::BatchTypeRow(index, text) => {
                let slot = slot(ws, ids, FormField::Artists, *index)?;
                input(ws, ids, FormField::Artists, slot, text)
            }
            Op::BatchMode(field, mode) => {
                let command = FormCommand::SetMode { field: form_field(*field), mode: field_mode(*mode) };
                send(ws, ids, command).map(drop)
            }
            Op::BatchReplace(field, text) => {
                let field = form_field(Some(*field));
                send(ws, ids, FormCommand::SetMode { field, mode: FieldMode::Replace })?;
                let slot = slot(ws, ids, field, 0)?;
                input(ws, ids, field, slot, text)
            }
            _ => {
                for &id in ids {
                    apply_single(ws, id, op)?;
                }
                Ok(())
            }
        }
    }

    fn apply_single(ws: &mut Workspace, id: u64, op: &Op) -> Result<(), String> {
        let ids = [id];
        match op {
            Op::Type(field, text) => {
                let field = form_field(Some(*field));
                let slot = slot(ws, &ids, field, 0)?;
                input(ws, &ids, field, slot, text)
            }
            Op::Revert(field) => {
                let command = FormCommand::SetMode { field: form_field(Some(*field)), mode: FieldMode::Keep };
                send(ws, &ids, command).map(drop)
            }
            Op::TypeRow(row, text) => input(ws, &ids, FormField::Artists, row.clone(), text),
            Op::AddRow(text) => {
                let slot = match added_slot(&ws.form_view(&ids)) {
                    Some(slot) => slot,
                    None => {
                        let view = send(ws, &ids, FormCommand::AddRow { field: FormField::Artists })?;
                        added_slot(&view).ok_or("AddRow made no new-… slot")?
                    }
                };
                input(ws, &ids, FormField::Artists, slot, text)
            }
            Op::DropAddedRow => match added_slot(&ws.form_view(&ids)) {
                Some(slot) => send(ws, &ids, FormCommand::RemoveRow { field: FormField::Artists, slot }).map(drop),
                None => Ok(()),
            },
            Op::RemoveRow(row) => {
                send(ws, &ids, FormCommand::RemoveRow { field: FormField::Artists, slot: row.clone() }).map(drop)
            }
            Op::RevertArtists => {
                send(ws, &ids, FormCommand::SetMode { field: FormField::Artists, mode: FieldMode::Keep }).map(drop)
            }
            Op::Only(..) | Op::BatchType(..) | Op::BatchTypeRow(..) | Op::BatchMode(..) | Op::BatchReplace(..) => {
                unreachable!("batch edits are handled in apply")
            }
        }
    }

    /// Answers every open question the same way in the edited and the control copy.
    pub fn settle(ws: &mut Workspace, ids: &[u64]) {
        ws.confirm_suggested_encodings(ids);
        ws.accept_proposed_priority_for_conflicts(ids);
    }
}
