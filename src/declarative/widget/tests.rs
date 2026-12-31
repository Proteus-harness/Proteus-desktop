use super::*;
use serde_json::json;

fn parse(value: Value) -> Result<Node> {
    let node: Node = serde_json::from_value(value)?;
    node.validate()?;
    Ok(node)
}

#[test]
fn steps_allow_a_disabled_preview_and_an_unset_selection() {
    let mut wire = json!({"type":"steps", "id":"reasoning", "options":["low","high"], "selected":1, "action":"effort"});
    assert!(matches!(
        parse(wire.clone()).unwrap(),
        Node::Steps {
            selected: Some(1),
            disabled: false,
            ..
        }
    ));
    wire["disabled"] = json!(true);
    wire["selected"] = Value::Null;
    assert!(matches!(
        parse(wire.clone()).unwrap(),
        Node::Steps {
            selected: None,
            disabled: true,
            ..
        }
    ));
    wire["selected"] = json!(2);
    assert!(parse(wire).is_err());
}

#[test]
fn select_shares_its_decoded_options_without_sharing_a_new_revision() {
    let mut wire = json!({
        "type": "select",
        "id": "model",
        "label": "Модель",
        "options": [
            {"label": "Первая", "value": {"provider": "a", "parts": [1, null]}, "selected": true},
            {"label": "Вторая", "value": "b", "selected": false}
        ],
        "action": "set_model"
    });
    let node = parse(wire.clone()).unwrap();
    let Node::Select { options, .. } = &node else {
        panic!("expected select")
    };
    let popup_options = Arc::clone(options);
    assert!(Arc::ptr_eq(options, &popup_options));
    drop(node);

    wire["options"][0]["selected"] = json!(false);
    let Node::Select { options: new, .. } = parse(wire.clone()).unwrap() else {
        panic!("expected new select")
    };
    assert!(!Arc::ptr_eq(&popup_options, &new));
    assert!(!new[0].selected);
    assert!(popup_options[0].selected);
    assert_eq!(popup_options[0].label, "Первая");
    assert_eq!(
        popup_options[0].value,
        json!({"provider": "a", "parts": [1, null]})
    );
    assert_eq!(popup_options[1].value, "b");

    wire["options"][0]["extra"] = json!(true);
    assert!(parse(wire.clone()).is_err());
    wire.as_object_mut().unwrap().remove("options");
    assert!(parse(wire).is_err());
}

#[test]
fn table_filter_is_optional_and_boolean() {
    let mut table = json!({"type":"table","columns":["Name"],"rows":[["example"]]});
    assert!(matches!(
        parse(table.clone()).unwrap(),
        Node::Table {
            filterable: false,
            ..
        }
    ));
    table["filterable"] = json!(true);
    assert!(matches!(
        parse(table.clone()).unwrap(),
        Node::Table {
            filterable: true,
            ..
        }
    ));
    table["filterable"] = json!("true");
    assert!(parse(table).is_err());
}

#[test]
fn badge_preview_uses_the_native_face_schema() {
    use crate::declarative::presentation::{Face, RingDisplay};

    let node = parse(json!({
        "type": "badge_preview",
        "face": {"type": "ring", "percent": 64, "display": "number"}
    }))
    .unwrap();
    assert!(matches!(
        node,
        Node::BadgePreview {
            face: Face::Ring {
                display: RingDisplay::Number,
                percent: 64.,
                ..
            },
        }
    ));

    for face in [
        json!({"type": "icon", "count": 3}),
        json!({"type": "text", "text": "42 t/s", "icon": true}),
    ] {
        assert!(parse(json!({"type": "badge_preview", "face": face})).is_ok());
    }
    for value in [
        json!({"type": "badge_preview", "face": {"type": "ring", "percent": 101}}),
        json!({"type": "badge_preview", "face": {"type": "icon"}, "action": "toggle"}),
    ] {
        assert!(parse(value).is_err());
    }
}

