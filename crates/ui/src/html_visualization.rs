//! Sandboxed inline HTML documents used by `t3-html` transcript fences.
//!
//! Generated HTML runs in an opaque-origin iframe. Its CSP permits inline
//! scripts and styles plus embedded data/blob assets, while blocking network,
//! forms, nested frames, workers, plugins, and base-URL changes. The native
//! host additionally refuses every navigation except its own `about:`
//! documents and strips WebRTC, which CSP cannot govern.

/// Limit on the model-authored source, before workspace images are inlined.
pub(crate) const MAX_SOURCE_BYTES: usize = 256 * 1024;
/// Combined raw bytes of workspace images inlined into one visualization.
const MAX_INLINED_IMAGE_BYTES: usize = 384 * 1024;
/// Limit on the final host document handed to the native WebView.
pub(crate) const MAX_DOCUMENT_BYTES: usize = 1536 * 1024;

const CHILD_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-src 'none'; media-src data: blob:; worker-src 'none'";

/// A streaming draft runs no script at all: half-written markup may hold an
/// unfinished `<script>` or handler, and the sandbox drops `allow-scripts` too.
const DRAFT_CHILD_CSP: &str = "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-src 'none'; media-src data: blob:; worker-src 'none'";

/// A visual's host page fades in on its first appearance in a streaming reply
/// (`body.zeron-enter`); later updates reuse the page and never replay it.
const ENTER_CSS: &str = "@keyframes zeron-enter { from { opacity: 0; transform: translateY(4px); } to { opacity: 1; transform: none; } } body.zeron-enter { animation: zeron-enter 180ms ease-out; } @media (prefers-reduced-motion: reduce) { body.zeron-enter { animation: none; } }";

/// `document` with its host body marked to fade in (see [`ENTER_CSS`]).
pub(crate) fn with_enter(document: &str) -> String {
    document.replacen("<body>", "<body class=\"zeron-enter\">", 1)
}

/// Prefix of the host document's title that carries the measured content
/// height to the native surface. Only the app-owned host page can set it; the
/// opaque-origin child cannot reach its parent's document.
pub(crate) const HEIGHT_TITLE_PREFIX: &str = "zeron-visual-height:";

/// App theme colors exposed to generated HTML as CSS custom properties.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Palette {
    pub bg: String,
    pub surface: String,
    pub text: String,
    pub muted: String,
    pub border: String,
    pub accent: String,
    pub dark: bool,
}

/// The fill a visual's code-block frame paints over the panel. The web page
/// sits inside that frame, so its background must be this color, not the
/// bare panel's.
pub(crate) fn frame_fill(theme: &crate::theme::Theme) -> gpui::Hsla {
    over(theme.ink(0.035), theme.bg)
}

/// `color` composited onto opaque `base`. Theme hairlines and inks are
/// translucent; CSS hex drops alpha, so an 8% white border became solid white.
fn over(color: gpui::Hsla, base: gpui::Hsla) -> gpui::Hsla {
    let (top, under) = (color.to_rgb(), base.to_rgb());
    let mix = |a: f32, b: f32| a * top.a + b * (1.0 - top.a);
    gpui::Rgba {
        r: mix(top.r, under.r),
        g: mix(top.g, under.g),
        b: mix(top.b, under.b),
        a: 1.0,
    }
    .into()
}

impl Palette {
    pub(crate) fn from_theme(theme: &crate::theme::Theme) -> Self {
        let bg = frame_fill(theme);
        let color = |value: gpui::Hsla| {
            let value = over(value, bg).to_rgb();
            format!(
                "#{:02x}{:02x}{:02x}",
                (value.r * 255.0).round() as u8,
                (value.g * 255.0).round() as u8,
                (value.b * 255.0).round() as u8,
            )
        };
        Self {
            bg: color(bg),
            surface: color(theme.surface),
            text: color(theme.text),
            muted: color(theme.text_muted),
            border: color(theme.border),
            accent: color(theme.accent),
            dark: theme.appearance.is_dark(),
        }
    }

