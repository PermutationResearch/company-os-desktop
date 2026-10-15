//! Native table charts and an inline web visual scrolled under the chrome.
//! `ZERON_CHART_FIXTURE_ONLY=1` runs only this; captures land in the output
//! directory as `charts-*.png`.
use super::*;
use gpui::{Entity, PlatformInput, ScrollDelta, ScrollWheelEvent, WindowHandle, point};

const REPLY: &str = r#"A warm build reused 0.7.0's cache and cut wall time by a third.

|  | 0.7.0 cold | 0.7.1 warm |
| --- | --- | --- |
| Wall time | 7m 48s | 5m 14s |
| CPU time (user) | 10,176s | 5,131s |
| Build units | 935 | 40 |
| Avg threads busy (of 40) | 22.6 | 16.8 |
| Peak memory (one process) | 8.9 GB | 9.1 GB |
| tern binary | 809 MB | 810 MB |

Kimi K2 is the slowest and the most expensive of the three.

| Model | p50 | p99 | Cost |
| --- | --- | --- | --- |
| Gemini 3 Flash | 120 ms | 410 ms | $0.30 |
| Grok Code Fast | 95 ms | 380 ms | $0.20 |
| Kimi K2 | 210 ms | 1.2 s | $0.60 |

Most turns use high effort.

| Effort | Share |
| --- | --- |
| low | 4% |
| medium | 23% |
| high | 55% |
| xhigh | 18% |

The chat view is the hottest file.

| File | Edits |
| --- | --- |
| ChatView.tsx | 68 |
| MessagesTimeline.tsx | 51 |
| ws.ts | 45 |
| Sidebar.tsx | 42 |

```t3-html
<div style="display:grid;gap:12px;padding:16px;font:13px system-ui">
  <div style="border:1px solid var(--zeron-border);border-radius:10px;padding:16px;height:220px">Top card: the border must read as a hairline, never solid white.</div>
  <div style="border:1px solid var(--zeron-border);border-radius:10px;padding:16px;height:220px;background:var(--zeron-surface)">Middle card</div>
  <div style="border:1px solid var(--zeron-border);border-radius:10px;padding:16px;height:220px">Bottom card: where the composer cuts it, it fades.</div>
</div>
```

Settings tables stay plain.

| Flag | Default |
| --- | --- |
| --fast | true |
| --json | false |
"#;

async fn scroll(
    window: WindowHandle<shell::Shell>,
    dy: f32,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    window.update(cx, |_, w, cx| {
        w.dispatch_event(
            PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: point(px(600.0), px(300.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
                ..Default::default()
            }),
            cx,
        );
        w.on_next_frame(|window, _| window.refresh());
    })?;
    pause(cx, 450).await;
    Ok(())
}

pub(super) async fn exercise(
    window: WindowHandle<shell::Shell>,
    state: Entity<state::AppState>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    window.update(cx, |shell, _, cx| {
        shell.fixture_open_chat("browser-fixture".into(), cx)
    })?;
    state.update(cx, |s, cx| {
        let entries = serde_json::from_value(serde_json::json!([
            {"id":"chart-user","role":"user","parts":[{"id":"text","kind":"text","text":"How did the warm build compare, and what do the model numbers say?"}],"createdAt":1788900000000_i64,"deviceId":"local"},
            {"id":"chart-reply","role":"assistant","parts":[{"id":"text","kind":"text","text":REPLY}],"createdAt":1788900001000_i64,"deviceId":"local","status":"complete"}
        ]))
        .unwrap();
        s.receive_transcript_frame(zeron_doc::TranscriptFrame::Reset { reset: entries }, cx)
            .unwrap();
    });
    pause(cx, 1500).await;
    // Start from the top of the reply, then walk down so every chart and the
    // web visual pass under the titlebar and the composer.
    scroll(window, 20_000.0, cx).await?;
    capture(output, "charts-00")?;
    for step in 1..=9 {
        scroll(window, -260.0, cx).await?;
        capture(output, &format!("charts-{step:02}"))?;
    }
    // A reply still writing its chart fence holds a placeholder frame, not
    // half-written JSON.
    state.update(cx, |s, cx| {
        let entries = serde_json::from_value(serde_json::json!([
            {"id":"stream-user","role":"user","parts":[{"id":"text","kind":"text","text":"Chart turn length by harness."}],"createdAt":1788900002000_i64,"deviceId":"local"},
            {"id":"stream-reply","role":"assistant","parts":[{"id":"text","kind":"text","text":STREAMING_REPLY}],"createdAt":1788900003000_i64,"deviceId":"local","status":"streaming"}
        ]))
        .unwrap();
        s.receive_transcript_frame(zeron_doc::TranscriptFrame::Reset { reset: entries }, cx)
            .unwrap();
    });
    pause(cx, 1500).await;
    scroll(window, -20_000.0, cx).await?;
    capture(output, "charts-streaming")?;
    // A reply still writing a t3-html fence paints its markup so far in a
    // scriptless draft, then grows without reloading.
    for (step, html) in [STREAMING_HTML_EARLY, STREAMING_HTML_LATER]
        .into_iter()
        .enumerate()
    {
        state.update(cx, |s, cx| {
            let entries = serde_json::from_value(serde_json::json!([
                {"id":"html-user","role":"user","parts":[{"id":"text","kind":"text","text":"Explain the SVG preview."}],"createdAt":1788900004000_i64,"deviceId":"local"},
                {"id":"html-reply","role":"assistant","parts":[{"id":"text","kind":"text","text":html}],"createdAt":1788900005000_i64,"deviceId":"local","status":"streaming"}
            ]))
            .unwrap();
            s.receive_transcript_frame(zeron_doc::TranscriptFrame::Reset { reset: entries }, cx)
                .unwrap();
        });
        pause(cx, 1500).await;
        scroll(window, -20_000.0, cx).await?;
        capture(output, &format!("charts-streaming-html-{step}"))?;
    }
    // A finished reply in the shapes models actually write: a flat one-measure
    // bar chart, an SVG painted with theme variables, code, and a chart the
    // parser rejects (its source must still read as code).
    state.update(cx, |s, cx| {
        let entries = serde_json::from_value(serde_json::json!([
            {"id":"visual-user","role":"user","parts":[{"id":"text","kind":"text","text":"Walk me through how a streaming chat renders visuals."}],"createdAt":1788900006000_i64,"deviceId":"local"},
            {"id":"visual-reply","role":"assistant","parts":[{"id":"text","kind":"text","text":VISUALS_REPLY}],"createdAt":1788900007000_i64,"deviceId":"local","status":"complete"}
        ]))
        .unwrap();
        s.receive_transcript_frame(zeron_doc::TranscriptFrame::Reset { reset: entries }, cx)
            .unwrap();
    });
    pause(cx, 2500).await;
    scroll(window, 20_000.0, cx).await?;
    capture(output, "charts-visuals-0")?;
    for step in 1..=3 {
        scroll(window, -420.0, cx).await?;
        capture(output, &format!("charts-visuals-{step}"))?;
    }
    Ok(())
}

