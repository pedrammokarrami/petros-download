#!/usr/bin/env node
// Extracts every inline <script> of index.html and syntax-checks it, so a
// one-line slip in the page cannot ship silently (the page has no build step).
const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");

const html = fs.readFileSync(path.join(__dirname, "..", "index.html"), "utf8");
const matches = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)]
  .filter((match) => !/\bsrc\s*=/.test(match[1]) && match[2].trim().length > 0);
if (!matches.length) {
  console.error("no inline script found in index.html");
  process.exit(1);
}
let failures = 0;
matches.forEach((match, index) => {
  const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), "page-js-")), `inline-${index}.js`);
  fs.writeFileSync(file, match[2]);
  const check = spawnSync(process.execPath, ["--check", file], { encoding: "utf8" });
  if (check.status !== 0) {
    failures += 1;
    console.error(`FAIL - inline script #${index}\n${check.stderr || check.stdout}`);
  } else {
    console.log(`ok   - inline script #${index} (${match[2].length} chars)`);
  }
});
if (failures) process.exit(1);
console.log(`all ${matches.length} inline script(s) pass`);
