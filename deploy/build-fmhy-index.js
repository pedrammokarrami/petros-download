// Builds the FMHY source index for the deep research service: every external
// link on the wiki pages of https://fmhy.net (the site's own sitemap says which
// pages those are), with the text it is shown with and the page it was found
// on. The resolver reads the written file (fmhy-links.json) beside server.js and
// searches it as one more source beside Archive.org and the web.
//
// Usage: node build-fmhy-index.js [out.json]
const fs = require("fs");
const https = require("https");

const BASE = "https://fmhy.net";
const OUT = process.argv[2] || "fmhy-links.json";
const MAX_PAGES = 80;
const MAX_LINKS = 60000;
const MAX_BYTES = 12 * 1024 * 1024;
// Navigation and community links that sit on every page rather than being a
// resource of their own.
const SKIP_HOSTS = new Set([
  "fmhy.net",
  "www.fmhy.net",
  "discord.gg",
  "discord.com",
  "twitter.com",
  "x.com",
  "reddit.com",
  "fmhy.beehiiv.com",
  "bsky.app",
]);
const PAGES_SKIPPED = [/^\/posts\//, /^\/other\/(contributing|discord|FAQ)$/, /^\/privacy$/, /^\/feedback$/, /^\/sandbox$/];

function fetchText(target, redirects = 0) {
  return new Promise((resolve, reject) => {
    let url;
    try {
      url = new URL(target);
    } catch {
      return reject(new Error("bad url " + target));
    }
    const req = https.request(
      url,
      {
        headers: {
          "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
          Accept: "text/html,application/xhtml+xml,application/xml,*/*",
        },
      },
      (response) => {
        const status = response.statusCode || 0;
        if ([301, 302, 303, 307, 308].includes(status) && response.headers.location && redirects < 4) {
          response.resume();
          return resolve(fetchText(new URL(response.headers.location, target).toString(), redirects + 1));
        }
        const chunks = [];
        let size = 0;
        response.on("data", (chunk) => {
          size += chunk.length;
          if (size <= MAX_BYTES) chunks.push(chunk);
        });
        response.on("end", () => resolve({ status, body: Buffer.concat(chunks).toString("utf8") }));
      },
    );
    req.on("error", reject);
    req.setTimeout(30000, () => req.destroy(new Error("timeout")));
    req.end();
  });
}

function decodeEntities(text) {
  return String(text || "")
    .replace(/&amp;/g, "&")
    .replace(/&#38;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'")
    .replace(/&#x2F;/gi, "/")
    .replace(/&nbsp;/g, " ");
}

function cleanUrl(url) {
  url.hash = "";
  for (const key of [...url.searchParams.keys()]) {
    if (/^(utm_|ref$|ref_|mc_|fbclid$|gclid$)/i.test(key)) url.searchParams.delete(key);
  }
  return url.toString();
}

// Every link on a wiki page keeps the section heading it sits under ("ROM
// Sites", "Emulators", "Iconic Sites" …) so a search can reach the whole list
// of a topic, not just the links whose own text happens to contain the words.
function extractLinks(html, page) {
  const out = [];
  let section = "";
  const re = /<h([1-4])\b[^>]*>([\s\S]*?)<\/h\1>|<a\b([^>]*?)\bhref\s*=\s*"([^"]+)"[^>]*>([\s\S]*?)<\/a>/gi;
  let match;
  while ((match = re.exec(html))) {
    if (match[1]) {
      const heading = decodeEntities(String(match[2]).replace(/<[^>]+>/g, " ")).replace(/\s+/g, " ").trim();
      if (heading) section = heading.slice(0, 90);
      continue;
    }
    const raw = decodeEntities(match[4]).trim();
    if (!/^https?:\/\//i.test(raw)) continue;
    let url;
    try {
      url = new URL(raw);
    } catch {
      continue;
    }
    const host = url.hostname.toLowerCase().replace(/^www\./, "");
    if (SKIP_HOSTS.has(host)) continue;
    if (host === "github.com" && /^\/(fmhy|FREEMEDIAHECKYEAH)(\/|$)/i.test(url.pathname)) continue;
    const title = decodeEntities(match[5].replace(/<[^>]+>/g, " ")).replace(/\s+/g, " ").trim().slice(0, 140);
    out.push({ u: cleanUrl(url), t: title, p: page, s: section });
  }
  return out;
}

async function main() {
  const sitemap = await fetchText(BASE + "/sitemap.xml");
  const pages = [];
  const locs = sitemap.status === 200 ? sitemap.body.match(/<loc>([^<]+)<\/loc>/gi) || [] : [];
  for (const loc of locs) {
    const link = decodeEntities(loc.replace(/<\/?loc>/gi, "").trim());
    if (!link.startsWith(BASE)) continue;
    const path = link.slice(BASE.length) || "/";
    if (PAGES_SKIPPED.some((pattern) => pattern.test(path))) continue;
    if (!pages.includes(path)) pages.push(path);
  }
  if (!pages.length) pages.push("/", "/file-tools", "/downloading", "/video", "/audio", "/gaming", "/reading");
  const chosen = pages.slice(0, MAX_PAGES);
  console.log("fmhy pages to read:", chosen.length);

  const seen = new Map();
  const readPages = [];
  const queue = chosen.slice();
  const worker = async () => {
    for (;;) {
      const page = queue.shift();
      if (!page) return;
      try {
        const response = await fetchText(BASE + (page === "/" ? "/" : page));
        if (response.status !== 200) continue;
        readPages.push(page);
        for (const link of extractLinks(response.body, page)) {
          if (seen.size >= MAX_LINKS) break;
          const key = link.u + "|" + link.s;
          const known = seen.get(key);
          if (!known) seen.set(key, link);
          else if (!known.t && link.t) known.t = link.t;
        }
      } catch (error) {
        console.log("skip", page, String((error && error.message) || error));
      }
    }
  };
  await Promise.all([worker(), worker(), worker(), worker()]);

  const links = [...seen.values()];
  const hosts = [...new Set(links.map((link) => new URL(link.u).hostname.toLowerCase().replace(/^www\./, "")))].sort();
  const index = { source: BASE, generatedAt: Date.now(), pages: readPages.length, hosts, links };
  fs.writeFileSync(OUT, JSON.stringify(index));
  console.log("fmhy pages read:", readPages.length, "| links:", links.length, "| hosts:", hosts.length, "| bytes:", fs.statSync(OUT).size);
}

main().catch((error) => {
  console.error("fmhy index failed:", (error && error.stack) || error);
  process.exit(1);
});
