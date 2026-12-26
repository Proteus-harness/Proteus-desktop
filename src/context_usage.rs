use proteus_contracts::app_protocol::AppContextUsageSnapshot;
use proteus_contracts::domain::TokenUsageSnapshot;
use proteus_contracts::model_standard::TokenUsage;
use std::sync::Arc;

/// Context window fill: the provider measurement when known, otherwise the
/// local estimate. A missing limit prevents a percentage, not a count.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename = "Context")]
pub(crate) struct ContextUsage {
    pub used: u32,
    pub max: Option<u32>,
    pub trigger: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    breakdown: Option<Arc<Breakdown>>,
}

/// Only the grid inputs are needed by the extension. Keep them tied to the
/// corresponding measurement even when a new sample has the same total.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct Breakdown {
    estimated: bool,
    categories: Vec<Category>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct Category {
    name: String,
    tokens: u32,
}

impl ContextUsage {
    fn new(
        actual: Option<&TokenUsage>,
        estimated: u32,
        max: Option<u32>,
        trigger: Option<u32>,
    ) -> Self {
        let max = max.filter(|max| *max > 0);
        let used = actual.map_or(estimated, |actual| actual.input_tokens);
        Self {
            used,
            max,
            trigger,
            breakdown: None,
        }
    }

    pub fn measured(used: u32, max: Option<u32>) -> Self {
        Self {
            used,
            max,
            trigger: None,
            breakdown: Some(Arc::new(Breakdown {
                estimated: false,
                categories: Vec::new(),
            })),
        }
    }

    fn with_breakdown<'a>(
        mut self,
        estimated: bool,
        items: impl ExactSizeIterator<Item = (&'a str, u32)>,
    ) -> Self {
        // A provider-defined category list must not inflate every state update.
        // Outliers keep the on-demand report path, never a truncated chart.
        if items.len() > 128 {
            return self;
        }
        let mut categories = Vec::with_capacity(items.len());
        for (name, tokens) in items {
            if name.len() > 256 {
                return self;
            }
            categories.push(Category {
                name: name.to_owned(),
                tokens,
            });
        }
        self.breakdown = Some(Arc::new(Breakdown {
            estimated,
            categories,
        }));
        self
    }

    pub fn from_event(usage: &TokenUsageSnapshot) -> Self {
        Self::new(
            usage.actual.as_ref(),
            usage.estimated_input_tokens,
            usage.max_input_tokens,
            usage.compaction_trigger_tokens,
        )
        .with_breakdown(
            usage.actual.is_none(),
            usage.categories.iter().map(|c| (c.name.as_str(), c.tokens)),
        )
    }

    pub fn from_snapshot(usage: &AppContextUsageSnapshot) -> Self {
        Self::new(
            usage.actual.as_ref(),
            usage.estimated_input_tokens,
            usage.max_input_tokens,
            usage.compaction_trigger_tokens,
        )
        .with_breakdown(
            usage.actual.is_none(),
            usage.categories.iter().map(|c| (c.name.as_str(), c.tokens)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::ContextUsage;

    #[test]
    fn snapshot_carries_categories_and_provenance_without_a_second_read() {
        use proteus_contracts::app_protocol::{AppContextUsageCategory, AppContextUsageSnapshot};
        let mut sample = AppContextUsageSnapshot::new("provider", "model", 42, "local");
        sample
            .categories
            .push(AppContextUsageCategory::new("messages", 42));
        let hint = serde_json::to_value(ContextUsage::from_snapshot(&sample)).unwrap();
        assert_eq!(
            hint["breakdown"],
            serde_json::json!({"estimated":true,"categories":[{"name":"messages","tokens":42}]})
        );
        let measure = serde_json::to_value(ContextUsage::measured(42, None)).unwrap();
        assert_eq!(measure["breakdown"]["estimated"], false);
        sample
            .categories
            .resize(129, AppContextUsageCategory::new("other", 0));
        assert!(ContextUsage::from_snapshot(&sample).breakdown.is_none());
    }

    #[test]
    fn absolute_usage_survives_unknown_and_zero_limits() {
        let usage = ContextUsage::new(None, 14_021, Some(200_000), Some(180_000));
        assert_eq!(usage.used, 14_021);
        assert_eq!(usage.max, Some(200_000));
        let empty = ContextUsage::new(None, 0, Some(1), None);
        assert_eq!(
            serde_json::to_string(&empty).unwrap(),
            r#"{"used":0,"max":1,"trigger":null}"#
        );
        for max in [None, Some(0)] {
            let usage = ContextUsage::new(None, 126_274, max, None);
            assert_eq!(
                serde_json::to_string(&usage).unwrap(),
                r#"{"used":126274,"max":null,"trigger":null}"#
            );
        }
    }
}
