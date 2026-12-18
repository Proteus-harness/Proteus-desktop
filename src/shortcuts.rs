//! Keyboard shortcuts of the window's commands: defaults plus the user's
//! overrides, kept headless so the keymap is rebuilt from data.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

// Keep the settings order, persisted IDs, labels and default chords together.
// The mapping to GPUI actions stays exhaustive in ui::keys.
macro_rules! commands {
    ($($name:ident => ($id:literal, $title:literal, [$($key:literal),*])),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Command {
            $($name),+
        }

        // Reuse just the variant names for typed mappings outside this module.
        macro_rules! with_commands {
            ($use_names:ident) => {
                $use_names!($($name),+)
            };
        }
        pub(crate) use with_commands;

        impl Command {
            pub const ALL: [Self; [$($id),+].len()] = [$(Self::$name),+];

            /// Stable key in preferences.
            pub fn id(self) -> &'static str {
                match self { $(Self::$name => $id),+ }
            }

            pub fn title(self) -> &'static str {
                match self { $(Self::$name => $title),+ }
            }

            pub fn defaults(self) -> &'static [&'static str] {
                match self { $(Self::$name => &[$($key),*]),+ }
            }
        }
    };
}

commands! {
    NewSession => ("new_session", "Новая сессия", ["ctrl-n"]),
    NewTerminal => ("new_terminal", "Новый терминал", ["ctrl-`"]),
    ToggleSettings => ("toggle_settings", "Настройки", ["ctrl-,"]),
    ToggleSessions => ("toggle_sessions", "Панель сессий", ["ctrl-shift-h"]),
    ToggleFiles => ("toggle_files", "Панель файлов", ["ctrl-shift-e"]),
    NextTab => ("next_tab", "Следующая вкладка", ["ctrl-tab"]),
    PreviousTab => ("previous_tab", "Предыдущая вкладка", ["ctrl-shift-tab"]),
    NavigateBack => ("navigate_back", "Назад", ["alt-left"]),
    NavigateForward => ("navigate_forward", "Вперёд", ["alt-right"]),
    CloseTab => ("close_tab", "Закрыть вкладку", ["ctrl-w", "ctrl-f4"]),
    ReopenClosedTab => ("reopen_closed_tab", "Вернуть закрытую вкладку", ["ctrl-shift-t"]),
    SplitRight => ("split_right", "Отделить вкладку вправо", ["ctrl-\\"]),
    // Shift+\ arrives as `|`.
    SplitDown => ("split_down", "Отделить вкладку вниз", ["ctrl-|"]),
    FocusPaneLeft => ("focus_pane_left", "Область слева", ["ctrl-alt-left"]),
    FocusPaneRight => ("focus_pane_right", "Область справа", ["ctrl-alt-right"]),
    FocusPaneUp => ("focus_pane_up", "Область сверху", ["ctrl-alt-up"]),
    FocusPaneDown => ("focus_pane_down", "Область снизу", ["ctrl-alt-down"]),
    // Shift+= arrives as `+`.
    ZoomIn => ("zoom_in", "Увеличить масштаб", ["ctrl-=", "ctrl-+"]),
    ZoomOut => ("zoom_out", "Уменьшить масштаб", ["ctrl--"]),
    ZoomReset => ("zoom_reset", "Сбросить масштаб", ["ctrl-0"]),
}

impl Command {
    /// Whether the shortcut wins over a focused terminal; otherwise the key
    /// goes to the shell (Ctrl+N is shell history there).
    pub fn in_terminal(self) -> bool {
        self != Command::NewSession
    }

    fn from_id(id: &str) -> Option<Command> {
        Command::ALL.into_iter().find(|command| command.id() == id)
    }
}

/// The user's overrides by command id; an empty list disables the command.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Shortcuts(BTreeMap<String, Vec<String>>);

impl Shortcuts {
    fn bindings(&self, command: Command) -> impl Iterator<Item = &str> {
        // A saved empty list disables the command rather than restoring defaults.
        let (saved, defaults): (&[String], &[&str]) = match self.0.get(command.id()) {
            Some(chords) => (chords, &[]),
            None => (&[], command.defaults()),
        };
        let saved = saved.iter().map(String::as_str);
        saved.chain(defaults.iter().copied())
    }

    pub fn chords(&self, command: Command) -> Vec<String> {
        self.bindings(command).map(str::to_owned).collect()
    }