    /// The value of one `--zeron-*` property, for documents that cannot see
    /// the host's CSS, such as an SVG drawn as an image.
    pub(crate) fn var(&self, name: &str) -> Option<&str> {
        Some(match name.strip_prefix("--zeron-")? {
            "bg" => &self.bg,
            "surface" => &self.surface,
            "text" => &self.text,
            "muted" => &self.muted,
            "border" => &self.border,
            "accent" => &self.accent,
            _ => return None,
        })
    }

    fn css(&self) -> String {
        let scheme = if self.dark { "dark" } else { "light" };
        format!(
            ":root{{--zeron-bg:{};--zeron-surface:{};--zeron-text:{};--zeron-muted:{};--zeron-border:{};--zeron-accent:{};color-scheme:{scheme}}}html,body{{background:var(--zeron-bg);color:var(--zeron-text);font:14px/1.5 -apple-system,BlinkMacSystemFont,system-ui,sans-serif}}",
            self.bg, self.surface, self.text, self.muted, self.border, self.accent,
        )
    }
}

/// Parses the content height the host page published in its title.
pub(crate) fn reported_height(title: &str) -> Option<f32> {
    let height: f32 = title.strip_prefix(HEIGHT_TITLE_PREFIX)?.parse().ok()?;
    height.is_finite().then_some(height)
}

/// Build the native WebView document that hosts a single untrusted srcdoc.
/// The outer document is app-owned; only the sandboxed child receives agent
/// HTML. The height message is accepted only from that exact iframe and is
/// clamped before it changes the preview's viewport and the published title.
pub(crate) fn document(source: &str, palette: &Palette) -> Result<String, String> {
    let background = &palette.bg;
    let foreground = &palette.text;
    let scheme = if palette.dark { "dark" } else { "light" };
    let child = with_child_policy(source, palette);
    let child_json = serde_json::to_string(&child)
        .map_err(|_| "Could not prepare the HTML visualization".to_owned())?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");

    Ok(format!(
        r#"<!doctype html>
<html><head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; frame-src about:; object-src 'none'; base-uri 'none'; form-action 'none'; media-src data: blob:; worker-src 'none'">
<meta http-equiv="x-dns-prefetch-control" content="off">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
html, body {{ margin: 0; width: 100%; min-height: 100%; overflow: auto; background: {background}; color: {foreground}; color-scheme: {scheme}; }}
iframe {{ display: block; width: 100%; height: 320px; border: 0; background: transparent; }}
{ENTER_CSS}
</style></head><body>
<iframe id="visualization" sandbox="allow-scripts" referrerpolicy="no-referrer" aria-label="Interactive visualization"></iframe>
<script>
const frame = document.getElementById('visualization');
frame.srcdoc = {child_json};
window.addEventListener('message', event => {{
  if (event.source !== frame.contentWindow || !event.data || event.data.type !== 'zeron:visual-height') return;
  const value = Number(event.data.height);
  if (!Number.isFinite(value)) return;
  const height = Math.max(120, Math.min(4000, Math.ceil(value)));
  frame.style.height = height + 'px';
  document.title = '{HEIGHT_TITLE_PREFIX}' + height;
}});
</script></body></html>"#
    ))
    .and_then(|document| {
        if document.len() > MAX_DOCUMENT_BYTES {
            Err("This visualization is too large to preview (embedded images included).".into())
        } else {
            Ok(document)
        }
    })
}

