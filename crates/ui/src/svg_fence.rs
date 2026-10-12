//! Static SVG fences in the transcript. A growing fence may only preview
//! complete top-level XML elements; SVG is loaded as an image in the existing
//! opaque-origin HTML host, so its markup never becomes active page content.

use base64::Engine as _;

const MAX_SOURCE_BYTES: usize = crate::html_visualization::MAX_SOURCE_BYTES;

fn tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in bytes[start..].iter().enumerate() {
        match (*byte, quote) {
            (b'\'', None) | (b'"', None) => quote = Some(*byte),
            (byte, Some(open)) if byte == open => quote = None,
            (b'>', None) => return Some(start + offset + 1),
            _ => {}
        }
    }
    None
}

/// Return the largest well-formed SVG prefix ending at a complete root child.
/// Incomplete tags and nested groups remain source text until they close.
fn complete_prefix(source: &str) -> Option<String> {
    if source.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let source = source.trim_start_matches(['\u{feff}', ' ', '\n', '\r', '\t']);
    let bytes = source.as_bytes();
    if !source.starts_with("<svg")
        || !bytes
            .get(4)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
    {
        return None;
    }
    let root_end = tag_end(bytes, 4)?;
    if source[..root_end].trim_end().ends_with("/>") {
        return None;
    }
    let mut at = root_end;
    let mut depth = 1usize;
    let mut cut = None;
    let mut finished = false;
    while at < bytes.len() {
        let Some(offset) = bytes[at..].iter().position(|byte| *byte == b'<') else {
            break;
        };
        let start = at + offset;
        let end = if bytes[start..].starts_with(b"<!--") {
            let Some(close) = source[start + 4..].find("-->") else {
                break;
            };
            start + 4 + close + 3
        } else if bytes[start..].starts_with(b"<![CDATA[") {
            let Some(close) = source[start + 9..].find("]]>") else {
                break;
            };
            start + 9 + close + 3
        } else {
            let Some(end) = tag_end(bytes, start + 1) else {
                break;
            };
            end
        };
        if bytes[start..].starts_with(b"<!") || bytes[start..].starts_with(b"<?") {
            // No DTD, entity declarations, or processing instructions in an
            // authored SVG preview. Comments and CDATA are inert and may stay.
            if !bytes[start..].starts_with(b"<!--") && !bytes[start..].starts_with(b"<![CDATA[") {
                return None;
            }
        } else if bytes[start..].starts_with(b"</") {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                if !source[start + 2..end - 1]
                    .trim()
                    .eq_ignore_ascii_case("svg")
                {
                    return None;
                }
                cut = Some(end);
                finished = true;
                break;
            }
            if depth == 1 {
                cut = Some(end);
            }
        } else if bytes[end - 2] == b'/' {
            if depth == 1 {
                cut = Some(end);
            }
        } else {
            depth += 1;
        }
        at = end;
    }
    let cut = cut?;
    let mut preview = source[..cut].to_owned();
    if !finished {
        preview.push_str("</svg>");
    }
    let tree = roxmltree::Document::parse(&preview).ok()?;
    if tree.root_element().tag_name().name() != "svg" {
        return None;
    }
    Some(preview)
}

pub(crate) fn document(
    source: &str,
    theme: &crate::theme::Theme,
) -> Result<Option<String>, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("SVG exceeds the 256 KiB source limit".into());
    }
    let Some(svg) = complete_prefix(source) else {
        return Ok(None);
    };
    // The shared decoder re-serializes a bounded SVG tree, stripping scripts,
    // HTML, and external resources before it reaches the browser image context.
    let media = crate::image_media::decode_image("image/svg+xml", svg.into_bytes())?;
    let sanitized = media.svg_source().ok_or("SVG preview is unavailable")?;
    let image = base64::engine::general_purpose::STANDARD.encode(sanitized);
    let html = format!(
        "<style>body{{margin:0}}img{{display:block;max-width:100%;height:auto;margin:auto}}</style><img alt=\"SVG diagram\" src=\"data:image/svg+xml;base64,{image}\">"
    );
    crate::html_visualization::document(
        &html,
        &crate::html_visualization::Palette::from_theme(theme),
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::complete_prefix;

    #[test]
    fn grows_only_at_complete_top_level_elements() {
        let root = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"60\">";
        assert_eq!(
            complete_prefix(&format!("{root}<g><rect width=\"10\"")),
            None
        );
        assert_eq!(
            complete_prefix(&format!("{root}<g><rect width=\"10\"/></g><cir")),
            Some(format!("{root}<g><rect width=\"10\"/></g></svg>"))
        );
        assert_eq!(
            complete_prefix(&format!(
                "{root}<rect width=\"10\"/><circle r=\"5\"/></svg>"
            )),
            Some(format!("{root}<rect width=\"10\"/><circle r=\"5\"/></svg>"))
        );
    }

    #[test]
    fn rejects_active_declarations_and_malformed_xml() {
        assert_eq!(complete_prefix("<!DOCTYPE svg><svg><rect/></svg>"), None);
        assert_eq!(
            complete_prefix("<svg><rect bad=\"a>b\"/></svg>"),
            Some("<svg><rect bad=\"a>b\"/></svg>".into())
        );
        assert_eq!(complete_prefix("<svg><g></wrong></svg>"), None);
    }
}
