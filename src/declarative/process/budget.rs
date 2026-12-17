//! The same reservation ownership as codex-client's transport, with a count
//! limit and interruptible backpressure for extension stdout.

use std::sync::{Arc, Condvar, Mutex};

use super::Lifecycle;

use anyhow::{Result, bail};

#[derive(Debug)]
pub struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("очередь сообщений расширения заполнена")
    }
}

impl std::error::Error for Busy {}

#[derive(Default)]
struct Used {
    count: usize,
    bytes: usize,
    #[cfg(test)]
    waiters: usize,
}

pub(super) struct Budget {
    used: Mutex<Used>,
    available: Condvar,
    count: usize,
    bytes: usize,
}

impl Budget {
    pub(super) fn new(count: usize, bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            used: Mutex::default(),
            available: Condvar::new(),
            count,
            bytes,
        })
    }

    fn fits(&self, used: &Used, bytes: usize) -> bool {
        used.count < self.count && bytes <= self.bytes.saturating_sub(used.bytes)
    }

    /// No waiting on the UI thread; admission precedes allocating encoded JSON.
    pub(super) fn try_reserve_with_headroom(
        self: &Arc<Self>,
        bytes: usize,
        lifecycle: &Lifecycle,
        headroom_count: usize,
        headroom_bytes: usize,
    ) -> Result<Permit> {
        let mut used = self.used.lock().unwrap();
        if lifecycle.is_closed() {
            bail!("транспорт расширения закрыт");
        }
        let headroom_count = headroom_count.min(self.count / 8);
        let headroom_bytes = headroom_bytes.min(self.bytes / 8);
        if used.count >= self.count.saturating_sub(headroom_count)
            || bytes
                > self
                    .bytes
                    .saturating_sub(headroom_bytes)
                    .saturating_sub(used.bytes)
        {
            return Err(Busy.into());
        }
        used.count += 1;
        used.bytes += bytes;
        Ok(Permit {
            budget: self.clone(),
            bytes,
        })
    }

    /// Stdout can block without losing messages. The budget mutex pairs the
    /// condition check with the wake after a transport publishes termination.
    pub(super) fn reserve(self: &Arc<Self>, bytes: usize, lifecycle: &Lifecycle) -> Result<Permit> {
        if bytes > self.bytes || self.count == 0 {
            bail!("сообщение превышает бюджет транспорта расширений");
        }
        let mut used = self.used.lock().unwrap();
        while !lifecycle.is_closed() && !self.fits(&used, bytes) {
            #[cfg(test)]
            {
                used.waiters += 1;
            }
            used = self.available.wait(used).unwrap();
            #[cfg(test)]
            {
                used.waiters -= 1;
            }
        }
        if lifecycle.is_closed() {
            bail!("транспорт расширения закрыт");
        }
        used.count += 1;
        used.bytes += bytes;
        Ok(Permit {
            budget: self.clone(),
            bytes,
        })
    }

    pub(super) fn wake_stopped(&self) {
        // Termination is already visible. Take the same lock as reserve so
        // a waiter cannot miss the wake between its check and wait.
        let _used = self.used.lock().unwrap();
        self.available.notify_all();
    }

    #[cfg(test)]
    pub(super) fn usage(&self) -> (usize, usize) {
        let used = self.used.lock().unwrap();
        (used.count, used.bytes)
    }

    #[cfg(test)]
    pub(super) fn waiters(&self) -> usize {
        self.used.lock().unwrap().waiters
    }
}

pub(super) struct Permit {
    budget: Arc<Budget>,
    bytes: usize,
}

impl Permit {
    pub(super) fn shrink(&mut self, bytes: usize) {
        assert!(bytes <= self.bytes);
        let mut used = self.budget.used.lock().unwrap();
        used.bytes -= self.bytes - bytes;
        self.bytes = bytes;
        self.budget.available.notify_all();
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut used = self.budget.used.lock().unwrap();
        used.count -= 1;
        used.bytes -= self.bytes;
        self.budget.available.notify_all();
    }
}
