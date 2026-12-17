//! Проверка десериализации команд IPC и обязательных и опциональных полей.
#[allow(dead_code)]
#[path = "../src/ipc.rs"]
mod ipc;
use ipc::UiCommand;
use retag::form::{FieldMode, FormCommand, FormField};
use retag::workspace::RawInspectMode;

#[test]
fn all_ui_commands_deserialize() {
    let mut failures = Vec::new();
    let mut commands = std::collections::BTreeSet::new();
    for line in include_str!("ui-commands.jsonl").lines() {
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        let cmd = value["cmd"].as_str().unwrap();
        assert!(commands.insert(cmd.to_owned()), "duplicate {cmd}");
        if let Err(e) = serde_json::from_str::<UiCommand>(line) {
            failures.push(format!("{cmd} {e}"));
        }
    }
    assert_eq!(commands.len(), 51);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn form_commands_preserve_tokens_cells_and_text() {
    for (body, expected) in [
        (
            r#"{"kind":"input","field":"artists","slot":"row-1","text":"  text "}"#,
            FormCommand::Input {
                field: FormField::Artists,
                slot: "row-1".into(),
                text: "  text ".into(),
            },
        ),
        (
            r#"{"kind":"addRow","field":"artists"}"#,
            FormCommand::AddRow {
                field: FormField::Artists,
            },
        ),
        (
            r#"{"kind":"removeRow","field":"artists","slot":"row-1"}"#,
            FormCommand::RemoveRow {
                field: FormField::Artists,
                slot: "row-1".into(),
            },
        ),
        (
            r#"{"kind":"setMode","field":"disc","mode":"clear"}"#,
            FormCommand::SetMode {
                field: FormField::Disc,
                mode: FieldMode::Clear,
            },
        ),
    ] {
        let payload = format!(r#"{{"cmd":"form","ids":[2,1],"token":"view","command":{body}}}"#);
        assert!(matches!(
            serde_json::from_str::<UiCommand>(&payload),
            Ok(UiCommand::Form { ids, token, command })
                if ids == [2,1] && token == "view" && command == expected
        ));
    }
    assert!(matches!(
        serde_json::from_str::<UiCommand>(r#"{"cmd":"formFinish","ids":[1,2],"token":"view"}"#),
        Ok(UiCommand::FormFinish { ids, token }) if ids == [1,2] && token == "view"
    ));
    assert!(matches!(
        serde_json::from_str::<UiCommand>(r#"{"cmd":"formReset","ids":[2,1],"token":"view"}"#),
        Ok(UiCommand::FormReset { ids, token }) if ids == [2,1] && token == "view"
    ));
    for cmd in ["editSingle", "applyBatch", "applyBatchArtistRows"] {
        let old = format!(
            r#"{{"cmd":"{cmd}","id":1,"ids":[1],"field":"album","action":"clear","targets":[],"changes":[],"additions":[]}}"#
        );
        assert!(serde_json::from_str::<UiCommand>(&old).is_err(), "{cmd}");
    }
}

#[test]
fn preserve_optional_fields_and_explicit_confirmation() {
    let payload = r#"{"cmd":"startSave","ids":[3,4],"fromSummary":true,"confirmedFullClear":true,"afterAction":"removeFiles","afterRemoveIds":[2,3,4]}"#;
    match serde_json::from_str::<UiCommand>(payload).unwrap() {
        UiCommand::StartSave {
            ids,
            from_summary,
            confirmed_full_clear,
            after_action,
            after_remove_ids,
        } => {
            assert_eq!(ids, vec![3, 4]);
            assert!(from_summary && confirmed_full_clear);
            assert_eq!(after_action.as_deref(), Some("removeFiles"));
            assert_eq!(after_remove_ids, Some(vec![2, 3, 4]));
        }
        _ => panic!("unexpected command"),
    }
    let c = r#"{"cmd":"setEncoding","fileId":4,"itemId":"unique","encoding":"latin1"}"#;
    assert!(
        matches!(serde_json::from_str::<UiCommand>(c), Ok(UiCommand::SetEncoding { file_id: 4, item_id: Some(item), .. }) if item == "unique")
    );
    assert!(
        serde_json::from_str::<UiCommand>(r#"{"cmd":"startSave","ids":[1],"fromSummary":false}"#)
            .is_err()
    );

    // Check added protocol commands & exact field values
    match serde_json::from_str::<UiCommand>(
        r#"{"cmd":"inspectRawPage","inspectionId":1,"id":7,"requestId":9,"mode":"logicalPayload","baseOffset":24,"rawTotalLen":72144,"pageOffset":65536,"pageSize":65536,"stripUnsync":true}"#,
    )
    .unwrap()
    {
        UiCommand::InspectRawPage {
            inspection_id: 1,
            id,
            request_id,
            mode,
            base_offset,
            raw_total_len,
            page_offset,
            page_size,
            strip_unsync,
        } => {
            assert_eq!(id, 7);
            assert_eq!(request_id, 9);
            assert_eq!(mode, RawInspectMode::LogicalPayload);
            assert_eq!(base_offset, 24);
            assert_eq!(raw_total_len, 72144);
            assert_eq!(page_offset, 65536);
            assert_eq!(page_size, 65536);
            assert!(strip_unsync);
        }
        _ => panic!("expected InspectRawPage"),
    }

    match serde_json::from_str::<UiCommand>(r#"{"cmd":"confirmFullClearSave","token":"fc-42-999"}"#)
        .unwrap()
    {
        UiCommand::ConfirmFullClearSave { token } => assert_eq!(token, "fc-42-999"),
        _ => panic!("expected ConfirmFullClearSave"),
    }

    match serde_json::from_str::<UiCommand>(
        r#"{"cmd":"confirmDropSubfolders","requestId":15,"includeSubfolders":true}"#,
    )
    .unwrap()
    {
        UiCommand::ConfirmDropSubfolders {
            request_id,
            include_subfolders,
        } => {
            assert_eq!(request_id, 15);
            assert!(include_subfolders);
        }
        _ => panic!("expected ConfirmDropSubfolders"),
    }

    match serde_json::from_str::<UiCommand>(
        r#"{"cmd":"revertFieldEdit","fileId":5,"target":"extra:TCON"}"#,
    )
    .unwrap()
    {
        UiCommand::RevertFieldEdit { file_id, target } => {
            assert_eq!(file_id, 5);
            assert_eq!(target, "extra:TCON");
        }
        _ => panic!("expected RevertFieldEdit"),
    }

    match serde_json::from_str::<UiCommand>(
        r#"{"cmd":"resolveReloadMismatch","fileId":8,"logicalKey":"COMM:eng:","applyAsNew":false,"reviewToken":"source"}"#,
    )
    .unwrap()
    {
        UiCommand::ResolveReloadMismatch {
            file_id,
            logical_key,
            apply_as_new,
            review_token,
        } => {
            assert_eq!(file_id, 8);
            assert_eq!(logical_key, "COMM:eng:");
            assert!(!apply_as_new);
            assert_eq!(review_token, "source");
        }
        _ => panic!("expected ResolveReloadMismatch"),
    }
}