/// A `t3-html` fence that is still streaming, as a document that paints its
/// markup as it arrives. The child is scriptless and same-origin, so the
/// app-owned host can measure it; two frames double-buffer each update so the
/// shown one never blanks. [`draft_update`] streams later sources in without a
/// reload, and the settled fence loads [`document`] in its place.
pub(crate) fn draft_document(source: &str, theme: &crate::theme::Theme) -> Result<String, String> {
    let palette = Palette::from_theme(theme);
    let child_json = script_string(&draft_child(source, &palette))?;
    let background = &palette.bg;
    let foreground = &palette.text;
    let scheme = if palette.dark { "dark" } else { "light" };
    Ok(format!(
        r#"<!doctype html>
<html><head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; frame-src about:; object-src 'none'; base-uri 'none'; form-action 'none'; media-src data: blob:; worker-src 'none'">
<meta http-equiv="x-dns-prefetch-control" content="off">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
html, body {{ margin: 0; width: 100%; background: {background}; color: {foreground}; color-scheme: {scheme}; overflow: hidden; }}
#stage {{ position: relative; width: 100%; height: 120px; }}
iframe {{ position: absolute; inset: 0; width: 100%; height: 100%; border: 0; background: transparent; visibility: hidden; }}
{ENTER_CSS}
</style></head><body>
<div id="stage">
<iframe id="a" sandbox="allow-same-origin" referrerpolicy="no-referrer" aria-label="Visualization preview"></iframe>
<iframe id="b" sandbox="allow-same-origin" referrerpolicy="no-referrer" aria-label="Visualization preview"></iframe>
</div>
<script>
(() => {{
  const stage = document.getElementById('stage');
  const frames = [document.getElementById('a'), document.getElementById('b')];
  let shown = -1, loading = false, pending = null, observer = null;
  const measure = () => {{
    const doc = shown >= 0 && frames[shown].contentDocument;
    const body = doc && doc.body;
    if (!body) return;
    const style = doc.defaultView.getComputedStyle(body);
    const value = body.getBoundingClientRect().height + parseFloat(style.marginTop || 0) + parseFloat(style.marginBottom || 0);
    const height = Math.max(120, Math.min(4000, Math.ceil(value)));
    stage.style.height = height + 'px';
    document.title = '{HEIGHT_TITLE_PREFIX}' + height;
  }};
  const show = (index) => {{
    frames[index].style.visibility = 'visible';
    if (shown >= 0 && shown !== index) frames[shown].style.visibility = 'hidden';
    shown = index;
    if (observer) observer.disconnect();
    const body = frames[index].contentDocument && frames[index].contentDocument.body;
    if (body && typeof ResizeObserver !== 'undefined') {{
      observer = new ResizeObserver(measure);
      observer.observe(body);
    }}
    measure();
  }};
  const load = (html) => {{
    loading = true;
    const next = shown === 0 ? 1 : 0;
    frames[next].onload = () => {{
      loading = false;
      show(next);
      if (pending !== null) {{ const queued = pending; pending = null; load(queued); }}
    }};
    frames[next].srcdoc = html;
  }};
  // Only the newest draft matters: a draft that arrives mid-load replaces any
  // queued one instead of stacking reloads.
  window.zeronDraft = (html) => {{ if (loading) pending = html; else load(html); }};
  load({child_json});
}})();
</script></body></html>"#
    ))
}

/// The script that streams a newer draft into a [`draft_document`] host.
pub(crate) fn draft_update(source: &str, theme: &crate::theme::Theme) -> Result<String, String> {
    let child = draft_child(source, &Palette::from_theme(theme));
    Ok(format!(
        "window.zeronDraft && window.zeronDraft({});",
        script_string(&child)?
    ))
}

/// The scriptless child for a draft: the final document's theme and policy
/// prefix, with a script-free CSP and no height reporter (the host measures).
fn draft_child(source: &str, palette: &Palette) -> String {
    let scheme = if palette.dark { "dark" } else { "light" };
    let mut html = format!(
        "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{DRAFT_CHILD_CSP}\"><meta http-equiv=\"x-dns-prefetch-control\" content=\"off\"><meta name=\"color-scheme\" content=\"{scheme}\"><style>{}</style>",
        palette.css()
    );
    html.push_str(source);
    html
}

