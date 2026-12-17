//! Editing invariants, checked on many generated edit sequences.
//!
//! The rules are explained in `docs/edit-model.md`:
//!
//! - I1. An edit that the user undid leaves the file as if it was never touched.
//! - I2. An edit changes only its own value: other fields, other rows of a list,
//!   frame flags and open questions stay exactly as they were.
//! - I3. A batch edit gives each file the same result as the same edit made in
//!   that file alone.
//! - I4. The file shows after saving what it showed before saving, and a second
//!   save does not rewrite it.
//!
//! Every test applies seeded edit sequences to a set of tricky files and
//! compares the result with an untouched copy of the same file. A failure lists
//! each broken rule once per file and target, with a count and the first
//! sequence that broke it.
//!
//! Only the `driver` module knows how the current edit API is called. When the
//! edit API changes, rewrite the driver and keep the invariants.

mod common;

use common::*;
use retag::encoding::nfc_eq;
use retag::model::FileEntry;
use retag::workspace::Workspace;
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

const SEQUENCES_PER_FILE: u64 = 24;
const EDITS_PER_TARGET: u64 = 4;

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

struct Fixture {
    name: &'static str,
    bytes: Vec<u8>,
}

fn text(id: &str, values: &[&str]) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &text_payload_utf8_multi(values))
}

fn v24(frames: &[Vec<u8>]) -> Vec<u8> {
    [
        make_v24_tag(frames, false, false, false, 64),
        sample_mp3_audio(),
    ]
    .concat()
}

fn fixtures() -> Vec<Fixture> {
    let latin1 = |bytes: &[u8]| [&[0u8][..], bytes].concat();
    vec![
        Fixture {
            name: "clean",
            bytes: v24(&[
                text("TIT2", &["Song"]),
                text("TPE1", &["Alpha", "Beta"]),
                text("TALB", &["Album"]),
                text("TDRC", &["2001-05-03"]),
                text("TRCK", &["03/12"]),
                text("TPOS", &["1/2"]),
            ]),
        },
        Fixture {
            name: "exact-rows",
            bytes: v24(&[
                text("TPE1", &["  Cafe\u{301}  ", "", "Old"]),
                text("TALB", &["Album"]),
            ]),
        },
        Fixture {
            // Composed and decomposed texts, in the form fields and in ⌘E.
            name: "unicode-forms",
            bytes: v24(&[
                text("TIT2", &["Cafe\u{301}"]),
                text("TPE1", &["\u{c5}ngstr\u{f6}m", "Cafe\u{301}"]),
                text("TALB", &["Caf\u{e9}"]),
                text("TCOM", &["Caf\u{e9}"]),
                lang_text("COMM", "", "Caf\u{e9}"),
                lang_text("USLT", "", "Cafe\u{301}"),
            ]),
        },
        Fixture {
            name: "line-breaks",
            bytes: v24(&[
                text("TIT2", &["Line1\nLine2"]),
                text("TPE1", &["\r\nNew\n", "Last"]),
            ]),
        },
        Fixture {
            name: "tag-alter-flag",
            bytes: v24(&[
                make_v24_frame(
                    "TPE1",
                    [0x40, 0],
                    &text_payload_utf8_multi(&["Alpha", "Beta"]),
                ),
                text("TALB", &["Album"]),
            ]),
        },
        Fixture {
            name: "conflicts",
            bytes: v24(&[
                text("TIT2", &["Song"]),
                text("TPE1", &["Alpha"]),
                text("TPE1", &["Beta"]),
                text("TALB", &["Alpha"]),
                text("TALB", &["Beta"]),
                text("TPOS", &["1/3"]),
                text("TPOS", &["2/3"]),
            ]),
        },
        Fixture {
            name: "album-conflict",
            bytes: v24(&[
                text("TIT2", &["Song"]),
                text("TALB", &["Alpha"]),
                text("TALB", &["Beta"]),
            ]),
        },
        Fixture {
            name: "alpha",
            bytes: v24(&[
                text("TIT2", &["Song"]),
                text("TPE1", &["Alpha"]),
                text("TALB", &["Alpha"]),
                text("TPOS", &["1/3"]),
            ]),
        },
        Fixture {
            name: "legacy-reading",
            bytes: v24(&[
                make_v24_frame(
                    "TPE1",
                    [0, 0],
                    &latin1(&[0xd2, 0xe5, 0xf1, 0xf2, 0, b'O', b'l', b'd']),
                ),
                text("TALB", &["Album"]),
            ]),
        },
        Fixture {
            name: "legacy-utf8",
            bytes: v24(&[text("TPE1", &["Òåñò", "Old"]), text("TALB", &["Album"])]),
        },
        Fixture {
            name: "v23",
            bytes: [
                make_v23_tag(
                    &[
                        make_v23_frame("TIT2", [0, 0], &text_payload_latin1(b"Song")),
                        make_v23_frame("TPE1", [0, 0], &text_payload_latin1(b"Lennon/McCartney")),
                        make_v23_frame("TALB", [0, 0], &text_payload_latin1(b"Album")),
                    ],
                    false,
                    false,
                    32,
                ),
                sample_mp3_audio(),
            ]
            .concat(),
        },
        Fixture {
            name: "repeated-rows",
            bytes: v24(&[
                text("TPE1", &["Old", "Old", "Keep"]),
                text("TALB", &["Album"]),
            ]),
        },
        Fixture {
            name: "id3v1",
            bytes: [
                sample_mp3_audio(),
                make_id3v1(b"Title", b"Artist", b"Album", b"1999", b"", Some(3), 255, 0),
            ]
            .concat(),
        },
        Fixture {
            name: "untagged",
            bytes: sample_mp3_audio(),
        },
        Fixture {
            name: "extras",
            bytes: v24(&[
                text("TIT2", &["Song"]),
                text("TCOM", &["Bach", "Handel"]),
                text("TCON", &["Rock", "Jazz"]),
                lang_text("COMM", "", "Note"),
                lang_text("USLT", "", "Words\nmore"),
            ]),
        },
        Fixture {
            name: "extras-exact",
            bytes: v24(&[
                text("TCOM", &["  Cafe\u{301}  ", "", "Old"]),
                text("TCON", &["17", "(9)", "Custom"]),
                lang_text("COMM", "", " Cafe\u{301} "),
                lang_text("COMM", "desc", "Other"),
                lang_text("USLT", "", "a\r\nb"),
            ]),
        },
        Fixture {
            name: "extras-legacy",
            bytes: v24(&[
                make_v24_frame(
                    "TCOM",
                    [0, 0],
                    &latin1(&[0xd2, 0xe5, 0xf1, 0xf2, 0, b'O', b'l', b'd']),
                ),
                make_v24_frame(
                    "COMM",
                    [0, 0],
                    &[&[0u8][..], b"eng", &[0], &cp1251_bytes("Привет")].concat(),
                ),
            ]),
        },
        Fixture {
            name: "extras-v23",
            bytes: [
                make_v23_tag(
                    &[
                        make_v23_frame("TIT2", [0, 0], &text_payload_latin1(b"Song")),
                        make_v23_frame("TCOM", [0, 0], &text_payload_latin1(b"Lennon/McCartney")),
                        make_v23_frame("TCON", [0, 0], &text_payload_latin1(b"(17)Rock")),
                        make_v23_frame(
                            "COMM",
                            [0, 0],
                            &[&[0u8][..], b"eng", &[0], b"Note"].concat(),
                        ),
                    ],
                    false,
                    false,
                    32,
                ),
                sample_mp3_audio(),
            ]
            .concat(),
        },
    ]
}

/// A comment or lyrics frame in UTF-8 with the language `eng`.
fn lang_text(id: &str, description: &str, value: &str) -> Vec<u8> {
    make_v24_frame(id, [0, 0], &comm_payload_utf8("eng", description, value))
}

fn fixture(name: &str) -> Fixture {
    fixtures()
        .into_iter()
        .find(|fx| fx.name == name)
        .expect("fixture names are defined in fixtures()")
}

/// Pairs of files edited together. Each pair shows the same artist list.
const GROUPS: &[(&str, &str)] = &[
    ("clean", "clean"),
    ("conflicts", "alpha"),
    ("legacy-reading", "legacy-utf8"),
    ("exact-rows", "exact-rows"),
    ("unicode-forms", "unicode-forms"),
    ("tag-alter-flag", "tag-alter-flag"),
    ("repeated-rows", "repeated-rows"),
];

