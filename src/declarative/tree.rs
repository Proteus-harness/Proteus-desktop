use super::control::MenuItem;
use super::widget::Tone;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub id: String,
    pub label: String,
    /// Muted text after the label, cut from its start when short of room,
    /// such as the folder of a file.
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub depth: usize,
    #[serde(default)]
    pub expanded: Option<bool>,
    #[serde(default)]
    pub tone: Tone,
    #[serde(default)]
    pub selected: bool,
    /// Lucide icon name; folders and files get a default one.
    #[serde(default)]
    pub icon: Option<String>,
    /// Tone of the icon alone; the row tone otherwise.
    #[serde(default)]
    pub icon_tone: Option<Tone>,
    /// Shows a checkbox at the end of the row; toggling it sends the
    /// `check` event.
    #[serde(default)]
    pub checked: Option<Check>,
    /// Draws the label struck through, such as a deleted file.
    #[serde(default)]
    pub strike: bool,
    /// Snapshot captured by the row's deferred context menu.
    #[serde(default, deserialize_with = "row_menu")]
    menu: Option<Arc<Vec<MenuItem>>>,
    #[serde(default)]
    pub kind: Kind,
    /// A small counter chip at the end of the row.
    #[serde(default)]
    pub count: Option<usize>,
    /// Added and deleted lines, at the end of the row.
    #[serde(default)]
    pub stats: Option<Stats>,
    /// Hover hint, such as the full path.
    #[serde(default)]
    pub hint: Option<String>,
}

// Preserve the menu vector produced by serde; a row with no actions needs no allocation.
fn row_menu<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Arc<Vec<MenuItem>>>, D::Error> {
    let items = Vec::<MenuItem>::deserialize(d)?;
    Ok((!items.is_empty()).then(|| Arc::new(items)))
}

impl Row {
    pub fn menu(&self) -> Option<&Arc<Vec<MenuItem>>> {
        self.menu.as_ref()
    }

    /// A closing fold paints the row but cannot open its context menu.
    pub(crate) fn closing_snapshot(&self) -> Self {
        Self {
            menu: None,
            ..self.clone()
        }
    }

    pub fn header(&self) -> bool {
        self.kind == Kind::Header
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Item,
    /// A clickable section title, skipped by the keyboard while any item row remains.
    Header,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Stats {
    pub added: u64,
    pub deleted: u64,
}

/// State of a row checkbox: JSON `true`, `false` or `"mixed"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Off,
    On,
    /// Part of what the row stands for is checked.
    Mixed,
}

impl<'de> Deserialize<'de> for Check {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Word(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Flag(true) => Ok(Check::On),
            Raw::Flag(false) => Ok(Check::Off),
            Raw::Word(word) if word == "mixed" => Ok(Check::Mixed),
            Raw::Word(word) => Err(serde::de::Error::custom(format!(
                "checked {word:?} is neither a boolean nor \"mixed\""
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unchanged_menu_handles_keep_the_snapshot_that_opened_them() {
        let make_row = |action: &str, confirm: &str| -> Row {
            serde_json::from_value(json!({
                "id": "same", "label": "same",
                "menu": [{"label": "Change", "action": action,
                          "confirm": {"title": confirm}}]
            }))
            .unwrap()
        };
        let old = make_row("stage", "Stage?");
        let open = Arc::clone(old.menu().unwrap());
        let same = make_row("stage", "Stage?");
        let new = make_row("unstage", "Unstage?");
        assert_eq!(old, same);
        assert_ne!(old, new);
        drop(old);
        assert_eq!(
            (
                open[0].action.as_str(),
                open[0].confirm.as_ref().unwrap().title.as_str()
            ),
            ("stage", "Stage?")
        );
        assert_eq!(new.menu().unwrap()[0].action, "unstage");
        let missing: Row = serde_json::from_value(json!({"id":"i","label":"i"})).unwrap();
        let empty: Row = serde_json::from_value(json!({"id":"i","label":"i","menu":[]})).unwrap();
        assert_eq!(missing, empty);
        assert!(empty.menu().is_none());
        assert!(serde_json::from_value::<Row>(json!({"id":"i","label":"i","menu":null})).is_err());
    }

    #[test]
    fn closing_snapshot_keeps_row_visuals_without_holding_its_actions() {
        let make = |menu: bool| -> Row {
            let mut value = json!({"id":"src/a", "label":"a", "detail":"src", "depth":1,
                "icon":"file", "tone":"warning", "checked":"mixed", "selected":true,
                "stats":{"added":2,"deleted":1}, "strike":true, "hint":"/src/a"});
            if menu {
                value["menu"] = json!([{"label":"Rename","action":"rename",
                    "value":{"parent":"src"},"prompt":{"title":"New name"}}]);
            }
            serde_json::from_value(value).unwrap()
        };
        let row = make(true);
        let popup = Arc::clone(row.menu().unwrap());
        let closing = row.closing_snapshot();
        assert_eq!(closing, make(false));
        drop(row);
        assert_eq!(Arc::strong_count(&popup), 1);
        assert_eq!(popup[0].action, "rename");
        assert_eq!(popup[0].prompt.as_ref().unwrap().title, "New name");
    }

    #[test]
    fn reads_tri_state_checks_and_headers() {
        let row: Row = serde_json::from_value(json!({
            "id": "s", "label": "Changes", "kind": "header", "expanded": true,
            "checked": "mixed", "count": 3
        }))
        .unwrap();
        assert!(row.header());
        assert_eq!((row.checked, row.count), (Some(Check::Mixed), Some(3)));
        let row: Row = serde_json::from_value(json!({
            "id": "a", "label": "a.rs", "checked": true,
            "stats": {"added": 4, "deleted": 1}, "hint": "/work/a.rs"
        }))
        .unwrap();
        assert_eq!(row.checked, Some(Check::On));
        assert_eq!(
            row.stats,
            Some(Stats {
                added: 4,
                deleted: 1
            })
        );
        for bad in [
            json!({"id": "a", "label": "a", "checked": "half"}),
            json!({"id": "a", "label": "a", "kind": "footer"}),
            json!({"id": "a", "label": "a", "stats": {"added": 1}}),
            json!({"id": "a", "label": "a", "stats": {"added": -1, "deleted": 0}}),
        ] {
            assert!(serde_json::from_value::<Row>(bad).is_err());
        }
    }
}
