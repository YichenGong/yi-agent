import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const desktopRoot = resolve(import.meta.dirname, "..");
const srcIcon = join(desktopRoot, "src-tauri", "icons", "icon.png");
const publicDir = join(desktopRoot, "public");

// `icon.png` is 1024x1024 with macOS Dock padding + outer shadow.
// Pixels with alpha >= 128 form the exact 824x824 rounded-square body at (100, 100).
const CROP_SIZE = 824;
const CROP_OFFSET = 100;

function runSips(args) {
  execFileSync("sips", args, { stdio: "pipe" });
}

function packPngsToIco(frames) {
  const headerSize = 6;
  const entrySize = 16;
  const dirSize = headerSize + entrySize * frames.length;
  const totalSize = dirSize + frames.reduce((sum, f) => sum + f.data.length, 0);
  const out = Buffer.alloc(totalSize);

  // ICONDIR header: reserved=0, type=1 (ICO), count=frames.length
  out.writeUInt16LE(0, 0);
  out.writeUInt16LE(1, 2);
  out.writeUInt16LE(frames.length, 4);

  let dataOffset = dirSize;
  for (let i = 0; i < frames.length; i++) {
    const { size, data } = frames[i];
    const entryOffset = headerSize + i * entrySize;
    out.writeUInt8(size >= 256 ? 0 : size, entryOffset);
    out.writeUInt8(size >= 256 ? 0 : size, entryOffset + 1);
    out.writeUInt8(0, entryOffset + 2); // color palette
    out.writeUInt8(0, entryOffset + 3); // reserved
    out.writeUInt16LE(1, entryOffset + 4); // color planes
    out.writeUInt16LE(32, entryOffset + 6); // bits per pixel
    out.writeUInt32LE(data.length, entryOffset + 8);
    out.writeUInt32LE(dataOffset, entryOffset + 12);

    data.copy(out, dataOffset);
    dataOffset += data.length;
  }
  return out;
}

const workDir = mkdtempSync(join(tmpdir(), "yi-agent-web-icons-"));
try {
  const cropped = join(workDir, "cropped.png");
  const png16Path = join(workDir, "favicon-16x16.png");
  const png32Path = join(publicDir, "favicon-32x32.png");
  const apple180Path = join(publicDir, "apple-touch-icon.png");

  runSips([
    "--cropOffset",
    String(CROP_OFFSET),
    String(CROP_OFFSET),
    "-c",
    String(CROP_SIZE),
    String(CROP_SIZE),
    srcIcon,
    "--out",
    cropped,
  ]);

  runSips(["-z", "16", "16", cropped, "--out", png16Path]);
  runSips(["-z", "32", "32", cropped, "--out", png32Path]);
  runSips(["-z", "180", "180", cropped, "--out", apple180Path]);

  const icoBuffer = packPngsToIco([
    { size: 16, data: readFileSync(png16Path) },
    { size: 32, data: readFileSync(png32Path) },
  ]);
  writeFileSync(join(publicDir, "favicon.ico"), icoBuffer);

  console.log("Generated web icons in desktop/public/:");
  for (const name of ["favicon.ico", "favicon-32x32.png", "apple-touch-icon.png"]) {
    const bytes = readFileSync(join(publicDir, name)).byteLength;
    console.log(`  - ${name} (${bytes} bytes)`);
  }
} finally {
  rmSync(workDir, { recursive: true, force: true });
}
