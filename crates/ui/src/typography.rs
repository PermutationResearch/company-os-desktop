//! Device-local code typography.
//!
//! Source, terminal, and diff text have different jobs. A font that is lovely
//! for reading a patch can be a poor terminal grid font, so the preferences are
//! deliberately independent and applied only to the native renderer.

use std::path::{Path, PathBuf};

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use crate::settings::UiSettings;
use crate::theme::Theme;

/// A curated set of well-known monospace families. Missing families fall back
/// through GPUI/the platform text system; selecting one never makes a document
/// unreadable on another machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CodeFontFamily {
    /// The bundled/default design family used by Company OS.
    #[default]
    GeistMono,
    SystemMono,
    Menlo,
    JetBrainsMono,
    FiraCode,
    CascadiaMono,
}

impl CodeFontFamily {
    pub const ALL: [Self; 6] = [
        Self::GeistMono,
        Self::SystemMono,
        Self::Menlo,
        Self::JetBrainsMono,
        Self::FiraCode,
        Self::CascadiaMono,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::GeistMono => "Geist Mono",
            Self::SystemMono => "System mono",
            Self::Menlo => "Menlo",
            Self::JetBrainsMono => "JetBrains Mono",
            Self::FiraCode => "Fira Code",
            Self::CascadiaMono => "Cascadia Mono",
        }
    }

    pub fn family(self) -> &'static str {
        match self {
            Self::GeistMono => "Geist Mono",
            Self::SystemMono => system_mono(),
            Self::Menlo => "Menlo",
            Self::JetBrainsMono => "JetBrains Mono",
            Self::FiraCode => "Fira Code",
            Self::CascadiaMono => "Cascadia Mono",
        }
    }
}

fn system_mono() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Cascadia Mono"
    } else {
        "DejaVu Sans Mono"
    }
}

/// The three separately rendered code surfaces. Kept value-like so a settings
/// write is small and an appearance switch can apply it without IO.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CodeFontPreferences {
    pub source: CodeFontFamily,
    pub terminal: CodeFontFamily,
    pub diff: CodeFontFamily,
}

impl Default for CodeFontPreferences {
    fn default() -> Self {
        Self {
            source: CodeFontFamily::GeistMono,
            terminal: CodeFontFamily::GeistMono,
            diff: CodeFontFamily::GeistMono,
        }
    }
}

/// Which renderer a preference is for. This is not serialized; JSON stores
/// named fields above so future additions remain backwards compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSurface {
    Source,
    Terminal,
    Diff,
}

impl CodeSurface {
    pub const ALL: [Self; 3] = [Self::Source, Self::Terminal, Self::Diff];

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Source & Markdown code",
            Self::Terminal => "Terminal",
            Self::Diff => "Git diffs",
        }
    }

    pub fn helper(self) -> &'static str {
        match self {
            Self::Source => "Code blocks and source previews.",
            Self::Terminal => "PTY grid, prompts, and command output.",
            Self::Diff => "Changed files, hunks, and commit diffs.",
        }
    }

    pub fn get(self, preferences: CodeFontPreferences) -> CodeFontFamily {
        match self {
            Self::Source => preferences.source,
            Self::Terminal => preferences.terminal,
            Self::Diff => preferences.diff,
        }
    }

    fn set(self, preferences: &mut CodeFontPreferences, family: CodeFontFamily) {
        match self {
            Self::Source => preferences.source = family,
            Self::Terminal => preferences.terminal = family,
            Self::Diff => preferences.diff = family,
        }
    }
}

/// Global ownership is intentional: appearance changes rebuild [`Theme`], and
/// the rebuilt theme needs the same in-memory selection rather than reading a
/// possibly concurrently updated settings file.
pub struct TypographyState {
    pub fonts: CodeFontPreferences,
    data_dir: PathBuf,
}

impl Global for TypographyState {}

/// Install before the first window opens. Reinstalling the current palette is
/// cheap here and means no first-frame flash back to the default mono family.
pub fn init(fonts: CodeFontPreferences, data_dir: impl Into<PathBuf>, cx: &mut App) {
    cx.set_global(TypographyState {
        fonts,
        data_dir: data_dir.into(),
    });
    let appearance = Theme::of(cx).appearance;
    Theme::install(appearance, cx);
}

pub fn preferences(cx: &App) -> CodeFontPreferences {
    cx.try_global::<TypographyState>()
        .map(|state| state.fonts)
        .unwrap_or_default()
}

/// Persist a code-surface choice and repaint every active window immediately.
/// The read-modify-write merge protects a setting made seconds before a debounced
/// shell-layout write flushes.
pub fn set(surface: CodeSurface, family: CodeFontFamily, cx: &mut App) {
    let Some(state) = cx.try_global::<TypographyState>() else {
        return;
    };
    if surface.get(state.fonts) == family {
        return;
    }
    let state = cx.global_mut::<TypographyState>();
    surface.set(&mut state.fonts, family);
    let fonts = state.fonts;
    let data_dir = state.data_dir.clone();
    if let Err(error) = persist(fonts, &data_dir) {
        tracing::warn!(error = %error, "could not persist code font preferences");
    }
    let appearance = Theme::of(cx).appearance;
    Theme::install(appearance, cx);
    cx.refresh_windows();
}

fn persist(fonts: CodeFontPreferences, data_dir: &Path) -> std::io::Result<()> {
    UiSettings::update(data_dir, |settings| settings.code_fonts = fonts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surfaces_are_independent() {
        let mut preferences = CodeFontPreferences::default();
        CodeSurface::Terminal.set(&mut preferences, CodeFontFamily::FiraCode);
        assert_eq!(preferences.terminal, CodeFontFamily::FiraCode);
        assert_eq!(preferences.source, CodeFontFamily::GeistMono);
        assert_eq!(preferences.diff, CodeFontFamily::GeistMono);
    }

    #[test]
    fn every_choice_has_a_renderer_family() {
        for family in CodeFontFamily::ALL {
            assert!(!family.label().is_empty());
            assert!(!family.family().is_empty());
        }
    }
}
