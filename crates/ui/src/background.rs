//! Device-local chat artwork. Images are cached; rendering never reads files.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use gpui::{App, Global, Image, ImageFormat, Task};

use crate::settings::UiSettings;

pub mod catalog;
pub mod preferences;
pub mod storage;

use preferences::{BackgroundSettings, CustomImage};

struct BackgroundState {
    settings: BackgroundSettings,
    custom_image: Option<Arc<Image>>,
    data_dir: PathBuf,
    error: Option<String>,
    load_task: Option<Task<()>>,
}

impl Global for BackgroundState {}

pub fn init(mut settings: BackgroundSettings, data_dir: PathBuf, cx: &mut App) {
    settings.normalize();
    let custom = settings.custom.clone();
    cx.set_global(BackgroundState {
        settings,
        custom_image: None,
        data_dir: data_dir.clone(),
        error: None,
        load_task: None,
    });
    if let Some(custom) = custom {
        let read = cx
            .background_executor()
            .spawn(async move { storage::load_custom(&custom, &data_dir) });
        let task = cx.spawn(async move |cx| {
            let result = read.await;
            cx.update(|cx| {
                let state = cx.global_mut::<BackgroundState>();
                match result {
                    Ok(loaded) => state.custom_image = Some(gpui_image(loaded)),
                    Err(error) => state.error = Some(error),
                }
                cx.refresh_windows();
            });
        });
        cx.global_mut::<BackgroundState>().load_task = Some(task);
    }
}

pub fn settings(cx: &App) -> BackgroundSettings {
    cx.try_global::<BackgroundState>()
        .map(|state| state.settings.clone())
        .unwrap_or_default()
}

pub fn data_dir(cx: &App) -> Option<PathBuf> {
    cx.try_global::<BackgroundState>()
        .map(|state| state.data_dir.clone())
}

pub fn load_error(cx: &App) -> Option<String> {
    cx.try_global::<BackgroundState>()
        .and_then(|state| state.error.clone())
}

pub fn select(selected: &str, cx: &mut App) -> Result<(), String> {
    let mut next = settings(cx);
    if selected == "adaptive" {
        next.adaptive = true;
        persist(&next, cx)?;
        cx.global_mut::<BackgroundState>().settings = next;
        cx.refresh_windows();
        return Ok(());
    }
    if selected == "custom" && custom_image(cx).is_none() {
        return Err("Upload an image to use your own background.".into());
    }
    if !matches!(selected, "plain" | "custom") && catalog::find_preset(selected).is_none() {
        return Err("That background is unavailable. Choose another image.".into());
    }
    next.selected = selected.to_string();
    next.adaptive = false;
    persist(&next, cx)?;
    cx.global_mut::<BackgroundState>().settings = next;
    cx.refresh_windows();
    Ok(())
}

pub fn use_upload(
    custom: CustomImage,
    loaded: storage::LoadedImage,
    cx: &mut App,
) -> Result<(), String> {
    let mut next = settings(cx);
    next.selected = "custom".into();
    next.adaptive = false;
    next.custom = Some(custom);
    persist(&next, cx)?;
    let image = gpui_image(loaded);
    if let Some(previous) = custom_image(cx)
        && previous.id() != image.id()
    {
        // GPUI retains decoded assets and atlas tiles beyond their Arc owners.
        // Trying another personal photo must release the replaced upload.
        gpui::ImageSource::Image(previous).evict(None, cx);
    }
    let state = cx.global_mut::<BackgroundState>();
    // A just-finished startup read must not replace a newer upload.
    state.load_task = None;
    state.settings = next;
    state.custom_image = Some(image);
    state.error = None;
    cx.refresh_windows();
    Ok(())
}

fn persist(settings: &BackgroundSettings, cx: &App) -> Result<(), String> {
    let dir = data_dir(cx).ok_or("Background settings are not ready yet.")?;
    UiSettings::update(&dir, |current| current.chat_background = settings.clone()).map_err(|_| {
        "Could not save this background. Check available disk space and try again.".into()
    })
}

