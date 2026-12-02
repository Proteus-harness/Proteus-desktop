//! A process changes wire mode only after a two-way FIFO barrier. Legacy
//! render replies preceding Ready are drained before queues are readmitted.

#[derive(Default)]
pub(super) enum ContentAck {
    #[default]
    Legacy,
    Enabling(String),
    Enabled,
}

impl ContentAck {
    pub(super) fn offer(
        &mut self,
        supported: bool,
        nonce: impl FnOnce() -> String,
    ) -> Option<String> {
        if !supported || !matches!(self, Self::Legacy) {
            return None;
        }
        let nonce = nonce();
        *self = Self::Enabling(nonce.clone());
        Some(nonce)
    }

    pub(super) fn ready(&mut self, nonce: &str) -> bool {
        if !matches!(self, Self::Enabling(expected) if expected == nonce) {
            return false;
        }
        *self = Self::Enabled;
        true
    }

    pub(super) fn waiting(&self) -> bool {
        matches!(self, Self::Enabling(_))
    }

    pub(super) fn enabled(&self) -> bool {
        matches!(self, Self::Enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_peers_never_wait_and_ready_requires_the_current_barrier() {
        let mut contract = ContentAck::default();
        assert_eq!(contract.offer(false, || panic!("legacy peer")), None);
        assert!(!contract.waiting());
        assert!(!contract.ready("unsolicited"));
        assert_eq!(
            contract.offer(true, || "first".into()),
            Some("first".into())
        );
        assert!(contract.waiting());
        assert_eq!(contract.offer(true, || panic!("duplicate offer")), None);
        assert!(!contract.ready("other"));
        assert!(contract.waiting());
        assert!(contract.ready("first"));
        assert!(contract.enabled());
        assert!(!contract.ready("first"));
        contract = ContentAck::default();
        assert!(!contract.ready("first"));
        assert!(!contract.enabled());
    }
}
