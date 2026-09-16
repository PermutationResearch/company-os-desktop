import { describe, expect, it } from "vitest";

import { fileLanguage, parseWorkspaceFile, parseWorkspaceListing, workspaceSearch } from "./model.ts";

describe("Company OS workspace explorer model", () => {
  it("parses a bounded tenant-scoped directory listing without host paths", () => {
    const listing = parseWorkspaceListing({
      schema: "hsm.company_os.workspace_listing.v1",
      companyId: "11111111-1111-4111-8111-111111111111",
      path: "src",
      truncated: false,
      entries: [
        { name: "nested", path: "src/nested", kind: "dir", sizeBytes: null, modifiedAt: null },
        { name: "main.rs", path: "src/main.rs", kind: "file", sizeBytes: 42, modifiedAt: "2026-09-15T12:00:00Z" },
      ],
    });
    expect(listing.entries.map((entry) => entry.path)).toEqual(["src/nested", "src/main.rs"]);
    expect(JSON.stringify(listing)).not.toContain("hsmii_home");
  });

  it("rejects absolute and escaping workspace paths", () => {
    for (const path of ["/etc/passwd", "../secret", "src/../../secret"]) {
      expect(() => parseWorkspaceListing({
        schema: "hsm.company_os.workspace_listing.v1",
        companyId: "company-1",
        path: "",
        truncated: false,
        entries: [{ name: "bad", path, kind: "file", sizeBytes: 1, modifiedAt: null }],
      })).toThrow(/relative workspace path/);
    }
  });

  it("parses text and image files for editing and preview", () => {
    expect(parseWorkspaceFile({
      schema: "company_os.desktop_workspace_file.v1",
      path: "README.md",
      encoding: "utf-8",
      content: "# Hello",
      contentBase64: null,
      mimeType: "text/markdown",
      byteLen: 7,
    }).content).toBe("# Hello");
    expect(parseWorkspaceFile({
      schema: "company_os.desktop_workspace_file.v1",
      path: "assets/logo.png",
      encoding: "base64",
      content: null,
      contentBase64: "aGVsbG8=",
      mimeType: "image/png",
      byteLen: 5,
    }).previewKind).toBe("image");
  });

  it("filters loaded project nodes and identifies syntax languages", () => {
    const entries = [
      { name: "main.rs", path: "src/main.rs", kind: "file" as const, sizeBytes: 1, modifiedAt: null },
      { name: "app.tsx", path: "web/app.tsx", kind: "file" as const, sizeBytes: 1, modifiedAt: null },
    ];
    expect(workspaceSearch(entries, "MAIN").map((entry) => entry.path)).toEqual(["src/main.rs"]);
    expect(fileLanguage("src/main.rs")).toBe("rust");
    expect(fileLanguage("web/app.tsx")).toBe("typescript");
  });
});
