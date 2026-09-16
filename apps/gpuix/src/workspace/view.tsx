import { useCallback, useEffect, useMemo, useState } from "react";

import { Button } from "../connectors/ui.tsx";
import { type CompanyOsRpcClient } from "../rpc/client.ts";
import { rpcMethods } from "../rpc/protocol.ts";
import {
  fileLanguage,
  parseWorkspaceFile,
  parseWorkspaceListing,
  workspaceSearch,
  type WorkspaceEntry,
  type WorkspaceFile,
} from "./model.ts";

const p = {
  panel: "#171915", raised: "#20231d", line: "#30352c", lineStrong: "#4a5142",
  text: "#f0f2e9", muted: "#9ba390", accent: "#b6f36b", danger: "#ff9b8e", info: "#8eb7ff",
};

type TreeRow = WorkspaceEntry & { depth: number };

function flattenTree(listings: Map<string, WorkspaceEntry[]>, expanded: Set<string>, path = "", depth = 0): TreeRow[] {
  const rows: TreeRow[] = [];
  for (const entry of listings.get(path) ?? []) {
    rows.push({ ...entry, depth });
    if (entry.kind === "dir" && expanded.has(entry.path)) {
      rows.push(...flattenTree(listings, expanded, entry.path, depth + 1));
    }
  }
  return rows;
}

