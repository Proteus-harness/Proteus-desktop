use super::*;
use crate::api::Api;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::Duration,
};

fn snapshot(current: bool, next: bool) -> StorageLaunchSnapshot {
    StorageLaunchSnapshot {
        module_id: "sqlite".to_owned(),
        current_new_conversations: current,
        next_new_conversations: next,
        stale: false,
        revision: "seen".to_owned(),
    }
}

#[::core::prelude::v1::test]
fn buttons_keep_the_exact_direction_and_revision_of_the_rendered_choice() {
    for current in [false, true] {
        let selected = snapshot(current, current);
        let (label, command) = choice(&selected);
        assert_eq!(
            label,
            if current {
                "Выбрать SQLite"
            } else {
                "Выбрать Conversation"
            }
        );
        assert_eq!(command.new_conversations, !current);
        assert_eq!(command.expected_revision, selected.revision);
        let mut state = State {
            snapshot: Some(selected),
            ..Default::default()
        };
        assert!(state.begin(Some(&command)));
        assert!(state.saving());
        assert!(!state.begin(None));
        assert!(!state.begin(Some(&command)));

        let mut updated = snapshot(current, !current);
        updated.revision = "newer".into();
        state = State {
            snapshot: Some(updated.clone()),
            ..Default::default()
        };
        assert!(!state.begin(Some(&command)), "old click after refresh");
        let (label, cancel) = choice(&updated);
        assert_eq!(label, "Отменить изменение");
        assert_eq!(cancel.new_conversations, current);
        assert!(state.begin(Some(&cancel)));
        updated.stale = true;
        let (label, clear) = choice(&updated);
        assert_eq!(label, "Убрать прежний выбор");
        assert_eq!(clear.new_conversations, current);
    }
}

#[::core::prelude::v1::test]
fn a_conflict_or_uncertain_write_reads_once_and_never_replays_the_post() {
    for failure in ["409 Conflict", "500 Internal Server Error"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "synthetic",
        );
        let mut latest = snapshot(false, true);
        latest.revision = "another-window".to_owned();
        let response = serde_json::to_string(&latest).unwrap();
        let server = std::thread::spawn(move || {
            for (method, status, body) in [
                ("POST", failure, "{}"),
                ("GET", "200 OK", response.as_str()),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(&format!("{method} /config/storage-launch?session_dir=")));
                assert!(line.contains("session"));
                let mut size = 0;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        size = value.trim().parse().unwrap();
                    }
                }
                if method == "POST" {
                    let mut payload = vec![0; size];
                    reader.read_exact(&mut payload).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&payload).unwrap(),
                        serde_json::json!({"expected_revision":"seen","new_conversations":true})
                    );
                }
                write!(socket,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let profile = context::Profile {
            api,
            dir: "/synthetic/session".into(),
        };
        let result = State::fetch(profile, Some(choice(&snapshot(false, false)).1));
        assert!(result.warning.is_some());
        assert!(result.pending.is_none());
        assert_eq!(result.snapshot, Some(latest));
        server.join().unwrap();
    }
}

#[::core::prelude::v1::test]
fn launch_preference_and_hot_edits_keep_separate_save_state() {
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let view = window.update(|window, cx| {
        cx.new(|cx| {
            SettingsView::new(
                WeakEntity::new_invalid(),
                context::SettingsContext::for_chat(None, || None),
                window,
                cx,
            )
        })
    });
    view.update(&mut cx, |view, cx| {
        let mut profile = ConfigBuilderSnapshot {
            writable: true,
            permission_mode: "normal".into(),
            permission_modes: vec!["normal".into(), "plan".into()],
            ..Default::default()
        };
        view.accept(profile.clone());
        let before = snapshot(false, false);
        view.storage.snapshot = Some(before.clone());
        assert!(view.storage.begin(Some(&choice(&before).1)));
        assert!(view.has_unsaved_changes());
        assert!(!view.dirty());
        view.update_draft(cx, |draft| draft.mode = "plan".into());
        assert!(view.can_save());
        let hot = view.draft.changes(&view.baseline);
        assert!(hot.permission_mode.is_some());
        assert!(hot.module_config.is_empty() && hot.modules.is_empty());
        let after = snapshot(false, true);
        view.storage = State {
            snapshot: Some(after.clone()),
            ..Default::default()
        };
        assert!(view.dirty());
        profile.permission_mode = "plan".into();
        view.accept_save(profile, view.edit_revision);
        assert!(!view.has_unsaved_changes());
        assert_eq!(view.storage.snapshot.as_ref(), Some(&after));
    });
}
