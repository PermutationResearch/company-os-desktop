//! Browser state shared by the chrome and platform host. No native handles.
use std::net::IpAddr;

/// NSEvent supplies characters, while GPUI bindings name non-printing keys.
/// Shift+Tab can arrive as NSBackTabCharacter rather than a literal tab.
#[cfg(any(target_os = "macos", test))]
pub(super) fn native_shortcut_key(characters: &str) -> &str {
    match characters {
        "\t" | "\u{19}" => "tab",
        other => other,
    }
}

#[cfg(test)]
mod native_shortcut_tests {
    use super::*;

    #[test]
    fn native_tabs_match_the_configured_navigation_keystrokes() {
        for (characters, modifiers, binding) in [
            ("\t", "ctrl-", "ctrl-tab"),
            ("\t", "ctrl-shift-", "ctrl-shift-tab"),
            ("\u{19}", "ctrl-shift-", "ctrl-shift-tab"),
            ("\t", "alt-", "alt-tab"),
            ("l", "cmd-", "cmd-l"),
        ] {
            let native = format!("{modifiers}{}", native_shortcut_key(characters));
            assert_eq!(
                gpui::Keystroke::parse(&native).unwrap(),
                gpui::Keystroke::parse(binding).unwrap(),
            );
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct PageState {
    pub url: Option<String>,
    pub title: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub error: Option<String>,
}

impl PageState {
    pub fn label(&self) -> String {
        if !self.title.trim().is_empty() {
            self.title.clone()
        } else {
            self.url
                .as_deref()
                .and_then(|s| url::Url::parse(s).ok())
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_else(|| "Browser".into())
        }
    }
}

pub fn loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost" || host.ends_with(".localhost"),
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

pub fn normalize_address(input: &str) -> Result<String, &'static str> {
    let text = input.trim();
    if text.is_empty() {
        return Err("Enter a website or localhost address.");
    }
    if text.chars().any(|c| c.is_control()) {
        return Err("This address contains invalid characters.");
    }
    // A bare host:port looks like a URI scheme to a URL parser. Only accept
    // that ambiguity when the suffix is an actual numeric port.
    let authority = text.split(['/', '?', '#']).next().unwrap_or(text);
    let host_port = authority
        .rsplit_once(':')
        .is_some_and(|(_, port)| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
    let explicit =
        text.contains("://") || (text.contains(':') && !host_port && !text.starts_with('['));
    let mut parsed = url::Url::parse(&if explicit {
        text.to_owned()
    } else {
        format!("https://{text}")
    })
    .map_err(|_| "Enter a valid website or localhost address.")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Only http and https addresses are supported.");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Use an address without an embedded username or password.");
    }
    if !explicit && loopback(&parsed) {
        let _ = parsed.set_scheme("http");
    }
    Ok(parsed.into())
}

/// Chat links require an explicit web authority; never infer a scheme or
/// silently strip controls, credentials, malformed escapes or backslashes.
pub fn transcript_address(input: &str) -> Result<String, &'static str> {
    let lower = input.to_ascii_lowercase();
    let authority = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or("Only explicit http and https links are supported.")?;
    if input.chars().any(|c| c.is_control() || c.is_whitespace())
        || input.contains('\\')
        || authority.is_empty()
        || authority.starts_with(['/', '?', '#'])
    {
        return Err("This link contains an invalid address.");
    }
    for (i, byte) in input.bytes().enumerate() {
        if byte == b'%'
            && !input
                .as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        {
            return Err("This link contains an invalid escape.");
        }
    }
    normalize_address(input)
}

