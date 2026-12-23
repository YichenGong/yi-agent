/** @vitest-environment node */
import { describe, it, expect } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { existsSync, readFileSync } from "node:fs";

const dir = String((import.meta as unknown as { dirname: string }).dirname);
const desktopRoot = `${dir}/..`;
const publicDir = `${desktopRoot}/public`;
const readIndexHtml = () => readFileSync(`${desktopRoot}/index.html`, "utf8");

function readPngDimensions(buf: Uint8Array): { width: number; height: number } {
  const sig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  for (let i = 0; i < sig.length; i++) {
    expect(buf[i]).toBe(sig[i]);
  }
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  return {
    width: view.getUint32(16, false),
    height: view.getUint32(20, false),
  };
}

function readIcoSizes(buf: Uint8Array): Array<{ width: number; height: number }> {
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  expect(view.getUint16(0, true)).toBe(0); // reserved
  expect(view.getUint16(2, true)).toBe(1); // type = ICO
  const count = view.getUint16(4, true);
  const sizes: Array<{ width: number; height: number }> = [];
  for (let i = 0; i < count; i++) {
    const off = 6 + i * 16;
    sizes.push({
      width: buf[off] === 0 ? 256 : buf[off],
      height: buf[off + 1] === 0 ? 256 : buf[off + 1],
    });
  }
  return sizes;
}

describe("web favicon alignment with macOS app logo", () => {
  it("declares yi-agent favicon and apple-touch-icon links without vite.svg", () => {
    const html = readIndexHtml();
    expect(html).not.toContain("vite.svg");
    expect(html).toMatch(
      /<link\s+rel="icon"\s+href="\/favicon\.ico"\s+sizes="16x16 32x32"\s*\/>/,
    );
    expect(html).toMatch(
      /<link\s+rel="icon"\s+type="image\/png"\s+sizes="32x32"\s+href="\/favicon-32x32\.png"\s*\/>/,
    );
    expect(html).toMatch(
      /<link\s+rel="apple-touch-icon"\s+sizes="180x180"\s+href="\/apple-touch-icon\.png"\s*\/>/,
    );
  });

  it("ships valid icon assets in desktop/public within size budget and removes vite.svg", () => {
    expect(existsSync(`${publicDir}/vite.svg`)).toBe(false);

    const ico = readFileSync(`${publicDir}/favicon.ico`);
    const png32 = readFileSync(`${publicDir}/favicon-32x32.png`);
    const apple180 = readFileSync(`${publicDir}/apple-touch-icon.png`);

    expect(readIcoSizes(ico)).toEqual([
      { width: 16, height: 16 },
      { width: 32, height: 32 },
    ]);
    expect(readPngDimensions(png32)).toEqual({ width: 32, height: 32 });
    expect(readPngDimensions(apple180)).toEqual({ width: 180, height: 180 });

    const totalBytes = ico.byteLength + png32.byteLength + apple180.byteLength;
    expect(totalBytes).toBeLessThan(60 * 1024);
  });
});
