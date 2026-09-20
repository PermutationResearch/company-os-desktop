import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import test from "node:test";

const script = resolve(import.meta.dirname, "build-reproducible-app-tar.py");

function digest(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

test("app archive is byte-identical despite source mtimes", () => {
  const root = mkdtempSync(join(tmpdir(), "company-os-repro-tar-"));
  const app = join(root, "Company OS.app");
  const macos = join(app, "Contents", "MacOS");
  mkdirSync(macos, { recursive: true });
  const executable = join(macos, "company-os-desktop");
  writeFileSync(executable, "same bytes", { mode: 0o755 });
  const first = join(root, "first.tar.gz");
  const second = join(root, "second.tar.gz");
  const run = (output) => spawnSync("python3", [script, "--source", app, "--output", output, "--epoch", "1700000000"], { encoding: "utf8" });
  assert.equal(run(first).status, 0);
  utimesSync(app, new Date(), new Date());
  utimesSync(executable, new Date(), new Date());
  assert.equal(run(second).status, 0);
  assert.equal(digest(first), digest(second));
});
