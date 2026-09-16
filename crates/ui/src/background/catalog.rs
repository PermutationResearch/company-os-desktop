//! Exact, bundled artwork supplied for the chat-background picker.

pub const DEFAULT_PRESET_ID: &str = "chat-canvas";

#[derive(Debug)]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub mode: BackgroundMode,
    /// The matching scene in the other appearance, when one exists.
    pub peer: Option<&'static str>,
    pub bytes: &'static [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetImageFormat {
    Png,
    Gif,
}

impl Preset {
    pub fn image_format(&self) -> Option<PresetImageFormat> {
        if self.bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(PresetImageFormat::Png)
        } else if self.bytes.starts_with(b"GIF87a") || self.bytes.starts_with(b"GIF89a") {
            Some(PresetImageFormat::Gif)
        } else {
            None
        }
    }

    pub fn is_animated(&self) -> bool {
        self.image_format() == Some(PresetImageFormat::Gif)
    }
}

pub static PRESETS: &[Preset] = &[
    Preset {
        id: DEFAULT_PRESET_ID,
        label: "Original",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/chat-canvas.png"),
    },
    Preset {
        id: "dream-collage",
        label: "Dream collage",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/dream-collage.png"),
    },
    Preset {
        id: "cup-kiss",
        label: "Cup kiss",
        mode: BackgroundMode::Dark,
        peer: Some("cup-kiss-light"),
        bytes: include_bytes!("../../assets/backgrounds/cup-kiss.png"),
    },
    Preset {
        id: "pink-dream",
        label: "Pink dream",
        mode: BackgroundMode::Dark,
        peer: Some("pink-dream-light"),
        bytes: include_bytes!("../../assets/backgrounds/pink-dream.png"),
    },
    Preset {
        id: "arctic-crew",
        label: "Arctic crew",
        mode: BackgroundMode::Dark,
        peer: Some("arctic-crew-light"),
        bytes: include_bytes!("../../assets/backgrounds/arctic-crew.png"),
    },
    Preset {
        id: "cyan-operator",
        label: "Cyan operator",
        mode: BackgroundMode::Dark,
        peer: Some("cyan-operator-light"),
        bytes: include_bytes!("../../assets/backgrounds/cyan-operator.png"),
    },
    Preset {
        id: "fractured-eye",
        label: "Fractured eye",
        mode: BackgroundMode::Dark,
        peer: Some("fractured-eye-light"),
        bytes: include_bytes!("../../assets/backgrounds/fractured-eye.png"),
    },
    Preset {
        id: "quiet-cat",
        label: "Quiet cat",
        mode: BackgroundMode::Dark,
        peer: Some("quiet-cat-light"),
        bytes: include_bytes!("../../assets/backgrounds/quiet-cat.png"),
    },
    Preset {
        id: "night-thoughts",
        label: "Night thoughts",
        mode: BackgroundMode::Dark,
        peer: Some("night-thoughts-light"),
        bytes: include_bytes!("../../assets/backgrounds/night-thoughts.png"),
    },
    Preset {
        id: "headphone-daydream",
        label: "Headphone daydream",
        mode: BackgroundMode::Dark,
        peer: Some("headphone-daydream-light"),
        bytes: include_bytes!("../../assets/backgrounds/headphone-daydream.png"),
    },
    Preset {
        id: "pixel-dream",
        label: "Pixel dream",
        mode: BackgroundMode::Dark,
        peer: Some("pixel-dream-light"),
        bytes: include_bytes!("../../assets/backgrounds/pixel-dream.png"),
    },
    Preset {
        id: "cozy-break",
        label: "Cozy break",
        mode: BackgroundMode::Dark,
        peer: Some("cozy-break-light"),
        bytes: include_bytes!("../../assets/backgrounds/cozy-break.png"),
    },
    Preset {
        id: "focus",
        label: "Focus",
        mode: BackgroundMode::Dark,
        peer: Some("focus-light"),
        bytes: include_bytes!("../../assets/backgrounds/focus.png"),
    },
    Preset {
        id: "moonlit-ride",
        label: "Moonlit ride",
        mode: BackgroundMode::Dark,
        peer: Some("daylight-ride"),
        bytes: include_bytes!("../../assets/backgrounds/moonlit-ride.png"),
    },
    Preset {
        id: "night-district",
        label: "Night district",
        mode: BackgroundMode::Dark,
        peer: Some("city-legend-light"),
        bytes: include_bytes!("../../assets/backgrounds/night-district.png"),
    },
    Preset {
        id: "after-hours",
        label: "After hours",
        mode: BackgroundMode::Dark,
        peer: Some("cyberpunk-light"),
        bytes: include_bytes!("../../assets/backgrounds/after-hours.png"),
    },
    Preset {
        id: "night-shift",
        label: "Night shift",
        mode: BackgroundMode::Dark,
        peer: Some("city-studio"),
        bytes: include_bytes!("../../assets/backgrounds/night-shift.png"),
    },
    Preset {
        id: "circuit-crew",
        label: "Circuit crew",
        mode: BackgroundMode::Dark,
        peer: Some("circuit-crew-light"),
        bytes: include_bytes!("../../assets/backgrounds/circuit-crew.png"),
    },
    Preset {
        id: "quiet-evening",
        label: "Quiet evening",
        mode: BackgroundMode::Dark,
        peer: Some("soft-daylight"),
        bytes: include_bytes!("../../assets/backgrounds/quiet-evening.png"),
    },
    Preset {
        id: "late-session",
        label: "Late session",
        mode: BackgroundMode::Dark,
        peer: Some("studio-together"),
        bytes: include_bytes!("../../assets/backgrounds/late-session.png"),
    },
    Preset {
        id: "circuit-crew-dark",
        label: "Circuit crew dark",
        mode: BackgroundMode::Dark,
        peer: Some("circuit-crew-light"),
        bytes: include_bytes!("../../assets/backgrounds/circuit-crew-dark.png"),
    },
    Preset {
        id: "city-studio",
        label: "City studio",
        mode: BackgroundMode::Light,
        peer: Some("night-shift"),
        bytes: include_bytes!("../../assets/backgrounds/city-studio.png"),
    },
    Preset {
        id: "soft-daylight",
        label: "Soft daylight",
        mode: BackgroundMode::Light,
        peer: Some("quiet-evening"),
        bytes: include_bytes!("../../assets/backgrounds/soft-daylight.png"),
    },
    Preset {
        id: "studio-together",
        label: "Studio together",
        mode: BackgroundMode::Light,
        peer: Some("late-session"),
        bytes: include_bytes!("../../assets/backgrounds/studio-together.png"),
    },
    Preset {
        id: "circuit-crew-light",
        label: "Circuit crew light",
        mode: BackgroundMode::Light,
        peer: Some("circuit-crew"),
        bytes: include_bytes!("../../assets/backgrounds/circuit-crew-light.png"),
    },
    Preset {
        id: "cyberpunk-light",
        label: "Cyberpunk light",
        mode: BackgroundMode::Light,
        peer: Some("after-hours"),
        bytes: include_bytes!("../../assets/backgrounds/cyberpunk-light.png"),
    },
    Preset {
        id: "daylight-ride",
        label: "Daylight ride",
        mode: BackgroundMode::Light,
        peer: Some("moonlit-ride"),
        bytes: include_bytes!("../../assets/backgrounds/daylight-ride.png"),
    },
    Preset {
        id: "focus-light",
        label: "Focus light",
        mode: BackgroundMode::Light,
        peer: Some("focus"),
        bytes: include_bytes!("../../assets/backgrounds/focus-light.png"),
    },
    Preset {
        id: "city-legend-light",
        label: "City legend light",
        mode: BackgroundMode::Light,
        peer: Some("night-district"),
        bytes: include_bytes!("../../assets/backgrounds/city-legend-light.png"),
    },
    Preset {
        id: "cozy-break-light",
        label: "Cozy break light",
        mode: BackgroundMode::Light,
        peer: Some("cozy-break"),
        bytes: include_bytes!("../../assets/backgrounds/cozy-break-light.png"),
    },
    Preset {
        id: "crossfire-light",
        label: "Crossfire light",
        mode: BackgroundMode::Light,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/crossfire-light.png"),
    },
    Preset {
        id: "cup-kiss-light",
        label: "Cup kiss light",
        mode: BackgroundMode::Light,
        peer: Some("cup-kiss"),
        bytes: include_bytes!("../../assets/backgrounds/cup-kiss-light.png"),
    },
    Preset {
        id: "pink-dream-light",
        label: "Pink dream light",
        mode: BackgroundMode::Light,
        peer: Some("pink-dream"),
        bytes: include_bytes!("../../assets/backgrounds/pink-dream-light.png"),
    },
    Preset {
        id: "arctic-crew-light",
        label: "Arctic crew light",
        mode: BackgroundMode::Light,
        peer: Some("arctic-crew"),
        bytes: include_bytes!("../../assets/backgrounds/arctic-crew-light.png"),
    },
    Preset {
        id: "cyan-operator-light",
        label: "Cyan operator light",
        mode: BackgroundMode::Light,
        peer: Some("cyan-operator"),
        bytes: include_bytes!("../../assets/backgrounds/cyan-operator-light.png"),
    },
    Preset {
        id: "fractured-eye-light",
        label: "Fractured eye light",
        mode: BackgroundMode::Light,
        peer: Some("fractured-eye"),
        bytes: include_bytes!("../../assets/backgrounds/fractured-eye-light.png"),
    },
    Preset {
        id: "quiet-cat-light",
        label: "Quiet cat light",
        mode: BackgroundMode::Light,
        peer: Some("quiet-cat"),
        bytes: include_bytes!("../../assets/backgrounds/quiet-cat-light.png"),
    },
    Preset {
        id: "night-thoughts-light",
        label: "Night thoughts light",
        mode: BackgroundMode::Light,
        peer: Some("night-thoughts"),
        bytes: include_bytes!("../../assets/backgrounds/night-thoughts-light.png"),
    },
    Preset {
        id: "headphone-daydream-light",
        label: "Headphone daydream light",
        mode: BackgroundMode::Light,
        peer: Some("headphone-daydream"),
        bytes: include_bytes!("../../assets/backgrounds/headphone-daydream-light.png"),
    },
    Preset {
        id: "pixel-dream-light",
        label: "Pixel dream light",
        mode: BackgroundMode::Light,
        peer: Some("pixel-dream"),
        bytes: include_bytes!("../../assets/backgrounds/pixel-dream-light.png"),
    },
    Preset {
        id: "soft-dream-light",
        label: "Soft dream light",
        mode: BackgroundMode::Light,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/soft-dream-light.png"),
    },
    Preset {
        id: "wealth-cat",
        label: "Wealth cat",
        mode: BackgroundMode::Dark,
        peer: Some("wealth-cat-light"),
        bytes: include_bytes!("../../assets/backgrounds/wealth-cat.png"),
    },
    Preset {
        id: "wealth-cat-light",
        label: "Wealth cat light",
        mode: BackgroundMode::Light,
        peer: Some("wealth-cat"),
        bytes: include_bytes!("../../assets/backgrounds/wealth-cat-light.png"),
    },
    Preset {
        id: "violet-terminal-light",
        label: "Violet terminal light",
        mode: BackgroundMode::Light,
        peer: Some("violet-terminal"),
        bytes: include_bytes!("../../assets/backgrounds/violet-terminal-light.png"),
    },
    Preset {
        id: "violet-terminal",
        label: "Violet terminal",
        mode: BackgroundMode::Dark,
        peer: Some("violet-terminal-light"),
        bytes: include_bytes!("../../assets/backgrounds/violet-terminal.png"),
    },
    Preset {
        id: "violet-orbit",
        label: "Violet orbit",
        mode: BackgroundMode::Dark,
        peer: Some("violet-orbit-light"),
        bytes: include_bytes!("../../assets/backgrounds/violet-orbit.png"),
    },
    Preset {
        id: "violet-orbit-close",
        label: "Violet orbit close",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/violet-orbit-close.png"),
    },
    Preset {
        id: "violet-orbit-light",
        label: "Violet orbit light",
        mode: BackgroundMode::Light,
        peer: Some("violet-orbit"),
        bytes: include_bytes!("../../assets/backgrounds/violet-orbit-light.png"),
    },
    Preset {
        id: "glitch-guitarist",
        label: "Glitch guitarist",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/glitch-guitarist.gif"),
    },
    Preset {
        id: "glow-red-eyes",
        label: "Glow red eyes",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/glow-red-eyes.gif"),
    },
    Preset {
        id: "animation-glitch",
        label: "Animation glitch",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/animation-glitch.gif"),
    },
    Preset {
        id: "neon-sentinel",
        label: "Neon sentinel",
        mode: BackgroundMode::Dark,
        peer: None,
        bytes: include_bytes!("../../assets/backgrounds/neon-sentinel.gif"),
    },
];

