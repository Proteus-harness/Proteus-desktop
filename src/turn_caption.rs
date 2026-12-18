//! Identical turn fields and formatting on desktop and phone. No view state,
//! fallback to the active model or accumulation across turns belongs here.
use serde::{Deserialize, Serialize};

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

pub(crate) fn speed(rate: f64) -> String {
    if rate > 0. && rate < 0.05 {
        "<0,1 TPS".into()
    } else {
        format!("{rate:.1} TPS").replace('.', ",")
    }
}

pub(crate) fn cache_hit(hit: u64, input: u64) -> Option<String> {
    if input == 0 || hit > input {
        return None;
    }
    let tenths = (u128::from(hit) * 1000 + u128::from(input) / 2) / u128::from(input);
    Some(match tenths {
        0 if hit != 0 => "Cache hit <0,1 %".into(),
        1000 if hit < input => "Cache hit >99,9 %".into(),
        n if n % 10 == 0 => format!("Cache hit {} %", n / 10),
        n => format!("Cache hit {},{} %", n / 10, n % 10),
    })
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
        let mut add = |value: &str| {
            if !value.is_empty() {
                if !text.is_empty() {
                    text.push_str("  ·  ");
                }
                text.push_str(value);
            }
        };
        for field in order {
            if !enabled(field) {
                continue;
            }
            match field {
                TurnField::Time => {
                    if let Some(t) = self.time.as_deref() {
                        add(t);
                    }
                }
                TurnField::Tps => {
                    if let Some(rate) = self.tps {
                        add(&speed(rate));
                        rate_shown = true;
                    }
                }
                TurnField::Model => models(&mut add),
                TurnField::Cache => {
                    if let Some((hit, total)) = self.cached.zip(self.input)
                        && let Some(label) = cache_hit(hit, total)
                    {
                        add(&label);
                    }
                }
                TurnField::Input => {
                    if let Some(n) = self.input {
                        add(&format!("Вход {n}"));
                    }
                }
                TurnField::Output => {
                    if let Some(n) = self.output {
                        add(&format!("Выход {n}"));
                    }
                }
            }
        }
        (text, rate_shown)
    }
}
