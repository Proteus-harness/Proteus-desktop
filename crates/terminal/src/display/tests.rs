use super::*;

fn engines() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut engines = vec!["alacritty"];
    #[cfg(all(feature = "ghostty-vt", unix))]
    engines.push("ghostty");
    engines
}

fn wait(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "display did not make progress");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn screen(display: &Display, condition: impl Fn(&Screen) -> bool) -> Arc<Screen> {
    let mut found = None;
    wait(|| {
        let value = display.snapshot(Base::DEFAULT);
        if condition(&value) {
            found = Some(value);
            true
        } else {
            false
        }
    });
    found.unwrap()
}

fn key<'a>(name: &'a str, text: Option<&'a str>) -> Key<'a> {
    Key {
        key: name,
        text,
        ctrl: false,
        alt: false,
        shift: false,
    }
}

fn input(receiver: &async_channel::Receiver<Vec<u8>>) -> Vec<u8> {
    let mut bytes = None;
    wait(|| match receiver.try_recv() {
        Ok(value) => {
            bytes = Some(value);
            true
        }
        Err(_) => false,
    });
    bytes.unwrap()
}

fn display_with_paused_consumer() -> (Display, mpsc::Receiver<Command>) {
    let grid = Grid::new(20, 3);
    let (commands, incoming) = mpsc::sync_channel(COMMANDS);
    let (signals, _) = async_channel::bounded(16);
    let display = Display {
        shared: Arc::new(Shared {
            view: Mutex::new(View {
                screen: Arc::new(Screen::empty(grid)),
                base: Base::DEFAULT,
                grid,
                scroll: 0,
                seek: None,
            }),
            output_bytes: AtomicUsize::new(0),
            input_bytes: AtomicUsize::new(0),
            frame_credit: AtomicBool::new(true),
            wake_pending: Mutex::new(false),
            shutdown: AtomicBool::new(false),
        }),
        commands,
        signals,
    };
    (display, incoming)
}

#[cfg(all(feature = "ghostty-vt", unix))]
#[test]
fn remote_ghostty_redraw_reuses_the_previous_unchanged_row() {
    let spawned = Display::with_engine(Grid::new(50, 5), Base::DEFAULT, "ghostty").unwrap();
    let display = &spawned.display;
    assert!(display.feed(b"older line\r\ninput".to_vec()));
    let previous = screen(display, |screen| screen.text().contains("input"));
    assert!(display.feed(b"!".to_vec()));
    let updated = screen(display, |screen| screen.text().contains("input!"));
    assert!(Arc::ptr_eq(&previous.rows[0], &updated.rows[0]));
    assert!(!Arc::ptr_eq(&previous.rows[1], &updated.rows[1]));
    assert_eq!(previous.rows[1][0].text, "input");
}

#[test]
fn repaint_and_scroll_burst_does_not_fill_the_command_queue() {
    // Pause the consumer to make the order deterministic. These are the same
    // producer entry points used while the VT worker is handling a large frame.
    let (display, incoming) = display_with_paused_consumer();
    for _ in 0..500 {
        display.snapshot(Base::DEFAULT);
        display.scroll(1);
    }
    assert!(display.try_feed(b"normal terminal output".to_vec()).is_ok());
    assert!(display.key(key("enter", None)));
    assert!(matches!(incoming.try_recv(), Ok(Command::Wake)));
    assert!(matches!(incoming.try_recv(), Ok(Command::Feed(bytes))
        if bytes == b"normal terminal output"));
    assert!(matches!(incoming.try_recv(), Ok(Command::Key(_))));
    assert!(incoming.try_recv().is_err());
    assert_eq!(display.shared.view.lock().unwrap().scroll, 500);
}

