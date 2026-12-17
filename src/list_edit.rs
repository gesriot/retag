//! Single-file list edits retain the identity of the source component across decoding and reloads.
use crate::encoding::nfc_eq;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListEdit {
    // Keep the source layout at the time of each edit to distinguish repeated equal components.
    pub(crate) changes: BTreeMap<String, RowChange>,
    additions: BTreeMap<String, String>,
    #[serde(default)]
    addition_order: Vec<String>,
    #[serde(default)]
    last_recovery_id: u64,
    /// A mixed batch cell can address the whole visible list. Bind the source
    /// conflict it addressed so a new conflict after reload still needs review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) replaced_conflict: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RowChange {
    layout: Vec<String>,
    value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entered: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceRow {
    pub key: String,
    pub value: String,
    pub component: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ListView {
    pub source: Vec<SourceRow>,
    pub ids: Vec<String>,
    pub unmatched: Vec<String>,
    pub split_applied: bool,
}

impl ListView {
    pub fn new(source: Vec<SourceRow>) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    pub fn source_ids(&self) -> Vec<String> {
        source_ids(self.source.iter().map(|row| &row.key))
    }

    fn layout(&self) -> Vec<String> {
        self.source.iter().map(|row| row.key.clone()).collect()
    }

    pub fn render(&mut self, edit: Option<&ListEdit>) -> (Vec<String>, Vec<usize>) {
        let layout = self.layout();
        let mut remaining: Vec<_> = edit.into_iter().flat_map(|e| e.changes.iter()).collect();
        remaining.sort_by_cached_key(|(id, change)| {
            (
                source_ids(&change.layout)
                    .iter()
                    .position(|candidate| candidate == *id),
                *id,
            )
        });
        let mut remaining: Vec<_> = remaining.into_iter().map(|(id, _)| id.clone()).collect();
        let mut values = Vec::new();
        let mut components = Vec::new();
        for (row, id) in self.source.iter().zip(self.source_ids()) {
            let change = edit
                .and_then(|e| e.changes.get(&id))
                .filter(|change| change.matches(&layout, &row.key));
            if let Some(c) = change {
                remaining.retain(|key| key != &id);
                if let Some(value) = &c.value {
                    self.ids.push(id);
                    values.push(value.clone());
                }
            } else {
                self.ids.push(id);
                values.push(row.value.clone());
                components.push((values.len() - 1, row.component));
            }
        }
        if let Some(edit) = edit {
            // Older drafts have no insertion order. Keep their stored order before new additions.
            let legacy = edit
                .additions
                .keys()
                .filter(|id| !edit.addition_order.contains(id));
            for id in legacy.chain(&edit.addition_order) {
                if let Some(value) = edit.additions.get(id) {
                    self.ids.push(id.clone());
                    values.push(value.clone());
                }
            }
            // A trailing empty value is indistinguishable from a terminator on disk.
            let len = values.iter().rposition(|value| !value.is_empty()).map_or(0, |i| i + 1);
            values.truncate(len);
            self.ids.truncate(len);
        }
        self.unmatched = remaining;
        let components = components.into_iter()
            .take_while(|(index, _)| *index < values.len())
            .map(|(_, component)| component)
            .collect();
        (values, components)
    }
}

fn source_ids<'a>(layout: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut counts = BTreeMap::new();
    layout
        .into_iter()
        .map(|key| {
            let occurrence = counts.entry(key).or_insert(0);
            *occurrence += 1;
            format!("{key}-{occurrence}")
        })
        .collect()
}

impl RowChange {
    fn matches(&self, layout: &[String], key: &str) -> bool {
        self.layout == layout
            || (layout.iter().filter(|k| k.as_str() == key).count() == 1
                && self.layout.iter().filter(|k| k.as_str() == key).count() == 1)
    }
}

impl ListEdit {
    // Use the order of the last source in which each target still matches.
    pub(crate) fn rebase(&mut self, view: &ListView) {
        let layout = view.layout();
        for (row, id) in view.source.iter().zip(view.source_ids()) {
            if let Some(change) = self.changes.get_mut(&id)
                && change.matches(&layout, &row.key)
            {
                change.layout.clone_from(&layout);
            }
        }
    }

    pub(crate) fn discard_split_parts(&mut self) {
        self.changes.retain(|id, _| !id.starts_with("split-"));
    }

    fn set_addition(&mut self, id: String, value: String) {
        if !self.additions.contains_key(&id) {
            self.addition_order.push(id.clone());
        }
        self.additions.insert(id, value);
    }

    pub(crate) fn update(
        &mut self, view: &ListView, id: &str, entered: Option<String>,
        normalize: impl FnOnce(&str) -> Option<String>,
    ) {
        // A current source row can reuse the ID of a draft from an ambiguous layout.
        // Only resolving the review can release that ID for editing again.
        if view.unmatched.iter().any(|unmatched| unmatched == id) {
            return;
        }
        if id.starts_with("new-") {
            if let Some(value) = entered.as_deref().and_then(normalize) {
                self.set_addition(id.into(), value);
            } else {
                self.additions.remove(id);
                self.addition_order.retain(|row| row != id);
            }
        } else if let Some(index) = view.source_ids().iter().position(|key| key == id) {
            if entered.as_deref().is_some_and(|text| nfc_eq(text, &view.source[index].value)) {
                self.changes.remove(id);
            } else {
                let value = entered.as_deref().and_then(normalize);
                // Keep the spelling of real edits typed by the user in the control across a redraw.
                // Other transformations such as genre-code expansion still use the resolved value.
                let entered = entered.filter(|input| value.as_ref().is_some_and(|output| {
                    input != output && nfc_eq(input, output)
                }));
                self.changes.insert(
                    id.into(),
                    RowChange {
                        layout: view.layout(),
                        value,
                        entered,
                    },
                );
            }
        }
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.additions.is_empty()
    }
    pub(crate) fn unmatched_value(&self, id: &str) -> Option<&str> {
        self.changes.get(id)?.value.as_deref()
    }

    pub(crate) fn replaces_conflict(&self, view: &ListView, fingerprint: &str) -> bool {
        self.replaced_conflict.as_deref() == Some(fingerprint)
            && view.unmatched.is_empty()
            && view.source_ids().iter().all(|id| {
                self.changes.get(id).is_some_and(|change| change.value.is_none())
            })
    }

    pub fn entered_value(&self, id: &str) -> Option<&str> {
        self.changes.get(id)?.entered.as_deref()
    }
    pub(crate) fn resolve_unmatched(&mut self, unmatched: &[String], append: bool) {
        for id in unmatched {
            if let Some(change) = self.changes.remove(id)
                && let Some(value) = change.value.filter(|_| append)
            {
                let id = loop {
                    self.last_recovery_id += 1;
                    let id = format!("new-recovered-{}", self.last_recovery_id);
                    if !self.additions.contains_key(&id) {
                        break id;
                    }
                };
                self.set_addition(id, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::to_nfc;

    #[test]
    fn equivalent_row_input_in_either_unicode_form_restores_the_source() {
        for (source, equivalent) in [("Cafe\u{301}", "Café"), ("Café", "Cafe\u{301}")] {
            let mut view = ListView::new(vec![SourceRow {
                key: "row".into(),
                value: source.into(),
                component: 0,
            }]);
            let id = &view.source_ids()[0];
            let mut draft = ListEdit::default();
            let normalize = |text: &str| Some(to_nfc(text));
            draft.update(&view, id, Some(equivalent.into()), normalize);
            assert!(draft.is_empty());
            for changed in ["Different", " Café ", "café", "Ｃafé"] {
                draft.update(&view, id, Some(changed.into()), normalize);
                assert!(!draft.is_empty());
                draft.update(&view, id, Some(equivalent.into()), normalize);
                assert!(draft.is_empty());
            }
            assert_eq!(view.render(None), (vec![source.into()], vec![0]));
            assert_eq!(view.ids.as_slice(), [id.as_str()]);
        }
    }

    #[test]
    fn editing_trims_only_empty_values_at_the_end_and_keeps_ids_aligned() {
        let source = ["  Cafe\u{301}  ", "", "Middle", "", "", "Old"]
            .into_iter()
            .enumerate()
            .map(|(component, value)| SourceRow {
                key: component.to_string(),
                value: value.into(),
                component,
            })
            .collect::<Vec<_>>();
        let initial = ListView::new(source.clone());
        let original_ids = initial.source_ids();
        let mut draft = ListEdit::default();
        draft.update(&initial, &original_ids[5], None, |value| Some(value.into()));

        let mut edited = ListView::new(source);
        let (values, components) = edited.render(Some(&draft));
        assert_eq!(values, ["  Cafe\u{301}  ", "", "Middle"]);
        assert_eq!(edited.ids, original_ids[..3]);
        assert_eq!(components, [0, 1, 2]);
        assert_eq!(edited.source, initial.source);

        draft.update(&initial, "new-1", Some(" ".into()), |value| {
            Some(value.into())
        });
        let mut appended = ListView::new(initial.source);
        assert_eq!(
            appended.render(Some(&draft)).0,
            ["  Cafe\u{301}  ", "", "Middle", "", "", " "]
        );
    }
}
