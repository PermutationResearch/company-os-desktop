//! Packaged OpenUI renderer hosted in the existing opaque-origin visual sandbox.
use crate::html_visualization::{HEIGHT_TITLE_PREFIX, MAX_SOURCE_BYTES, Palette};
const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
const RENDERER: &str = include_str!("../assets/openui/renderer.js");
const CHILD_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-src 'none'; media-src data: blob:; worker-src 'none'";

pub(crate) fn enabled() -> bool {
    std::env::var("HSM_COMPANY_OPENUI").as_deref() != Ok("0")
}

pub(crate) fn themed_document(source: &str, theme: &crate::theme::Theme) -> Result<String, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("This visualization exceeds the 256 KiB source limit.".into());
    }
    let response = serde_json::to_string(source)
        .map_err(|_| "Could not prepare the OpenUI visualization".to_owned())?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    // Escape script terminators in packaged code as well as model-authored data.
    let renderer = RENDERER.replace("</script", "<\\/script");
    let child = format!(
        "<div id=\"openui-root\"></div><script>{renderer}</script><script>window.CompanyOpenUI.render(document.getElementById('openui-root'), {response}, {{isStreaming:false}});</script>"
    );
    document(&child, &Palette::from_theme(theme))
}

fn theme_css(p: &Palette) -> String {
    format!(
        ":root{{--zeron-bg:{};--zeron-surface:{};--zeron-text:{};--zeron-muted:{};--zeron-border:{};--zeron-accent:{}}}html,body{{background:var(--zeron-bg);color:var(--zeron-text);margin:0}}",
        p.bg, p.surface, p.text, p.muted, p.border, p.accent
    )
}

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

fn with_child_policy(source: &str, palette: &Palette) -> String {
    let scheme = if palette.dark { "dark" } else { "light" };
    let mut html = format!(
        "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{CHILD_CSP}\"><meta http-equiv=\"x-dns-prefetch-control\" content=\"off\"><meta name=\"color-scheme\" content=\"{scheme}\"><style>{}</style>",
        theme_css(palette)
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

    #[test]
    fn openui_source_remains_data_in_the_opaque_sandbox() {
        let source = "</script><script>parent.document.title='escaped'</script>";
        let doc = themed_document(source, &crate::theme::Theme::default()).unwrap();
        assert!(doc.contains("sandbox=\"allow-scripts\""));
        assert!(!doc.contains("allow-same-origin"));
        assert!(doc.contains("connect-src 'none'"));
        assert!(doc.contains("event.source !== frame.contentWindow"));
        let host_script = &doc[doc.find("<script>").unwrap()..];
        assert_eq!(host_script.matches("</script>").count(), 1);
        assert!(!doc.contains(source));
        let encoded_child = doc
            .split("frame.srcdoc = ")
            .nth(1)
            .unwrap()
            .split(";\nwindow.addEventListener")
            .next()
            .unwrap();
        let child: String = serde_json::from_str(encoded_child).unwrap();
        assert!(
            !child.contains(source),
            "model text must stay data in the child document too"
        );
    }

    #[test]
    fn compiled_visual_uses_opaque_runtime_and_acknowledged_host_events() {
        let doc = compiled_document(&crate::theme::Theme::default()).unwrap();
        assert!(doc.contains("sandbox=\"allow-scripts\""));
        assert!(!doc.contains("allow-same-origin"));
        assert!(doc.contains("connect-src 'none'"));
        assert!(doc.contains("if(e.source!==frame.contentWindow"));
        assert!(doc.contains("window.zeronOpenUIAck=id=>"));
        assert!(doc.contains("queue.shift();pump();"));
        let child_json = doc
            .split("frame.srcdoc = ")
            .nth(1)
            .unwrap()
            .split(";\n")
            .next()
            .unwrap();
        let child: String = serde_json::from_str(child_json).unwrap();
        assert!(child.contains("window.CompanyOpenUI.renderCompiled(root,d.document"));
        assert!(child.contains("if(e.source!==parent"));
        assert!(
            !child.contains("window.CompanyOpenUI.render("),
            "host must only deliver compiled data"
        );
        assert!(child.contains("type: 'zeron:visual-height'"));
        assert!(
            doc.contains("if(d.type==='zeron:visual-height')"),
            "native bridge must consume the child's actual height protocol"
        );
    }

    #[test]
    fn openui_model_source_limit_excludes_the_packaged_runtime() {
        let theme = crate::theme::Theme::default();
        assert!(themed_document(&"x".repeat(MAX_SOURCE_BYTES + 1), &theme).is_err());
        assert!(themed_document("root = TextContent(\"Hello\")", &theme).is_ok());
    }
}

/// Stable opaque child. Only compiled data crosses its bridge.
pub(crate) fn compiled_document(theme: &crate::theme::Theme) -> Result<String, String> {
    let renderer = RENDERER.replace("</script", "<\\/script");
    let child = format!(
        r#"<div id="openui-root"></div><script>{renderer}</script><script>
const root=document.getElementById('openui-root'); let state={{}}, initialized=false;
window.addEventListener('message',e=>{{
 if(e.source!==parent || e.data?.type!=='company-os:openui-compiled')return;
 try{{const d=e.data;state=initialized?{{...d.state,...state}}:(d.state??state);initialized=true;
 const render=()=>window.CompanyOpenUI.renderCompiled(root,d.document,{{state,
 onState:next=>{{state=next;render();parent.postMessage({{type:'company-os:openui-state',state}},'*');}},
 onSubmit:d.canSubmit?input=>parent.postMessage({{type:'company-os:openui-submit',...input}},'*'):undefined}});render();
 }}catch{{root.textContent='Visual unavailable';}}
}});
</script>"#
    );
    let doc = document(&child, &Palette::from_theme(theme))?;
    let bridge = r#"
const queue=[];let seq=0;let lastHeight;
const pump=()=>{if(queue.length)document.title='zeron:openui:'+JSON.stringify(queue[0]);};
const enqueue=data=>{
 if(data.type==='height' || data.type==='company-os:openui-state'){
  const i=queue.findIndex((item,index)=>index>0 && item.data.type===data.type);
  if(i>=0){queue[i].data=data;return;}
 }
 if(queue.length>=64)return;
 queue.push({id:++seq,data});pump();
};
window.zeronOpenUIAck=id=>{if(queue[0]?.id===id){queue.shift();pump();}};
window.zeronOpenUIUpdate=data=>{frame.contentWindow.postMessage(data,'*');};
frame.addEventListener('load',()=>enqueue({type:'ready'}));
window.addEventListener('message',e=>{
 if(e.source!==frame.contentWindow || !e.data || typeof e.data!=='object')return;
 const d=e.data;
 if(d.type==='zeron:visual-height'){
 const n=Number(d.height);if(!Number.isFinite(n))return;
 const height=Math.max(120,Math.min(4000,Math.ceil(n)));frame.style.height=height+'px';
 if(height!==lastHeight){lastHeight=height;enqueue({type:'height',height});}
 }else if(d.type==='company-os:openui-state' && new TextEncoder().encode(JSON.stringify(d.state)).length<=98304){enqueue(d);}
 else if(d.type==='company-os:openui-submit' && typeof d.formId==='string' && new TextEncoder().encode(JSON.stringify(d.values)).length<=4096){enqueue(d);}
});
"#;
    let start = doc
        .find(";\nwindow.addEventListener('message'")
        .ok_or("Missing host bridge")?
        + 2;
    let end = doc[start..]
        .find("</script>")
        .ok_or("Missing host script")?
        + start;
    Ok(format!("{}{}{}", &doc[..start], bridge, &doc[end..]))
}