/// A JSON string literal that is also inert inside an HTML `<script>` block.
fn script_string(value: &str) -> Result<String, String> {
    Ok(serde_json::to_string(value)
        .map_err(|_| "Could not prepare the HTML visualization".to_owned())?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026"))
}

pub(crate) fn themed_document(
    source: &str,
    theme: &crate::theme::Theme,
    workspace_root: Option<&str>,
) -> Result<String, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("This visualization exceeds the 256 KiB source limit.".into());
    }
    let source = inline_workspace_images(source, workspace_root);
    document(&source, &Palette::from_theme(theme))
}

fn inline_workspace_images(source: &str, workspace_root: Option<&str>) -> String {
    use base64::Engine as _;
    use std::path::Path;

    let Some(root) = workspace_root.and_then(|root| Path::new(root).canonicalize().ok()) else {
        return source.to_owned();
    };
    let mut total = 0usize;
    let mut output = String::with_capacity(source.len());
    let mut rest = source;
    while let Some((offset, quote)) = find_src_attribute(rest) {
        output.push_str(&rest[..offset]);
        output.push_str(if quote == '"' { "src=\"" } else { "src='" });
        let value_start = offset + 5;
        let Some(value_end) = rest[value_start..].find(quote) else {
            output.push_str(&rest[offset + 5..]);
            return output;
        };
        let value = &rest[value_start..value_start + value_end];
        if let Some((mime, bytes)) = read_workspace_image(value, &root)
            && total.saturating_add(bytes.len()) <= MAX_INLINED_IMAGE_BYTES
        {
            total += bytes.len();
            output.push_str("data:");
            output.push_str(mime);
            output.push_str(";base64,");
            output.push_str(&base64::engine::general_purpose::STANDARD.encode(bytes));
        } else {
            output.push_str(value);
        }
        output.push(quote);
        rest = &rest[value_start + value_end + 1..];
    }
    output.push_str(rest);
    output
}

/// Finds the next `src="` / `src='` that is a standalone attribute name, so
/// `data-src=` or a script's `x.src=` is left untouched.
fn find_src_attribute(html: &str) -> Option<(usize, char)> {
    let bytes = html.as_bytes();
    let mut from = 0;
    while let Some(found) = html[from..].find("src=") {
        let at = from + found;
        let quote = bytes.get(at + 4).copied();
        let standalone = at > 0 && bytes[at - 1].is_ascii_whitespace();
        if standalone && matches!(quote, Some(b'"') | Some(b'\'')) {
            return Some((at, quote.unwrap() as char));
        }
        from = at + 4;
    }
    None
}

fn read_workspace_image(value: &str, root: &std::path::Path) -> Option<(&'static str, Vec<u8>)> {
    use std::path::PathBuf;
    let path = if let Ok(url) = url::Url::parse(value) {
        if url.scheme() != "file" {
            return None;
        }
        url.to_file_path().ok()?
    } else {
        let relative = PathBuf::from(value);
        if relative.is_absolute() {
            relative
        } else {
            root.join(relative)
        }
    };
    let path = path.canonicalize().ok()?;
    if !path.starts_with(root) {
        return None;
    }
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => return None,
    };
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_INLINED_IMAGE_BYTES as u64 {
        return None;
    }
    Some((mime, std::fs::read(path).ok()?))
}

