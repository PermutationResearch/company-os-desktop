export const WORKSPACE_LISTING_SCHEMA = "hsm.company_os.workspace_listing.v1";
export const WORKSPACE_FILE_SCHEMA = "company_os.desktop_workspace_file.v1";

export interface WorkspaceEntry {
  name: string;
  path: string;
  kind: "file" | "dir";
  sizeBytes: number | null;
  modifiedAt: string | null;
}

export interface WorkspaceListing {
  schema: typeof WORKSPACE_LISTING_SCHEMA;
  companyId: string;
  path: string;
  truncated: boolean;
  entries: WorkspaceEntry[];
}

export interface WorkspaceFile {
  schema: typeof WORKSPACE_FILE_SCHEMA;
  path: string;
  encoding: "utf-8" | "base64";
  content: string | null;
  contentBase64: string | null;
  mimeType: string | null;
  byteLen: number;
  previewKind: "markdown" | "image" | "text" | "binary";
  editable: boolean;
}

function object(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error(`${label} is invalid`);
  return value as Record<string, unknown>;
}

function text(value: unknown, label: string): string {
  if (typeof value !== "string" || !value.trim()) throw new Error(`${label} is missing`);
  return value;
}

export function relativeWorkspacePath(value: unknown): string {
  if (typeof value !== "string") throw new Error("relative workspace path is invalid");
  const path = value.trim().replaceAll("\\", "/").replace(/^\.\//, "").replace(/\/$/, "");
  if (path.startsWith("/") || path.includes("://") || path.split("/").includes("..")) {
    throw new Error("relative workspace path is invalid");
  }
  return path;
}

export function parseWorkspaceListing(value: unknown, expectedCompanyId?: string): WorkspaceListing {
  const record = object(value, "workspace listing");
  if (record.schema !== WORKSPACE_LISTING_SCHEMA) throw new Error("unsupported workspace listing schema");
  const companyId = text(record.companyId, "workspace company id");
  if (expectedCompanyId && companyId !== expectedCompanyId) throw new Error("workspace listing crossed the company boundary");
  if (!Array.isArray(record.entries) || record.entries.length > 800) throw new Error("workspace listing exceeds its bounded limit");
  const entries = record.entries.map((item) => {
    const entry = object(item, "workspace entry");
    if (entry.kind !== "file" && entry.kind !== "dir") throw new Error("workspace entry has an invalid kind");
    return {
      name: text(entry.name, "workspace entry name"),
      path: relativeWorkspacePath(entry.path),
      kind: entry.kind,
      sizeBytes: typeof entry.sizeBytes === "number" && Number.isFinite(entry.sizeBytes) ? entry.sizeBytes : null,
      modifiedAt: typeof entry.modifiedAt === "string" && entry.modifiedAt.trim() ? entry.modifiedAt : null,
    } satisfies WorkspaceEntry;
  });
  return {
    schema: WORKSPACE_LISTING_SCHEMA,
    companyId,
    path: relativeWorkspacePath(record.path),
    truncated: record.truncated === true,
    entries,
  };
}

export function parseWorkspaceFile(value: unknown): WorkspaceFile {
  const record = object(value, "workspace file");
  if (record.schema !== WORKSPACE_FILE_SCHEMA) throw new Error("unsupported workspace file schema");
  const path = relativeWorkspacePath(record.path);
  const encoding = record.encoding === "base64" ? "base64" : "utf-8";
  const content = typeof record.content === "string" ? record.content : null;
  const contentBase64 = typeof record.contentBase64 === "string" ? record.contentBase64 : null;
  const mimeType = typeof record.mimeType === "string" ? record.mimeType : null;
  const byteLen = typeof record.byteLen === "number" && Number.isFinite(record.byteLen) ? record.byteLen : 0;
  const previewKind = mimeType?.startsWith("image/") ? "image"
    : mimeType === "text/markdown" || /\.mdx?$/i.test(path) ? "markdown"
      : encoding === "utf-8" ? "text" : "binary";
  return {
    schema: WORKSPACE_FILE_SCHEMA,
    path,
    encoding,
    content,
    contentBase64,
    mimeType,
    byteLen,
    previewKind,
    editable: encoding === "utf-8" && previewKind !== "image",
  };
}

export function workspaceSearch(entries: WorkspaceEntry[], query: string): WorkspaceEntry[] {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) return entries;
  return entries.filter((entry) => entry.name.toLocaleLowerCase().includes(needle) || entry.path.toLocaleLowerCase().includes(needle));
}

export function fileLanguage(path: string): string {
  const extension = path.split(".").pop()?.toLowerCase();
  if (extension === "rs") return "rust";
  if (["ts", "tsx", "js", "jsx"].includes(extension ?? "")) return "typescript";
  if (["md", "mdx"].includes(extension ?? "")) return "markdown";
  if (["json", "jsonl"].includes(extension ?? "")) return "json";
  if (["py", "pyi"].includes(extension ?? "")) return "python";
  if (["toml", "yaml", "yml"].includes(extension ?? "")) return "config";
  if (["css", "scss"].includes(extension ?? "")) return "css";
  if (["html", "htm"].includes(extension ?? "")) return "html";
  return "text";
}
