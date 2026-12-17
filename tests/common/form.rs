//! Drive workspace edits through the same form commands as the UI.

#![allow(dead_code)]

use retag::form::FieldView;
pub use retag::form::{FieldMode, FormCommand, FormError, FormField, FormView};
use retag::workspace::Workspace;

pub fn field(view: &FormView, field: FormField) -> &FieldView {
    view.fields.iter().find(|view| view.field == field).unwrap()
}

pub trait FormTestExt {
    fn send_form(&mut self, ids: &[u64], command: FormCommand) -> Result<FormView, FormError>;

    fn type_slot(
        &mut self,
        ids: &[u64],
        field: FormField,
        index: usize,
        text: impl Into<String>,
    ) -> Result<FormView, FormError>;

    fn type_field(&mut self, id: u64, field: FormField, text: impl Into<String>) {
        self.type_slot(&[id], field, 0, text).unwrap();
    }

    fn set_mode(&mut self, ids: &[u64], field: FormField, mode: FieldMode) -> FormView {
        self.send_form(ids, FormCommand::SetMode { field, mode })
            .unwrap()
    }

    fn replace_batch_field(
        &mut self,
        ids: &[u64],
        field: FormField,
        text: impl Into<String>,
    ) -> FormView {
        assert!(ids.len() > 1);
        self.set_mode(ids, field, FieldMode::Replace);
        self.type_slot(ids, field, 0, text).unwrap()
    }

    fn replace_batch_artists(&mut self, ids: &[u64], values: &[&str]) -> FormView {
        assert!(ids.len() > 1 && !values.is_empty());
        let target = FormField::Artists;
        let mut view = self.set_mode(ids, target, FieldMode::Replace);
        while field(&view, target).slots.len() > values.len() {
            let slot = field(&view, target).slots.last().unwrap().id.clone();
            view = self
                .send_form(
                    ids,
                    FormCommand::RemoveRow {
                        field: target,
                        slot,
                    },
                )
                .unwrap();
        }
        for (index, &text) in values.iter().enumerate() {
            if index == field(&view, target).slots.len() {
                self.send_form(ids, FormCommand::AddRow { field: target })
                    .unwrap();
            }
            view = self.type_slot(ids, target, index, text).unwrap();
        }
        view
    }

    fn type_artist(&mut self, id: u64, text: impl Into<String>);
}

impl FormTestExt for Workspace {
    fn send_form(&mut self, ids: &[u64], command: FormCommand) -> Result<FormView, FormError> {
        let view = self.form_view(ids);
        self.form_command(ids, &view.token, command)
    }

    fn type_slot(
        &mut self,
        ids: &[u64],
        target: FormField,
        index: usize,
        text: impl Into<String>,
    ) -> Result<FormView, FormError> {
        let view = self.form_view(ids);
        self.form_command(
            ids,
            &view.token,
            FormCommand::Input {
                field: target,
                slot: field(&view, target).slots[index].id.clone(),
                text: text.into(),
            },
        )
    }

    fn type_artist(&mut self, id: u64, text: impl Into<String>) {
        let target = FormField::Artists;
        let view = self.form_view(&[id]);
        let slots = &field(&view, target).slots;
        if slots.is_empty() {
            self.send_form(&[id], FormCommand::AddRow { field: target })
                .unwrap();
        }
        self.type_slot(&[id], target, 0, text).unwrap();
    }
}