    pub fn is_default(&self, command: Command) -> bool {
        !self.0.contains_key(command.id())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds a chord to the command and takes it from every other command.
    pub fn add(&mut self, command: Command, chord: &str) -> Result<()> {
        let chord = normalize(chord)?;
        for other in Command::ALL {
            if other != command && self.bindings(other).any(|it| it == chord) {
                self.remove(other, &chord);
            }
        }
        self.edit(command, |chords| {
            if !chords.contains(&chord) {
                chords.push(chord);
            }
        });
        Ok(())
    }

    pub fn remove(&mut self, command: Command, chord: &str) {
        self.unbind(command, &[chord]);
    }

    fn unbind(&mut self, command: Command, removed: &[&str]) {
        if self.is_default(command) && !command.defaults().iter().any(|key| removed.contains(key)) {
            return;
        }
        self.edit(command, |chords| {
            chords.retain(|chord| !removed.contains(&chord.as_str()));
        });
    }

    pub fn reset(&mut self, command: Command) {
        self.0.remove(command.id());
        // Restoring defaults claims them just like an explicit assignment.
        // A chord may have been moved to another command since startup.
        for other in Command::ALL {
            if other != command {
                self.unbind(other, command.defaults());
            }
        }
    }

    pub fn reset_all(&mut self) {
        self.0.clear();
    }

    /// Validation reports only the first duplicate in lexical order.
    fn first_conflict(&self) -> Option<&str> {
        let mut seen = BTreeSet::new();
        let mut first = None;
        for command in Command::ALL {
            for chord in self.bindings(command) {
                if first.is_none_or(|first| chord < first) && !seen.insert(chord) {
                    first = Some(chord);
                }
            }
        }
        first
    }

    pub fn validate(&self) -> Result<()> {
        for (id, chords) in &self.0 {
            if Command::from_id(id).is_none() {
                bail!("unknown shortcut command `{id}`");
            }
            for chord in chords {
                if normalize(chord)? != *chord {
                    bail!("shortcut `{chord}` of `{id}` is not in canonical form");
                }
            }
        }
        if let Some(chord) = self.first_conflict() {
            // Only the failing chord needs a list. Preserve command order
            // and report repeated occurrences even within the same command.
            let ids: Vec<_> = Command::ALL
                .into_iter()
                .flat_map(|command| {
                    self.bindings(command)
                        .filter(move |bound| *bound == chord)
                        .map(move |_| command.id())
                })
                .collect();
            bail!(
                "shortcut `{chord}` is bound to several commands: {}",
                ids.join(", ")
            );
        }
        Ok(())
    }

    fn edit(&mut self, command: Command, change: impl FnOnce(&mut Vec<String>)) {
        let id = command.id();
        let defaults = command.defaults();
        let chords = self
            .0
            .entry(id.to_owned())
            .or_insert_with(|| defaults.iter().copied().map(str::to_owned).collect());
        change(chords);
        if chords.as_slice() == defaults {
            self.0.remove(id);
        }
    }
}

const MODIFIERS: [&str; 5] = ["ctrl", "alt", "shift", "super", "fn"];

/// Keep the minus key distinct from the separator in both bare and modified chords.
fn split_chord(chord: &str) -> (&str, &str) {
    match chord.strip_suffix("--") {
        Some(head) => (head, "-"),
        None if chord == "-" => ("", "-"),
        None => chord.rsplit_once('-').unwrap_or(("", chord)),
    }
}

/// Canonical chord text: lower case, modifiers in a fixed order, one key.
pub fn normalize(chord: &str) -> Result<String> {
    let chord = chord.trim().to_lowercase();
    let (head, key) = split_chord(&chord);
    if key.is_empty() || key.contains(' ') {
        bail!("shortcut `{chord}` has no key");
    }
    if MODIFIERS.contains(&key) {
        bail!("shortcut `{chord}` has only modifiers");
    }
    let mut present = [false; MODIFIERS.len()];
    if !head.is_empty() {
        for part in head.split('-') {
            let Some(index) = MODIFIERS.iter().position(|it| *it == part) else {
                bail!("unknown modifier `{part}` in shortcut `{chord}`");
            };
            present[index] = true;
        }
    }
    let mut parts: Vec<&str> = MODIFIERS
        .iter()
        .zip(present)
        .filter(|(_, on)| *on)
        .map(|(name, _)| *name)
        .collect();
    parts.push(key);
    Ok(parts.join("-"))
}

/// Human form of a chord: `Ctrl+Shift+E`.
pub fn label(chord: &str) -> String {
    let (head, key) = split_chord(chord);
    let mut label = String::with_capacity(chord.len().min(32));
    for part in head.split('-').filter(|part| !part.is_empty()) {
        label.push_str(match part {
            "ctrl" => "Ctrl",
            "alt" => "Alt",
            "shift" => "Shift",
            "super" => "Super",
            other => other,
        });
        label.push('+');
    }
    let key = match key {
        "left" => "←",
        "right" => "→",
        "up" => "↑",
        "down" => "↓",
        "tab" => "Tab",
        "enter" => "Enter",
        "space" => "Space",
        "escape" => "Esc",
        "backspace" => "Backspace",
        "delete" => "Delete",
        other => {
            let mut chars = other.chars();
            if let Some(first) = chars.next() {
                label.extend(first.to_uppercase());
                label.push_str(chars.as_str());
            }
            return label;
        }
    };
    label.push_str(key);
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_chords() {
        assert_eq!(normalize("Shift-Ctrl-E").unwrap(), "ctrl-shift-e");
        assert_eq!(normalize("ctrl--").unwrap(), "ctrl--");
        assert_eq!(normalize("ctrl-alt-left").unwrap(), "ctrl-alt-left");
        assert_eq!(normalize("f5").unwrap(), "f5");
        assert!(normalize("ctrl-shift").is_err());
        assert!(normalize("hyper-x").is_err());
        assert!(normalize("").is_err());
        assert_eq!(label("ctrl-shift-e"), "Ctrl+Shift+E");
        assert_eq!(label("ctrl--"), "Ctrl+-");
        assert_eq!(label("ctrl-alt-left"), "Ctrl+Alt+←");
    }

    #[test]
    fn labels_keep_literal_modifiers_and_unicode_key_names() {
        assert_eq!(label("fn-ß"), "fn+SS");
        assert_eq!(label("custom--ömega"), "custom+Ömega");
        assert_eq!(label("super-кнопка"), "Super+Кнопка");
        assert_eq!(label("ctrl-"), "Ctrl+");
        assert_eq!(label(""), "");
    }

    #[test]
    fn saved_bare_minus_has_a_visible_label() {
        let saved: Shortcuts = serde_json::from_str(r#"{"zoom_out":["-"]}"#).unwrap();
        saved.validate().unwrap();
        assert_eq!(label(&saved.chords(Command::ZoomOut)[0]), "-");
    }

    #[test]
    fn overrides_move_chords_between_commands() {
        let mut shortcuts = Shortcuts::default();
        assert!(shortcuts.first_conflict().is_none());
        shortcuts.add(Command::NewTerminal, "Ctrl-N").unwrap();
        assert_eq!(shortcuts.chords(Command::NewTerminal), ["ctrl-`", "ctrl-n"]);
        assert!(shortcuts.chords(Command::NewSession).is_empty());
        assert!(!shortcuts.is_default(Command::NewSession));
        assert!(shortcuts.first_conflict().is_none());
        shortcuts.validate().unwrap();

        shortcuts.remove(Command::NewTerminal, "ctrl-n");
        assert!(shortcuts.is_default(Command::NewTerminal));
        shortcuts.reset(Command::NewSession);
        assert!(shortcuts.is_empty());

        let saved: Shortcuts = serde_json::from_str(r#"{"zoom_in": ["Ctrl-="]}"#).unwrap();
        assert!(saved.validate().is_err());
        let saved: Shortcuts = serde_json::from_str(r#"{"launch": []}"#).unwrap();
        assert!(saved.validate().is_err());
        let saved: Shortcuts = serde_json::from_str(r#"{"new_terminal": ["ctrl-n"]}"#).unwrap();
        assert!(saved.validate().is_err());
    }

    #[test]
    fn validation_reports_first_chord_and_keeps_every_occurrence() {
        let saved: Shortcuts = serde_json::from_str(
            r#"{"new_session":["ctrl-a","ctrl-z","ctrl-a"],"new_terminal":["ctrl-z","ctrl-a"]}"#,
        )
        .unwrap();
        assert_eq!(
            saved.validate().unwrap_err().to_string(),
            "shortcut `ctrl-a` is bound to several commands: new_session, new_session, new_terminal"
        );
    }

    #[test]
    fn reset_reclaims_a_default_from_its_new_owner() {
        let mut shortcuts = Shortcuts::default();
        shortcuts.add(Command::NewTerminal, "ctrl-n").unwrap();
        shortcuts.reset(Command::NewSession);
        shortcuts.validate().unwrap();
        assert_eq!(shortcuts.chords(Command::NewSession), ["ctrl-n"]);
        assert_eq!(shortcuts.chords(Command::NewTerminal), ["ctrl-`"]);
    }
}