#[test]
fn settings_rows_visit_and_validate_their_one_control() {
    let row = json!({"type":"setting_row", "id":"radius-row", "label":"Радиус",
        "description":"Enter сохраняет значение",
        "control":{"type":"input", "id":"radius", "value":"8", "placeholder":"0", "action":"radius"}});
    let node = parse(row.clone()).unwrap();
    assert!(matches!(&node, Node::SettingRow { below: false, .. }));
    let mut ids = Vec::new();
    node.visit(&mut |node| {
        if let Node::Input { id, .. } = node {
            ids.push(id.clone())
        }
    });
    assert_eq!(ids, ["radius"]);
    let mut content_row = row.clone();
    content_row["below"] = json!(true);
    content_row["control"] = json!({"type":"content", "id":"diagram", "language":"mermaid", "source":"flowchart LR\n A --> B"});
    let content_row = parse(content_row).unwrap();
    let mut contents = 0;
    content_row.visit(&mut |node| contents += matches!(node, Node::Content { .. }) as usize);
    assert_eq!(contents, 1);
    let mut bad = row.clone();
    bad["unknown"] = json!(true);
    assert!(parse(bad).is_err());
    let mut bad = row.clone();
    bad["control"]["unknown"] = json!(true);
    assert!(parse(bad).is_err());
    let mut bad = row.clone();
    bad["control"]["lines"] = json!(0);
    assert!(parse(bad).is_err());
    let mut bad = row.clone();
    bad["id"] = json!("");
    assert!(parse(bad).is_err());
    let mut deep = row.clone();
    for _ in 0..MAX_DEPTH {
        deep = json!({"type":"setting_row", "id":"nested", "label":"L", "control":deep});
    }
    assert!(parse(deep).is_err());
    let mut many = row;
    many["control"] =
        json!({"type":"stack", "children":vec![json!({"type":"divider"}); MAX_NODES]});
    assert!(parse(many).is_err());
}

#[test]
fn setting_reset_has_a_closed_bounded_action_descriptor() {
    let row = json!({"type":"setting_row", "id":"r", "label":"Радиус",
        "control":{"type":"divider"},
        "reset":{"action":"reset-radius", "hint":"По умолчанию: 8 px", "value":{"radius":8}}});
    let parsed = parse(row.clone()).unwrap();
    let Node::SettingRow {
        reset: Some(reset), ..
    } = parsed
    else {
        panic!("missing reset")
    };
    assert_eq!(reset.action, "reset-radius");
    assert_eq!(reset.value.as_deref(), Some(&json!({"radius":8})));
    for invalid in [
        json!({"action":""}),
        json!({"action":" \n"}),
        json!({"action":"я".repeat(129)}),
        json!({"action":"reset", "hint":"я".repeat(2049)}),
        json!({"action":"reset", "extra":true}),
        json!({"hint":"Reset"}),
        json!({"action":"reset", "hint":8}),
        json!("reset"),
    ] {
        let mut bad = row.clone();
        bad["reset"] = invalid;
        assert!(parse(bad).is_err());
    }
    let mut boundary = row;
    boundary["reset"] = json!({"action":"я".repeat(128), "hint":"я".repeat(2048)});
    assert!(parse(boundary).is_ok());
}

#[test]
fn reads_a_nested_tree_with_defaults() {
    let node = parse(json!({
        "type": "stack",
        "children": [
            {"type": "metric", "label": "Задачи", "value": "3"},
            {"type": "button", "label": "Обновить", "action": "refresh"},
            {"type": "divider"}
        ]
    }))
    .unwrap();
    let Node::Stack {
        direction,
        gap,
        transition,
        popup_layout,
        children,
    } = node
    else {
        panic!("stack expected");
    };
    assert_eq!(transition, None);
    assert_eq!(popup_layout, None);
    assert_eq!(
        (direction, gap, children.len()),
        (Direction::Column, Gap::Small, 3)
    );
}

#[test]
fn reads_a_split_with_fixed_and_flexible_columns() {
    let node = parse(json!({"type": "split", "widths": [240, null], "children": [
        {"type": "text", "text": "слева"},
        {"type": "fill", "children": [{"type": "text", "text": "справа"}]}
    ]}))
    .unwrap();
    let Node::Split { children, widths } = node else {
        panic!("split expected");
    };
    assert_eq!((children.len(), widths), (2, vec![Some(240.), None]));
    let one = json!({"type": "text", "text": "x"});
    for widths in [json!([0]), json!([10, 10])] {
        assert!(parse(json!({"type": "split", "widths": widths, "children": [one]})).is_err());
    }
}

#[test]
fn reads_a_cells_grid() {
    let node = parse(json!({"type": "cells", "segments": [
        {"label": "история", "cells": 3, "color": "#5cc784", "value": "3k"},
        {"label": "свободно", "cells": 17, "tone": "muted"}
    ]}))
    .unwrap();
    let Node::Cells {
        columns,
        legend,
        segments,
    } = node
    else {
        panic!("cells expected");
    };
    assert_eq!((columns, segments.len()), (20, 2));
    assert!(legend);
    assert_eq!(hex_color("#5cc784"), Some(0x5cc784));
}

