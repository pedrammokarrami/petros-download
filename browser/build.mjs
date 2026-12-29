// Assembles browser/dist/<browser> from the shared sources and that browser's
// manifest, and validates the manifest before anything can be loaded.
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = dirname(fileURLToPath(import.meta.url));
const browsers = ["chromium", "firefox", "safari"];
const shared = ["api.js", "background.js", "popup.js", "popup.html", "popup.css"];
const required = ["manifest_version", "name", "version", "permissions", "background", "action"];

for (const browser of browsers) {
  const out = join(root, "dist", browser);
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  for (const file of shared) cpSync(join(root, "shared", file), join(out, file));

  const manifest = JSON.parse(readFileSync(join(root, browser, "manifest.json"), "utf8"));
  for (const key of required) {
    if (!(key in manifest)) throw new Error(`${browser}: manifest is missing "${key}"`);
  }
  if (manifest.manifest_version !== 3) throw new Error(`${browser}: manifest must be MV3`);
  const hosts = manifest.host_permissions ?? [];
  if (hosts.length === 0) throw new Error(`${browser}: manifest declares no host_permissions`);
  for (const host of hosts) {
    if (!/^http:\/\/(127\.0\.0\.1|localhost)\//.test(host)) {
      throw new Error(`${browser}: host_permissions must stay on loopback, found ${host}`);
    }
  }
  if (manifest.permissions.includes("<all_urls>")) {
    throw new Error(`${browser}: <all_urls> is not allowed`);
  }
  writeFileSync(join(out, "manifest.json"), JSON.stringify(manifest, null, 2));
  console.log(`built browser/dist/${browser} (${shared.length} files + manifest)`);
}