const STREAMING_HTML_EARLY: &str = "Here is the explainer.\n\n```t3-html\n<h2 style=\"font:600 18px system-ui;margin:16px\">The SVG preview only grows when a top-level element closes</h2>\n<p style=\"font:14px system-ui;margin:0 16px;color:var(--zeron-muted)\">Streaming an SVG does not stream a picture.</p>\n<div style=\"margin:16px;border:1px solid var(--zeron-border);border-radius:12px;padding:16px;height:120px\">Streamed source";

const STREAMING_HTML_LATER: &str = "Here is the explainer.\n\n```t3-html\n<h2 style=\"font:600 18px system-ui;margin:16px\">The SVG preview only grows when a top-level element closes</h2>\n<p style=\"font:14px system-ui;margin:0 16px;color:var(--zeron-muted)\">Streaming an SVG does not stream a picture.</p>\n<div style=\"margin:16px;border:1px solid var(--zeron-border);border-radius:12px;padding:16px;height:120px\">Streamed source</div>\n<div style=\"margin:16px;border:1px solid var(--zeron-border);border-radius:12px;padding:16px;height:120px;background:var(--zeron-surface)\">Live preview<script>document.body.dataset.ran='yes'</script>";

const STREAMING_REPLY: &str = "A Codex turn runs about twice as long as a Claude turn.\n\n```chart\n{\"type\":\"bar\",\"title\":\"A Codex turn runs about twice as long\",\"categories\":[\"Codex\",\"Claude\"],\"series\":[{\"name\":\"p50\",\"values\":[48";

const VISUALS_REPLY: &str = r##"A Codex turn runs about twice as long as a Claude turn.

```chart
{"type":"bar","title":"A Codex turn runs about twice as long as a Claude turn","subtitle":"Seconds per turn, four runtimes","categories":["Claude","Codex","Gemini","Local"],"values":[41,83,57,29],"labels":["41 s","83 s","57 s","29 s"]}
```

Each stage hands the next one smaller, finished pieces.

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 140">
  <rect x="10" y="40" width="160" height="60" rx="10" fill="var(--zeron-surface)" stroke="var(--zeron-border)"/>
  <text x="90" y="76" text-anchor="middle" font-size="15" fill="var(--zeron-text)">Model</text>
  <path d="M176 70 H234" stroke="var(--zeron-muted)" stroke-width="1.5"/>
  <text x="205" y="60" text-anchor="middle" font-size="11" fill="var(--zeron-muted)">tokens</text>
  <rect x="240" y="40" width="160" height="60" rx="10" fill="var(--zeron-surface)" stroke="var(--zeron-accent)"/>
  <text x="320" y="76" text-anchor="middle" font-size="15" fill="currentColor">Parser</text>
  <path d="M406 70 H464" stroke="var(--zeron-muted)" stroke-width="1.5"/>
  <text x="435" y="60" text-anchor="middle" font-size="11" fill="var(--zeron-muted)">elements</text>
  <rect x="470" y="40" width="160" height="60" rx="10" fill="var(--zeron-surface)" stroke="var(--zeron-border)"/>
  <text x="550" y="76" text-anchor="middle" font-size="15" fill="var(--zeron-text)">Screen</text>
</svg>
```

```rust
enum Token { Word(String), Number(f64) }

fn lex(input: &str) -> Vec<Token> {
    // Split on whitespace; numbers parse, the rest stays a word.
    input.split_whitespace().map(|w| match w.parse() {
        Ok(n) => Token::Number(n),
        Err(_) => Token::Word(w.to_string()),
    }).collect()
}
```

```chart
{"type":"bar","title":"Rejected on purpose","categories":["a","b"]}
```
"##;