#[test]
fn cells_can_omit_legend_without_losing_hover_details() {
    let node = parse(json!({"type":"cells", "legend":false, "segments":[
        {"label":"история", "cells":3, "value":"3k", "detail":"10%"}
    ]}))
    .unwrap();
    let Node::Cells {
        legend: false,
        segments,
        ..
    } = node
    else {
        panic!("cells without legend expected");
    };
    assert_eq!(segments[0].label, "история");
    assert_eq!(segments[0].value.as_deref(), Some("3k"));
    assert_eq!(segments[0].detail.as_deref(), Some("10%"));
}

#[test]
fn svg_is_inline_source_with_bounded_native_dimensions() {
    let mut svg = json!({"type":"svg", "source":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" fill=\"red\"/></svg>", "width":640, "height":360});
    assert!(matches!(parse(svg.clone()).unwrap(), Node::Svg { .. }));
    for width in [json!(0), json!(-1), json!(4097)] {
        svg["width"] = width;
        assert!(parse(svg.clone()).is_err());
    }
    svg["width"] = json!(640);
    svg["url"] = json!("https://example.com/image.svg");
    assert!(parse(svg).is_err());
}

#[test]
fn rejects_unknown_types_fields_and_bad_shapes() {
    assert!(parse(json!({"type": "text", "text": "a", "color": "red"})).is_err());
    assert!(parse(json!({"type": "table", "columns": ["a", "b"], "rows": [["1"]]})).is_err());
    assert!(parse(json!({"type": "progress", "value": 1, "max": 0})).is_err());
    assert!(
        parse(json!({"type": "cells", "segments": [
            {"label": "a", "cells": 1, "color": "red"}
        ]}))
        .is_err()
    );
    assert!(parse(json!({"type": "cells", "columns": 0, "segments": []})).is_err());
    let mut deep = json!({"type": "divider"});
    for _ in 0..40 {
        deep = json!({"type": "stack", "children": [deep]});
    }
    assert!(parse(deep).is_err());
    assert!(
        parse(json!({"type": "button", "label": "", "action": "a", "icon": "refresh"})).is_err()
    );
    assert!(parse(json!({"type": "menu", "items": []})).is_err());
    assert!(parse(json!({"type": "text", "text": "a", "tone": "#12345"})).is_err());
    assert!(parse(json!({"type": "input", "id": "i", "value": "", "placeholder": "", "action": "a", "lines": 0})).is_err());
}

#[test]
fn unknown_node_types_become_placeholders() {
    let node = parse(json!({"type": "stack", "children": [
        {"type": "video", "src": "x.mp4", "loop": true}
    ]}))
    .unwrap();
    let Node::Stack { children, .. } = node else {
        panic!("stack expected")
    };
    assert_eq!(children, vec![Node::Unknown]);
}

#[test]
fn diff_is_a_closed_native_widget_with_optional_file_metadata() {
    let diff = json!({"type":"diff", "id":"d", "patch":"", "files":[
        {"path":"image.png", "status":"added", "message":"Двоичный файл"}
    ]});
    assert!(matches!(
        parse(diff.clone()).unwrap(),
        Node::Diff { height: None, .. }
    ));
    let mut bad = diff.clone();
    bad["files"][0]["colour"] = json!("red");
    assert!(parse(bad).is_err());
    let mut bad = diff;
    bad["height"] = json!(0);
    assert!(parse(bad).is_err());
}

#[test]
fn reads_controls_icons_and_colors() {
    let node = parse(json!({"type": "stack", "children": [
        {"type": "checkbox", "label": "Amend", "checked": true, "action": "amend"},
        {"type": "menu", "icon": "git-branch", "items": [
            {"label": "Discard", "action": "discard", "danger": true, "separated": true,
             "confirm": {"title": "Sure?", "danger": true}}
        ]},
        {"type": "input", "id": "m", "value": "", "placeholder": "", "action": "m", "lines": 4, "submit": "commit"},
        {"type": "button", "label": "", "action": "r", "icon": "refresh-cw", "confirm": {"title": "Again?"}},
        {"type": "text", "text": "x", "tone": "#E5C07B"},
        {"type": "tree", "id": "t", "action": "t", "rows": [
            {"id": "a", "label": "a.rs", "icon": "file-code", "icon_tone": "#00ff00", "checked": false,
             "strike": true, "menu": [{"label": "Copy", "action": "copy", "icon": "copy"}]}
        ]}
    ]}))
    .unwrap();
    let Node::Stack { children, .. } = node else {
        panic!("stack expected")
    };
    assert!(matches!(
        &children[4],
        Node::Text {
            tone: Tone::Color(0xe5c07b),
            ..
        }
    ));
    assert!(matches!(
        &children[2],
        Node::Input {
            lines: 4,
            submit: Some(_),
            ..
        }
    ));
    assert!(
        parse(json!({"type": "tree", "id": "t", "action": "t", "rows": [
            {"id": "a", "label": "a", "menu": [{"label": "x", "action": "x", "icon": "nope"}]}
        ]}))
        .is_err()
    );
}

