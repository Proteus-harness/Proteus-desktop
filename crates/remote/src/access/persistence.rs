//! Disk work runs on a blocking worker. Take the registry lock before briefly
//! checking live state, never the other way around. A stopped service cannot
//! lend its registry to a stale UI action or an already queued RPC.
use super::*;

type Registry = Arc<Mutex<TrustedDevices>>;

impl Access {
    fn registry(shared: &Shared) -> Result<Registry, Error> {
        shared
            .lock()
            .unwrap()
            .registry
            .clone()
            .ok_or(Error::Unauthorized)
    }

    fn current(&self, registry: &Registry) -> bool {
        self.registry
            .as_ref()
            .is_some_and(|store| Arc::ptr_eq(registry, store))
    }

    fn saved<T>(&mut self, registry: &Registry, result: std::io::Result<T>) -> Result<T, Error> {
        if !self.current(registry) {
            return Err(Error::Unauthorized);
        }
        self.persistence_error = result.is_err();
        result.map_err(|_| Error::Persistence)
    }

    pub(crate) fn pair(
        shared: &Shared,
        peer: EndpointId,
        code: &str,
        name: &str,
    ) -> Result<(), Error> {
        let registry = Self::registry(shared)?;
        let mut store = registry.lock().map_err(|_| Error::Persistence)?;
        let (ticket, name) = {
            let mut state = shared.lock().unwrap();
            if !state.current(&registry) || state.host != Some(store.identity().public()) {
                return Err(Error::Unauthorized);
            }
            state.expire();
            let ticket = state.invitation.clone().ok_or(Error::Expired)?;
            if !bool::from(ticket.code.as_bytes().ct_eq(code.as_bytes())) {
                return Err(Error::Unauthorized);
            }
            if state.grants.len() >= DEVICE_LIMIT && !state.grants.contains_key(&peer) {
                return Err(Error::Busy);
            }
            let name = name.trim();
            if !valid_name(name) {
                return Err(Error::Invalid);
            }
            let name = state
                .grants
                .get(&peer)
                .map_or_else(|| name.to_owned(), |grant| grant.name.clone());
            (ticket, name)
        };
        let result = store.enroll(peer, name.clone(), || {
            let mut state = shared.lock().unwrap();
            state.expire();
            if !state.current(&registry)
                || !state
                    .invitation
                    .as_ref()
                    .is_some_and(|invite| Arc::ptr_eq(invite, &ticket))
            {
                return false;
            }
            state.invitation = None;
            true
        });
        let mut state = shared.lock().unwrap();
        if !state.saved(&registry, result)? {
            return Err(Error::Expired);
        }
        state.grants.entry(peer).or_insert_with(|| Grant::new(name));
        Ok(())
    }

    pub(crate) fn revoke(shared: &Shared, peer: EndpointId, disconnect: bool) -> Result<(), Error> {
        let registry = Self::registry(shared)?;
        let mut store = registry.lock().map_err(|_| Error::Persistence)?;
        {
            let state = shared.lock().unwrap();
            if !state.current(&registry) || !state.grants.contains_key(&peer) {
                return Err(Error::NotFound);
            }
        }
        let result = store.revoke(peer);
        let mut state = shared.lock().unwrap();
        state.saved(&registry, result)?;
        let mut grant = state.grants.remove(&peer).ok_or(Error::NotFound)?;
        if disconnect && let Some(link) = grant.link.take() {
            link.close(0u32.into(), b"revoked");
        }
        Ok(())
    }

    pub(crate) fn clear_trust(shared: &Shared) -> Result<(), Error> {
        let registry = Self::registry(shared)?;
        let mut store = registry.lock().map_err(|_| Error::Persistence)?;
        if !shared.lock().unwrap().current(&registry) {
            return Err(Error::Unauthorized);
        }
        let result = store.clear();
        let mut state = shared.lock().unwrap();
        state.saved(&registry, result)?;
        state.close(Phase::Stopped);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_listener_leaves_saved_devices_visible_and_revocable_without_live_access() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("phones");
        let mut vault = TrustedDevices::open(&dir, b"project", false)
            .unwrap()
            .unwrap();
        let phone = iroh::SecretKey::from_bytes(&[8; 32]).public();
        let other = iroh::SecretKey::from_bytes(&[9; 32]).public();
        let host = vault.identity().public();
        vault.enroll(phone, "Phone".into(), || true).unwrap();
        vault.enroll(other, "Tablet".into(), || true).unwrap();
        let mut state = Access::restored(vault);
        let active = Permit(state.grants[&phone].live.subscribe());
        state.close(Phase::Failed);
        assert_eq!(active.check(), Err(Error::Unauthorized));
        assert!(!state.paired(phone));
        assert_eq!(state.status().devices.len(), 2);
        assert_eq!(state.issue(), Err(Error::Unavailable));
        let shared = Arc::new(Mutex::new(state));
        Access::revoke(&shared, other, true).unwrap();
        drop(shared);
        let restored = TrustedDevices::open(&dir, b"project", true)
            .unwrap()
            .unwrap();
        assert_eq!(restored.identity().public(), host);
        assert_eq!(restored.phones().len(), 1);
        assert_eq!(restored.phones()[&phone], "Phone");
    }

    #[test]
    fn slow_storage_does_not_hold_the_live_lock_or_revive_a_cancelled_invitation() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("phones");
        let vault = TrustedDevices::open(&dir, b"test", false).unwrap().unwrap();
        let host = vault.identity().public();
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let mut state = Access::restored(vault);
        state.update(host, None, true);
        let ticket = state.invitation.as_ref().unwrap();
        assert_eq!(PAIR_LIFETIME, Duration::from_secs(300));
        assert!(ticket.remaining() <= PAIR_LIFETIME);
        let code = ticket.code.clone();
        let shared = Arc::new(Mutex::new(state));
        let registry = Access::registry(&shared).unwrap();
        let blocked = registry.lock().unwrap();
        let worker = shared.clone();
        let pending = std::thread::spawn(move || Access::pair(&worker, peer, &code, "Phone"));
        let deadline = Instant::now() + Duration::from_secs(3);
        // A third reference means pair() took its snapshot of the live registry.
        loop {
            if Arc::strong_count(&registry) == 3
                && let Ok(mut state) = shared.try_lock()
            {
                assert!(state.status().devices.is_empty());
                state.hide();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "blocked storage held the live state"
            );
            std::thread::yield_now();
        }
        drop(blocked);
        assert_eq!(pending.join().unwrap(), Err(Error::Expired));
        let mut state = shared.lock().unwrap();
        state.issue().unwrap();
        let ticket = Arc::get_mut(state.invitation.as_mut().unwrap()).unwrap();
        ticket.expires = Instant::now() - Duration::from_secs(1);
        let expired = ticket.code.clone();
        drop(state);
        assert_eq!(
            Access::pair(&shared, peer, &expired, "Phone"),
            Err(Error::Expired)
        );
        assert!(!shared.lock().unwrap().paired(peer));
        assert!(TrustedDevices::open(&dir, b"test", true).unwrap().is_none());
    }
}
