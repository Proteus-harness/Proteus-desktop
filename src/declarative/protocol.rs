//! JSON lines between the client and an extension process.
//!
//! The client says hello once, then asks for views and forwards user actions
//! and host events. The process answers with whole view trees whenever it
//! wants: after a request, an action or on its own timer.

use std::{path::PathBuf, sync::Arc};

pub use proteus_contracts::app_protocol::settings::SessionSettingUpdate as SessionSetting;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::presentation::Face;
use super::widget::Node;

pub const PROTOCOL: u32 = 4;
pub const CONTENT_RENDER_ACK: &str = "surfaces.content.render_ack.v1";
pub const PANEL_VISIBILITY: &str = "surfaces.panel.visibility.v1";
pub const SESSION_ENTRY_TOOLS: &str = "session.entries.tools.v1";

pub const FEATURES: &[&str] = &[
    "session.state_only.v1",
    SESSION_ENTRY_TOOLS,
    "session.settings.v1",
    "session.tool_state.v1",
    "widgets.controls.v1",
    "widgets.table.filterable.v1",
    "widgets.badge_preview.v1",
    "widgets.search.v1",
    "widgets.selection.v1",
    "widgets.picker.v1",
    "widgets.picker.v2",
    "widgets.picker.v3",
    "widgets.picker.v4",
    "widgets.steps.state.v1",
    "widgets.steps.empty_label.v1",
    "widgets.transitions.v1",
    "widgets.popup_layout.v1",
    "widgets.sortable.v1",
    "widgets.status.v1",
    "widgets.diff.v1",
    "widgets.lanes.v2",
    "widgets.disclosure.v1",
    "widgets.cells.legend.v1",
    "widgets.setting_row.v1",
    "widgets.setting_row.reset.v1",
    "surfaces.badge.visibility.v1",
    PANEL_VISIBILITY,
    "surfaces.badge.ring_display.v1",
    "surfaces.activity.v1",
    "surfaces.preview.v1",
    "surfaces.invalidate.v1",
    "surfaces.page.embedded.v1",
    "manifest.dependencies.tools.v1",
    "manifest.dependencies.core.v1",
    "manifest.agent_instructions.v1",
    "widgets.person.v1",
    "documents.title.v1",
    "documents.retarget.v1",
    "surfaces.content.v1",
    "surfaces.content.invalidate.v1",
    "surfaces.content.render_ack.v1",
    "widgets.svg.v1",
    "widgets.svg.typography.v1",
    "widgets.rich_text.v1",
    "widgets.rich_text.inlines.v1",
    "widgets.content.v1",
    "widgets.code_embedded.v1",
    "preferences.visual.v1",
];