/// Prefixes the generated document with its CSP so the policy is the first
/// element of `<head>` and applies before any authored markup or script. A
/// later doctype, `<html>`, or `<head>` in the source is merged by the HTML
/// parser, so authored content can never precede the policy.
fn with_child_policy(source: &str, palette: &Palette) -> String {
    let scheme = if palette.dark { "dark" } else { "light" };
    let mut html = format!(
        "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{CHILD_CSP}\"><meta http-equiv=\"x-dns-prefetch-control\" content=\"off\"><meta name=\"color-scheme\" content=\"{scheme}\"><style>{}</style>",
        palette.css()
    );
    html.push_str(source);

    let height_reporter = r#"<script>
(() => {
  const report = () => {
    const body = document.body;
    if (!body) return;
    const style = getComputedStyle(body);
    // Content height, not viewport height, so a short visualization shrinks.
    const height = Math.ceil(body.getBoundingClientRect().height + parseFloat(style.marginTop || 0) + parseFloat(style.marginBottom || 0));
    parent.postMessage({type: 'zeron:visual-height', height}, '*');
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', report, {once:true});
  else report();
  if (typeof ResizeObserver !== 'undefined') {
    const observe = () => document.body && new ResizeObserver(report).observe(document.body);
    if (document.body) observe(); else document.addEventListener('DOMContentLoaded', observe, {once:true});
  }
  window.addEventListener('load', report, {once:true});
})();
</script>"#;
    html.push_str(height_reporter);
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> Palette {
        Palette {
            bg: "#101010".into(),
            surface: "#181818".into(),
            text: "#f0f0f0".into(),
            muted: "#a0a0a0".into(),
            border: "#303030".into(),
            accent: "#4c8dff".into(),
            dark: true,
        }
    }

    #[test]
    fn generated_html_receives_the_app_theme() {
        let child = with_child_policy("<p>hi</p>", &palette());
        assert!(child.contains("--zeron-bg:#101010"), "{child}");
        assert!(child.contains("--zeron-accent:#4c8dff"));
        assert!(child.contains("<meta name=\"color-scheme\" content=\"dark\">"));
        let host = document("<p>hi</p>", &palette()).unwrap();
        assert!(host.contains("color-scheme: dark;"));
    }

    #[test]
    fn translucent_theme_colors_composite_onto_the_frame_fill() {
        let channel = |hex: &str, at: usize| u8::from_str_radix(&hex[1 + at * 2..3 + at * 2], 16);
        let theme = crate::theme::Theme::dark();
        let palette = Palette::from_theme(&theme);
        // Dark borders are white at 8%: a hairline, never solid white.
        let border = channel(&palette.border, 0).unwrap();
        assert!(border < 0x40, "border {} is not a hairline", palette.border);
        // The page shares the code frame's fill, not the bare panel's black.
        let frame = frame_fill(&theme).to_rgb();
        let bg = channel(&palette.bg, 0).unwrap();
        assert_eq!(bg, (frame.r * 255.0).round() as u8, "{}", palette.bg);
        assert_ne!(palette.bg, "#060606");
    }

    #[test]
    fn content_height_travels_only_through_the_host_title() {
        assert_eq!(reported_height("zeron-visual-height:640"), Some(640.0));
        assert_eq!(reported_height("Weekly signups"), None);
        assert_eq!(reported_height("zeron-visual-height:NaN"), None);
        let host = document("<p>hi</p>", &palette()).unwrap();
        assert!(
            host.contains("document.title = 'zeron-visual-height:' + height;"),
            "{host}"
        );
    }

    #[test]
    fn child_policy_precedes_all_authored_markup() {
        for source in [
            "<header>x</header><script>leak()</script>",
            "<script>early()</script><html><head><title>t</title></head></html>",
            "<!-- <head> --><body>hi</body>",
        ] {
            let child = with_child_policy(source, &palette());
            let policy = child.find("Content-Security-Policy").expect("policy");
            let script = child.find("<script").unwrap_or(usize::MAX);
            let header = child.find("<header").unwrap_or(usize::MAX);
            assert!(policy < script && policy < header, "{source}");
            assert!(
                child.starts_with("<!doctype html><meta http-equiv=\"Content-Security-Policy\"")
            );
        }
    }

    #[test]
    fn host_document_blocks_nested_data_and_blob_frames() {
        let host = document("<p>hi</p>", &palette()).unwrap();
        assert!(host.contains("frame-src about:;"), "{host}");
        assert!(!host.contains("frame-src about: data:"));
        assert!(host.contains("sandbox=\"allow-scripts\""));
        assert!(!host.contains("allow-same-origin"));
    }

    #[test]
    fn source_cannot_break_out_of_the_srcdoc_script() {
        let host = document("</script><script>alert(1)</script>", &palette()).unwrap();
        let script_start = host.find("<script>").unwrap();
        assert_eq!(host[script_start..].matches("</script>").count(), 1);
    }

    #[test]
    fn unstyled_visual_text_uses_the_system_font() {
        for child in [
            draft_child("<div>Live preview</div>", &palette()),
            with_child_policy("<div>Live preview</div>", &palette()),
        ] {
            let font = child.find("-apple-system").expect("system font default");
            assert!(
                font < child.find("<div>").unwrap(),
                "the default precedes authored markup so authored styles win"
            );
        }
    }

    #[test]
    fn a_visual_fades_in_only_when_marked() {
        let theme = crate::theme::Theme::dark();
        for host in [
            document("<p>x</p>", &palette()).unwrap(),
            draft_document("<p>x</p>", &theme).unwrap(),
        ] {
            assert!(host.contains("body.zeron-enter"), "rule present");
            assert!(!host.contains("<body class="), "unmarked by default");
            let entering = with_enter(&host);
            assert_eq!(entering.matches("<body class=\"zeron-enter\">").count(), 1);
            assert!(entering.contains("prefers-reduced-motion"));
        }
    }

    #[test]
    fn a_streaming_draft_never_runs_authored_script() {
        let theme = crate::theme::Theme::dark();
        let partial = "<h2>Draft</h2><img src=x onerror=alert(1)><script>alert(2)";
        let host = draft_document(partial, &theme).unwrap();
        // Both buffers are scriptless; only the app-owned host script runs.
        assert_eq!(
            host.matches("sandbox=\"allow-same-origin\"").count(),
            2,
            "{host}"
        );
        assert!(!host.contains("allow-scripts"), "{host}");
        assert!(
            host.contains("script-src 'none'"),
            "child policy is scriptless"
        );
        // Authored markup stays an inert string inside the host script.
        let script_start = host.find("<script>").unwrap();
        assert_eq!(host[script_start..].matches("</script>").count(), 1);
        assert!(
            !host.contains("<img src=x"),
            "markup must be escaped: {host}"
        );
    }

    #[test]
    fn a_draft_update_carries_markup_only_as_a_string() {
        let theme = crate::theme::Theme::dark();
        let update = draft_update("</script><b>x</b>", &theme).unwrap();
        assert!(
            update.starts_with("window.zeronDraft && window.zeronDraft(\""),
            "{update}"
        );
        assert!(update.ends_with("\");"), "{update}");
        assert!(!update.contains('<'), "{update}");
        assert!(update.contains("script-src 'none'"), "{update}");
    }

    #[test]
    fn only_standalone_src_attributes_are_rewritten() {
        assert_eq!(find_src_attribute("<img data-src=\"a.png\">"), None);
        assert_eq!(find_src_attribute("x.src='a.png'"), None);
        assert_eq!(find_src_attribute("<img src=\"a.png\">"), Some((5, '"')));
        assert_eq!(
            find_src_attribute("<img data-src='b' src='a'>"),
            Some((18, '\''))
        );
    }

    #[test]
    fn workspace_images_inline_but_never_escape_the_root() {
        let dir = std::env::temp_dir().join(format!("zeron-viz-{}", std::process::id()));
        let inside = dir.join("ws");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("dot.png"), [0x89, b'P', b'N', b'G']).unwrap();
        std::fs::write(dir.join("secret.png"), [1, 2, 3]).unwrap();
        let root = inside.to_str().unwrap();
        let inlined = inline_workspace_images(
            "<img src=\"dot.png\"><img src=\"../secret.png\">",
            Some(root),
        );
        assert!(
            inlined.contains("src=\"data:image/png;base64,iVBORw==\""),
            "{inlined}"
        );
        assert!(inlined.contains("src=\"../secret.png\""), "{inlined}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_sources_are_refused_before_inlining() {
        let theme = crate::theme::Theme::default();
        let big = "x".repeat(MAX_SOURCE_BYTES + 1);
        assert!(themed_document(&big, &theme, None).is_err());
    }
}