// ---------------------------------------------------------------------------
// Fields and edits
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Title,
    Album,
    Year,
    Track,
    Disc,
}

impl Field {
    const ALL: [Field; 5] = [
        Field::Title,
        Field::Album,
        Field::Year,
        Field::Track,
        Field::Disc,
    ];
    const BATCH: [Field; 3] = [Field::Album, Field::Year, Field::Disc];

    fn frame(self) -> &'static str {
        match self {
            Field::Title => "TIT2",
            Field::Album => "TALB",
            Field::Year => "TDRC",
            Field::Track => "TRCK",
            Field::Disc => "TPOS",
        }
    }

    /// Texts a user may type on the way, including invalid and empty ones.
    fn drafts(self) -> &'static [&'static str] {
        match self {
            Field::Title | Field::Album => &[
                "Alpha1",
                "  Spaced  ",
                "Cafe\u{301}",
                "\tTab\t",
                "x\r\ny",
                "",
                "Beta",
            ],
            Field::Year => &["1999", "abcd", "", "2001-13-40"],
            Field::Track => &["7", "x", "", "07/12", "0"],
            Field::Disc => &["2", "z", "", "1/3"],
        }
    }

    /// Valid values a user may keep.
    fn values(self) -> &'static [&'static str] {
        match self {
            Field::Title | Field::Album => {
                &["Alpha1", "  Spaced  ", "Cafe\u{301}", "\tTab\t", "Beta"]
            }
            Field::Year => &["1999", "2010"],
            Field::Track => &["7", "07/12"],
            Field::Disc => &["2", "1/3"],
        }
    }
}

/// Texts typed into artist rows.
const ROW_TEXTS: &[&str] = &[
    "Alpha1",
    "  Spaced  ",
    "Cafe\u{301}",
    "\tTab\t",
    "AC/DC",
    "x\r\ny",
    "\u{a0}nbsp\u{a0}",
    "Beta",
    "Old",
];

/// Composers, genres, comments and lyrics that ⌘E edits in the test files.
const EXTRA_KEYS: &[&str] = &[
    "TCOM",
    "TCON",
    "COMM:eng:",
    "USLT:eng:",
    "COMM:und:",
    "USLT:und:",
];

/// What the «+» buttons of ⌘E add to a file that lacks them.
const NEW_EXTRA_KEYS: &[&str] = &["TCOM", "TCON", "COMM:und:", "USLT:und:"];

fn is_extra_list(key: &str) -> bool {
    matches!(key, "TCOM" | "TCON")
}

fn extra_frame(key: &str) -> &str {
    key.split(':').next().unwrap_or(key)
}

/// Texts typed into a composer or genre row. An empty row removes its value.
const EXTRA_ROW_TEXTS: &[&str] = &[
    "Bach1",
    "  Spaced  ",
    "Cafe\u{301}",
    "AC/DC",
    "x\r\ny",
    "Old",
    "",
];

/// Texts typed into a comment or lyrics. Empty text clears it.
const EXTRA_TEXTS: &[&str] = &[
    "Note1",
    "  Spaced  ",
    "Cafe\u{301}",
    "Line\nbreak",
    "x\r\ny",
    "",
];

/// The buttons «Не менять», «Заменить», «Очистить» of a batch field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Keep,
    Replace,
    Clear,
}

#[derive(Clone, Debug)]
enum Op {
    /// Text typed into a field of a single-file form.
    Type(Field, String),
    /// «Отменить правку» of a field.
    Revert(Field),
    TypeRow(String, String),
    AddRow(String),
    DropAddedRow,
    RemoveRow(String),
    RevertArtists,
    /// Text typed into a row of the batch artist field.
    BatchTypeRow(usize, String),
    /// «Заменить» pressed, then the value typed.
    BatchReplace(Field, String),
    /// Text typed into a batch field without pressing a button first.
    /// For the artists of a group with different lists, the first row.
    BatchType(Option<Field>, String),
    /// A button of a batch field; `None` is the artist field.
    BatchMode(Option<Field>, Mode),
    /// An edit made to one file of the selection alone.
    Only(usize, Box<Op>),
    /// ⌘E: text typed into a composer or genre row (key, row, text).
    ExtraTypeRow(String, String, String),
    /// ⌘E: «+ Значение» of a list, then text typed into the new row.
    ExtraAddRow(String, String),
    /// ⌘E: ✕ of the row added by `ExtraAddRow`.
    ExtraDropAddedRow(String),
    /// ⌘E: ✕ of an existing row.
    ExtraRemoveRow(String, String),
    /// ⌘E: the text of a comment or lyrics.
    ExtraText(String, String),
    /// ⌘E: «Очистить».
    ExtraClear(String),
    /// ⌘E: «+» for a composer, genre, comment or lyrics the file lacks, with its first value.
    ExtraNew(String, String),
}

/// What the user sees in the form and in ⌘E.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    fields: Vec<String>,
    artists: Vec<String>,
    /// Editable composers, genres, comment and lyrics by key.
    extras: BTreeMap<String, Vec<String>>,
}

/// The only code that knows how the edit API is called.
mod driver {
    use super::{Field, Mode, Op};
    use retag::form::{FieldMode, FormCommand, FormField, FormView};
    use retag::model::{ExtraEditValue, FieldEdit};
    use retag::workspace::Workspace;

    pub const ARTISTS: &str = "TPE1";
    /// The window names a row added with «+ Значение» before it reaches the core.
    const ADDED_EXTRA_ROW: &str = "new-000000000001";

    pub fn row_ids(ws: &Workspace, id: u64) -> Vec<String> {
        list_row_ids(ws, id, ARTISTS)
    }

    pub fn list_row_ids(ws: &Workspace, id: u64, key: &str) -> Vec<String> {
        ws.entry(id)
            .and_then(|e| e.analysis.as_ref())
            .map(|a| a.list_row_ids(key).to_vec())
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
        ws.form_command(ids, &token, command)
            .map_err(|e| e.to_string())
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

    fn input(
        ws: &mut Workspace,
        ids: &[u64],
        field: FormField,
        slot: String,
        text: &str,
    ) -> Result<(), String> {
        send(
            ws,
            ids,
            FormCommand::Input {
                field,
                slot,
                text: text.to_string(),
            },
        )
        .map(drop)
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
                let command = FormCommand::SetMode {
                    field: form_field(*field),
                    mode: field_mode(*mode),
                };
                send(ws, ids, command).map(drop)
            }
            Op::BatchReplace(field, text) => {
                let field = form_field(Some(*field));
                send(
                    ws,
                    ids,
                    FormCommand::SetMode {
                        field,
                        mode: FieldMode::Replace,
                    },
                )?;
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
                let command = FormCommand::SetMode {
                    field: form_field(Some(*field)),
                    mode: FieldMode::Keep,
                };
                send(ws, &ids, command).map(drop)
            }
            Op::TypeRow(row, text) => input(ws, &ids, FormField::Artists, row.clone(), text),
            Op::AddRow(text) => {
                let slot = match added_slot(&ws.form_view(&ids)) {
                    Some(slot) => slot,
                    None => {
                        let view = send(
                            ws,
                            &ids,
                            FormCommand::AddRow {
                                field: FormField::Artists,
                            },
                        )?;
                        added_slot(&view).ok_or("AddRow made no new-… slot")?
                    }
                };
                input(ws, &ids, FormField::Artists, slot, text)
            }
            Op::DropAddedRow => match added_slot(&ws.form_view(&ids)) {
                Some(slot) => send(
                    ws,
                    &ids,
                    FormCommand::RemoveRow {
                        field: FormField::Artists,
                        slot,
                    },
                )
                .map(drop),
                None => Ok(()),
            },
            Op::RemoveRow(row) => send(
                ws,
                &ids,
                FormCommand::RemoveRow {
                    field: FormField::Artists,
                    slot: row.clone(),
                },
            )
            .map(drop),
            Op::RevertArtists => send(
                ws,
                &ids,
                FormCommand::SetMode {
                    field: FormField::Artists,
                    mode: FieldMode::Keep,
                },
            )
            .map(drop),
            Op::ExtraTypeRow(key, row, text) => {
                ws.edit_list_row(id, key, row, Some(text.clone()));
                Ok(())
            }
            Op::ExtraAddRow(key, text) => {
                ws.edit_list_row(id, key, ADDED_EXTRA_ROW, Some(text.clone()));
                Ok(())
            }
            Op::ExtraDropAddedRow(key) => {
                ws.edit_list_row(id, key, ADDED_EXTRA_ROW, None);
                Ok(())
            }
            Op::ExtraRemoveRow(key, row) => {
                ws.edit_list_row(id, key, row, None);
                Ok(())
            }
            Op::ExtraText(key, text) => {
                let edit = if text.is_empty() {
                    FieldEdit::Clear
                } else if key.starts_with("COMM:") {
                    FieldEdit::Set(ExtraEditValue::CommentText(text.clone()))
                } else {
                    FieldEdit::Set(ExtraEditValue::LyricsText(text.clone()))
                };
                ws.edit_extra_item(id, key, edit);
                Ok(())
            }
            Op::ExtraClear(key) => {
                ws.edit_extra_item(id, key, FieldEdit::Clear);
                Ok(())
            }
            Op::ExtraNew(key, text) => {
                // The window refuses to add an empty value.
                if text.is_empty() {
                    return Ok(());
                }
                let value = match key.as_str() {
                    "TCOM" => ExtraEditValue::Composers(vec![text.clone()]),
                    "TCON" => ExtraEditValue::Genres(vec![text.clone()]),
                    k if k.starts_with("COMM:") => ExtraEditValue::CommentText(text.clone()),
                    _ => ExtraEditValue::LyricsText(text.clone()),
                };
                ws.edit_extra_item(id, key, FieldEdit::Set(value));
                Ok(())
            }
            Op::Only(..)
            | Op::BatchType(..)
            | Op::BatchTypeRow(..)
            | Op::BatchMode(..)
            | Op::BatchReplace(..) => {
                unreachable!("batch edits are handled in apply")
            }
        }
    }

    /// Mode and warning of each batch field, as the form shows them.
    pub fn batch_fields(ws: &Workspace, ids: &[u64]) -> Vec<(Option<Field>, Mode, Option<String>)> {
        let view = ws.form_view(ids);
        [
            None,
            Some(Field::Album),
            Some(Field::Year),
            Some(Field::Disc),
        ]
        .into_iter()
        .filter_map(|field| {
            let shown = view.fields.iter().find(|f| f.field == form_field(field))?;
            let mode = match shown.mode {
                FieldMode::Keep => Mode::Keep,
                FieldMode::Replace => Mode::Replace,
                FieldMode::Clear => Mode::Clear,
            };
            Some((field, mode, shown.warning.clone()))
        })
        .collect()
    }

    /// Answers every open question the same way in the edited and the control copy.
    pub fn settle(ws: &mut Workspace, ids: &[u64]) {
        ws.confirm_suggested_encodings(ids);
        ws.accept_proposed_priority_for_conflicts(ids);
    }
}