/// Visual values of this package in the addressed native window. They never
/// contain model, tool or other agent configuration.
#[derive(Clone, Debug, Default, Serialize)]
pub struct WindowVisual {
    pub revision: u64,
    pub preferences: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outgoing<'a> {
    CommandResult {
        context: String,
        id: String,
        session_dir: PathBuf,
        #[serde(serialize_with = "super::session::serialize_shared")]
        config: Option<Arc<proteus_contracts::app_protocol::config::ConfigSummary>>,
        error: Option<String>,
    },
    SessionSnapshot {
        context: String,
        session_dir: Option<PathBuf>,
        state: Option<Box<super::session::State>>,
        entries: super::session::SnapshotEntries,
    },
    // The writer encodes this before returning; only the frame bytes are queued.
    SessionUpdate {
        context: &'a str,
        session_dir: &'a std::path::Path,
        update: &'a super::session::Update,
    },
    /// First message: how to reach the agent server on its own.
    Hello {
        protocol: u32,
        features: Vec<String>,
        workspace: PathBuf,
        server: Server,
    },
    /// FIFO barrier, sent only after the child explicitly advertises support.
    EnableContentRenderAck {
        nonce: String,
    },
    /// A surface was shown; the process should send its view.
    Render {
        context: String,
        view: String,
        surface: SurfaceKind,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<RenderContent>,
        #[serde(skip_serializing_if = "Option::is_none")]
        argument: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_dir: Option<PathBuf>,
        #[serde(skip_serializing_if = "Option::is_none")]
        render_request_id: Option<String>,
    },
    /// The surface is gone; its view is no longer needed.
    Close {
        view: String,
    },
    /// One retained surface moved to another window; its identity and process
    /// state are unchanged. Context is announced before this message.
    Rehost {
        view: String,
        context: String,
    },
    Context {
        context: String,
        workspace: PathBuf,
        session_dir: Option<PathBuf>,
        window_visual: WindowVisual,
    },
    VisualPreferencesResult {
        context: String,
        id: String,
        revision: u64,
        values: serde_json::Map<String, Value>,
        error: Option<String>,
    },
    CloseContext {
        context: String,
    },
    /// The user pressed a button or a list row.
    Action {
        sequence: u64,
        view: String,
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
    },
    /// Something changed in the client, e.g. another chat became active.
    Event {
        context: String,
        event: HostEventKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        document: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_dir: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Server {
    pub origin: String,
    pub token: String,
}

/// Reply bodies borrow the transcript's immutable allocation. Other content
/// producers keep the existing owned-string path.
#[derive(Clone, Debug)]
pub enum ContentSource {
    Owned(Arc<str>),
    Shared(Arc<str>),
}

impl ContentSource {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Owned(source) | Self::Shared(source) => source,
        }
    }
}

impl PartialEq for ContentSource {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for ContentSource {}

impl Serialize for ContentSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl From<String> for ContentSource {
    fn from(source: String) -> Self {
        Self::Owned(source.into())
    }
}

impl From<&String> for ContentSource {
    fn from(source: &String) -> Self {
        Self::Owned(Arc::from(source.as_str()))
    }
}

impl From<&str> for ContentSource {
    fn from(source: &str) -> Self {
        Self::Owned(source.into())
    }
}

impl From<&Arc<str>> for ContentSource {
    fn from(source: &Arc<str>) -> Self {
        Self::Shared(Arc::clone(source))
    }
}

/// Original closed fence contents, separate from its stable view address.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Content {
    pub language: String,
    pub source: ContentSource,
    pub context: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<u64>,
}

/// Immutable render payload sent to the writer with its byte reservation.
#[derive(Clone, Debug, Serialize)]
pub struct RenderContent {
    language: String,
    pub(super) source: ContentSource,
    context: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_revision: Option<u64>,
}

impl Content {
    pub fn for_render(&self, theme: Value) -> RenderContent {
        let mut context = self.context.as_object().cloned().unwrap_or_default();
        context.insert("theme".into(), theme);
        RenderContent {
            language: self.language.clone(),
            source: self.source.clone(),
            context: Value::Object(context),
            source_revision: self.source_revision,
        }
    }
}