fn gpui_image(loaded: storage::LoadedImage) -> Arc<Image> {
    let format = match loaded.format {
        storage::ImageFormat::Png => ImageFormat::Png,
        storage::ImageFormat::Jpeg => ImageFormat::Jpeg,
        storage::ImageFormat::Webp => ImageFormat::Webp,
        storage::ImageFormat::Gif => ImageFormat::Gif,
    };
    Arc::new(Image::from_bytes(format, loaded.bytes))
}

pub fn preset_image(id: &str) -> Option<Arc<Image>> {
    static IMAGES: OnceLock<Vec<OnceLock<Arc<Image>>>> = OnceLock::new();
    let index = catalog::PRESETS.iter().position(|preset| preset.id == id)?;
    let preset = &catalog::PRESETS[index];
    let format = match preset.image_format()? {
        catalog::PresetImageFormat::Png => ImageFormat::Png,
        catalog::PresetImageFormat::Gif => ImageFormat::Gif,
    };
    let images = IMAGES.get_or_init(|| catalog::PRESETS.iter().map(|_| OnceLock::new()).collect());
    Some(
        images[index]
            .get_or_init(|| Arc::new(Image::from_bytes(format, preset.bytes.to_vec())))
            .clone(),
    )
}

pub fn custom_image(cx: &App) -> Option<Arc<Image>> {
    cx.try_global::<BackgroundState>()
        .and_then(|state| state.custom_image.clone())
}

pub fn current_image(cx: &App) -> Option<Arc<Image>> {
    let background_settings = settings(cx);
    let selected = background_settings.selected;
    let selected_id = if background_settings.adaptive {
        catalog::adaptive_peer(&selected, crate::theme::current_appearance())
            .unwrap_or(selected.as_str())
    } else {
        selected.as_str()
    };
    match selected_id {
        "plain" => None,
        "custom" => custom_image(cx),
        id => preset_image(id).or_else(|| preset_image(catalog::DEFAULT_PRESET_ID)),
    }
}

/// The automatic artwork visibility preserves the treatment shipped before the
/// opacity control existed. It is deliberately expressed as artwork visibility;
/// [`overlay_opacity`] converts it into the veil painted over the image.
fn automatic_artwork_opacity(theme: &crate::theme::Theme, selected: &str) -> f32 {
    if !theme.appearance.is_dark() {
        0.09
    } else if selected == "custom" {
        0.14
    } else {
        0.62
    }
}

/// The user-facing artwork visibility, in the range `0.0..=1.0`.
pub fn artwork_opacity(theme: &crate::theme::Theme, cx: &App) -> f32 {
    let background_settings = settings(cx);
    background_settings
        .opacity
        .unwrap_or_else(|| automatic_artwork_opacity(theme, &background_settings.selected))
        .clamp(0.0, 1.0)
}

/// Personal photos may be entirely white. Keep a sufficient veil for the
/// chat's foreground text while retaining the lighter treatment of dark presets.
pub fn overlay_opacity(theme: &crate::theme::Theme, cx: &App) -> f32 {
    1.0 - artwork_opacity(theme, cx)
}

pub fn set_opacity(opacity: f32, cx: &mut App) -> Result<(), String> {
    let mut next = settings(cx);
    next.opacity = Some(opacity.clamp(0.0, 1.0));
    persist(&next, cx)?;
    cx.global_mut::<BackgroundState>().settings = next;
    cx.refresh_windows();
    Ok(())
}

pub fn reset_opacity(cx: &mut App) -> Result<(), String> {
    let mut next = settings(cx);
    next.opacity = None;
    persist(&next, cx)?;
    cx.global_mut::<BackgroundState>().settings = next;
    cx.refresh_windows();
    Ok(())
}