// ---------------------------------------------------------------------------
// Running a case
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct FileResult {
    /// Readings, conflicts, decisions and input errors before saving.
    questions: Vec<String>,
    /// Whether the list marks the file as changed and closing asks to save it.
    marked_changed: bool,
    plan: &'static str,
    bytes: Vec<u8>,
    rewritten: bool,
}

struct Run {
    rejected: Option<String>,
    files: Vec<FileResult>,
    /// The form of a fresh workspace that reads the saved files.
    reread: Vec<Shown>,
    /// Mode and warning of each batch field after the edits; empty for one file.
    batch: Vec<(Option<Field>, Mode, Option<String>)>,
}

fn shown(entry: &FileEntry) -> Shown {
    let a = entry
        .analysis
        .as_ref()
        .expect("files are analysed when added");
    let value = |v: &Option<String>| v.clone().unwrap_or_default();
    Shown {
        fields: vec![
            value(&a.title),
            value(&a.album),
            value(&a.year_display),
            value(&a.track_display),
            value(&a.disc_display),
        ],
        artists: a.artists.clone(),
        // A cleared value may keep an empty editor until saving; both mean no value.
        extras: a
            .extras
            .iter()
            .filter(|x| x.editable_kind.is_some())
            .filter(|x| {
                x.editable_values
                    .as_ref()
                    .is_some_and(|v| v.iter().any(|s| !s.is_empty()))
            })
            .map(|x| {
                (
                    x.logical_key.clone(),
                    x.editable_values.clone().unwrap_or_default(),
                )
            })
            .collect(),
    }
}

fn field_value(s: &Shown, field: Field) -> &str {
    let index = Field::ALL
        .iter()
        .position(|f| *f == field)
        .expect("field is listed in ALL");
    &s.fields[index]
}

fn questions(entry: &FileEntry) -> Vec<String> {
    let a = entry
        .analysis
        .as_ref()
        .expect("files are analysed when added");
    let mut q: Vec<String> = a
        .pending_encodings
        .iter()
        .filter(|p| p.confirmed.is_none())
        .map(|p| format!("reading {}", p.id))
        .chain(
            a.conflicts
                .iter()
                .filter(|c| c.blocking && c.chosen_index.is_none())
                .map(|c| format!("conflict {} {}", c.frame_id, c.id)),
        )
        .chain(a.decisions.iter().map(|d| format!("decision {}", d.id)))
        .chain(
            a.input_errors
                .iter()
                .map(|e| format!("input error {}", e.field)),
        )
        .collect();
    q.sort();
    q
}

type Stamp = (Vec<u8>, u64, i64, i64);

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).expect("test file exists");
    (
        std::fs::read(path).expect("test file is readable"),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
    )
}

fn run(files: &[&Fixture], ops: &[Op], settle: bool) -> Run {
    let dir = TempTestDir::new("invariants");
    let paths: Vec<PathBuf> = files
        .iter()
        .enumerate()
        .map(|(i, fx)| dir.write_file(&format!("{i}-{}.mp3", fx.name), &fx.bytes))
        .collect();
    let mut ws = Workspace::new();
    let ids = ws.add_files(&paths).added_ids;
    assert_eq!(ids.len(), files.len(), "every fixture is accepted");
    for &id in &ids {
        ws.build_snapshot_for_entry(id, None)
            .expect("local test files have snapshots");
    }
    let before: Vec<Stamp> = paths.iter().map(|p| stamp(p)).collect();
    let mut rejected = None;
    for op in ops {
        if let Err(message) = driver::apply(&mut ws, &ids, op) {
            rejected.get_or_insert(format!("{op:?}: {message}"));
        }
    }
    let entries: Vec<&FileEntry> = ids.iter().map(|&id| ws.entry(id).expect("added")).collect();
    let questions: Vec<_> = entries.iter().map(|e| questions(e)).collect();
    let marked: Vec<_> = entries.iter().map(|e| e.has_unsaved_changes()).collect();
    let batch = if ids.len() > 1 {
        driver::batch_fields(&ws, &ids)
    } else {
        Vec::new()
    };
    if settle {
        driver::settle(&mut ws, &ids);
    }
    let mut results = Vec::new();
    for (i, &id) in ids.iter().enumerate() {
        let plan = ws.build_save_plan(&[id], &HashSet::new());
        let class = if plan.ready_to_write_ids.contains(&id) {
            "write"
        } else if plan.unchanged_ids.contains(&id) {
            "unchanged"
        } else if plan.not_ready_ids.contains(&id) {
            "needs decision"
        } else {
            "other"
        };
        ws.execute_save_plan(&plan, None);
        let after = stamp(&paths[i]);
        results.push(FileResult {
            questions: questions[i].clone(),
            marked_changed: marked[i],
            plan: class,
            rewritten: (after.1, after.2, after.3) != (before[i].1, before[i].2, before[i].3)
                || after.0 != before[i].0,
            bytes: after.0,
        });
    }
    let mut fresh = Workspace::new();
    let reread_ids = fresh.add_files(&paths).added_ids;
    let reread = reread_ids
        .iter()
        .map(|&id| shown(fresh.entry(id).expect("added")))
        .collect();
    Run {
        rejected,
        files: results,
        reread,
        batch,
    }
}

fn start(fx: &Fixture) -> (Shown, Vec<String>) {
    let dir = TempTestDir::new("invariants-start");
    let path = dir.write_file("start.mp3", &fx.bytes);
    let mut ws = Workspace::new();
    let id = ws.add_files(&[path]).added_ids[0];
    (
        shown(ws.entry(id).expect("added")),
        driver::row_ids(&ws, id),
    )
}

