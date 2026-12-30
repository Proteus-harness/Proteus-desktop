//! Policy for the model-free pieces of chat feedback. No wall-clock timestamps
//! are exchanged between machines: a host observes a duration, then ticks locally.
use std::time::Duration;

pub const MODEL_WAIT: &str = "Ожидаю модель…";
pub const THINKING: &str = "Думаю";
pub const RECONNECTING: &str = "Переподключение…";
pub const COPIED: &str = "Скопировано";

pub const SHOWN: Duration = Duration::from_secs(4);
const PER_CHAR: Duration = Duration::from_millis(40);
pub const LONGEST: Duration = Duration::from_secs(12);

/// For user actions only. A connection problem or uncertain send never expires.
pub fn notice_duration(text: &str) -> Duration {
    const SATURATED_CHARS: usize =
        (LONGEST.as_millis() - SHOWN.as_millis()).div_ceil(PER_CHAR.as_millis()) as usize;
    if text.len() >= 4 * SATURATED_CHARS {
        return LONGEST;
    }
    (SHOWN + PER_CHAR * text.chars().count() as u32).min(LONGEST)
}

pub const SHOW_AFTER: Duration = Duration::from_secs(3);

/// A compact tool group's run clock is visible immediately. Model and command
/// clocks stay quiet for short operations. A late frame skips missed seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    Run,
    Delayed,
}

impl Clock {
    pub fn visible(self, age: Duration) -> bool {
        self == Self::Run || age >= SHOW_AFTER
    }

    pub fn next_update(self, age: Duration) -> Duration {
        if self.visible(age) {
            Duration::from_secs(age.as_secs().saturating_add(1))
        } else {
            SHOW_AFTER
        }
    }

    pub fn label(self, age: Duration) -> Option<String> {
        self.visible(age).then(|| format!("{} с", age.as_secs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_count_characters_and_cap_large_diagnostics() {
        assert_eq!(notice_duration(""), SHOWN);
        for glyph in ["x", "я", "文", "🌿"] {
            assert_eq!(notice_duration(glyph), SHOWN + PER_CHAR);
            assert_eq!(notice_duration(&glyph.repeat(200)), LONGEST);
            assert_eq!(notice_duration(&glyph.repeat(1000)), LONGEST);
        }
    }

    #[test]
    fn skip_short_waits_and_missed_ticks() {
        let before = SHOW_AFTER - Duration::from_nanos(1);
        assert_eq!(Clock::Delayed.label(before), None);
        assert_eq!(Clock::Delayed.next_update(before), SHOW_AFTER);
        assert_eq!(Clock::Delayed.label(SHOW_AFTER).as_deref(), Some("3 с"));
        assert_eq!(Clock::Run.label(Duration::ZERO).as_deref(), Some("0 с"));
        for clock in [Clock::Run, Clock::Delayed] {
            let age = Duration::from_millis(41_876);
            assert_eq!(clock.label(age).as_deref(), Some("41 с"));
            assert_eq!(clock.next_update(age), Duration::from_secs(42));
        }
    }
}