#[test]
fn clean_snapshot_reads_use_one_wake_per_new_credit_or_theme() {
    let (display, incoming) = display_with_paused_consumer();
    // The real worker can consume a Wake without using credit if its frame
    // was already clean. Mimic that idle transition between read requests.
    let mut redundant_wakes = 0;
    let first = display.shared.view.lock().unwrap().screen.clone();
    for _ in 0..1000 {
        assert!(Arc::ptr_eq(&display.snapshot(Base::DEFAULT), &first));
        if let Ok(Command::Wake) = incoming.try_recv() {
            redundant_wakes += 1;
            *display.shared.wake_pending.lock().unwrap() = false;
        }
    }
    assert_eq!(redundant_wakes, 0);
    assert!(display.shared.frame_credit.swap(false, Ordering::AcqRel));
    display.snapshot(Base::DEFAULT);
    assert!(matches!(incoming.try_recv(), Ok(Command::Wake)));
    *display.shared.wake_pending.lock().unwrap() = false;

    let theme = Base {
        background: [255; 3],
        ..Base::DEFAULT
    };
    display.snapshot(theme);
    assert_eq!(display.shared.view.lock().unwrap().base, theme);
    assert!(matches!(incoming.try_recv(), Ok(Command::Wake)));
}

#[test]
fn full_queue_does_not_claim_to_hold_a_wake() {
    let (display, incoming) = display_with_paused_consumer();
    for _ in 0..COMMANDS {
        assert!(display.reset());
    }
    display.scroll(1);
    assert!(!*display.shared.wake_pending.lock().unwrap());
    for _ in 0..COMMANDS {
        assert!(matches!(incoming.try_recv(), Ok(Command::Reset)));
    }
    assert!(incoming.try_recv().is_err());

    display.scroll(2);
    assert!(*display.shared.wake_pending.lock().unwrap());
    assert!(matches!(incoming.try_recv(), Ok(Command::Wake)));
    assert_eq!(display.shared.view.lock().unwrap().scroll, 3);
}

#[test]
fn empty_terminal_input_preserves_display_scrollback_but_real_typing_resumes_it() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(30, 3), Base::DEFAULT, engine).unwrap();
        let display = &spawned.display;
        assert!(display.feed("older line\r\n".repeat(40).into_bytes()));
        screen(display, |screen| screen.history > 25);
        display.scroll_to(8);
        let previous = screen(display, |screen| screen.scrolled == 8);
        while spawned.redraw.try_recv().is_ok() {}
        display.paste("");
        assert!(display.key(key("ime", Some(""))));
        // A later feed is FIFO with both input events and forces a redraw
        // even when the empty input itself did not dirty the display.
        assert!(display.feed(b"\x1b]0;input queue drained\x07".to_vec()));
        wait(|| {
            matches!(
                spawned.signals.try_recv(),
                Ok(Signal::Title(Some(title))) if title == "input queue drained"
            )
        });
        wait(|| {
            display.snapshot(Base::DEFAULT);
            spawned.redraw.try_recv().is_ok()
        });
        let actual = display.snapshot(Base::DEFAULT);
        assert_eq!(actual.scrolled, previous.scrolled, "{engine}");
        assert!(spawned.input.try_recv().is_err());

        assert!(display.key(key("a", Some("a"))));
        assert_eq!(input(&spawned.input), b"a");
        screen(display, |screen| screen.scrolled == 0);
    }
}

#[test]
fn rejected_terminal_input_keeps_scrollback_until_a_key_is_accepted() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(30, 3), Base::DEFAULT, engine).unwrap();
        let display = &spawned.display;
        assert!(display.feed("older line\r\n".repeat(40).into_bytes()));
        screen(display, |screen| screen.history > 25);
        // Keep the input receiver alive but stop draining its bounded queue.
        for occupied in 1..=COMMANDS {
            assert!(display.key(key("a", Some("a"))));
            wait(|| spawned.input.len() == occupied);
        }
        display.scroll_to(8);
        let previous = screen(display, |screen| screen.scrolled == 8);

        assert!(display.key(key("b", Some("b"))));
        wait(|| matches!(spawned.signals.try_recv(), Ok(Signal::InputRejected(_))));
        assert!(display.feed(b"\x1b]0;rejected input settled\x07".to_vec()));
        wait(|| {
            matches!(
                spawned.signals.try_recv(),
                Ok(Signal::Title(Some(title))) if title == "rejected input settled"
            )
        });
        let redraw = screen(display, |view| !std::ptr::eq(view, previous.as_ref()));
        assert_eq!(redraw.scrolled, 8, "{engine}");
        assert_eq!(spawned.input.len(), COMMANDS, "{engine}");

        assert_eq!(input(&spawned.input), b"a");
        assert!(display.key(key("b", Some("b"))));
        wait(|| spawned.input.len() == COMMANDS);
        screen(display, |screen| screen.scrolled == 0);
        for _ in 1..COMMANDS {
            assert_eq!(input(&spawned.input), b"a");
        }
        assert_eq!(input(&spawned.input), b"b");
    }
}