#[test]
fn reads_tree_layout_options_and_rejects_bad_indents() {
    let node = parse(json!({"type": "tree", "id": "t", "action": "t", "rows": []})).unwrap();
    assert!(matches!(
        node,
        Node::Tree {
            indent: 16.,
            chevrons: true,
            guides: true,
            ..
        }
    ));
    let node = parse(json!({"type": "tree", "id": "t", "action": "t", "rows": [],
        "indent": 20, "chevrons": false, "guides": false}))
    .unwrap();
    assert!(matches!(
        node,
        Node::Tree {
            chevrons: false,
            guides: false,
            ..
        }
    ));
    assert!(
        parse(json!({"type": "tree", "id": "t", "action": "t", "rows": [], "indent": 100}))
            .is_err()
    );
}

#[test]
fn menu_capture_keeps_its_snapshot_when_the_view_is_replaced() {
    let menu = |value: &str| {
        parse(
            json!({"type":"menu", "items":[{"label":"Use", "action":"switch",
            "value":value, "confirm":{"title":value}}]}),
        )
        .unwrap()
    };
    let old = menu("old");
    let Node::Menu { items, .. } = &old else {
        unreachable!()
    };
    let popup = Arc::clone(items);
    assert!(Arc::ptr_eq(items, &popup));
    drop(old);
    let Node::Menu { items, .. } = menu("new") else {
        unreachable!()
    };
    assert_eq!(popup[0].value, Some(json!("old")));
    assert_eq!(popup[0].confirm.as_ref().unwrap().title, "old");
    assert_eq!(items[0].value, Some(json!("new")));
}

#[test]
fn reads_menu_options_prompts_and_split_buttons() {
    let node = parse(
        json!({"type": "button", "label": "Commit", "action": "commit",
        "disabled": true, "hint": "Nothing staged", "menu": [
            {"label": "Mode", "header": true},
            {"label": "Amend", "action": "amend", "checked": false},
            {"label": "Push", "action": "push", "disabled": true},
            {"label": "Rename", "action": "rename", "value": "a.rs",
             "prompt": {"title": "New name", "value": "a.rs", "stem": true, "ok": "Rename"}},
            {"label": "Status", "action": "group", "selected": true}
        ]}),
    )
    .unwrap();
    let Node::Button { menu, disabled, .. } = node else {
        panic!("button expected")
    };
    assert!(disabled && menu[0].header && menu[1].checked == Some(false));
    assert!(!menu[1].selected && menu[4].selected && menu[4].checked.is_none());
    assert!(menu[3].prompt.as_ref().is_some_and(|prompt| prompt.stem));
    assert!(
        parse(json!({"type": "button", "label": "x", "action": "x",
            "prompt": {"title": "Name"}}))
        .is_ok()
    );
    for bad in [
        json!({"type": "menu", "items": [{"label": "No action"}]}),
        json!({"type": "menu", "items": [{"label": "x", "action": "x",
            "confirm": {"title": "a"}, "prompt": {"title": "b"}}]}),
        json!({"type": "menu", "items": [{"label": "x", "action": "x",
            "prompt": {"title": "b", "select": "all"}}]}),
        json!({"type": "button", "label": "x", "action": "x", "menu": [{"label": "y"}]}),
        json!({"type": "menu", "items": [{"label": "x", "action": "x", "selected": true, "checked": true}]}),
    ] {
        assert!(parse(bad).is_err());
    }
}

