//! Placement shared by package declarations and saved user overrides.

use serde::{Deserialize, Serialize};

/// Places for extension widgets in the composer, the top bar and the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgePlace {
    ComposerStart,
    ComposerEnd,
    ComposerControlsStart,
    ComposerControlsEnd,
    HeaderStart,
    HeaderEnd,
    RailStart,
    RailEnd,
    Hidden,
}

impl BadgePlace {
    /// Every place where icons are drawn.
    pub const SHOWN: [BadgePlace; 8] = [
        BadgePlace::ComposerStart,
        BadgePlace::ComposerEnd,
        BadgePlace::ComposerControlsStart,
        BadgePlace::ComposerControlsEnd,
        BadgePlace::HeaderStart,
        BadgePlace::HeaderEnd,
        BadgePlace::RailStart,
        BadgePlace::RailEnd,
    ];

    pub fn is_composer(self) -> bool {
        matches!(self, Self::ComposerStart | Self::ComposerEnd) || self.is_composer_controls()
    }

    pub fn is_composer_controls(self) -> bool {
        matches!(
            self,
            Self::ComposerControlsStart | Self::ComposerControlsEnd
        )
    }

    /// Icons here stand in a column, so only narrow ones fit.
    pub fn is_rail(self) -> bool {
        matches!(self, BadgePlace::RailStart | BadgePlace::RailEnd)
    }
}

#[cfg(test)]
mod tests {
    use super::BadgePlace;

    #[test]
    fn badge_place_keeps_public_names_visible_order_and_rails() {
        let places = BadgePlace::SHOWN.into_iter().chain([BadgePlace::Hidden]);
        for (place, (name, is_rail)) in places.zip([
            ("composer_start", false),
            ("composer_end", false),
            ("composer_controls_start", false),
            ("composer_controls_end", false),
            ("header_start", false),
            ("header_end", false),
            ("rail_start", true),
            ("rail_end", true),
            ("hidden", false),
        ]) {
            let serialized = serde_json::to_value(place).unwrap();
            assert_eq!(serialized.as_str(), Some(name));
            assert_eq!(
                serde_json::from_value::<BadgePlace>(serialized).unwrap(),
                place
            );
            assert_eq!(place.is_rail(), is_rail);
        }
    }
}
