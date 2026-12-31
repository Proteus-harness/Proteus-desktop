//! Language editing configuration. Grammar resources live in `highlighter`.

pub use gpui_base::input::language_config::LanguageConfig;

use gpui_base::input::{AutoClosingPair, BracketPair, IndentationRules, SyntaxContext};
use regex::Regex;
use std::{cell::OnceCell, rc::Rc, sync::LazyLock};

// Plain inputs must not pull the Python indentation regex compiler into
// memory. Cache only known languages, never arbitrary names from documents.
#[derive(Default)]
struct ComponentLanguages {
    text: OnceCell<Rc<LanguageConfig>>,
    json: OnceCell<Rc<LanguageConfig>>,
    python: OnceCell<Rc<LanguageConfig>>,
    fallback: Rc<LanguageConfig>,
}

impl gpui_base::input::LanguageProvider for ComponentLanguages {
    fn language_name(&self, name: &str) -> gpui::SharedString {
        crate::highlighter::LanguageRegistry::singleton().editing_language_name(name)
    }

    fn config(&self, name: &str) -> Rc<LanguageConfig> {
        let slot = match name {
            "text" => &self.text,
            "json" => &self.json,
            "python" => &self.python,
            _ => return self.fallback.clone(),
        };
        slot.get_or_init(|| Rc::new(default_language_config(name)))
            .clone()
    }

    fn syntax_context_provider(
        &self,
        name: &str,
    ) -> Option<std::rc::Rc<dyn gpui_base::input::SyntaxContextProvider>> {
        super::syntax_context::syntax_context_provider(name)
    }
}

pub(crate) fn init(cx: &mut gpui::App) {
    gpui_base::input::set_language_provider(Rc::new(ComponentLanguages::default()), cx);
}

/// Language editing defaults. Editor preferences are stored separately on EditorState.
/// Unknown languages use structural bracket indentation; only Python treats a colon
/// as a block opener. Plain text has no structural or automatic pairs.
fn default_language_config(language: &str) -> LanguageConfig {
    static PYTHON_INDENT: LazyLock<IndentationRules> = LazyLock::new(|| {
        IndentationRules::new(
            Regex::new(r"[\{\(\[:]\s*$").unwrap(),
            Regex::new(r"^\s*[\}\)\]]").unwrap(),
        )
    });
    match language.to_lowercase().as_str() {
        "text" => LanguageConfig::default()
            .brackets([])
            .auto_closing_pairs([]),
        "json" => LanguageConfig::default()
            .brackets([BracketPair::new("{", "}"), BracketPair::new("[", "]")])
            .auto_closing_pairs(
                [
                    AutoClosingPair::new("{", "}"),
                    AutoClosingPair::new("[", "]"),
                    AutoClosingPair::new("\"", "\""),
                ]
                .into_iter()
                .map(|p| p.not_in([SyntaxContext::String, SyntaxContext::Comment])),
            ),
        "python" => LanguageConfig::default().indentation_rules(PYTHON_INDENT.clone()),
        _ => LanguageConfig::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_defaults_are_bounded_and_only_built_on_first_use() {
        use gpui_base::input::LanguageProvider as _;
        let languages = ComponentLanguages::default();
        assert!(Rc::ptr_eq(
            &languages.config("unknown"),
            &languages.config("other")
        ));
        assert!(languages.text.get().is_none());
        assert!(languages.config("text").brackets.is_empty());
        assert!(languages.json.get().is_none());
        assert_eq!(languages.config("json").brackets.len(), 2);
        assert!(languages.python.get().is_none());
        let python = languages.config("python");
        assert!(python.indentation_rules.is_some());
        assert!(Rc::ptr_eq(&python, &languages.config("python")));
    }

    #[test]
    fn plain_text_has_no_editing_rules() {
        let rules = default_language_config("text");
        assert!(rules.brackets.is_empty());
        assert!(rules.auto_closing_pairs.unwrap().is_empty());
        assert!(rules.indentation_rules.is_none());
    }

    #[test]
    fn json_only_closes_json_delimiters() {
        let rules = default_language_config("json");
        let pairs = rules.auto_closing_pairs.unwrap();
        assert_eq!(pairs.len(), 3);
        assert!(
            pairs
                .iter()
                .all(|p| p.open.as_ref() != "'" && p.open.as_ref() != "(")
        );
    }

    #[test]
    fn colon_indentation_is_language_specific() {
        assert!(
            default_language_config("python")
                .indentation_rules
                .unwrap()
                .increase_indent_pattern
                .unwrap()
                .is_match("if enabled:")
        );
        for language in ["rust", "javascript", "json", "unknown"] {
            assert!(
                default_language_config(language)
                    .indentation_rules
                    .is_none()
            );
        }
    }
}