/// Row identities of each composer and genre list as ⌘E shows them.
fn extra_rows(fx: &Fixture) -> BTreeMap<String, Vec<String>> {
    let dir = TempTestDir::new("invariants-extra-rows");
    let path = dir.write_file("start.mp3", &fx.bytes);
    let mut ws = Workspace::new();
    let id = ws.add_files(&[path]).added_ids[0];
    EXTRA_KEYS
        .iter()
        .filter(|key| is_extra_list(key))
        .map(|&key| (key.to_string(), driver::list_row_ids(&ws, id, key)))
        .collect()
}

// ---------------------------------------------------------------------------
// Comparing results
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Content {
    Text(Vec<String>),
    Raw(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Frame {
    id: String,
    flags: [u8; 2],
    content: Content,
}

fn synchsafe(b: &[u8]) -> usize {
    b.iter()
        .fold(0usize, |acc, &x| (acc << 7) | usize::from(x & 0x7f))
}

fn decode_text(payload: &[u8]) -> Option<Vec<String>> {
    let (&encoding, body) = payload.split_first()?;
    let text: String = match encoding {
        0 => body.iter().map(|&b| char::from(b)).collect(),
        3 => String::from_utf8(body.to_vec()).ok()?,
        1 | 2 => {
            let big_endian = encoding == 2 || body.starts_with(&[0xfe, 0xff]);
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|c| {
                    if big_endian {
                        u16::from_be_bytes([c[0], c[1]])
                    } else {
                        u16::from_le_bytes([c[0], c[1]])
                    }
                })
                .collect();
            String::from_utf16(&units).ok()?.replace('\u{feff}', "")
        }
        _ => return None,
    };
    let mut values: Vec<String> = text.split('\0').map(String::from).collect();
    if values.len() > 1 && values.last().is_some_and(String::is_empty) {
        values.pop();
    }
    Some(values)
}

/// Frames of the leading ID3v2 tag, compared by value: a text frame by its exact
/// strings, any other frame by its payload bytes. Flags are compared as they are.
fn frames(bytes: &[u8]) -> Vec<Frame> {
    if bytes.len() < 10 || &bytes[..3] != b"ID3" {
        return Vec::new();
    }
    let version = bytes[3];
    let end = (10 + synchsafe(&bytes[6..10])).min(bytes.len());
    let mut pos = 10;
    let mut out = Vec::new();
    while pos + 10 <= end && bytes[pos] != 0 {
        let id = String::from_utf8_lossy(&bytes[pos..pos + 4]).into_owned();
        let size = &bytes[pos + 4..pos + 8];
        let len = if version == 4 {
            synchsafe(size)
        } else {
            u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize
        };
        let body_end = (pos + 10 + len).min(end);
        let payload = &bytes[pos + 10..body_end];
        let content = match decode_text(payload).filter(|_| id.starts_with('T')) {
            Some(values) => Content::Text(values),
            None => Content::Raw(payload.to_vec()),
        };
        out.push(Frame {
            id,
            flags: [bytes[pos + 8], bytes[pos + 9]],
            content,
        });
        pos = body_end;
    }
    out.sort();
    out
}

/// Frames other than those of an edited value: a frame ID, or
/// `<frame>:<language>:<description>` for one comment or lyrics.
fn frames_without_key(bytes: &[u8], key: &str) -> Vec<Frame> {
    let mut parts = key.splitn(3, ':');
    let id = parts.next().unwrap_or(key);
    let language = parts.next().zip(parts.next());
    frames(bytes)
        .into_iter()
        .filter(|f| {
            if f.id != id {
                return true;
            }
            let (Some((lang, description)), Content::Raw(p)) = (language, &f.content) else {
                return false;
            };
            let own = p
                .get(4..)
                .map(|rest| rest.split(|&b| b == 0).next().unwrap_or_default());
            !(p.get(1..4) == Some(lang.as_bytes()) && own == Some(description.as_bytes()))
        })
        .collect()
}

fn frame_diff(expected: &[u8], actual: &[u8]) -> String {
    let (a, b) = (frames(expected), frames(actual));
    let missing: Vec<_> = a.iter().filter(|f| !b.contains(f)).collect();
    let extra: Vec<_> = b.iter().filter(|f| !a.contains(f)).collect();
    if missing.is_empty() && extra.is_empty() {
        format!("same frames, {} vs {} bytes", expected.len(), actual.len())
    } else {
        format!("expected but missing {missing:?}; written instead {extra:?}")
    }
}

struct Report {
    rule: &'static str,
    cases: usize,
    broken: BTreeMap<String, (usize, String)>,
}

impl Report {
    fn new(rule: &'static str) -> Self {
        Self {
            rule,
            cases: 0,
            broken: BTreeMap::new(),
        }
    }

    fn fail(&mut self, key: String, example: impl FnOnce() -> String) {
        let entry = self.broken.entry(key).or_insert_with(|| (0, example()));
        entry.0 += 1;
    }

    fn finish(self) {
        if self.broken.is_empty() {
            return;
        }
        let failed: usize = self.broken.values().map(|(n, _)| n).sum();
        let mut text = format!(
            "{}\n{failed} failed checks in {} cases, {} kinds:\n",
            self.rule,
            self.cases,
            self.broken.len()
        );
        for (key, (count, example)) in &self.broken {
            let mut example = example.clone();
            if example.len() > 1200 {
                let cut = (0..=1200)
                    .rev()
                    .find(|&i| example.is_char_boundary(i))
                    .unwrap_or(0);
                example.truncate(cut);
                example.push('…');
            }
            text.push_str(&format!("\n• {key} — {count}×\n  {example}\n"));
        }
        panic!("{text}");
    }
}

fn field_name(field: Option<Field>) -> &'static str {
    match field {
        Some(Field::Title) => "title",
        Some(Field::Album) => "album",
        Some(Field::Year) => "year",
        Some(Field::Track) => "track",
        Some(Field::Disc) => "disc",
        None => "artists",
    }
}

fn op_name(op: &Op) -> String {
    match op {
        Op::Type(f, _) | Op::Revert(f) | Op::BatchReplace(f, _) => field_name(Some(*f)).into(),
        Op::BatchType(f, _) | Op::BatchMode(f, _) => field_name(*f).into(),
        Op::TypeRow(..) | Op::BatchTypeRow(..) | Op::RevertArtists => "artist row".into(),
        Op::AddRow(_) | Op::DropAddedRow => "added artist row".into(),
        Op::RemoveRow(_) => "removed artist row".into(),
        Op::Only(_, op) => op_name(op),
        Op::ExtraTypeRow(key, ..) => format!("⌘E {key} row"),
        Op::ExtraAddRow(key, _) | Op::ExtraDropAddedRow(key) => format!("⌘E added {key} row"),
        Op::ExtraRemoveRow(key, _) => format!("⌘E removed {key} row"),
        Op::ExtraText(key, _) | Op::ExtraClear(key) => format!("⌘E {key}"),
        Op::ExtraNew(key, _) => format!("⌘E new {key}"),
    }
}

fn target(ops: &[Op]) -> String {
    let mut names: Vec<String> = ops.iter().map(op_name).collect();
    names.sort_unstable();
    names.dedup();
    names.join(" + ")
}

/// Compares an edited file with its untouched control and records every difference.
fn compare_untouched(
    report: &mut Report,
    file: &str,
    ops: &[Op],
    control: &FileResult,
    edited: &FileResult,
) {
    let key = |what: &str| format!("{file} · {} · {what}", target(ops));
    let seq = || format!("{ops:?}");
    if edited.plan != control.plan {
        report.fail(key("save plan"), || {
            format!(
                "{} instead of {} after {}",
                edited.plan,
                control.plan,
                seq()
            )
        });
    }
    if edited.questions != control.questions {
        report.fail(key("open questions"), || {
            format!(
                "{:?} instead of {:?} after {}",
                edited.questions,
                control.questions,
                seq()
            )
        });
    }
    if edited.marked_changed != control.marked_changed {
        report.fail(key("marked as changed"), || format!("after {}", seq()));
    }
    if edited.bytes != control.bytes {
        report.fail(key("saved bytes"), || {
            format!(
                "{} after {}",
                frame_diff(&control.bytes, &edited.bytes),
                seq()
            )
        });
    }
    if edited.rewritten != control.rewritten {
        report.fail(key("file rewritten"), || {
            format!(
                "rewritten={} instead of {} after {}",
                edited.rewritten,
                control.rewritten,
                seq()
            )
        });
    }
}