export function WorkspaceExplorer({ client, workspaceScope }: { client: CompanyOsRpcClient; workspaceScope: string }) {
  const [listings, setListings] = useState<Map<string, WorkspaceEntry[]>>(() => new Map());
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set([""]));
  const [selected, setSelected] = useState<WorkspaceFile | null>(null);
  const [draft, setDraft] = useState("");
  const [query, setQuery] = useState("");
  const [preview, setPreview] = useState(false);
  const [loadingPath, setLoadingPath] = useState<string | null>("");
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const loadDirectory = useCallback(async (path: string) => {
    setLoadingPath(path);
    try {
      const listing = parseWorkspaceListing(await client.call(rpcMethods.listWorkspaceFiles, { path }, 25_000));
      setListings((current) => {
        const next = new Map(current);
        next.set(path, listing.entries);
        return next;
      });
      if (listing.truncated) setNotice(`${path || "Workspace"} contains more than 800 entries; this view is bounded.`);
    } catch (error: unknown) {
      setNotice(error instanceof Error ? error.message : "Workspace directory is unavailable");
    } finally {
      setLoadingPath(null);
    }
  }, [client]);

  useEffect(() => { void loadDirectory(""); }, [loadDirectory]);

  const openEntry = useCallback(async (entry: WorkspaceEntry) => {
    if (entry.kind === "dir") {
      const opening = !expanded.has(entry.path);
      setExpanded((current) => {
        const next = new Set(current);
        if (opening) next.add(entry.path); else next.delete(entry.path);
        return next;
      });
      if (opening && !listings.has(entry.path)) await loadDirectory(entry.path);
      return;
    }
    setNotice(null);
    try {
      const file = parseWorkspaceFile(await client.call(rpcMethods.readWorkspaceFile, { path: entry.path }, 25_000));
      setSelected(file);
      setDraft(file.content ?? "");
      setPreview(file.previewKind === "image");
    } catch (error: unknown) {
      setNotice(error instanceof Error ? error.message : "Workspace file is unavailable");
    }
  }, [client, expanded, listings, loadDirectory]);

  const save = useCallback(async () => {
    if (!selected?.editable || saving) return;
    setSaving(true);
    setNotice("Saving through Company OS authority…");
    try {
      const receipt = await client.call<Record<string, unknown>>(rpcMethods.writeWorkspaceFile, { path: selected.path, content: draft }, 25_000);
      setSelected({ ...selected, content: draft, byteLen: new TextEncoder().encode(draft).length });
      setNotice(`Saved ${selected.path} · receipt ${String(receipt.receiptId ?? "recorded")}`);
      const parent = selected.path.includes("/") ? selected.path.slice(0, selected.path.lastIndexOf("/")) : "";
      await loadDirectory(parent);
    } catch (error: unknown) {
      setNotice(error instanceof Error ? error.message : "Workspace edit failed");
    } finally {
      setSaving(false);
    }
  }, [client, draft, loadDirectory, saving, selected]);

  const rows = useMemo(() => {
    const flattened = flattenTree(listings, expanded);
    return workspaceSearch(flattened, query) as TreeRow[];
  }, [expanded, listings, query]);
  const dirty = selected?.editable === true && draft !== selected.content;
  const imageSource = selected?.previewKind === "image" && selected.contentBase64 && selected.mimeType
    ? `data:${selected.mimeType};base64,${selected.contentBase64}` : null;

  return <div style={{ minHeight: 650, display: "flex", borderWidth: 1, borderColor: p.line, backgroundColor: p.panel }}>
    <div style={{ width: 310, flexShrink: 0, borderRightWidth: 1, borderColor: p.line, display: "flex", flexDirection: "column" }}>
      <div style={{ padding: 14, borderBottomWidth: 1, borderColor: p.line, display: "flex", flexDirection: "column", gap: 8 }}>
        <text style={{ color: p.text, fontSize: 14, fontWeight: 650 }}>Project tree</text>
        <text style={{ color: p.muted, fontSize: 10 }}>{workspaceScope.toUpperCase()} · SERVER-ROOTED · PATH JAILED</text>
        <input value={query} placeholder="Search loaded files" onChange={(event) => setQuery(event.value ?? "")} style={{ height: 34, paddingLeft: 10, paddingRight: 10, backgroundColor: p.raised, color: p.text, borderWidth: 1, borderColor: p.lineStrong, fontSize: 11 }} />
      </div>
      <div style={{ flexGrow: 1, overflowY: "auto", paddingTop: 6, paddingBottom: 10 }}>
        {loadingPath === "" && rows.length === 0 ? <text style={{ color: p.muted, fontSize: 12, padding: 14 }}>Loading workspace…</text> : null}
        {rows.map((entry) => {
          const active = selected?.path === entry.path;
          const open = entry.kind === "dir" && expanded.has(entry.path);
          return <div key={entry.path} onClick={() => void openEntry(entry)} style={{ minHeight: 31, paddingLeft: 12 + entry.depth * 16, paddingRight: 10, display: "flex", alignItems: "center", gap: 8, cursor: "pointer", backgroundColor: active ? p.raised : "transparent", hover: { backgroundColor: p.raised } }}>
            <text style={{ color: entry.kind === "dir" ? p.accent : p.muted, fontSize: 10 }}>{entry.kind === "dir" ? (open ? "▾" : "▸") : "·"}</text>
            <text style={{ color: active ? p.text : entry.kind === "dir" ? p.text : p.muted, fontSize: 11 }}>{entry.name}</text>
          </div>;
        })}
      </div>
    </div>

    <div style={{ flexGrow: 1, minWidth: 0, display: "flex", flexDirection: "column" }}>
      <div style={{ minHeight: 56, padding: 12, paddingLeft: 16, paddingRight: 16, borderBottomWidth: 1, borderColor: p.line, display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12 }}>
        <div style={{ display: "flex", flexDirection: "column", gap: 3 }}>
          <text style={{ color: p.text, fontSize: 13, fontWeight: 650 }}>{selected?.path ?? "Select a file"}</text>
          <text style={{ color: p.muted, fontSize: 10 }}>{selected ? `${fileLanguage(selected.path).toUpperCase()} · ${selected.byteLen} BYTES${dirty ? " · UNSAVED" : ""}` : "Read and write through the company-scoped workspace broker"}</text>
        </div>
        <div style={{ display: "flex", gap: 8 }}>
          {selected?.editable ? <Button onClick={() => setPreview((value) => !value)}>{preview ? "Edit" : "Syntax preview"}</Button> : null}
          {selected?.editable ? <Button primary onClick={() => void save()} disabled={!dirty || saving}>{saving ? "Saving…" : "Save"}</Button> : null}
        </div>
      </div>
      {notice ? <div style={{ padding: 10, paddingLeft: 16, borderBottomWidth: 1, borderColor: p.line }}><text style={{ color: notice.includes("failed") || notice.includes("unavailable") ? p.danger : p.info, fontSize: 11 }}>{notice}</text></div> : null}
      <div style={{ flexGrow: 1, minHeight: 560, padding: 16, overflow: "auto", backgroundColor: "#11130f" }}>
        {!selected ? <div style={{ height: "100%", display: "flex", alignItems: "center", justifyContent: "center" }}><text style={{ color: p.muted, fontSize: 13 }}>Choose a file from the remote-safe tree.</text></div> : null}
        {selected?.previewKind === "image" && imageSource ? <div style={{ height: "100%", display: "flex", alignItems: "center", justifyContent: "center" }}><img src={imageSource} alt={selected.path} objectFit="contain" style={{ width: "100%", height: "100%" }} /></div> : null}
        {selected?.previewKind === "binary" ? <text style={{ color: p.muted, fontSize: 12 }}>Binary preview is unavailable for {selected.mimeType ?? "this file type"}.</text> : null}
        {selected?.previewKind === "markdown" && preview ? <markdown source={draft} style={{ color: p.text, fontSize: 13, maxWidth: 920 }} /> : null}
        {selected?.previewKind === "text" && preview ? <code code={draft} path={selected.path} language={fileLanguage(selected.path)} showLineNumbers style={{ minHeight: 520, padding: 14, backgroundColor: p.panel, color: p.text, fontFamily: "monospace", fontSize: 12 }} /> : null}
        {selected?.editable && !preview ? <textarea value={draft} onChange={(event) => setDraft(event.value ?? "")} minRows={24} style={{ width: "100%", minHeight: 520, padding: 14, backgroundColor: p.panel, color: p.text, borderWidth: 1, borderColor: p.line, fontFamily: "monospace", fontSize: 12 }} /> : null}
      </div>
    </div>
  </div>;
}