#[test]
fn reads_lanes_and_checks_their_indexes() {
    let row = |lane: usize, color: usize| {
        json!({"id": "c", "lane": lane, "color": color, "label": "Fix",
            "up": [{"from": 0, "to": lane, "color": color}],
            "down": [{"from": lane, "to": 1, "color": 2}],
            "refs": [{"label": "main", "tone": "accent"}],
            "cells": ["", "Ann", "2 h"], "selected": true, "hint": "abc123",
            "menu": [{"label": "Copy", "action": "copy"}]})
    };
    let node =
        parse(json!({"type": "lanes", "columns":[{"label":"Graph","kind":"graph","weight":1},{"label":"Author","weight":1},{"label":"Time","weight":1}], "id": "log", "action": "log", "rows": [row(1, 7)]})).unwrap();
    let Node::Lanes { rows, .. } = node else {
        panic!("lanes expected")
    };
    assert_eq!(rows[0].width(), 2);
    for columns in [
        json!([]),
        json!([{"label":"Graph","kind":"graph","weight":0}]),
        json!([{"label":"Text","weight":1}]),
        json!([{"label":"Graph","kind":"graph","weight":1}]),
    ] {
        // Empty/invalid layouts and mismatched cells cannot reach native rows.
        assert!(
            parse(
                json!({"type":"lanes","id":"l","action":"l","columns":columns,"rows":[row(1,7)]})
            )
            .is_err()
        );
    }
    for (lane, color) in [(64, 0), (0, 8)] {
        assert!(
            parse(json!({"type": "lanes", "columns":[{"label":"Graph","kind":"graph","weight":1},{"label":"Author","weight":1},{"label":"Time","weight":1}], "id": "l", "action": "l", "rows": [row(lane, color)]}))
                .is_err()
        );
    }
}

#[test]
fn reads_spacers_and_tab_actions() {
    let node = parse(json!({"type": "stack", "direction": "row", "children": [
        {"type": "text", "text": "main"}, {"type": "spacer"},
        {"type": "tabs", "action": "tab", "tabs": [{"label": "Changes 3"}]}
    ]}))
    .unwrap();
    let Node::Stack { children, .. } = node else {
        panic!("stack expected")
    };
    assert_eq!(children[1], Node::Spacer {});
    assert!(matches!(
        &children[2],
        Node::Tabs {
            action: Some(_),
            ..
        }
    ));
    assert!(parse(json!({"type": "spacer", "size": 4})).is_err());
}

#[test]
fn reads_panel_strips_lists_and_tab_counts() {
    let node = parse(json!({"type": "fill", "children": [
        {"type": "tabs", "tabs": [{"label": "Changes", "count": 3, "children": [
            {"type": "empty", "text": "Нет изменений"}
        ]}, {"label": "History", "children": [
            {"type": "list", "id": "log", "action": "log", "rows": [
                {"id": "c1", "label": "Fix", "chips": ["v1", "v2", "v3", "v4"], "mark": "arrow-up",
                 "avatar": true, "meta": ["Ann", "2 ч", "abc1234"], "hint": "View Commit",
                 "hint_detail": "abc1234", "menu": [{"label": "Copy", "action": "copy"}]}
            ]}
        ]}]},
        {"type": "bar", "border": false, "children": [
            {"type": "icon", "name": "git-branch"},
            {"type": "menu", "label": "main", "items": [{"label": "main", "action": "checkout"}]},
            {"type": "spacer"},
            {"type": "button", "label": "Fetch", "action": "fetch"}
        ]},
        {"type": "panel_editor", "children": [
            {"type": "input", "id": "m", "value": "", "placeholder": "", "action": "m",
             "lines": 6, "flush": true, "mono": true},
            {"type": "bar", "children": [{"type": "spacer"}]}
        ]}
    ]}))
    .unwrap();
    let Node::Fill { children } = node else {
        panic!("fill expected")
    };
    let Node::Tabs { tabs, .. } = &children[0] else {
        panic!("tabs expected")
    };
    assert_eq!((tabs[0].count, tabs[1].count), (Some(3), None));
    let Node::List { rows, .. } = &tabs[1].children[0] else {
        panic!("list expected")
    };
    assert_eq!((rows[0].chips.len(), rows[0].avatar), (4, true));
    assert!(matches!(&children[1], Node::Bar { border: false, .. }));
    assert!(matches!(
        &children[2],
        Node::PanelEditor { children } if matches!(children[1], Node::Bar { border: true, .. })
    ));
    for bad in [
        json!({"type": "icon", "name": "nope"}),
        json!({"type": "list", "id": "l", "action": "l", "rows": [{"id": "a", "label": "a", "mark": "nope"}]}),
        json!({"type": "list", "id": "l", "action": "l", "rows": [{"id": "a", "label": "a", "time": "1"}]}),
        json!({"type": "bar", "children": [], "gap": 2}),
    ] {
        assert!(parse(bad).is_err());
    }
}

