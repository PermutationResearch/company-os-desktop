---
name: zeron-visuals
description: Draw charts, codebase maps, flow diagrams and interactive HTML visualizations or mockups inside a Zeron (Company OS desktop) chat reply. Use when the user asks to visualize, chart, graph, plot, map, or diagram something — usage trends, distributions, breakdowns, heatmaps, a codebase/churn treemap, or a process/architecture flow — and the reply will be read in Zeron.
---

# Zeron visuals

Zeron draws three fenced blocks in assistant replies: ```chart and
```mermaid natively (also in Markdown file previews), and ```t3-html as a
sandboxed interactive page in chat. Anything else stays a code block. Put prose before or after
the fence, never inside it.

## Flow and architecture diagrams: ```mermaid

Use Mermaid `flowchart`, `sequenceDiagram`, `classDiagram`, `stateDiagram`,
`erDiagram` or `gantt`. Subgraphs, edge labels, dashed edges (`-.->`) and
diamond decisions (`{text}`) work. Limit: 16 KiB and 256 lines per diagram.
Prefer one diagram per idea over one giant one.

## Interactive pages and mockups: ```t3-html

Use when the visual needs layout or behavior the chart types cannot express:
UI mockups, interactive explorers, custom diagrams, collages. The fence body is
one complete, self-contained HTML document.

- Inline all CSS and JavaScript. There is no network: external scripts,
  fonts, fetch/XHR, WebSockets and WebRTC are blocked, and so are forms,
  popups, nested frames and storage. Draw with HTML, CSS, SVG or canvas.
- Images: `data:` URLs, or `src` paths relative to the chat's working
  directory (embedded when they total under 384 KiB).
- Match the app theme with `var(--zeron-bg)`, `--zeron-surface`,
  `--zeron-text`, `--zeron-muted`, `--zeron-border` and `--zeron-accent`;
  `prefers-color-scheme` is unreliable here.
- The preview sizes itself to the content height (taller pages scroll inside
  the card) and has Source, Full view and Save HTML controls.
- Limit: 256 KiB of source. Label illustrative data as such.

## Charts: ```chart

The fence body is one JSON object. `type` picks the chart. Every type accepts
`title`, `subtitle`, `note` (small print under the chart) and `stats`
(headline numbers: `[{"value":"1.36M","label":"lines of code"}]`).

| type | required fields | options |
| --- | --- | --- |
| `area` | `x` labels, `series` | stacks by default; `percent: true` normalizes each x to 100%; `markers`; `yFormat` |
| `line` | `x` labels, `series` | `stacked`, `percent`, `markers`, `yFormat`; `null` values leave gaps |
| `bar` | `categories`, `series` | one series = ranked list; several = stacked horizontal bars; `percent`, `valueFormat` |
| `heatmap` | `rows`, `columns`, `values[row][column]` | `valueFormat`, `lowLabel`, `highLabel` |
| `treemap` | `root` tree | `valueLabel`, `heatLabel`; nodes `{name, value, heat, test, children}` |
| `codebase` | nothing | `path` inside the checkout, `days` (default 60), `extensions` |

`series` is `[{"name": "...", "values": [...]}]` with one value per x label or
category. A series named `Other` draws in a neutral gray. `markers` are
`[{"x": "Sep 22", "label": "Opus 5.5 ships"}]` (an x label or an index).
Formats: `number` (default), `percent` (values already 0–100), `compact`
(1.2k, 3.4M), `duration` (seconds → 41 s, 1.5 min).

### Codebase map

`{"type":"codebase"}` makes Zeron measure the chat's own checkout: line
counts of tracked source files (size), file edits in the last `days` from
`git log` (color), test share, and the hottest files. The viewer can zoom by
clicking, right-click to zoom out, switch color between churn and file type,
and hide tests. You do not need to compute anything for it — emit the fence
and comment on what it shows if you have measured it yourself. It only works
for a checkout on the same computer as Zeron.

## Examples

```chart
{"type":"area","title":"Opus 5.5 went from 0 to half of all turns in 3 days",
 "subtitle":"Share of sent turns per day, by model family","percent":true,
 "x":["Sep 18","Sep 20","Sep 22","Sep 24","Sep 26"],
 "series":[{"name":"Sol 5.x","values":[40,38,30,8,4]},
           {"name":"Opus 5.5","values":[0,0,5,45,51]},
           {"name":"GPT-6.x","values":[30,32,35,30,28]},
           {"name":"Other","values":[30,30,30,17,17]}],
 "markers":[{"x":"Sep 22","label":"Opus 5.5 ships"}]}
```

```chart
{"type":"heatmap","title":"Peak is Thursday 3 PM","rows":["Mon","Tue"],
 "columns":["12a","6a","12p","6p"],"values":[[1,3,9,4],[2,3,10,5]]}
```

```chart
{"type":"bar","title":"Effort level by harness","percent":true,
 "categories":["Claude Code","Codex"],
 "series":[{"name":"low","values":[2,11]},{"name":"medium","values":[23,30]},
           {"name":"high","values":[55,39]},{"name":"xhigh","values":[13,13]}]}
```

```chart
{"type":"codebase","days":60}
```

## Rules

- Only chart numbers you measured or were given; say where they came from in
  the prose. Never invent data to fill a chart.
- Invalid JSON or mismatched lengths show the source with an error marker —
  check that every series has one value per label.
- Keep fences under 2 MiB; aggregate before charting (top 20, buckets).
- Tables stay Markdown tables.
