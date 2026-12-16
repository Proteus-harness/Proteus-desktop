//! Keyboard presentation and the window commands' configurable keymap.
use std::cell::Cell;

use gpui_kit::*;

use crate::shortcuts::{Command, Shortcuts};

thread_local! {
    static KEYBOARD: Cell<bool> = const { Cell::new(false) };
}

/// Any keystroke enables keyboard presentation until a pointer press.
/// Pointer movement deliberately has no hook here. Return whether retained
/// windows need redrawing; native focus and input routing are unchanged.
pub(crate) fn keyboard_input(keyboard: bool) -> bool {
    KEYBOARD.replace(keyboard) != keyboard
}

pub(crate) fn keyboard() -> bool {
    KEYBOARD.get()
}

fn action(command: Command) -> Box<dyn Action> {
    macro_rules! box_actions {
        ($($name:ident),+) => {
            match command {
                $(Command::$name => Box::new(super::$name)),+
            }
        };
    }
    crate::shortcuts::with_commands!(box_actions)
}

fn command_of(bound: &dyn Action) -> Option<Command> {
    Command::ALL
        .into_iter()
        .find(|command| action(*command).name() == bound.name())
}

/// Replaces the commands' bindings, keeping every other binding in order.
pub(super) fn bind(shortcuts: &Shortcuts, cx: &mut App) {
    let keymap = cx.key_bindings();
    let rest: Vec<KeyBinding> = keymap
        .borrow()
        .bindings()
        .filter(|binding| command_of(binding.action()).is_none())
        .cloned()
        .collect();
    let cx = &*cx;
    let commands = Command::ALL.into_iter().flat_map(|command| {
        shortcuts
            .chords(command)
            .into_iter()
            .filter_map(move |chord| {
                KeyBinding::load(&chord, action(command), None, false, None, cx).ok()
            })
    });
    let mut keymap = keymap.borrow_mut();
    keymap.clear();
    keymap.add_bindings(rest.into_iter().chain(commands));
}

/// Whether the keystroke runs a command that wins over a focused terminal.
pub(in crate::ui) fn reserved_in_terminal(keystroke: &Keystroke, cx: &App) -> bool {
    cx.key_bindings()
        .borrow()
        .all_bindings_for_input(std::slice::from_ref(keystroke))
        .iter()
        .any(|binding| command_of(binding.action()).is_some_and(Command::in_terminal))
}