#[test]
fn picker_keeps_arbitrary_values_but_rejects_ambiguous_selection() {
    let root = json!({"type":"picker", "id":"models", "action":"choose", "title":"Model", "back_action":"back", "options":[
        {"label":"Обычная", "value":{"provider":"local","model":"a"}, "selected":true, "group":"Local"},
        {"label":"Быстрая", "value":42, "selected":false}
    ]});
    assert!(
        matches!(parse(root.clone()).unwrap(), Node::Picker { title: Some(title), back_action: Some(back), .. } if title == "Model" && back == "back")
    );
    assert!(matches!(
        parse(root.clone()).unwrap(),
        Node::Picker { search: true, options, .. }
            if options[0].group.as_deref() == Some("Local") && options[1].group.is_none()
    ));
    let mut compact = root.clone();
    compact["search"] = json!(false);
    assert!(matches!(
        parse(compact).unwrap(),
        Node::Picker { search: false, .. }
    ));
    let mut bad = root.clone();
    bad["options"][1]["selected"] = json!(true);
    assert!(parse(bad).is_err());
    let mut bad = root.clone();
    bad["options"][1]["value"] = bad["options"][0]["value"].clone();
    assert!(parse(bad).is_err());
    let mut bad = root;
    bad["custom_animation"] = json!("slide");
    assert!(parse(bad).is_err());
}

#[test]
fn picker_values_keep_text_and_encoded_json_distinct() {
    let picker = |values: &[Value]| {
        let options: Vec<_> = values
            .iter()
            .map(|value| json!({"label":"item", "value":value, "selected":false}))
            .collect();
        parse(json!({"type":"picker", "id":"models", "action":"choose", "options":options}))
    };
    assert!(picker(&[json!("1"), json!(1), json!(1.0), json!(-0.0), json!(0.0)]).is_ok());
    let escaped = json!("模型\n\"");
    assert!(picker(&[escaped.clone(), escaped]).is_err());
}

#[test]
fn sortable_owns_stable_ids_and_validates_all_nested_controls() {
    let input =
        json!({"type":"input","id":"query","value":"","placeholder":"Search","action":"query"});
    let row = json!({"id":"first","label":"First","children":[input]});
    let root = json!({"type":"sortable","id":"order","action":"move","items":[row]});
    let node = parse(root.clone()).unwrap();
    let mut seen = Vec::new();
    node.visit(&mut |node| {
        if let Node::Input { id, .. } = node {
            seen.push(id.clone());
        }
    });
    assert_eq!(seen, ["query"]);
    let mut duplicate = root.clone();
    let repeated = duplicate["items"][0].clone();
    duplicate["items"].as_array_mut().unwrap().push(repeated);
    assert!(parse(duplicate).is_err());
    let mut empty = root.clone();
    empty["items"][0]["id"] = json!("");
    assert!(parse(empty).is_err());
    let mut invalid = root;
    invalid["items"][0]["children"][0]["lines"] = json!(41);
    assert!(parse(invalid).is_err());
}

#[test]
fn sortable_preview_keeps_the_accepted_children_after_replacement() {
    let tree = |label: &str| {
        parse(json!({
            "type":"sortable", "id":"order", "action":"move",
            "items":[{"id":"first", "label":"First", "children":[
                {"type":"stack", "children":[{"type":"text", "text":label}]}
            ]}],
        }))
        .unwrap()
    };
    let Node::Sortable { items, .. } = tree("old") else {
        panic!("sortable fixture");
    };
    let old = Arc::downgrade(&items[0].children);
    let snapshot = Arc::clone(&items[0].children);
    assert!(Arc::ptr_eq(&snapshot, &items[0].children));
    let preview = move || {
        let mut visible = String::new();
        snapshot[0].visit(&mut |node| {
            if let Node::Text { text, .. } = node {
                visible.push_str(text);
            }
        });
        visible
    };
    drop(items);
    let Node::Sortable { items, .. } = tree("new") else {
        panic!("replacement sortable fixture");
    };
    assert_eq!(items[0].id, "first");
    assert!(!Arc::ptr_eq(&old.upgrade().unwrap(), &items[0].children));
    assert_eq!(preview(), "old");
    assert_eq!(preview(), "old");
    drop(preview);
    assert!(old.upgrade().is_none());
}

