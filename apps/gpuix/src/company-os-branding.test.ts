import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const customerFiles = [
  new URL("./app.tsx", import.meta.url),
  new URL("./connectors/accounts.tsx", import.meta.url),
  new URL("../README.md", import.meta.url),
];

describe("Company OS customer identity", () => {
  it("does not expose the upstream Zeron brand", () => {
    for (const file of customerFiles) {
      expect(readFileSync(file, "utf8"), file.pathname).not.toMatch(/\bzeron\b/i);
    }
  });
});
