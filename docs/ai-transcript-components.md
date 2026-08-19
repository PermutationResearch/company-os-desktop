# Native AI transcript components

Zeron renders a small set of explicit JSON fences as native GPUI transcript
surfaces. The fences are presentation contracts: they do not create a second
task database, grant a model new permissions, or fetch the web from the UI.
Malformed JSON (or an unknown fence name) remains a normal code block.

## Task list

```task-list
{"title":"Release","items":[{"label":"Build","status":"done"},{"label":"Verify","status":"active"},{"label":"Ship","status":"pending"}]}
```

Ordinary GFM `- [x]` / `- [ ]` lists are promoted to the same native task
surface. The disclosure toggle is local presentation state; authoritative task
changes still go through Company OS task routes and receipts.

## Data and comparison tables

```data-table
{"title":"Models","columns":[{"key":"model","label":"Model"},{"key":"price","label":"Price"}],"rows":[{"model":"local","price":0},{"model":"openrouter","price":"free"}]}
```

Use `comparison-table` as the fence name, or set `comparison: true`, for the
comparison treatment.

## Inline citations

```inline-citations
{"text":"The result is documented here [1].","sources":[{"n":1,"label":"Company OS contract","url":"https://example.com/contract"}]}
```

Only `http://` and `https://` source URLs are accepted. The marker and source
footer are linkable, but presentation is not a verification claim; evidence
integrity and freshness remain governed by the Company OS evidence pipeline.

## Web search

```web-search
{"query":"Company OS evidence contract","state":"done","sources":[{"title":"Evidence contract","url":"https://example.com/contract","status":"done"}]}
```

The renderer shows pending/loading/done/failed states and opens approved links.
Search execution and source admission happen outside the renderer through the
existing governed tool/harness path.
