//! Peaks are simultaneous readings, not sums of per-process high water marks.
//! Only the most recent reading and the two records can keep process rows alive.
use std::rc::Rc;

use chrono::{DateTime, Local};

use super::sample::{Group, Snapshot};

#[derive(Copy, Clone, Eq, PartialEq)]
pub(super) enum View {
    Live,
    Proteus,
    Total,
}

pub(super) struct Reading {
    pub at: DateTime<Local>,
    pub snapshot: Snapshot,
}

#[derive(Default)]
pub(super) struct Readings {
    current: Option<Rc<Reading>>,
    proteus: Option<Rc<Reading>>,
    total: Option<Rc<Reading>>,
}

impl Readings {
    pub fn record(&mut self, sample: Option<Reading>) {
        self.current = sample.map(Rc::new);
        let Some(next) = &self.current else { return };
        let update = |peak: &mut Option<Rc<Reading>>, view: View| {
            if peak.as_ref().is_none_or(|last| {
                let a = &last.snapshot;
                let b = &next.snapshot;
                // Prefer a complete reading on a tie. Otherwise keep the
                // timestamp and participants of the first record.
                (view.total_kib(b), !b.partial) > (view.total_kib(a), !a.partial)
            }) {
                *peak = Some(Rc::clone(next));
            }
        };
        update(&mut self.proteus, View::Proteus);
        update(&mut self.total, View::Total);
    }

    pub fn get(&self, view: View) -> Option<&Reading> {
        match view {
            View::Live => &self.current,
            View::Proteus => &self.proteus,
            View::Total => &self.total,
        }
        .as_deref()
    }
}

impl View {
    pub fn includes(self, group: Group) -> bool {
        self != Self::Proteus || group != Group::Command
    }

    pub fn total_kib(self, s: &Snapshot) -> u64 {
        if self == Self::Proteus {
            s.proteus_kib()
        } else {
            s.total_kib
        }
    }

    pub fn swap_kib(self, s: &Snapshot) -> u64 {
        if self == Self::Proteus {
            s.rows
                .iter()
                .filter(|r| self.includes(r.group))
                .map(|r| r.swap_kib)
                .sum()
        } else {
            s.swap_kib
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::chrome::memory::sample::Row;

    fn measurement(id: u32, app: u64, command: u64) -> Reading {
        let mut rows = vec![Row {
            pid: 1,
            agent_pid: None,
            group: Group::Desktop,
            name: "desktop".into(),
            pss_kib: app,
            swap_kib: 5,
        }];
        if command != 0 {
            rows.push(Row {
                pid: id,
                agent_pid: None,
                group: Group::Command,
                name: "cargo".into(),
                pss_kib: command,
                swap_kib: 17,
            });
        }
        Reading {
            at: DateTime::from_timestamp(id.into(), 0).unwrap().into(),
            snapshot: Snapshot {
                total_kib: app + command,
                commands_kib: command,
                swap_kib: rows.iter().map(|row| row.swap_kib).sum(),
                partial: false,
                rows,
            },
        }
    }

    #[test]
    fn peaks_keep_processes_that_have_exited_and_never_sum_different_ticks() {
        let mut readings = Readings::default();
        readings.record(Some(measurement(11, 100, 900)));
        assert!(Rc::ptr_eq(
            readings.current.as_ref().unwrap(),
            readings.total.as_ref().unwrap()
        ));
        assert!(Rc::ptr_eq(
            readings.proteus.as_ref().unwrap(),
            readings.total.as_ref().unwrap()
        ));
        readings.record(Some(measurement(12, 300, 200)));
        readings.record(Some(measurement(13, 270, 0)));
        assert_eq!(readings.get(View::Live).unwrap().snapshot.rows.len(), 1);
        let app = readings.get(View::Proteus).unwrap();
        assert_eq!(app.at.timestamp(), 12);
        assert_eq!(View::Proteus.total_kib(&app.snapshot), 300);
        assert_eq!(View::Proteus.swap_kib(&app.snapshot), 5);
        assert!(!View::Proteus.includes(Group::Command));
        let total = readings.get(View::Total).unwrap();
        assert_eq!(total.at.timestamp(), 11);
        assert_eq!(View::Total.total_kib(&total.snapshot), 1000);
        assert_eq!(View::Total.swap_kib(&total.snapshot), 22);
        assert_eq!(total.snapshot.rows[1].pid, 11);
        assert_eq!(total.snapshot.rows[1].pss_kib, 900);
    }

    #[test]
    fn failure_preserves_peaks_and_complete_data_wins_a_tie_once() {
        let mut readings = Readings::default();
        readings.record(None);
        assert!(readings.get(View::Total).is_none());
        let mut partial = measurement(41, 5, 6);
        partial.snapshot.partial = true;
        readings.record(Some(partial));
        assert!(readings.get(View::Proteus).unwrap().snapshot.partial);
        let obsolete = Rc::downgrade(readings.current.as_ref().unwrap());
        readings.record(Some(measurement(42, 5, 6)));
        assert!(obsolete.upgrade().is_none());
        readings.record(Some(measurement(43, 5, 6)));
        let previous = Rc::downgrade(readings.current.as_ref().unwrap());
        readings.record(None);
        assert!(previous.upgrade().is_none());
        assert!(readings.get(View::Live).is_none());
        for view in [View::Proteus, View::Total] {
            let reading = readings.get(view).unwrap();
            assert_eq!(reading.at.timestamp(), 42);
            assert!(!reading.snapshot.partial);
        }
    }
}
