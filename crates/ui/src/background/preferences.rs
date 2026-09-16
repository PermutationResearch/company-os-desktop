//! Device-local background preferences. Upload paths never point at the source.

use serde::{Deserialize, Serialize};

use super::catalog::{DEFAULT_PRESET_ID, find_preset};

pub const PLAIN_BACKGROUND_ID: &str = "plain";
pub const CUSTOM_BACKGROUND_ID: &str = "custom";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomImage {
    /// Content-derived basename inside the app's managed backgrounds directory.
    pub file_name: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BackgroundSettings {
    pub selected: String,
    /// Retained while a preset is selected, so the user's upload remains available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom: Option<CustomImage>,
    /// When enabled, a preset with a paired light/dark variant follows the
    /// current Company OS appearance. The selected preset remains the user's
    /// scene choice; only its visual variant changes.
    pub adaptive: bool,
    /// User-selected artwork visibility. `None` keeps the automatic veil that
    /// preserves the existing appearance for settings files written before the
    /// opacity control existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
}

impl Default for BackgroundSettings {
    fn default() -> Self {
        Self {
            selected: DEFAULT_PRESET_ID.to_owned(),
            custom: None,
            adaptive: false,
            opacity: None,
        }
    }
}

impl BackgroundSettings {
    /// Heal obsolete IDs without dropping a retained upload. Its bytes are
    /// validated separately by storage before the UI displays it.
    pub fn normalize(&mut self) {
        let valid = find_preset(&self.selected).is_some()
            || self.selected == PLAIN_BACKGROUND_ID
            || (self.selected == CUSTOM_BACKGROUND_ID && self.custom.is_some());
        if !valid {
            self.selected = DEFAULT_PRESET_ID.to_owned();
        }
        self.opacity = self
            .opacity
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_settings_without_background_fields_keep_the_original_artwork() {
        let settings: BackgroundSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings, BackgroundSettings::default());
        assert_eq!(settings.selected, DEFAULT_PRESET_ID);
    }

    #[test]
    fn preset_selection_retains_uploaded_image_across_serialization() {
        let settings = BackgroundSettings {
            selected: "quiet-evening".to_owned(),
            custom: Some(CustomImage {
                file_name: format!("{}.png", "a".repeat(64)),
                label: "My wallpaper".to_owned(),
            }),
            ..BackgroundSettings::default()
        };
        let encoded = serde_json::to_string(&settings).unwrap();
        let mut restored: BackgroundSettings = serde_json::from_str(&encoded).unwrap();
        restored.normalize();
        assert_eq!(
            restored, settings,
            "switching to a preset must retain the upload"
        );
    }

    #[test]
    fn unknown_preset_falls_back_without_losing_the_upload() {
        let mut settings: BackgroundSettings = serde_json::from_value(serde_json::json!({
            "selected": "retired-preset",
            "custom": { "fileName": "saved.png", "label": "My wallpaper" }
        }))
        .unwrap();
        settings.normalize();
        assert_eq!(settings.selected, DEFAULT_PRESET_ID);
        assert_eq!(settings.custom.unwrap().label, "My wallpaper");
    }

    #[test]
    fn custom_selection_without_a_saved_image_falls_back() {
        let mut settings: BackgroundSettings =
            serde_json::from_str(r#"{"selected":"custom"}"#).unwrap();
        settings.normalize();
        assert_eq!(settings.selected, DEFAULT_PRESET_ID);
    }

    #[test]
    fn plain_background_is_a_persistent_choice() {
        let mut settings: BackgroundSettings =
            serde_json::from_str(r#"{"selected":"plain"}"#).unwrap();
        settings.normalize();
        assert_eq!(settings.selected, PLAIN_BACKGROUND_ID);
    }

    #[test]
    fn adaptive_and_opacity_are_backward_compatible() {
        let settings: BackgroundSettings =
            serde_json::from_str(r#"{"selected":"focus","adaptive":true,"opacity":0.62}"#).unwrap();
        assert!(settings.adaptive);
        assert_eq!(settings.opacity, Some(0.62));
    }

    #[test]
    fn opacity_is_healed_into_the_supported_range() {
        let mut settings: BackgroundSettings = serde_json::from_str(r#"{"opacity":1.7}"#).unwrap();
        settings.normalize();
        assert_eq!(settings.opacity, Some(1.0));

        let mut settings: BackgroundSettings = serde_json::from_str(r#"{"opacity":-0.4}"#).unwrap();
        settings.normalize();
        assert_eq!(settings.opacity, Some(0.0));
    }
}
