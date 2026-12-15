use gpui_kit::{App, WeakEntity};

use super::view::DeclarativeView;

/// A retained widget keeps a weak view; its current declaration names the action.
pub(super) struct WidgetAction {
    name: String,
    view: WeakEntity<DeclarativeView>,
    #[cfg(test)]
    send: Option<Box<dyn Fn(String, serde_json::Value, &mut App)>>,
}

impl WidgetAction {
    pub(super) fn for_view(name: &str, view: WeakEntity<DeclarativeView>) -> Self {
        Self {
            name: name.to_owned(),
            view,
            #[cfg(test)]
            send: None,
        }
    }

    #[cfg(test)]
    pub(super) fn new(
        name: &str,
        send: impl Fn(String, serde_json::Value, &mut App) + 'static,
    ) -> Self {
        Self {
            send: Some(Box::new(send)),
            ..Self::for_view(name, WeakEntity::new_invalid())
        }
    }

    pub(super) fn rebind(&mut self, name: &str) -> bool {
        if self.name != name {
            name.clone_into(&mut self.name);
            true
        } else {
            false
        }
    }

    pub(super) fn emit(&self, value: serde_json::Value, cx: &mut App) {
        #[cfg(test)]
        if let Some(send) = &self.send {
            send(self.name.clone(), value, cx);
            return;
        }
        let _ = self
            .view
            .update(cx, |view, cx| view.act(self.name.clone(), Some(value), cx));
    }

    pub(super) fn row(&self, id: &str, event: &'static str, cx: &mut App) {
        self.emit(serde_json::json!({"id": id, "event": event}), cx);
    }
}