impl RenderContent {
    pub fn preview(theme: Value) -> Self {
        Self {
            language: String::new(),
            source: "".into(),
            context: Value::Object(serde_json::Map::from_iter([("theme".into(), theme)])),
            source_revision: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceKind {
    Preview,
    Page,
    Panel,
    Document,
    Badge,
    Popup,
    Content,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostEventKind {
    SessionOpened,
    RunSettled,
    NavigationChanged,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Incoming {
    Capabilities {
        features: Vec<String>,
    },
    ContentRenderAckReady {
        nonce: String,
    },
    /// Only this terminal envelope acknowledges a negotiated content render.
    RenderDone {
        view: String,
        session_dir: Option<PathBuf>,
        render_request_id: String,
        outcome: RenderOutcome,
    },
    /// Refresh derived surfaces after an extension preference changes.
    /// Settings editors keep their in-progress drafts.
    InvalidateSurfaces {},
    /// Refresh this extension's attached content across all host runtimes.
    InvalidateContent {},
    /// A content renderer declined this source; the host preserves the raw fence.
    ContentError {
        view: String,
        session_dir: Option<PathBuf>,
        error: String,
        #[serde(default)]
        sequence: u64,
        #[serde(default)]
        source_revision: Option<u64>,
        #[serde(default)]
        content_render: Option<ContentRender>,
    },
    Focus {
        view: String,
        control: Option<String>,
    },
    ClosePopup {
        context: String,
    },
    Clipboard {
        text: String,
    },
    SetSession {
        context: String,
        view: Option<String>,
        id: String,
        session_dir: PathBuf,
        setting: SessionSetting,
    },
    SetVisualPreferences {
        context: String,
        view: String,
        id: String,
        expected_revision: u64,
        values: serde_json::Map<String, Value>,
    },
    /// Icon/ring/text and full hover details, bound to the current session.
    Badge {
        #[serde(default)]
        hidden: bool,
        view: String,
        session_dir: Option<PathBuf>,
        title: String,
        lines: Vec<String>,
        face: Face,
    },
    /// The whole tree of one view.
    View {
        #[serde(default)]
        source_revision: Option<u64>,
        #[serde(default)]
        content_render: Option<ContentRender>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        keys: std::collections::HashMap<String, String>,
        session_dir: Option<PathBuf>,
        view: String,
        root: Node,
        #[serde(default)]
        sequence: u64,
    },
    /// Exact argument change, authorized by the addressed context's session.
    RetargetDocument {
        context: String,
        from: String,
        to: String,
    },
    /// Opens a document of this extension as a tab.
    OpenDocument {
        context: String,
        view: Option<String>,
        argument: String,
        #[serde(default)]
        preview: bool,
        #[serde(default = "yes")]
        focus: bool,
    },
}

/// Presence marks negotiated output. An unsolicited refresh has no request id.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContentRender {
    pub request_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RenderOutcome {
    Complete,
    Declined,
    Error,
}

fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn yes() -> bool {
    true
}

/// Parses one line from the process.
pub fn parse(line: &str) -> anyhow::Result<Incoming> {
    let message: Incoming = serde_json::from_str(line)?;
    let token = match &message {
        Incoming::ContentRenderAckReady { nonce } => Some(nonce),
        Incoming::RenderDone {
            render_request_id, ..
        } => Some(render_request_id),
        Incoming::View { content_render, .. } | Incoming::ContentError { content_render, .. } => {
            content_render
                .as_ref()
                .and_then(|render| render.request_id.as_ref())
        }
        _ => None,
    };
    anyhow::ensure!(
        token.is_none_or(|token| valid_token(token)),
        "invalid content render token"
    );
    if let Incoming::View {
        view,
        session_dir,
        sequence,
        source_revision,
        content_render,
        root,
        ..
    } = &message
        && let Err(error) = root.validate()
    {
        // A valid envelope still identifies the failed content surface.
        // Keep its error local, just like a renderer's own content_error;
        // a bad SVG must not invalidate other views of the same process.
        if view.starts_with("content:") {
            return Ok(Incoming::ContentError {
                view: view.clone(),
                session_dir: session_dir.clone(),
                sequence: *sequence,
                source_revision: *source_revision,
                content_render: content_render.clone(),
                error: format!("{error:#}"),
            });
        }
        return Err(error);
    }
    if let Incoming::Badge { face, .. } = &message {
        face.validate()?;
    }
    Ok(message)
}

/// View id of a surface; documents are told apart by their argument.
pub fn view_id(surface: SurfaceKind, argument: Option<&str>) -> String {
    match (surface, argument) {
        (SurfaceKind::Preview, _) => "preview".into(),
        (SurfaceKind::Panel, _) => "panel".into(),
        (SurfaceKind::Page, _) => "page".into(),
        (SurfaceKind::Badge, _) => "badge".into(),
        (SurfaceKind::Popup, _) => "popup".into(),
        (SurfaceKind::Document, argument) => format!("document:{}", argument.unwrap_or("")),
        (SurfaceKind::Content, argument) => format!("content:{}", argument.unwrap_or("")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn visual_preferences_are_bound_to_a_view_without_an_agent_write_target() {
        assert!(FEATURES.contains(&"preferences.visual.v1"));
        let request = json!({"type":"set_visual_preferences", "context":"window-one",
            "view":"page", "id":"visual-1", "expected_revision":7,
            "values":{"visibility":"always"}});
        assert!(
            matches!(parse(&request.to_string()), Ok(Incoming::SetVisualPreferences {
            context, view, expected_revision:7, ..
        }) if context == "window-one" && view == "page")
        );
        for forbidden in ["session_dir", "config_path", "setting", "package"] {
            let mut forged = request.clone();
            forged[forbidden] = json!("foreign");
            assert!(parse(&forged.to_string()).is_err(), "{forbidden}");
        }
        let mut missing_view = request;
        missing_view.as_object_mut().unwrap().remove("view");
        assert!(parse(&missing_view.to_string()).is_err());
    }

    #[test]
    fn document_retarget_uses_only_the_addressed_context_and_exact_arguments() {
        assert!(FEATURES.contains(&"documents.retarget.v1"));
        let message = r#"{"type":"retarget_document","context":"one","from":"old","to":"new"}"#;
        assert_eq!(
            parse(message).unwrap(),
            Incoming::RetargetDocument {
                context: "one".into(),
                from: "old".into(),
                to: "new".into(),
            }
        );
        let forged = r#"{"type":"retarget_document","context":"one","from":"old","to":"new","session_dir":"/foreign"}"#;
        assert!(parse(forged).is_err());
    }

    #[test]
    fn writes_messages_as_tagged_json() {
        let render = Outgoing::Render {
            context: "fixture".into(),
            view: view_id(SurfaceKind::Document, Some("a")),
            surface: SurfaceKind::Document,
            hidden: false,
            content: None,
            argument: Some("a".into()),
            session_dir: None,
            render_request_id: None,
        };
        assert_eq!(
            serde_json::to_value(render).unwrap(),
            json!({"type": "render", "context":"fixture", "view": "document:a", "surface": "document", "argument": "a"})
        );
    }

    #[test]
    fn content_invalidation_is_explicit_and_cannot_name_another_extension() {
        assert!(matches!(
            parse(r#"{"type":"invalidate_content"}"#).unwrap(),
            Incoming::InvalidateContent {}
        ));
        assert!(parse(r#"{"type":"invalidate_content","extension":"other"}"#).is_err());
        assert!(parse(r#"{"type":"invalidate_content","view":"content:one"}"#).is_err());
        assert!(FEATURES.contains(&"surfaces.content.invalidate.v1"));
    }

    #[test]
    fn negotiated_render_ack_is_strict_and_preserved_by_local_root_validation() {
        assert!(FEATURES.contains(&CONTENT_RENDER_ACK));
        assert!(
            matches!(parse(r#"{"type":"content_render_ack_ready","nonce":"barrier"}"#),
            Ok(Incoming::ContentRenderAckReady { nonce }) if nonce == "barrier")
        );
        assert!(matches!(
            parse(
                r#"{"type":"render_done","view":"content:one","session_dir":"/session","render_request_id":"A","outcome":"complete"}"#
            ),
            Ok(Incoming::RenderDone {
                outcome: RenderOutcome::Complete,
                ..
            })
        ));
        for invalid in [
            r#"{"type":"render_done","view":"content:one","render_request_id":"","outcome":"complete"}"#,
            r#"{"type":"render_done","view":"content:one","render_request_id":"A","outcome":"unknown"}"#,
            r#"{"type":"render_done","view":"content:one","render_request_id":"A","outcome":"complete","source_revision":7}"#,
            r#"{"type":"content_render_ack_ready","nonce":"barrier","extra":1}"#,
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }

        let request = json!({"type":"view", "view":"content:one", "session_dir":"/session",
            "source_revision":7, "content_render":{"request_id":"A"},
            "root":{"type":"svg", "source":"<svg><foreignObject/></svg>", "width":12, "height":12}});
        let failure = parse(&request.to_string()).unwrap();
        assert!(
            matches!(failure, Incoming::ContentError { content_render: Some(ContentRender { request_id: Some(id) }), .. } if id == "A")
        );
    }

    #[test]
    fn content_source_has_a_typed_payload_and_errors_target_its_stable_view() {
        let message = Outgoing::Render {
            context: "fixture".into(),
            view: view_id(SurfaceKind::Content, Some("entry-1-block-2")),
            surface: SurfaceKind::Content,
            hidden: false,
            argument: Some("entry-1-block-2".into()),
            content: Some(RenderContent {
                language: "future-figure".into(),
                source: "original source\n".into(),
                context: serde_json::json!({}),
                source_revision: None,
            }),
            session_dir: Some("/fixture/chat-one".into()),
            render_request_id: None,
        };
        let value = serde_json::to_value(message).unwrap();
        assert_eq!(
            value["content"],
            json!({"language":"future-figure","source":"original source\n","context":{}})
        );
        assert_eq!(value["view"], "content:entry-1-block-2");
        let error = parse(r#"{"type":"content_error","view":"content:entry-1-block-2","session_dir":"/fixture/chat-one","error":"unsupported source","sequence":4}"#).unwrap();
        assert!(matches!(error, Incoming::ContentError { sequence: 4, .. }));
    }

    #[test]
    fn render_borrows_source_and_preserves_themed_wire_payload() {
        let text = "alpha\r\n\"β\" 🦀 \\";
        for source in [
            ContentSource::from(text),
            ContentSource::from(&Arc::from(text)),
        ] {
            for context in [
                Value::Null,
                json!([1, 2]),
                json!({"a": "before", "z": "after"}),
                json!({"a": "before", "theme": "replace", "z": "after"}),
            ] {
                for source_revision in [None, Some(0), Some(u64::MAX)] {
                    let content = Content {
                        language: "text/markdown".into(),
                        source: source.clone(),
                        context: context.clone(),
                        source_revision,
                    };
                    let theme = json!({"palette": ["α", 0.5]});
                    let payload = content.for_render(theme.clone());
                    assert!(std::ptr::eq(
                        payload.source.as_str(),
                        content.source.as_str()
                    ));
                    assert_eq!(payload.language, content.language);

                    let mut former = content.clone();
                    if !former.context.is_object() {
                        former.context = json!({});
                    }
                    former.context["theme"] = theme;
                    assert_eq!(
                        serde_json::to_vec(&payload).unwrap(),
                        serde_json::to_vec(&former).unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn reads_views_and_rejects_invalid_trees() {
        let view = parse(r#"{"type": "view", "view": "panel", "root": {"type": "divider"}}"#);
        assert!(matches!(view, Ok(Incoming::View { .. })));
        assert!(parse(r#"{"type": "view", "view": "panel", "root": {"type": "nope"}}"#).is_ok());
        assert!(parse(r#"{"type": "view", "view": "panel", "root": {"type": "text"}}"#).is_err());
        assert!(parse(r#"{"type": "log", "text": "x"}"#).is_err());
        // Value types belong to the advertised setting, not the native router.
        assert!(matches!(
            parse(
                r#"{"type":"set_session","context":"fixture","id":"a","session_dir":"/s","setting":{"id":"org.example/flag","value":true}}"#
            ),
            Ok(Incoming::SetSession { .. })
        ));
        assert!(parse(r#"{"type":"set_session","context":"fixture","id":"a","session_dir":"/s","setting":{"type":"mode","value":"auto"}}"#).is_err());
    }

    #[test]
    fn invalid_content_trees_keep_their_view_session_and_action_sequence() {
        for source in [
            "<svg",
            "<svg><image href=\"/tmp/private.png\"/></svg>",
            "<svg><foreignObject/></svg>",
        ] {
            // The SVG can be nested in any renderer's public widget tree.
            let root = json!({"type":"stack", "children":[{
                "type":"svg", "source":source, "width":640, "height":360
            }]});
            let mut envelope = json!({
                "type":"view", "view":"content:broken-block",
                "session_dir":"/fixture/chat-one", "sequence":7, "root":root
            });
            let failure = parse(&envelope.to_string()).unwrap();
            assert!(matches!(failure, Incoming::ContentError {
                view, session_dir: Some(session), sequence: 7, error, ..
            } if view == "content:broken-block"
                && session == std::path::Path::new("/fixture/chat-one")
                && !error.is_empty()));

            // A subsequent healthy block remains a normal view; it cannot
            // clear the failure addressed to broken-block.
            envelope["view"] = json!("content:healthy-block");
            envelope["root"] = json!({"type":"text", "text":"healthy"});
            assert!(matches!(
                parse(&envelope.to_string()).unwrap(),
                Incoming::View { .. }
            ));

            envelope["view"] = json!("panel");
            envelope["root"] = root;
            assert!(parse(&envelope.to_string()).is_err());
        }
    }

    #[test]
    fn validates_independent_badge_presentations() {
        use crate::declarative::presentation::RingDisplay;

        let badge = r#"{"type":"badge","view":"badge","session_dir":"/a","title":"Left 8%","lines":["Weekly"],"face":{"type":"ring","percent":92,"tone":"danger"}}"#;
        for (field, expected) in [
            ("", RingDisplay::RingNumber),
            (r#", "display":"ring_number""#, RingDisplay::RingNumber),
            (r#", "display":"ring""#, RingDisplay::Ring),
            (r#", "display":"number""#, RingDisplay::Number),
        ] {
            let variant = badge.replace("\"percent\":92", &format!("\"percent\":92{field}"));
            assert!(matches!(
                parse(&variant).unwrap(),
                Incoming::Badge { face: Face::Ring { display, .. }, .. } if display == expected
            ));
        }
        assert!(
            parse(&badge.replace("\"percent\":92", "\"percent\":92,\"display\":\"unknown\""))
                .is_err()
        );
        assert!(parse(&badge.replace("\"percent\":92", "\"percent\":101")).is_err());
        assert!(parse(&badge.replace("\"type\":\"ring\"", "\"type\":\"unknown\"")).is_err());
    }

    #[test]
    #[ignore = "explicit extension conformance; scripts/test.py --extensions"]
    fn shipped_processes_conform_to_the_public_ui_protocol() {
        let root = std::env::var_os("PROTEUS_TEST_EXTENSIONS_SOURCE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../Proteus-desktop-extensions")
            });
        assert!(
            root.join("package.py").is_file(),
            "run python3 scripts/test.py --build-extensions to prepare the separately versioned extensions"
        );
        let (packages, errors) = crate::declarative::manifest::discover(&root.join("packages"));
        assert!(errors.is_empty(), "{errors:?}");
        let catalog: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("proteus-catalog.json")).unwrap())
                .unwrap();
        let expected: std::collections::BTreeSet<_> = catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect();
        let installed: std::collections::BTreeSet<_> = packages
            .iter()
            .map(|package| package.manifest.id.as_str())
            .collect();
        assert_eq!(installed, expected);
        let output = std::process::Command::new("python3")
            .arg(root.join("tests/wire.py"))
            .arg("--wire")
            .env(
                "PROTEUS_TEST_EXTENSION_HELLO",
                json!({"protocol": PROTOCOL, "features": FEATURES}).to_string(),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let wire = String::from_utf8(output.stdout).unwrap();
        let mut count = 0;
        for line in wire.lines() {
            let message = parse(line)
                .unwrap_or_else(|error| panic!("invalid extension output: {error}: {line}"));
            if let Incoming::View { root, .. } = message {
                root.visit(&mut |node| {
                    assert!(
                        !matches!(node, super::super::widget::Node::Unknown),
                        "shipped extension emitted an unsupported widget: {line}"
                    );
                });
            }
            count += 1;
        }
        assert!(count >= 30, "not all declared surfaces were exercised");
        if let Some(marker) = std::env::var_os("PROTEUS_TEST_WIRE_COMPLETED") {
            std::fs::File::create_new(marker).expect("record completed extension wire test");
        }
    }
}
