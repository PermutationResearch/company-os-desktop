import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const root = resolve(import.meta.dirname, "..");
const builder = join(import.meta.dirname, "build-icns.mjs");
const source = join(root, "dist", "macos", "icon-1024.png");

test("builds a decodable multi-size ICNS without iconutil encoding", () => {
  const scratch = mkdtempSync(join(tmpdir(), "company-os-icns-test-"));
  try {
    const output = join(scratch, "company-os.icns");
    execFileSync(process.execPath, [builder, source, output], { stdio: "pipe" });

    const bytes = readFileSync(output);
    assert.equal(bytes.subarray(0, 4).toString("ascii"), "icns");
    assert.equal(bytes.readUInt32BE(4), bytes.length);

    const types = [];
    for (let offset = 8; offset < bytes.length;) {
      const type = bytes.subarray(offset, offset + 4).toString("ascii");
      const length = bytes.readUInt32BE(offset + 4);
      assert.ok(length > 8 && offset + length <= bytes.length, `${type} chunk is bounded`);
      assert.deepEqual(
        bytes.subarray(offset + 8, offset + 16),
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        `${type} stores PNG data`,
      );
      types.push(type);
      offset += length;
    }
    assert.deepEqual(types, ["icp4", "icp5", "icp6", "ic07", "ic08", "ic09", "ic10"]);

    const decoded = join(scratch, "decoded.iconset");
    const result = spawnSync("iconutil", ["-c", "iconset", output, "-o", decoded], { encoding: "utf8" });
    assert.equal(result.status, 0, result.stderr || result.stdout);
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});