pub fn allowed_navigation(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

/// Navigation policy for app-owned inline HTML visualizations. The host page
/// is loaded as `about:blank` and its only child is a `srcdoc` iframe; every
/// other navigation (web, file, data, blob, custom schemes) is cancelled so a
/// generated document cannot leave its sandbox through the native view.
pub fn allowed_inline_navigation(address: &str, main_frame: bool) -> bool {
    match address {
        "about:blank" => true,
        "about:srcdoc" => !main_frame,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presentation {
    #[default]
    Hidden,
    Live,
    /// Keep rendering while GPUI owns drag input.
    Passthrough,
}

pub fn presentation(active: bool, dragging: bool) -> Presentation {
    if !active {
        Presentation::Hidden
    } else if dragging {
        Presentation::Passthrough
    } else {
        Presentation::Live
    }
}

/// Fade lengths for a clipped native surface, as fractions of its visible
/// height, `(top, bottom)`. Only an edge the clip actually cut fades; an edge
/// the surface's own bounds end on stays crisp. `fade` is in points.
pub fn edge_fade_fractions(bounds: (f32, f32), visible: (f32, f32), fade: f32) -> (f64, f64) {
    let (top, bottom) = visible;
    let height = bottom - top;
    if fade <= 0.0 || height <= 0.0 {
        return (0.0, 0.0);
    }
    let cut = |inside: bool| {
        if inside {
            fade.min(height / 2.0) / height
        } else {
            0.0
        }
    };
    (
        f64::from(cut(top > bounds.0 + 0.5)),
        f64::from(cut(bottom < bounds.1 - 0.5)),
    )
}

/// The vertical span `(top, bottom)` a native surface may show: its own clip
/// `clip`, further limited by the window chrome — `top_band` below the
/// window's top edge and `bottom_band` above its bottom edge (`window_height`).
/// The bands are window-relative: a visual in mid-transcript keeps its whole
/// clip, and only the part actually under the titlebar or composer is cut.
pub fn chrome_clipped_span(
    clip: (f32, f32),
    window_height: f32,
    top_band: f32,
    bottom_band: f32,
) -> (f32, f32) {
    let top = clip.0.max(top_band);
    let bottom = clip.1.min(window_height - bottom_band).max(top);
    (top, bottom)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chrome_bands_cut_only_what_they_cover() {
        // A visual in mid-transcript, clear of both bands, keeps its clip.
        assert_eq!(
            chrome_clipped_span((300.0, 800.0), 1000.0, 52.0, 120.0),
            (300.0, 800.0)
        );
        // Scrolled under the composer: cut at the composer, not before.
        assert_eq!(
            chrome_clipped_span((700.0, 950.0), 1000.0, 52.0, 120.0),
            (700.0, 880.0)
        );
        // Scrolled under the titlebar: cut at the titlebar.
        assert_eq!(
            chrome_clipped_span((20.0, 400.0), 1000.0, 52.0, 120.0),
            (52.0, 400.0)
        );
        // Entirely under the composer: an empty span, never inverted.
        let (top, bottom) = chrome_clipped_span((900.0, 980.0), 1000.0, 52.0, 120.0);
        assert!(top >= bottom - f32::EPSILON, "({top}, {bottom})");
    }

    #[test]
    fn only_edges_the_clip_cut_fade() {
        // Fully visible: crisp on both edges.
        assert_eq!(
            edge_fade_fractions((0.0, 400.0), (0.0, 400.0), 24.0),
            (0.0, 0.0)
        );
        // Cut by the composer at 300: the bottom fades over 24 of 300 points.
        let (top, bottom) = edge_fade_fractions((0.0, 400.0), (0.0, 300.0), 24.0);
        assert_eq!(top, 0.0);
        assert!((bottom - 0.08).abs() < 1e-6, "{bottom}");
        // Cut under the titlebar at 100: the top fades.
        let (top, bottom) = edge_fade_fractions((0.0, 400.0), (100.0, 400.0), 24.0);
        assert!((top - 0.08).abs() < 1e-6, "{top}");
        assert_eq!(bottom, 0.0);
        // A sliver never fades past its middle, and tabs (no fade) stay crisp.
        let (top, bottom) = edge_fade_fractions((0.0, 400.0), (190.0, 210.0), 24.0);
        assert!(top + bottom <= 1.0 + 1e-6);
        assert_eq!(
            edge_fade_fractions((0.0, 400.0), (0.0, 300.0), 0.0),
            (0.0, 0.0)
        );
    }

    #[test]
    fn normalizes_web_addresses_and_loopback_ports() {
        for (input, expected) in [
            ("localhost:3000", "http://localhost:3000/"),
            ("127.0.0.1:5173/a?x=1", "http://127.0.0.1:5173/a?x=1"),
            ("[::1]:8080", "http://[::1]:8080/"),
            ("[::1]", "http://[::1]/"),
            (" app.localhost:3000 ", "http://app.localhost:3000/"),
            ("example.com/path", "https://example.com/path"),
            ("https://localhost:3000", "https://localhost:3000/"),
            ("http://example.com", "http://example.com/"),
        ] {
            assert_eq!(normalize_address(input), Ok(expected.into()), "{input}");
        }
    }
    #[test]
    fn rejects_non_web_schemes_credentials_and_bad_input() {
        for input in [
            "",
            "javascript:alert(1)",
            "file:///tmp/a",
            "data:text/html,hi",
            "zeron://open/chat/a",
            "https://user:pass@example.com",
            "https://",
            "two words",
            "https://example.com/\nsecret",
        ] {
            assert!(normalize_address(input).is_err(), "{input}");
        }
        assert!(!allowed_navigation("javascript:alert(1)"));
        assert!(!allowed_navigation("https://user@example.com/"));
    }
    #[test]
    fn inline_visualizations_only_load_their_own_documents() {
        assert!(allowed_inline_navigation("about:blank", true));
        assert!(allowed_inline_navigation("about:srcdoc", false));
        assert!(!allowed_inline_navigation("about:srcdoc", true));
        for denied in [
            "https://example.com/",
            "http://localhost:3000/",
            "data:text/html,hi",
            "blob:null/0f6c",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "about:blank#x",
            "",
        ] {
            assert!(!allowed_inline_navigation(denied, false), "{denied}");
            assert!(!allowed_inline_navigation(denied, true), "{denied}");
        }
    }
    #[test]
    fn native_visibility_never_outlives_its_surface() {
        assert_eq!(presentation(false, false), Presentation::Hidden);
        assert_eq!(presentation(false, true), Presentation::Hidden);
        assert_eq!(presentation(true, true), Presentation::Passthrough);
        assert_eq!(presentation(true, false), Presentation::Live);
    }
    #[test]
    fn tab_labels_fall_back_to_host_then_browser() {
        let mut page = PageState::default();
        assert_eq!(page.label(), "Browser");
        page.url = Some("http://localhost:3000/path".into());
        assert_eq!(page.label(), "localhost");
        page.title = "Local preview".into();
        assert_eq!(page.label(), "Local preview");
    }
}
