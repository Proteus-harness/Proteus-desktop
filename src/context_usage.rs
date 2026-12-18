use proteus_contracts::app_protocol::AppContextUsageSnapshot;
use proteus_contracts::domain::TokenUsageSnapshot;
use proteus_contracts::model_standard::TokenUsage;

/// Context window fill: the provider measurement when known, otherwise the
/// local estimate. A missing limit prevents a percentage, not a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename = "Context")]
pub(crate) struct ContextUsage {
    pub used: u32,
    pub max: Option<u32>,
    pub trigger: Option<u32>,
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
        Self { used, max, trigger }
    }

    pub fn from_event(usage: &TokenUsageSnapshot) -> Self {
        Self::new(
            usage.actual.as_ref(),
            usage.estimated_input_tokens,
            usage.max_input_tokens,
            usage.compaction_trigger_tokens,
        )
    }

    pub fn from_snapshot(usage: &AppContextUsageSnapshot) -> Self {
        Self::new(
            usage.actual.as_ref(),
            usage.estimated_input_tokens,
            usage.max_input_tokens,
            usage.compaction_trigger_tokens,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::ContextUsage;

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