#[test]
fn sortable_cannot_bypass_tree_size_or_depth_limits() {
    let items = (0..MAX_NODES)
        .map(|id| SortableItem {
            id: id.to_string(),
            label: "x".into(),
            children: Arc::default(),
        })
        .collect();
    assert!(
        Node::Sortable {
            id: "order".into(),
            action: "move".into(),
            items
        }
        .validate()
        .is_err()
    );
    let mut node = Node::Text {
        text: "leaf".into(),
        single_line: false,
        tone: Tone::Default,
        size: TextSize::Normal,
        mono: false,
    };
    for _ in 0..=MAX_DEPTH {
        node = Node::Sortable {
            id: "order".into(),
            action: "move".into(),
            items: vec![SortableItem {
                id: "item".into(),
                label: "Item".into(),
                children: vec![node].into(),
            }],
        };
    }
    assert!(node.validate().is_err());
}

#[test]
fn compact_search_is_an_explicit_single_line_input() {
    let value = json!({"type":"input","id":"find","value":"needle","placeholder":"Поиск…","action":"filter","search":true});
    assert!(matches!(
        parse(value.clone()).unwrap(),
        Node::Input {
            search: true,
            lines: 1,
            ..
        }
    ));
    let mut multiline = value;
    multiline["lines"] = json!(2);
    assert!(parse(multiline).is_err());
}

#[test]
fn native_rich_text_and_nested_content_have_closed_typed_fields() {
    assert!(matches!(
        parse(json!({"type":"rich_text", "id":"p", "html":"<p>Привет</p>"})).unwrap(),
        Node::RichText { .. }
    ));
    assert!(matches!(
        parse(json!({"type":"content", "id":"c", "language":"figure", "source":"x"})).unwrap(),
        Node::Content { .. }
    ));
    assert!(parse(json!({"type":"rich_text", "id":"p", "html":"x", "markdown":true})).is_err());
    assert!(parse(json!({"type":"content", "id":"c", "language":"figure"})).is_err());
    assert!(matches!(
        parse(json!({"type":"code", "id":"c", "text":"x", "language":"rust", "embedded":true}))
            .unwrap(),
        Node::Code { embedded: true, .. }
    ));
}

#[test]
fn inline_content_slots_and_svg_typography_are_bounded() {
    let slot = json!({"id":"formula", "language":"tex", "source":"x_1"});
    let mut rich = json!({"type":"rich_text", "id":"p", "html":"<p><span data-content=\"formula\">$x_1$</span></p>", "inlines":[slot.clone()]});
    assert!(parse(rich.clone()).is_ok());
    for slots in [
        json!([slot.clone(), slot.clone()]),
        json!([{"id":"", "language":"tex", "source":"x"}]),
        json!([{"id":"x", "language":"", "source":"x"}]),
        json!([{"id":"x", "language":"tex", "source":"x".repeat(32769)}]),
        json!(
            (0..257)
                .map(|id| json!({"id":id.to_string(),"language":"tex","source":"x"}))
                .collect::<Vec<_>>()
        ),
    ] {
        rich["inlines"] = slots;
        assert!(parse(rich.clone()).is_err());
    }
    let mut svg = json!({"type":"svg", "source":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"/>", "width":20, "height":24, "baseline":18, "em_size":16});
    assert!(parse(svg.clone()).is_ok());
    for (field, value) in [
        ("baseline", -1),
        ("baseline", 25),
        ("em_size", 0),
        ("em_size", 4097),
    ] {
        let original = svg[field].clone();
        svg[field] = json!(value);
        assert!(parse(svg.clone()).is_err());
        svg[field] = original;
    }
}

