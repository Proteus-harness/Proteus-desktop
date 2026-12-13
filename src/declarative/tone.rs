//! Semantic and literal colors in extension widget declarations.

use anyhow::Result;
use serde::Deserialize;

/// Parses `#rrggbb` into `0xrrggbb`.
pub fn hex_color(color: &str) -> Option<u32> {
    let hex = color.strip_prefix('#')?;
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Default,
    Muted,
    Accent,
    Success,
    Warning,
    Danger,
    /// `#rrggbb` from the process.
    Color(u32),
}

impl<'de> Deserialize<'de> for Tone {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ToneVisitor;

        impl serde::de::Visitor<'_> for ToneVisitor {
            type Value = Result<Tone, String>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string")
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Self::Value, E> {
                Ok(match name {
                    "default" => Ok(Tone::Default),
                    "muted" => Ok(Tone::Muted),
                    "accent" => Ok(Tone::Accent),
                    "success" => Ok(Tone::Success),
                    "warning" => Ok(Tone::Warning),
                    "danger" => Ok(Tone::Danger),
                    color => hex_color(color).map(Tone::Color).ok_or_else(|| {
                        format!("tone {color:?} is neither a tone name nor #rrggbb")
                    }),
                })
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                let name = std::str::from_utf8(bytes)
                    .map_err(|_| E::invalid_value(serde::de::Unexpected::Bytes(bytes), &self))?;
                self.visit_str(name)
            }
        }

        // As before, a malformed tone is reported after reading the string.
        deserializer
            .deserialize_str(ToneVisitor)?
            .map_err(serde::de::Error::custom)
    }
}
