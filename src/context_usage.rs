use proteus_contracts::app_protocol::AppContextUsageSnapshot;
use proteus_contracts::domain::TokenUsageSnapshot;
use proteus_contracts::model_standard::TokenUsage;

/// Context window fill: the provider measurement when known, otherwise the
/// local estimate. Without a known window size there is nothing to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename = "Context")]
pub(crate) struct ContextUsage {
    pub used: u32,
    pub max: u32,
    pub trigger: Option<u32>,
}

impl ContextUsage {
    fn new(
        actual: Option<&TokenUsage>,
        estimated: u32,
        max: Option<u32>,
        trigger: Option<u32>,
    ) -> Option<Self> {
        let max = max.filter(|max| *max > 0)?;
        let used = actual.map_or(estimated, |actual| actual.input_tokens);
        Some(Self { used, max, trigger })
    }

    pub fn from_event(usage: &TokenUsageSnapshot) -> Option<Self> {
        Self::new(
            usage.actual.as_ref(),
            usage.estimated_input_tokens,
            usage.max_input_tokens,
            usage.compaction_trigger_tokens,
        )
    }

    pub fn from_snapshot(usage: &AppContextUsageSnapshot) -> Option<Self> {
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
    fn usage_needs_a_known_window() {
        let usage = ContextUsage::new(None, 14_021, Some(200_000), Some(180_000)).unwrap();
        assert_eq!(usage.used, 14_021);
        assert_eq!(usage.max, 200_000);
        let empty = ContextUsage::new(None, 0, Some(1), None).unwrap();
        assert_eq!(
            serde_json::to_string(&empty).unwrap(),
            r#"{"used":0,"max":1,"trigger":null}"#
        );
        assert_eq!(ContextUsage::new(None, 10, Some(0), None), None);
        assert_eq!(ContextUsage::new(None, 10, None, None), None);
    }
}