#[test]
fn tone_accepts_unescaped_and_escaped_strings_without_changing_validation() {
    assert_eq!(
        serde_json::from_str::<Tone>(r#""default""#).unwrap(),
        Tone::Default
    );
    assert_eq!(
        serde_json::from_str::<Tone>(r#""m\u0075ted""#).unwrap(),
        Tone::Muted
    );
    assert_eq!(
        serde_json::from_str::<Tone>(r##""#3355aA""##).unwrap(),
        Tone::Color(0x3355aa)
    );

    let bad = serde_json::from_str::<Tone>(r##""#12xyz0""##).unwrap_err();
    assert!(
        bad.to_string()
            .starts_with("tone \"#12xyz0\" is neither a tone name nor #rrggbb")
    );
    let wrong_type = serde_json::from_str::<Tone>("17").unwrap_err();
    assert!(wrong_type.to_string().starts_with("invalid type: integer "));
}

#[test]
fn node_any_stops_inside_a_nested_tab_without_losing_full_visitation() {
    let root: Node = serde_json::from_value(json!({"type":"fill","children":[
        {"type":"divider"},
        {"type":"tabs","tabs":[{"label":"tab","children":[
            {"type":"sortable","id":"order","action":"move","items":[
                {"id":"box","label":"Box","children":[
                    {"type":"setting_row","id":"q","label":"Q","control":{"type":"divider"}},
                    {"type":"spacer"}
                ]}
            ]}
        ]}]},
        {"type":"spacer"}
    ]}))
    .unwrap();
    let mut nodes = Vec::new();
    root.visit(&mut |node| nodes.push(node));
    assert_eq!(nodes.len(), 8);
    for stop in 0..=nodes.len() {
        let mut seen = 0;
        let found = root.any(&mut |node| {
            assert!(std::ptr::eq(node, nodes[seen]));
            seen += 1;
            seen == stop + 1
        });
        assert_eq!(seen, (stop + 1).min(nodes.len()));
        assert_eq!(found, stop < nodes.len());
    }
}

#[test]
fn github_avatar_accepts_only_positive_numbers_and_never_an_image_url() {
    let legacy = json!({"type":"person","name":"Sample","detail":"Local"});
    assert!(matches!(
        parse(legacy.clone()).unwrap(),
        Node::Person {
            github_user_id: None,
            inline: false,
            ..
        }
    ));
    let mut person = legacy;
    person["github_user_id"] = json!(583231);
    person["inline"] = json!(true);
    assert!(
        matches!(parse(person.clone()).unwrap(), Node::Person { github_user_id: Some(id), inline:true, .. } if id.get() == 583231)
    );
    for bad in [
        json!(0),
        json!(-1),
        json!("1"),
        json!("https://example.invalid/a"),
        json!(1.5),
    ] {
        person["github_user_id"] = bad;
        assert!(parse(person.clone()).is_err());
    }
}

#[test]
fn selected_children_exclude_hidden_tabs_but_validation_never_does() {
    let mut root = json!({"type":"tabs","tabs":[
        {"label":"a","children":[{"type":"divider"}]},
        {"label":"b","children":[{"type":"spacer"},{"type":"divider"}]}
    ]});
    let node = parse(root.clone()).unwrap();
    let mut children = 0;
    node.visit_children(|_| children += 1);
    assert_eq!(children, 3);
    let selected = node.find_child(Some(1), |child, key| {
        assert!(matches!(key, ChildKey::Tab(1, 0)));
        Some(child)
    });
    assert!(matches!(selected, Some(Node::Spacer {})));
    root["tabs"][0]["children"][0] = json!({"type":"steps","id":"s","action":"go","options":[]});
    assert!(parse(root).is_err());
}

#[test]
fn long_text_shares_borrowed_wire_but_moves_already_owned_text() {
    use crate::declarative::protocol::{self, Incoming};
    let plain = "plain 🦀 ".repeat(4096);
    let escaped = "line\r\n\"quoted\" 🦀".repeat(4096);
    let wire = json!({
        "type": "view",
        "view": "text",
        "root": {"type":"stack", "children":[
            {"type":"text", "text": plain},
            {"type":"text", "text": escaped},
            {"type":"text", "text": "small label"}
        ]}
    });
    let Incoming::View { root: Node::Stack { children, .. }, .. } =
        protocol::parse(&wire.to_string()).unwrap()
    else {
        panic!("widget fixture");
    };
    let Node::Text { text: TextSource::Shared(first), .. } = &children[0] else {
        panic!("long borrowed text should share the native owner");
    };
    assert_eq!(first.as_ref(), plain);
    let Node::Text { text: TextSource::Owned(second), .. } = &children[1] else {
        panic!("already decoded escaped text must move");
    };
    assert_eq!(second, &escaped);
    assert!(matches!(&children[2], Node::Text { text: TextSource::Owned(text), .. } if text == "small label"));
    let owned: Node = serde_json::from_value(wire["root"].clone()).unwrap();
    let Node::Stack { children: owned, .. } = owned else {
        panic!("owned fixture");
    };
    assert!(matches!(&owned[0], Node::Text { text: TextSource::Owned(text), .. } if text == &plain));
    assert_eq!(children, owned, "source representation is not widget identity");
}