#[test]
fn clipboard_empty_text_is_not_a_bracketed_paste_event() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(30, 3), Base::DEFAULT, engine).unwrap();
        let display = &spawned.display;
        assert!(display.feed("older line\r\n".repeat(40).into_bytes()));
        assert!(display.feed(b"\x1b[?2004h".to_vec()));
        screen(display, |screen| screen.history > 25);
        display.scroll_to(8);
        screen(display, |screen| screen.scrolled == 8);

        display.paste("");
        assert!(display.feed(b"\x1b]0;empty paste settled\x07".to_vec()));
        wait(|| {
            matches!(
                spawned.signals.try_recv(),
                Ok(Signal::Title(Some(title))) if title == "empty paste settled"
            )
        });
        assert!(spawned.input.try_recv().is_err(), "{engine}");
        assert_eq!(display.snapshot(Base::DEFAULT).scrolled, 8, "{engine}");

        display.paste("line\nnext");
        assert_eq!(
            input(&spawned.input),
            b"\x1b[200~line\rnext\x1b[201~",
            "{engine}"
        );
        screen(display, |screen| screen.scrolled == 0);
    }
}

#[test]
fn split_binary_utf8_and_ansi_preserve_parser_state() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 3), Base::DEFAULT, engine).unwrap();
        for bytes in [
            b"\x1b[38;2;1;".as_slice(),
            b"2;3m\xd0",
            b"\x9f\xd1",
            b"\x80\x1b[0",
            b"m\r\nready",
        ] {
            assert!(spawned.display.feed(bytes.to_vec()));
        }
        let found = screen(&spawned.display, |screen| screen.text().contains("ready"));
        assert!(found.text().contains("Пр"), "{engine}: {}", found.text());
        assert!(!found.text().contains('\u{fffd}'));
        assert!(
            found.rows[0]
                .iter()
                .any(|run| run.text.contains("Пр") && run.style.foreground == [1, 2, 3])
        );
        assert_eq!(found.cursor, Some((1, 5)));
    }
}

#[test]
fn theme_changes_recolor_existing_ansi_cells_and_preserve_osc_and_truecolor() {
    let mut original = Base::DEFAULT;
    original.ansi[15] = [224, 225, 226];
    let mut changed = Base {
        foreground: [25; 3],
        background: [255; 3],
        ..original
    };
    changed.ansi[15] = [70, 71, 72];
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 2), original, engine).unwrap();
        let display = spawned.display;
        assert!(display.feed(
            b"\x1b]4;2;#234567\x07\x1b[97mN\x1b[38;5;15mI\x1b[32mO\x1b[38;2;1;2;3mT\x1b[38;5;231mC"
                .to_vec()
        ));
        for base in [original, changed] {
            let expected = [
                ('N', base.ansi[15]),
                ('I', base.ansi[15]),
                ('O', [0x23, 0x45, 0x67]),
                ('T', [1, 2, 3]),
                ('C', [255; 3]),
            ];
            wait(|| {
                let screen = display.snapshot(base);
                expected.iter().all(|(ch, rgb)| {
                    screen.rows[0]
                        .iter()
                        .any(|run| run.text.contains(*ch) && run.style.foreground == *rgb)
                })
            });
        }
        assert!(display.feed(b"\x1b]104;2\x07".to_vec()));
        wait(|| {
            display.snapshot(changed).rows[0]
                .iter()
                .any(|run| run.text.contains('O') && run.style.foreground == changed.ansi[2])
        });
    }
}

#[test]
fn typed_password_and_paste_only_reach_user_input_queue() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(40, 3), Base::DEFAULT, engine).unwrap();
        assert!(spawned.display.feed(b"Password: \x1b[6n\x1b[c".to_vec()));
        screen(&spawned.display, |screen| {
            screen.text().contains("Password:")
        });
        assert!(spawned.input.is_empty(), "VT replies must be ignored");
        let password = "synthetic-not-a-password";
        assert!(spawned.display.key(key("s", Some(password))));
        assert_eq!(input(&spawned.input), password.as_bytes());
        assert!(spawned.display.key(key("enter", None)));
        assert_eq!(input(&spawned.input), b"\r");
        let found = spawned.display.snapshot(Base::DEFAULT);
        assert!(!found.text().contains(password), "no local echo: {engine}");
        assert!(spawned.display.feed(b"\r\naccepted\x1b[?2004h".to_vec()));
        screen(&spawned.display, |screen| {
            screen.text().contains("accepted")
        });
        spawned.display.paste("hello\nworld\x1b[201~");
        assert_eq!(input(&spawned.input), b"\x1b[200~hello\rworld\x1b[201~");
        assert!(
            !spawned
                .display
                .snapshot(Base::DEFAULT)
                .text()
                .contains("hello")
        );
    }
}

