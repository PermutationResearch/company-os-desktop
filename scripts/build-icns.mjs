#!/usr/bin/env node

import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";

const [, , sourceArgument, outputArgument] = process.argv;
if (!sourceArgument || !outputArgument || process.argv.length !== 4) {
  console.error("Usage: build-icns.mjs SOURCE_1024_PNG OUTPUT_ICNS");
  process.exit(2);
}

const source = resolve(sourceArgument);
const output = resolve(outputArgument);
const pngSignature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const slots = [
  ["icp4", 16],
  ["icp5", 32],
  ["icp6", 64],
  ["ic07", 128],
  ["ic08", 256],
  ["ic09", 512],
  ["ic10", 1024],
];

function pngDimensions(bytes, label) {
  if (bytes.length < 24 || !bytes.subarray(0, 8).equals(pngSignature)) {
    throw new Error(`${label} is not a PNG`);
  }
  return [bytes.readUInt32BE(16), bytes.readUInt32BE(20)];
}

function icnsChunk(type, png) {
  const header = Buffer.alloc(8);
  header.write(type, 0, 4, "ascii");
  header.writeUInt32BE(png.length + header.length, 4);
  return Buffer.concat([header, png]);
}

const sourceBytes = readFileSync(source);
const [sourceWidth, sourceHeight] = pngDimensions(sourceBytes, basename(source));
if (sourceWidth !== 1024 || sourceHeight !== 1024) {
  throw new Error(`source icon must be exactly 1024x1024, got ${sourceWidth}x${sourceHeight}`);
}

const scratch = mkdtempSync(join(tmpdir(), "company-os-icns-"));
try {
  const chunks = slots.map(([type, size]) => {
    const resized = join(scratch, `${size}.png`);
    execFileSync("sips", ["-z", String(size), String(size), source, "--out", resized], {
      stdio: "ignore",
    });
    const png = readFileSync(resized);
    const [width, height] = pngDimensions(png, `${type} icon`);
    if (width !== size || height !== size) {
      throw new Error(`${type} icon must be ${size}x${size}, got ${width}x${height}`);
    }
    return icnsChunk(type, png);
  });

  const header = Buffer.alloc(8);
  header.write("icns", 0, 4, "ascii");
  header.writeUInt32BE(header.length + chunks.reduce((sum, chunk) => sum + chunk.length, 0), 4);
  writeFileSync(output, Buffer.concat([header, ...chunks]), { mode: 0o644 });
} finally {
  rmSync(scratch, { recursive: true, force: true });
}
