//! Identical turn fields and formatting on desktop and phone. No view state,
//! fallback to the active model or accumulation across turns belongs here.
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Stable serialized identifiers; the switch and its position are independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnField {
    Time,
    Tps,
    Model,
    Cache,
    Input,
    Output,
}

impl TurnField {
    pub const DEFAULT: [Self; 6] = [
        Self::Time,
        Self::Tps,
        Self::Model,
        Self::Cache,
        Self::Input,
        Self::Output,
    ];
}

fn next_field(text: &mut String) -> &mut String {
    if !text.is_empty() {
        text.push_str("  ·  ");
    }
    text
}

fn push_speed(text: &mut String, rate: f64) {
    let text = next_field(text);
    if rate > 0. && rate < 0.05 {
        text.push_str("<0,1 TPS");
    } else {
        let start = text.len();
        write!(text, "{rate:.1} TPS").unwrap();
        if let Some(dot) = text[start..].find('.') {
            text.replace_range(start + dot..start + dot + 1, ",");
        }
    }
}

/// No unit spacing or prefix here: the same value also appears on a compact badge.
pub fn cache_hit_percent(hit: u64, input: u64) -> Option<impl std::fmt::Display> {
    if input == 0 || hit > input {
        return None;
    }
    let tenths = (u128::from(hit) * 1000 + u128::from(input) / 2) / u128::from(input);
    Some(std::fmt::from_fn(move |out| match tenths {
        0 if hit != 0 => out.write_str("<0,1"),
        1000 if hit < input => out.write_str(">99,9"),
        n if n % 10 == 0 => write!(out, "{}", n / 10),
        n => write!(out, "{},{}", n / 10, n % 10),
    }))
}

impl TurnField {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Time => "Дата и время ответа",
            Self::Model => "Модель ответа",
            Self::Tps => "Средняя скорость (TPS)",
            Self::Cache => "Cache hit",
            Self::Input => "Входные токены",
            Self::Output => "Выходные токены",
        }
    }
}

pub(crate) struct Caption {
    pub time: Option<String>,
    pub tps: Option<f64>,
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
}

impl Caption {
    // Desktop may have several routes. Mobile receives a bounded, already
    // disambiguated label. Don't split a model name on a display separator.
    pub fn render(
        self,
        order: [TurnField; 6],
        enabled: impl Fn(TurnField) -> bool,
        models: impl Fn(&mut dyn FnMut(&str)),
    ) -> (String, bool) {
        let mut text = String::new();
        let mut rate_shown = false;
        for field in order {
            if !enabled(field) {
                continue;
            }
            match field {
                TurnField::Time => {
                    if let Some(t) = self.time.as_deref().filter(|t| !t.is_empty()) {
                        next_field(&mut text).push_str(t);
                    }
                }
                TurnField::Tps => {
                    if let Some(rate) = self.tps {
                        push_speed(&mut text, rate);
                        rate_shown = true;
                    }
                }
                TurnField::Model => models(&mut |label| {
                    if !label.is_empty() {
                        next_field(&mut text).push_str(label);
                    }
                }),
                TurnField::Cache => {
                    if let Some((hit, total)) = self.cached.zip(self.input)
                        && let Some(percent) = cache_hit_percent(hit, total)
                    {
                        write!(next_field(&mut text), "Cache hit {percent} %").unwrap();
                    }
                }
                TurnField::Input => {
                    if let Some(n) = self.input {
                        write!(next_field(&mut text), "Вход {n}").unwrap();
                    }
                }
                TurnField::Output => {
                    if let Some(n) = self.output {
                        write!(next_field(&mut text), "Выход {n}").unwrap();
                    }
                }
            }
        }
        (text, rate_shown)
    }
}