#[test]
fn key_modes_and_unknown_key_admission() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 3), Base::DEFAULT, engine).unwrap();
        assert!(!spawned.display.key(key("shift", None)));
        assert!(spawned.display.key(key("up", None)));
        assert_eq!(input(&spawned.input), b"\x1b[A");
        assert!(spawned.display.feed(b"\x1b[?1hMODE".to_vec()));
        screen(&spawned.display, |screen| screen.text().contains("MODE"));
        assert!(spawned.display.key(key("up", None)));
        assert_eq!(input(&spawned.input), b"\x1bOA");
        let mut ctrl_c = key("c", None);
        ctrl_c.ctrl = true;
        assert!(spawned.display.key(ctrl_c));
        assert_eq!(input(&spawned.input), b"\x03");
    }
}

#[test]
fn reset_discards_incomplete_escape_and_scrollback() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 2), Base::DEFAULT, engine).unwrap();
        assert!(
            spawned
                .display
                .feed(b"old\r\nolder\r\noldest\x1b[38;2;".to_vec())
        );
        assert!(spawned.display.reset());
        assert!(spawned.display.feed(b"fresh".to_vec()));
        let found = screen(&spawned.display, |screen| screen.text().contains("fresh"));
        assert!(!found.text().contains("old"));
        assert_eq!(found.cursor, Some((0, 5)));
        spawned.display.scroll(100);
        screen(&spawned.display, |screen| {
            screen.text().contains("fresh") && screen.scrolled == 0
        });
    }
}

#[test]
fn resize_scroll_and_title_bell_are_display_only() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 2), Base::DEFAULT, engine).unwrap();
        assert!(
            spawned
                .display
                .feed(b"a\r\nb\r\nc\r\nd\x1b]2;remote\x07\x07".to_vec())
        );
        screen(&spawned.display, |screen| screen.text().contains('d'));
        spawned.display.scroll(1);
        let painted = screen(&spawned.display, |screen| screen.scrolled > 0);
        assert_eq!(painted.history, 2);
        spawned.display.scroll_to(0);
        spawned.display.scroll_to(2);
        let archived = screen(&spawned.display, |s| {
            s.scrolled == 2 && s.text().contains('a')
        });
        assert_eq!(archived.cursor, None);
        spawned.display.scroll_to(0);
        let live = screen(&spawned.display, |s| {
            s.scrolled == 0 && s.history == 2 && s.text().contains('d')
        });
        assert_eq!(live.cursor, Some((1, 1)));
        assert!(spawned.input.try_recv().is_err());
        spawned.display.resize(Grid::new(30, 4));
        screen(&spawned.display, |screen| {
            screen.columns == 30 && screen.rows.len() == 4
        });
        let mut signals = vec![];
        while let Ok(signal) = spawned.signals.try_recv() {
            signals.push(signal);
        }
        assert!(
            signals.contains(&Signal::Title(Some("remote".into()))),
            "{engine}: {signals:?}"
        );
        assert!(signals.contains(&Signal::Bell));
        assert!(spawned.input.is_empty());
    }
}