// ---------------------------------------------------------------------------
// Sequences
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(name: &str, seed: u64) -> Self {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in name.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        Rng((h ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn coin(&mut self) -> bool {
        self.next() & 1 == 1
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Field(Field),
    Row(usize),
    NewRow,
    Removal(usize),
    /// A row of a ⌘E list (key, row).
    ExtraRow(&'static str, usize),
    ExtraNewRow(&'static str),
    ExtraText(&'static str),
    /// A ⌘E value the file lacks.
    ExtraNew(&'static str),
    /// An existing ⌘E row removed with ✕. ⌘E has no way to undo it.
    ExtraRemoval(&'static str, usize),
}

fn targets(start: &Shown) -> Vec<Target> {
    let mut t: Vec<Target> = Field::ALL.iter().map(|&f| Target::Field(f)).collect();
    t.extend((0..start.artists.len()).map(Target::Row));
    t.push(Target::NewRow);
    t.extend((0..start.artists.len()).map(Target::Removal));
    for &key in EXTRA_KEYS {
        match start.extras.get(key) {
            None if NEW_EXTRA_KEYS.contains(&key) => t.push(Target::ExtraNew(key)),
            None => {}
            Some(values) if is_extra_list(key) => {
                t.extend((0..values.len()).map(|i| Target::ExtraRow(key, i)));
                t.push(Target::ExtraNewRow(key));
            }
            Some(_) => t.push(Target::ExtraText(key)),
        }
    }
    t
}

/// The shown text typed back, sometimes in its other Unicode form. R1 compares
/// composed and decomposed forms as equal, as the specification compares
/// human text.
fn typed_back(rng: &mut Rng, shown: &str) -> String {
    let composed: String = shown.nfc().collect();
    let other = if composed != shown {
        composed
    } else {
        shown.nfd().collect()
    };
    if other != shown && rng.coin() {
        other
    } else {
        shown.to_string()
    }
}

/// Edits on one or two targets, each followed by a way to undo it.
fn undone_sequence(
    rng: &mut Rng,
    start: &Shown,
    row_ids: &[String],
    extra_rows: &BTreeMap<String, Vec<String>>,
) -> Vec<Op> {
    let all = targets(start);
    let first = all[rng.below(all.len())];
    let mut chosen = vec![first];
    if rng.coin() {
        let second = all[rng.below(all.len())];
        let artists = |t: Target| matches!(t, Target::Row(_) | Target::NewRow | Target::Removal(_));
        // Removing a row and typing into a row are undone together by "revert".
        if second != first && !(artists(first) && artists(second)) {
            chosen.push(second);
        }
    }
    let mut edits = Vec::new();
    let mut undo = Vec::new();
    for t in chosen {
        let k = 1 + rng.below(3);
        match t {
            Target::Field(f) => {
                for _ in 0..k {
                    edits.push(Op::Type(f, rng.pick(f.drafts()).into()));
                }
                undo.push(if rng.coin() {
                    Op::Type(f, typed_back(rng, field_value(start, f)))
                } else {
                    Op::Revert(f)
                });
            }
            Target::Row(i) => {
                for _ in 0..k {
                    edits.push(Op::TypeRow(row_ids[i].clone(), rng.pick(ROW_TEXTS).into()));
                }
                undo.push(if rng.coin() {
                    Op::TypeRow(row_ids[i].clone(), typed_back(rng, &start.artists[i]))
                } else {
                    Op::RevertArtists
                });
            }
            Target::NewRow => {
                for _ in 0..k {
                    edits.push(Op::AddRow(rng.pick(ROW_TEXTS).into()));
                }
                undo.push(if rng.coin() {
                    Op::DropAddedRow
                } else {
                    Op::RevertArtists
                });
            }
            Target::Removal(i) => {
                edits.push(Op::RemoveRow(row_ids[i].clone()));
                undo.push(Op::RevertArtists);
            }
            Target::ExtraRow(key, i) => {
                let row = extra_rows[key][i].clone();
                for _ in 0..k {
                    edits.push(Op::ExtraTypeRow(
                        key.into(),
                        row.clone(),
                        rng.pick(EXTRA_ROW_TEXTS).into(),
                    ));
                }
                undo.push(Op::ExtraTypeRow(
                    key.into(),
                    row,
                    typed_back(rng, &start.extras[key][i]),
                ));
            }
            Target::ExtraNewRow(key) => {
                for _ in 0..k {
                    edits.push(Op::ExtraAddRow(
                        key.into(),
                        rng.pick(EXTRA_ROW_TEXTS).into(),
                    ));
                }
                undo.push(if rng.coin() {
                    Op::ExtraDropAddedRow(key.into())
                } else {
                    Op::ExtraAddRow(key.into(), String::new())
                });
            }
            Target::ExtraText(key) => {
                for _ in 0..k {
                    edits.push(Op::ExtraText(key.into(), rng.pick(EXTRA_TEXTS).into()));
                }
                undo.push(Op::ExtraText(
                    key.into(),
                    typed_back(rng, &start.extras[key][0]),
                ));
            }
            Target::ExtraNew(key) => {
                let texts = if is_extra_list(key) {
                    EXTRA_ROW_TEXTS
                } else {
                    EXTRA_TEXTS
                };
                edits.push(Op::ExtraNew(
                    key.into(),
                    rng.pick(&texts[..texts.len() - 1]).into(),
                ));
                undo.push(if !is_extra_list(key) && rng.coin() {
                    Op::ExtraText(key.into(), String::new())
                } else {
                    Op::ExtraClear(key.into())
                });
            }
            Target::ExtraRemoval(..) => unreachable!("targets() offers no removal in ⌘E"),
        }
    }
    undo.reverse();
    edits.extend(undo);
    edits
}

// ---------------------------------------------------------------------------
// I1. Undone edits leave no trace
// ---------------------------------------------------------------------------

#[test]
fn i1_undone_edit_leaves_the_file_untouched() {
    let mut report =
        Report::new("I1. An edit that the user undid leaves the file as if it was never touched");
    for fx in fixtures() {
        let control = run(&[&fx], &[], false);
        let (start, row_ids) = start(&fx);
        let extra_rows = extra_rows(&fx);
        for seed in 0..SEQUENCES_PER_FILE {
            let mut rng = Rng::new(fx.name, seed);
            let ops = undone_sequence(&mut rng, &start, &row_ids, &extra_rows);
            let edited = run(&[&fx], &ops, false);
            report.cases += 1;
            if let Some(message) = &edited.rejected {
                report.fail(
                    format!("{} · {} · command rejected", fx.name, target(&ops)),
                    || message.clone(),
                );
                continue;
            }
            compare_untouched(
                &mut report,
                fx.name,
                &ops,
                &control.files[0],
                &edited.files[0],
            );
        }
    }
    report.finish();
}

#[test]
fn i1_undone_batch_edit_leaves_every_file_untouched() {
    let mut report = Report::new(
        "I1. A batch edit that the user undid leaves every file as if it was never touched",
    );
    for &(a, b) in GROUPS {
        let (fa, fb) = (fixture(a), fixture(b));
        let controls = [run(&[&fa], &[], false), run(&[&fb], &[], false)];
        let (start, _) = start(&fa);
        if start.artists != start_of(&fb).artists {
            report.fail(
                format!("{a} + {b} · group shows different artists"),
                String::new,
            );
            continue;
        }
        for seed in 0..SEQUENCES_PER_FILE / 2 {
            let mut rng = Rng::new(a, seed);
            let row = rng.below(start.artists.len().max(1));
            let mut ops: Vec<Op> = (0..1 + rng.below(3))
                .map(|_| Op::BatchTypeRow(row, rng.pick(ROW_TEXTS).into()))
                .collect();
            let back = typed_back(&mut rng, start.artists.get(row).map_or("", String::as_str));
            ops.push(Op::BatchTypeRow(row, back));
            let edited = run(&[&fa, &fb], &ops, false);
            report.cases += 1;
            if let Some(message) = &edited.rejected {
                report.fail(format!("{a} + {b} · command rejected"), || message.clone());
                continue;
            }
            for (i, name) in [a, b].iter().enumerate() {
                let file = format!("{name} in {a} + {b}");
                compare_untouched(
                    &mut report,
                    &file,
                    &ops,
                    &controls[i].files[0],
                    &edited.files[i],
                );
            }
        }
    }
    report.finish();
}

fn start_of(fx: &Fixture) -> Shown {
    start(fx).0
}

// ---------------------------------------------------------------------------
// I2. An edit changes only its own value
// ---------------------------------------------------------------------------

/// Questions about the edited row may go away; questions about anything else stay.
/// A reading question appears twice, as a pending reading and as a decision,
/// both with the id `enc:<frame>:<source>:<block>:<frame index>:<part>:<sha>`.
fn other_questions(questions: &[String], frame: &str, row: Option<usize>) -> Vec<String> {
    questions
        .iter()
        .filter(|q| match row {
            None => !q.contains(frame),
            Some(i) => {
                let id = q.split_once(' ').map_or(q.as_str(), |(_, id)| id);
                let part = i.to_string();
                !(id.starts_with(&format!("enc:{frame}:"))
                    && id.split(':').nth(5) == Some(part.as_str()))
            }
        })
        .cloned()
        .collect()
}

/// An empty value cannot end a stored list: read back, it is a terminator. When
/// an edit leaves empty values at the end, the form and the file drop them.
fn drop_trailing_empty(values: &mut Vec<String>) {
    while values.last().is_some_and(String::is_empty) {
        values.pop();
    }
}

/// By T4 a frame whose tag-alter-preservation flag is set must be dropped or
/// decided on whenever the tag changes, so any edit of such a file opens a
/// question. I1 still covers these files: an undone edit must not open it.
const TAG_ALTER: &str = "tag-alter-flag";

#[test]
fn i2_edit_changes_only_its_own_value() {
    let mut report = Report::new("I2. An edit changes only its own value");
    for fx in fixtures().into_iter().filter(|fx| fx.name != TAG_ALTER) {
        let control = run(&[&fx], &[], true);
        let (start, row_ids) = start(&fx);
        let mut rng = Rng::new(fx.name, 2);
        let mut cases: Vec<(Vec<Op>, Target, String)> = Vec::new();
        for f in Field::ALL {
            for _ in 0..EDITS_PER_TARGET {
                let value = rng.pick(f.values());
                // Typing the shown text in either Unicode form is no edit (R1).
                if !nfc_eq(value, field_value(&start, f)) {
                    cases.push((
                        vec![Op::Type(f, value.into())],
                        Target::Field(f),
                        value.into(),
                    ));
                }
            }
        }
        for (i, row) in row_ids.iter().enumerate() {
            for _ in 0..EDITS_PER_TARGET {
                let value = rng.pick(ROW_TEXTS);
                if !nfc_eq(value, &start.artists[i]) {
                    cases.push((
                        vec![Op::TypeRow(row.clone(), value.into())],
                        Target::Row(i),
                        value.into(),
                    ));
                }
            }
        }
        for (i, row) in row_ids.iter().enumerate() {
            cases.push((
                vec![Op::RemoveRow(row.clone())],
                Target::Removal(i),
                String::new(),
            ));
        }
        let extra_rows = extra_rows(&fx);
        for &key in EXTRA_KEYS {
            match start.extras.get(key) {
                None if !NEW_EXTRA_KEYS.contains(&key) => {}
                None => {
                    let texts = if is_extra_list(key) {
                        EXTRA_ROW_TEXTS
                    } else {
                        EXTRA_TEXTS
                    };
                    let value = rng.pick(&texts[..texts.len() - 1]);
                    cases.push((
                        vec![Op::ExtraNew(key.into(), value.into())],
                        Target::ExtraNew(key),
                        value.into(),
                    ));
                }
                Some(values) if is_extra_list(key) => {
                    for (i, row) in extra_rows[key].iter().enumerate() {
                        for _ in 0..EDITS_PER_TARGET {
                            let value = rng.pick(EXTRA_ROW_TEXTS);
                            if !nfc_eq(value, &values[i]) {
                                cases.push((
                                    vec![Op::ExtraTypeRow(key.into(), row.clone(), value.into())],
                                    Target::ExtraRow(key, i),
                                    value.into(),
                                ));
                            }
                        }
                        cases.push((
                            vec![Op::ExtraRemoveRow(key.into(), row.clone())],
                            Target::ExtraRemoval(key, i),
                            String::new(),
                        ));
                    }
                }
                Some(values) => {
                    for _ in 0..EDITS_PER_TARGET {
                        let value = rng.pick(EXTRA_TEXTS);
                        if !nfc_eq(value, &values[0]) {
                            cases.push((
                                vec![Op::ExtraText(key.into(), value.into())],
                                Target::ExtraText(key),
                                value.into(),
                            ));
                        }
                    }
                }
            }
        }
        for (ops, edited_target, value) in cases {
            let (frame, row) = match edited_target {
                Target::Field(f) => (f.frame(), None),
                Target::Row(i) | Target::Removal(i) => ("TPE1", Some(i)),
                Target::ExtraRow(key, i) | Target::ExtraRemoval(key, i) => {
                    (extra_frame(key), Some(i))
                }
                Target::ExtraText(key) | Target::ExtraNew(key) => (extra_frame(key), None),
                Target::NewRow | Target::ExtraNewRow(_) => {
                    unreachable!("only fields and rows are edited here")
                }
            };
            let edited_key = match edited_target {
                Target::ExtraRow(key, _)
                | Target::ExtraRemoval(key, _)
                | Target::ExtraText(key)
                | Target::ExtraNew(key) => key,
                _ => frame,
            };
            let edited = run(&[&fx], &ops, true);
            report.cases += 1;
            let key = |what: &str| format!("{} · {} · {what}", fx.name, target(&ops));
            let seq = || format!("{ops:?}");
            let (c, e) = (&control.files[0], &edited.files[0]);
            if let Some(message) = &edited.rejected {
                report.fail(key("command rejected"), || message.clone());
                continue;
            }
            let (cq, eq) = (
                other_questions(&c.questions, frame, row),
                other_questions(&e.questions, frame, row),
            );
            if cq != eq {
                report.fail(key("questions about other values"), || {
                    format!("{eq:?} instead of {cq:?} after {}", seq())
                });
            }
            if e.plan != "write" {
                report.fail(key("edit is not saved"), || {
                    format!("plan {} after {}", e.plan, seq())
                });
                continue;
            }
            // A rewritten file stores a genre code such as `17` as `Rock` (spec, T3 and
            // table of cases: «TCON=(17) — в форме и результате Rock»). Genres are
            // compared as shown, under «other ⌘E values».
            let without_genres = |bytes: &[u8]| -> Vec<Frame> {
                frames_without_key(bytes, edited_key)
                    .into_iter()
                    .filter(|f| f.id != "TCON")
                    .collect()
            };
            let (cf, ef) = (without_genres(&c.bytes), without_genres(&e.bytes));
            if cf != ef {
                let missing: Vec<_> = cf.iter().filter(|f| !ef.contains(f)).collect();
                let extra: Vec<_> = ef.iter().filter(|f| !cf.contains(f)).collect();
                report.fail(key("other frames"), || {
                    format!("expected {missing:?}, written {extra:?} after {}", seq())
                });
            }
            let (cr, er) = (&control.reread[0], &edited.reread[0]);
            for f in Field::ALL {
                if f.frame() != frame && field_value(cr, f) != field_value(er, f) {
                    report.fail(key("other fields"), || {
                        format!(
                            "{f:?} reads {:?} instead of {:?} after {}",
                            field_value(er, f),
                            field_value(cr, f),
                            seq()
                        )
                    });
                }
            }
            match edited_target {
                Target::Field(f) => {
                    let expected = retag::encoding::to_nfc(&value);
                    if field_value(er, f) != expected {
                        report.fail(key("edited value"), || {
                            format!("reads {:?}, typed {value:?}", field_value(er, f))
                        });
                    }
                    if cr.artists != er.artists {
                        report.fail(key("artists"), || {
                            format!(
                                "{:?} instead of {:?} after {}",
                                er.artists,
                                cr.artists,
                                seq()
                            )
                        });
                    }
                }
                Target::NewRow | Target::ExtraNewRow(_) => {
                    unreachable!("only fields and rows are edited here")
                }
                Target::Row(i) | Target::Removal(i) => {
                    let mut expected = cr.artists.clone();
                    if matches!(edited_target, Target::Removal(_)) {
                        expected.remove(i);
                        drop_trailing_empty(&mut expected);
                    } else if let Some(slot) = expected.get_mut(i) {
                        *slot = retag::encoding::to_nfc(&value);
                    }
                    if er.artists != expected {
                        report.fail(key("artist rows"), || {
                            format!("{:?} instead of {:?} after {}", er.artists, expected, seq())
                        });
                    }
                }
                Target::ExtraRow(..)
                | Target::ExtraRemoval(..)
                | Target::ExtraText(_)
                | Target::ExtraNew(_) => {
                    if cr.artists != er.artists {
                        report.fail(key("artists"), || {
                            format!(
                                "{:?} instead of {:?} after {}",
                                er.artists,
                                cr.artists,
                                seq()
                            )
                        });
                    }
                    let mut expected = cr.extras.get(edited_key).cloned().unwrap_or_default();
                    match edited_target {
                        Target::ExtraRow(_, i) if !value.is_empty() => {
                            expected[i] = retag::encoding::to_nfc(&value);
                        }
                        Target::ExtraRow(_, i) | Target::ExtraRemoval(_, i) => {
                            expected.remove(i);
                            drop_trailing_empty(&mut expected);
                        }
                        _ if value.is_empty() => expected.clear(),
                        _ => expected = vec![retag::encoding::to_nfc(&value)],
                    }
                    let read = er.extras.get(edited_key).cloned().unwrap_or_default();
                    if read != expected {
                        report.fail(key("edited ⌘E value"), || {
                            format!("{read:?} instead of {expected:?} after {}", seq())
                        });
                    }
                }
            }
            let others = |s: &Shown| -> Vec<(String, Vec<String>)> {
                s.extras
                    .iter()
                    .filter(|(k, _)| k.as_str() != edited_key)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            if others(cr) != others(er) {
                report.fail(key("other ⌘E values"), || {
                    format!(
                        "{:?} instead of {:?} after {}",
                        others(er),
                        others(cr),
                        seq()
                    )
                });
            }
        }
    }
    report.finish();
}

// ---------------------------------------------------------------------------
// I3. A batch edit equals the same edit in each file
// ---------------------------------------------------------------------------

#[test]
fn i3_batch_edit_equals_the_same_edit_in_each_file() {
    let mut report = Report::new(
        "I3. A batch edit gives each file the same result as the same edit made in that file alone",
    );
    for &(a, b) in GROUPS {
        let (fa, fb) = (fixture(a), fixture(b));
        let (start_a, rows_a) = start(&fa);
        let (start_b, rows_b) = start(&fb);
        let mut rng = Rng::new(b, 3);
        let mut cases: Vec<(Vec<Op>, Vec<Vec<Op>>)> = Vec::new();
        if start_a.artists == start_b.artists {
            for row in 0..start_a.artists.len() {
                let value = rng.pick(ROW_TEXTS).to_string();
                let single = vec![
                    vec![Op::TypeRow(rows_a[row].clone(), value.clone())],
                    vec![Op::TypeRow(rows_b[row].clone(), value.clone())],
                ];
                cases.push((vec![Op::BatchTypeRow(row, value)], single));
            }
        }
        for f in Field::BATCH {
            // Typing the shown value back, in either Unicode form, is no edit in
            // a single file, while «Заменить» with it is; that case is checked
            // separately.
            let value = rng.pick(f.values()).to_string();
            if nfc_eq(&value, field_value(&start_a, f)) || nfc_eq(&value, field_value(&start_b, f))
            {
                continue;
            }
            let single = vec![
                vec![Op::Type(f, value.clone())],
                vec![Op::Type(f, value.clone())],
            ];
            cases.push((vec![Op::BatchReplace(f, value)], single));
        }
        for (batch, single) in cases {
            let together = run(&[&fa, &fb], &batch, true);
            report.cases += 1;
            if let Some(message) = &together.rejected {
                report.fail(
                    format!("{a} + {b} · {} · command rejected", target(&batch)),
                    || message.clone(),
                );
                continue;
            }
            for (i, (name, fx)) in [(a, &fa), (b, &fb)].into_iter().enumerate() {
                let alone = run(&[fx], &single[i], true);
                let key = |what: &str| format!("{name} in {a} + {b} · {} · {what}", target(&batch));
                let (s, t) = (&alone.files[0], &together.files[i]);
                if s.questions != t.questions {
                    report.fail(key("open questions"), || {
                        format!(
                            "batch {:?}, alone {:?} after {batch:?}",
                            t.questions, s.questions
                        )
                    });
                }
                if s.plan != t.plan {
                    report.fail(key("save plan"), || {
                        format!("batch {}, alone {} after {batch:?}", t.plan, s.plan)
                    });
                }
                if s.bytes != t.bytes {
                    report.fail(key("saved bytes"), || {
                        format!("{} after {batch:?}", frame_diff(&s.bytes, &t.bytes))
                    });
                }
            }
        }
    }
    report.finish();
}

// ---------------------------------------------------------------------------
// I4. What is shown is what is written, and saving twice changes nothing
// ---------------------------------------------------------------------------

#[test]
fn i4_saved_file_shows_what_the_form_showed_and_needs_no_second_write() {
    let mut report = Report::new(
        "I4. The file shows after saving what it showed before saving, and a second save does not rewrite it",
    );
    for fx in fixtures().into_iter().filter(|fx| fx.name != TAG_ALTER) {
        let (_, row_ids) = start(&fx);
        let mut rng = Rng::new(fx.name, 4);
        let mut cases: Vec<Vec<Op>> = vec![Vec::new()];
        for f in Field::ALL {
            cases.push(vec![Op::Type(f, rng.pick(f.values()).into())]);
        }
        for row in &row_ids {
            cases.push(vec![Op::TypeRow(row.clone(), rng.pick(ROW_TEXTS).into())]);
        }
        cases.push(vec![Op::AddRow(rng.pick(ROW_TEXTS).into())]);
        for row in &row_ids {
            cases.push(vec![Op::RemoveRow(row.clone())]);
        }
        let start = start_of(&fx);
        for (key, rows) in extra_rows(&fx) {
            for row in &rows {
                cases.push(vec![Op::ExtraTypeRow(
                    key.clone(),
                    row.clone(),
                    rng.pick(EXTRA_ROW_TEXTS).into(),
                )]);
                cases.push(vec![Op::ExtraRemoveRow(key.clone(), row.clone())]);
            }
            if !rows.is_empty() {
                cases.push(vec![Op::ExtraAddRow(
                    key.clone(),
                    rng.pick(EXTRA_ROW_TEXTS).into(),
                )]);
            }
        }
        for &key in EXTRA_KEYS {
            if !start.extras.contains_key(key) && NEW_EXTRA_KEYS.contains(&key) {
                cases.push(vec![Op::ExtraNew(key.into(), "New value".into())]);
            } else if start.extras.contains_key(key) && !is_extra_list(key) {
                cases.push(vec![Op::ExtraText(
                    key.into(),
                    rng.pick(EXTRA_TEXTS).into(),
                )]);
            }
        }
        for ops in cases {
            let first = run(&[&fx], &ops, true);
            report.cases += 1;
            let what = if ops.is_empty() {
                "no edit".to_string()
            } else {
                target(&ops)
            };
            let key = |check: &str| format!("{} · {what} · {check}", fx.name);
            let result = &first.files[0];
            if result.plan == "needs decision" {
                report.fail(key("not saved after answering questions"), || {
                    format!("{:?} after {ops:?}", result.questions)
                });
                continue;
            }
            let expected = shown_after_answers(&fx, &ops);
            if result.plan == "write" && first.reread[0] != expected {
                report.fail(key("shown after saving"), || {
                    format!(
                        "{:?} instead of {expected:?} after {ops:?}",
                        first.reread[0]
                    )
                });
            }
            let dir = TempTestDir::new("invariants-twice");
            let path = dir.write_file("twice.mp3", &result.bytes);
            let mut ws = Workspace::new();
            let id = ws.add_files(std::slice::from_ref(&path)).added_ids[0];
            ws.build_snapshot_for_entry(id, None)
                .expect("local test files have snapshots");
            let plan = ws.build_save_plan(&[id], &HashSet::new());
            let before = stamp(&path);
            ws.execute_save_plan(&plan, None);
            if !plan.unchanged_ids.contains(&id) || stamp(&path) != before {
                report.fail(key("second save"), || {
                    format!(
                        "plan {:?}, reasons {:?} after {ops:?}",
                        plan.ready_to_write_ids, plan.not_ready_reasons
                    )
                });
            }
        }
    }
    report.finish();
}

// ---------------------------------------------------------------------------
// I1 for the batch form: typing that the user took back
// ---------------------------------------------------------------------------

/// Pairs for the batch form: equal and different values, conflicts, readings
/// and a protected flag.
const TYPING_GROUPS: &[(&str, &str)] = &[
    ("conflicts", "alpha"),
    ("album-conflict", "alpha"),
    ("legacy-reading", "legacy-utf8"),
    ("clean", "alpha"),
    ("exact-rows", "repeated-rows"),
    ("tag-alter-flag", "tag-alter-flag"),
    ("clean", "clean"),
    ("unicode-forms", "unicode-forms"),
];

/// What a batch field shows: the common value, or an empty slot when files differ.
fn group_value(a: &Shown, b: &Shown, field: Option<Field>) -> Vec<String> {
    match field {
        Some(f) if field_value(a, f) == field_value(b, f) => vec![field_value(a, f).to_string()],
        Some(_) => vec![String::new()],
        None if a.artists == b.artists && !a.artists.is_empty() => a.artists.clone(),
        None => vec![String::new()],
    }
}

#[test]
fn i1_undone_batch_typing_keeps_each_file_as_it_was() {
    let mut report = Report::new(
        "I1. Typing in the batch form that the user took back leaves every file with its own earlier edits only",
    );
    for &(a, b) in TYPING_GROUPS {
        let (fa, fb) = (fixture(a), fixture(b));
        for seed in 0..SEQUENCES_PER_FILE {
            let mut rng = Rng::new(&format!("{a}+{b}"), seed);
            // Earlier edits of single files, which «Не менять» must keep.
            let own: Vec<Vec<Op>> = if rng.coin() {
                (0..2)
                    .map(|i| {
                        vec![Op::Only(
                            i,
                            Box::new(Op::Type(Field::Album, format!("Draft {i}"))),
                        )]
                    })
                    .collect()
            } else {
                vec![Vec::new(), Vec::new()]
            };
            let fields = [
                None,
                Some(Field::Album),
                Some(Field::Year),
                Some(Field::Disc),
            ];
            let field = fields[rng.below(fields.len())];
            // Each file alone, with only its own earlier edits.
            let alone: Vec<Vec<Op>> = own
                .iter()
                .map(|ops| {
                    ops.iter()
                        .map(|op| match op {
                            Op::Only(_, op) => Op::Only(0, op.clone()),
                            other => other.clone(),
                        })
                        .collect()
                })
                .collect();
            // The batch field shows the files with those edits applied.
            let (sa, sb) = (shown_with(&fa, &alone[0]), shown_with(&fb, &alone[1]));
            let same_artists = sa.artists == sb.artists && !sa.artists.is_empty();
            let shown = group_value(&sa, &sb, field);
            let row = rng.below(shown.len());
            let type_op = |text: String| match field {
                None if same_artists => Op::BatchTypeRow(row, text),
                _ => Op::BatchType(field, text),
            };
            let mut ops: Vec<Op> = own.iter().flatten().cloned().collect();
            for _ in 0..1 + rng.below(3) {
                let text = match field {
                    Some(f) => rng.pick(f.drafts()),
                    None => rng.pick(ROW_TEXTS),
                };
                ops.push(type_op(text.to_string()));
            }
            ops.push(if rng.coin() {
                type_op(typed_back(&mut rng, &shown[row]))
            } else {
                Op::BatchMode(field, Mode::Keep)
            });
            let edited = run(&[&fa, &fb], &ops, false);
            report.cases += 1;
            if let Some(message) = &edited.rejected {
                report.fail(
                    format!("{a} + {b} · {} · command rejected", field_name(field)),
                    || message.clone(),
                );
                continue;
            }
            for (i, fx) in [&fa, &fb].into_iter().enumerate() {
                let control = run(&[fx], &alone[i], false);
                let file = format!("{} in {a} + {b}", fx.name);
                compare_untouched(
                    &mut report,
                    &file,
                    &ops,
                    &control.files[0],
                    &edited.files[i],
                );
            }
            // Taking the typing back returns the field to «Не менять».
            if let Some((_, mode, warning)) = edited.batch.iter().find(|(f, ..)| *f == field)
                && (*mode != Mode::Keep || warning.is_some())
            {
                report.fail(
                    format!(
                        "{a} + {b} · {} · field still shows an edit",
                        field_name(field)
                    ),
                    || format!("{mode:?}, warning {warning:?} after {ops:?}"),
                );
            }
        }
    }
    report.finish();
}

#[test]
fn blank_batch_typing_changes_no_file() {
    let mut report = Report::new(
        "R3, R5. Erasing a batch field or typing only spaces changes no file: only «Очистить» clears",
    );
    for &(a, b) in TYPING_GROUPS {
        let (fa, fb) = (fixture(a), fixture(b));
        let controls = [run(&[&fa], &[], false), run(&[&fb], &[], false)];
        for field in Field::BATCH {
            for blank in ["", "  ", "\t"] {
                let typed = Op::BatchType(Some(field), "Alpha1".into());
                let erased = Op::BatchType(Some(field), blank.into());
                for ops in [vec![erased.clone()], vec![typed, erased]] {
                    let edited = run(&[&fa, &fb], &ops, false);
                    report.cases += 1;
                    if let Some(message) = &edited.rejected {
                        report.fail(
                            format!("{a} + {b} · {} · command rejected", target(&ops)),
                            || message.clone(),
                        );
                        continue;
                    }
                    for (i, name) in [a, b].iter().enumerate() {
                        let file = format!("{name} in {a} + {b}");
                        compare_untouched(
                            &mut report,
                            &file,
                            &ops,
                            &controls[i].files[0],
                            &edited.files[i],
                        );
                    }
                }
            }
        }
    }
    report.finish();
}

/// The form of one file after `ops`, before answering any question.
fn shown_with(fx: &Fixture, ops: &[Op]) -> Shown {
    let dir = TempTestDir::new("invariants-shown");
    let path = dir.write_file("shown.mp3", &fx.bytes);
    let mut ws = Workspace::new();
    let ids = ws.add_files(&[path]).added_ids;
    for op in ops {
        driver::apply(&mut ws, &ids, op).expect("edits of a single file are accepted");
    }
    shown(ws.entry(ids[0]).expect("added"))
}

#[test]
fn explicit_batch_buttons_are_edits_even_with_the_shown_value() {
    let (e, f) = (fixture("album-conflict"), fixture("alpha"));
    let album = Some(Field::Album);

    // Typed and taken back: no edit, the conflict stays and nothing is written.
    let typed = run(
        &[&e, &f],
        &[
            Op::BatchType(album, "Alpha1".into()),
            Op::BatchType(album, "Alpha".into()),
        ],
        false,
    );
    assert_eq!(typed.rejected, None);
    assert_eq!(typed.files[0].plan, "needs decision");
    assert_eq!(typed.files[0].bytes, e.bytes);

    // «Заменить» with the shown text is a manual edit: it resolves the conflict.
    let replaced = run(
        &[&e, &f],
        &[
            Op::BatchMode(album, Mode::Replace),
            Op::BatchType(album, "Alpha".into()),
        ],
        false,
    );
    assert_eq!(replaced.rejected, None);
    assert_eq!(replaced.files[0].plan, "write");
    let albums: Vec<Frame> = frames(&replaced.files[0].bytes)
        .into_iter()
        .filter(|f| f.id == "TALB")
        .collect();
    assert_eq!(
        albums,
        [Frame {
            id: "TALB".into(),
            flags: [0, 0],
            content: Content::Text(vec!["Alpha".into()])
        }]
    );

    // «Очистить» removes the album from both files.
    let cleared = run(&[&e, &f], &[Op::BatchMode(album, Mode::Clear)], false);
    assert_eq!(cleared.rejected, None);
    for file in &cleared.files {
        assert_eq!(file.plan, "write");
        assert!(frames(&file.bytes).iter().all(|f| f.id != "TALB"));
    }
}

/// The form after the edits and after answering every question, before saving.
fn shown_after_answers(fx: &Fixture, ops: &[Op]) -> Shown {
    let dir = TempTestDir::new("invariants-answers");
    let path = dir.write_file("answers.mp3", &fx.bytes);
    let mut ws = Workspace::new();
    let ids = ws.add_files(&[path]).added_ids;
    for op in ops {
        let _ = driver::apply(&mut ws, &ids, op);
    }
    driver::settle(&mut ws, &ids);
    shown(ws.entry(ids[0]).expect("added"))
}
