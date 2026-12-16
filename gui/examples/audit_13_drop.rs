//! macOS. Place in gui/examples/audit_13_drop.rs, run cargo run --locked -p retag-gui --example audit_13_drop.
//! Direct NativeDrop / IPC probe. Does not synthesize a Finder gesture.
use retag::{mpeg::make_valid_mp3_frames, workspace::Workspace};
use retag_gui::app::{AppState, UserEvent, handle_ipc_raw, handle_user_event};
use std::{
    fs,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tao::event::Event;
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;

fn main() {
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let mut state = AppState::new(Arc::new(Mutex::new(Workspace::new())));
    let eval = |s: String| {
        if s.contains("promptDropSubfolders") || s.contains("toast(") {
            println!("{s}")
        }
    };
    let ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("retag-drop-{}-{ns}", std::process::id()));
    fs::create_dir(&base).unwrap();
    let audio = make_valid_mp3_frames(6);
    let a = base.join("First");
    let b = base.join("Second");
    for (folder, name) in [(&a, "A.mp3"), (&b, "B.mp3")] {
        fs::create_dir(folder).unwrap();
        fs::write(folder.join(name), &audio).unwrap();
    }
    let send_drop = |paths: Vec<std::path::PathBuf>, s: &mut AppState| {
        handle_user_event(
            UserEvent::NativeDrop {
                paths,
                position: Some((120, 120)),
            },
            s,
            &eval,
            &proxy,
            None,
        );
        println!(
            "pending {:?}, busy={}",
            s.pending_drop,
            s.busy_importing
        );
    };
    let respond = |command, request_id, state: &mut AppState| {
        let msg = serde_json::json!({"cmd":command,"requestId":request_id,"includeSubfolders":false});
        handle_ipc_raw(&msg.to_string(), state, &eval, &proxy, None);
    };
    send_drop(vec![a.clone()], &mut state);
    let cancelled = state.pending_drop.as_ref().unwrap().request_id;
    respond("cancelDropSubfolders", cancelled, &mut state);
    assert!(
        state.pending_drop.is_none()
            && !state.busy_importing
            && state.ws.lock().unwrap().entries.is_empty()
    );
    println!("Cancel control OK. New sequence starts now");
    send_drop(vec![a.clone()], &mut state);
    let current = state.pending_drop.as_ref().unwrap().request_id;
    assert_ne!(cancelled, current);
    send_drop(vec![b.clone()], &mut state);
    send_drop(vec![b.join("B.mp3")], &mut state);
    send_drop(vec![b.clone(), a.join("A.mp3")], &mut state);
    respond("confirmDropSubfolders", cancelled, &mut state);
    respond("cancelDropSubfolders", cancelled, &mut state);
    let pending = state.pending_drop.as_ref().unwrap();
    let first_preserved = pending.paths == [a.clone()] && pending.request_id == current;
    assert!(!state.busy_importing);
    respond("confirmDropSubfolders", current, &mut state);
    let deadline = Instant::now() + Duration::from_secs(10);
    event_loop.run_return(|ev, _, control| {
        if let Event::UserEvent(e) = ev {
            handle_user_event(e, &mut state, &eval, &proxy, None);
        }
        *control = if !state.busy_importing || Instant::now() >= deadline {
            ControlFlow::Exit
        } else {
            ControlFlow::WaitUntil(deadline)
        };
    });
    let imported = state
        .ws
        .lock()
        .unwrap()
        .entries
        .iter()
        .map(|e| e.file_name.clone())
        .collect::<Vec<_>>();
    println!(
        "First prompt preserved={first_preserved}, after one confirmation imported={imported:?}"
    );
    for (folder, name) in [(&a, "A.mp3"), (&b, "B.mp3")] {
        assert_eq!(fs::read(folder.join(name)).unwrap(), audio);
        fs::remove_file(folder.join(name)).unwrap();
        fs::remove_dir(folder).unwrap();
    }
    fs::remove_dir(base).unwrap();
    assert!(!state.busy_importing, "import timeout");
    assert!(
        first_preserved && imported == ["A.mp3"],
        "second drop replaced an earlier unconfirmed folder"
    );
}