pub fn find_preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.id == id)
}

/// Return a selected preset's matching variant for the requested appearance.
/// The selected variant is retained when it already matches, so callers only
/// need this helper when the current appearance differs from the selection.
pub fn adaptive_peer(id: &str, appearance: crate::theme::Appearance) -> Option<&'static str> {
    let preset = find_preset(id)?;
    let wants = if appearance.is_dark() {
        BackgroundMode::Dark
    } else {
        BackgroundMode::Light
    };
    if preset.mode == wants {
        return None;
    }
    preset
        .peer
        .filter(|peer_id| find_preset(peer_id).is_some_and(|peer| peer.mode == wants))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn adaptive_peers_exist_in_the_other_appearance() {
        for preset in PRESETS {
            let Some(peer_id) = preset.peer else {
                continue;
            };
            let peer = find_preset(peer_id).expect("adaptive peer must be in the catalog");
            assert_ne!(peer.mode, preset.mode);
        }
    }

    #[test]
    fn preset_ids_are_unique_and_assets_have_supported_formats() {
        let mut ids = HashSet::new();
        for preset in PRESETS {
            assert!(ids.insert(preset.id), "duplicate preset id: {}", preset.id);
            assert!(
                preset.image_format().is_some(),
                "unsupported preset image format: {}",
                preset.id
            );
        }
    }
}