#[test]
fn queued_keys_preserve_utf8_optional_text_and_input_credit() {
    let (display, incoming) = display_with_paused_consumer();
    let typed = Key {
        alt: true,
        shift: true,
        ..key("ж", Some("ёж"))
    };
    let cases = [typed, key("up", None), key("x", Some(""))];
    let mut total = 0;
    for original in cases {
        assert!(display.key(original));
        let Command::Key(queued) = incoming.try_recv().unwrap() else {
            panic!("expected a queued key");
        };
        let queued = queued.borrowed();
        assert_eq!(queued.key, original.key);
        assert_eq!(queued.text, original.text);
        assert_eq!(
            (queued.ctrl, queued.alt, queued.shift),
            (original.ctrl, original.alt, original.shift)
        );
        total += 128 + original.text.map_or(0, str::len);
    }
    assert_eq!(display.shared.input_bytes.load(Ordering::Relaxed), total);

    let oversized = "x".repeat(4097);
    assert!(!display.key(key("x", Some(&oversized))));
    assert!(!display.key(key("shift", None)));
    assert_eq!(display.shared.input_bytes.load(Ordering::Relaxed), total);
    assert!(incoming.try_recv().is_err());

    // A known terminal key is still consumed by the focus handler when its
    // bounded queue cannot accept the input; it must not reach unrelated UI.
    display
        .shared
        .input_bytes
        .store(QUEUE_BYTES, Ordering::Relaxed);
    assert!(display.key(typed));
    assert_eq!(
        display.shared.input_bytes.load(Ordering::Relaxed),
        QUEUE_BYTES
    );
    assert!(incoming.try_recv().is_err());
}

#[test]
fn queues_reject_whole_input_without_retaining_payload_in_signal() {
    let (sender, receiver) = async_channel::bounded(COMMANDS);
    let (signals, signal_rx) = async_channel::bounded(16);
    for _ in 0..COMMANDS - 1 {
        sender.try_send(vec![b'x'; INPUT_CHUNK]).unwrap();
    }
    deliver_input(vec![b'y'; INPUT_CHUNK + 1], &sender, &signals);
    assert_eq!(
        receiver.len(),
        COMMANDS - 1,
        "paste must not be partially delivered"
    );
    assert!(matches!(
        signal_rx.try_recv().unwrap(),
        Signal::InputRejected(_)
    ));
    deliver_input(vec![b'z'], &sender, &signals);
    assert_eq!(receiver.len(), COMMANDS);

    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 2), Base::DEFAULT, engine).unwrap();
        let oversized = vec![0; QUEUE_BYTES + 1];
        let allocation = oversized.as_ptr();
        let rejected = spawned.display.try_feed(oversized).unwrap_err();
        assert_eq!(
            rejected.as_ptr(),
            allocation,
            "backpressure returns the same allocation"
        );
        assert!(!spawned.display.feed(vec![0; QUEUE_BYTES + 1]));
        spawned.display.paste(&"synthetic".repeat(QUEUE_BYTES / 8));
        assert!(
            matches!(spawned.signals.try_recv().unwrap(), Signal::InputRejected(message) if !message.contains("synthetic"))
        );
        assert!(spawned.display.feed(b"healthy".to_vec()));
        screen(&spawned.display, |screen| screen.text().contains("healthy"));
        spawned.display.paste("ok");
        assert_eq!(input(&spawned.input), b"ok");
    }
}

#[test]
fn hidden_bursts_coalesce_and_drop_closes_without_process_exit() {
    for engine in engines() {
        let spawned = Display::with_engine(Grid::new(20, 2), Base::DEFAULT, engine).unwrap();
        for _ in 0..20 {
            assert!(spawned.display.feed(b"\r\nline".to_vec()));
        }
        assert!(spawned.display.feed(b"\r\nlast".to_vec()));
        screen(&spawned.display, |screen| screen.text().contains("last"));
        assert!(spawned.redraw.len() <= 1);
        drop(spawned.display);
        wait(|| {
            spawned.input.is_closed() && spawned.redraw.is_closed() && spawned.signals.is_closed()
        });
        while let Ok(signal) = spawned.signals.try_recv() {
            assert!(!matches!(signal, Signal::Exited | Signal::Failed(_)));
        }
    }
}

#[cfg(all(feature = "ghostty-vt", unix))]
#[test]
fn ghostty_uses_maintained_kitty_keyboard_encoder() {
    let spawned = Display::with_engine(Grid::new(20, 2), Base::DEFAULT, "ghostty").unwrap();
    assert!(spawned.display.feed(b"\x1b[>1uKITTY".to_vec()));
    screen(&spawned.display, |screen| screen.text().contains("KITTY"));
    let mut ctrl_c = key("c", Some("c"));
    ctrl_c.ctrl = true;
    assert!(spawned.display.key(ctrl_c));
    assert_eq!(input(&spawned.input), b"\x1b[99;5u");
}
