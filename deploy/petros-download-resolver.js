// petros-download resolver: runs on the aipetros.xyz server, bound to
// 127.0.0.1:8391 behind nginx at /petros-download/api/.
// GET /resolve?url=...  -> runs yt-dlp and answers { url, filename }:
//                          a progressive stream through the /media proxy, or a
//                          /merged job when only separate video and audio exist
//                          (yt-dlp downloads and merges them on the server).
// GET /media?url=...    -> streams that direct URL through this server with
//                          Range support (googlevideo URLs are tied to the
//                          server's IP, so the browser cannot fetch them).
// GET /status?id=...    -> progress of a /merged job: state, pct, size, error.
// GET /merged?id=...    -> serves the merged file with Range support once the
//                          job is ready (waits for it if it is still running).
// GET /resolve?url=...  also understands file-host download pages
//                          (filekeeper.net): the page is read, its token is
//                          posted back as the page's own button does, and the
//                          302 it answers points at the real file.
const http = require("http");
const https = require("https");
const fs = require("fs");
const os = require("os");
const path = require("path");
const crypto = require("crypto");
const { execFile, spawn } = require("child_process");

const PORT = Number(process.env.PORT || 8391);
const YTDLP = process.env.YTDLP || "/usr/local/bin/yt-dlp";
const FFMPEG =
  process.env.FFMPEG ||
  ["/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"].find((p) => fs.existsSync(p)) ||
  "";
// The streams handed out by `yt-dlp -J` are signed for the server's own IP and
// expire, and fetching them by hand answers 403, so the server lets yt-dlp
// itself download and merge the two streams. YouTube's HLS (m3u8) formats and
// 1080p+ streams answer 403 from this server's IP often enough that the job
// tries a cascade: direct-https 720p first, then lower heights, then anything.
const FORMATS = [
  "bv*[height<=720][protocol=https][vcodec^=avc1]+ba[protocol=https]/bv*[height<=720][protocol=https]+ba[protocol=https]/b[height<=720][protocol=https]",
  "bv*[height<=720]+ba/b[height<=720]/b",
  "bv*[height<=480][protocol=https]+ba[protocol=https]/b[height<=480][protocol=https]",
  "bv*[height<=360][protocol=https]+ba[protocol=https]/b[height<=360][protocol=https]",
  "b[protocol=https]/b",
];
const JOB_TTL_MS = 3 * 3600 * 1000;

const jobs = new Map();

function send(res, code, body) {
  res.writeHead(code, {
    "Content-Type": "application/json",
    "Access-Control-Allow-Origin": "*",
    "Cache-Control": "no-store",
  });
  res.end(JSON.stringify(body));
}

function contentFor(file, fallback) {
  const ext = path.extname(file).toLowerCase();
  return { ".mp4": "video/mp4", ".webm": "video/webm", ".mkv": "video/x-matroska", ".m4a": "audio/mp4", ".mp3": "audio/mpeg" }[ext] || fallback;
}

function jobDir(id) {
  return path.join(os.tmpdir(), `petros-${id}`);
}

function findOutput(dir) {
  let names = [];
  try {
    names = fs.readdirSync(dir);
  } catch {
    return "";
  }
  const finals = names.filter((name) => !/\.(part|ytdl|temp)$/i.test(name));
  return finals.length ? path.join(dir, finals[0]) : "";
}

function startJob(source, title) {
  for (const job of jobs.values()) {
    if (job.source === source && (job.state === "running" || job.state === "ready")) return job;
  }
  const id = crypto.randomBytes(8).toString("hex");
  const job = {
    id,
    source,
    title,
    state: "running",
    pct: 0,
    size: 0,
    file: "",
    error: "",
    createdAt: Date.now(),
    promise: null,
  };
  jobs.set(id, job);
  const dir = jobDir(id);
  fs.mkdirSync(dir, { recursive: true });
  const attempt = (format) =>
    new Promise((resolve) => {
      const args = [
        "--no-playlist",
        "--no-warnings",
        "--newline",
        "--retries",
        "5",
        "--socket-timeout",
        "30",
        "-f",
        format,
        "--merge-output-format",
        "mkv",
        "-o",
        path.join(dir, "video.%(ext)s"),
      ];
      if (FFMPEG) args.push("--ffmpeg-location", FFMPEG);
      args.push(source);
      const child = spawn(YTDLP, args);
      let errors = "";
      const progress = (chunk) => {
        const lines = String(chunk).split(/\r?\n/);
        for (const line of lines) {
          const match = /\[download\]\s+(\d+(?:\.\d+)?)%/.exec(line);
          if (match) job.pct = Math.min(100, Math.floor(Number(match[1])));
          if (/\[Merger\]|\[VideoRemuxer\]/.test(line)) job.pct = 100;
          if (/^ERROR:/.test(line.trim())) errors = line.trim();
        }
      };
      child.stdout.on("data", progress);
      child.stderr.on("data", (chunk) => {
        errors += chunk;
        progress(chunk);
      });
      child.on("error", (error) => resolve({ code: -1, error: `yt-dlp: ${error.message}` }));
      child.on("close", (code) => {
        const lines = String(errors).trim().split(/\r?\n/).filter(Boolean);
        resolve({ code, error: lines.pop() || `yt-dlp exit ${code}` });
      });
    });
  job.promise = (async () => {
    let error = "";
    for (const format of FORMATS) {
      job.pct = 0;
      const result = await attempt(format);
      const file = result.code === 0 ? findOutput(dir) : "";
      if (file) {
        job.file = file;
        job.size = fs.statSync(file).size;
        job.pct = 100;
        job.state = "ready";
        return job;
      }
      error = result.error;
      for (const name of fs.readdirSync(dir)) fs.rmSync(path.join(dir, name), { recursive: true, force: true });
    }
    job.state = "error";
    job.error = error || "yt-dlp could not download this video";
    return job;
  })();
  job.promise.finally(() => {
    if (job.state === "error") fs.rmSync(dir, { recursive: true, force: true });
  });
  return job;
}

function serveFile(req, res, file, type) {
  const size = fs.statSync(file).size;
  const headers = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Expose-Headers": "content-length,content-range,accept-ranges,content-type,content-disposition",
    "Content-Type": type,
    "Accept-Ranges": "bytes",
  };
  const range = req.headers.range;
  if (range) {
    const match = /bytes=(\d*)-(\d*)/.exec(range);
    let start = match && match[1] ? parseInt(match[1], 10) : 0;
    let end = match && match[2] ? parseInt(match[2], 10) : size - 1;
    if (Number.isNaN(start)) start = 0;
    if (Number.isNaN(end) || end >= size) end = size - 1;
    if (start > end || start >= size) {
      res.writeHead(416, { ...headers, "Content-Range": `bytes */${size}` });
      return res.end();
    }
    res.writeHead(206, {
      ...headers,
      "Content-Range": `bytes ${start}-${end}/${size}`,
      "Content-Length": end - start + 1,
    });
    return fs.createReadStream(file, { start, end }).pipe(res);
  }
  res.writeHead(200, { ...headers, "Content-Length": size });
  fs.createReadStream(file).pipe(res);
}

function proxyMedia(req, res, target) {
  let parsed;
  try {
    parsed = new URL(target);
  } catch {
    return send(res, 400, { error: "bad url" });
  }
  if (!/^https?:$/.test(parsed.protocol)) return send(res, 400, { error: "bad scheme" });
  const headers = { "User-Agent": "Mozilla/5.0 (petros-download)" };
  if (req.headers.range) headers.Range = req.headers.range;
  const client = parsed.protocol === "http:" ? http : https;
  const upstream = client.get(parsed, { headers }, (response) => {
    const out = {
      "Access-Control-Allow-Origin": "*",
      "Access-Control-Expose-Headers": "content-length,content-range,accept-ranges,content-type,content-disposition",
      "Content-Type": response.headers["content-type"] || "application/octet-stream",
      "Accept-Ranges": "bytes",
    };
    if (response.headers["content-length"]) out["Content-Length"] = response.headers["content-length"];
    if (response.headers["content-range"]) out["Content-Range"] = response.headers["content-range"];
    res.writeHead(response.statusCode || 200, out);
    response.pipe(res);
  });
  upstream.on("error", (error) => {
    if (!res.headersSent) send(res, 502, { error: String(error.message || error) });
    else res.end();
  });
}

setInterval(() => {
  const cutoff = Date.now() - JOB_TTL_MS;
  for (const [id, job] of jobs) {
    if (job.createdAt > cutoff || job.state === "running") continue;
    jobs.delete(id);
    fs.rmSync(jobDir(id), { recursive: true, force: true });
  }
}, 15 * 60 * 1000).unref();

// Download pages such as filekeeper.net serve no file at their own URL: the
// page runs a countdown, then posts a form back to itself
// (op=download2 with the data-dl-token it was handed) and that POST answers a
// 302 to the real file, on another host. This does the same two steps.
const BROWSER_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

function request(target, options = {}) {
  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = new URL(target);
    } catch {
      return reject(new Error("bad url"));
    }
    const client = parsed.protocol === "http:" ? http : https;
    const req = client.request(parsed, { method: options.method || "GET", headers: options.headers || {} }, (response) => {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", () =>
        resolve({
          status: response.statusCode || 0,
          headers: response.headers,
          body: Buffer.concat(chunks).toString("utf8"),
        }),
      );
    });
    req.on("error", reject);
    req.setTimeout(30000, () => req.destroy(new Error("page timeout")));
    if (options.body) req.write(options.body);
    req.end();
  });
}

function attrOf(tag, name) {
  const match = new RegExp(name + '="([^"]*)"').exec(tag);
  return match ? match[1] : "";
}

function fileNameFromPage(html, target) {
  const pattern = /([^\\/:*?"<>|]+\.(?:rar|zip|7z|tar|gz|bz2|xz|zst|iso|img|apk|exe|msi|deb|rpm|dmg|ipa|mp4|mkv|webm|pdf|bin))/i;
  const byId = /id="dl-filename"[^>]*>([\s\S]*?)</.exec(html);
  const sources = [
    byId ? byId[1] : "",
    (/\btitle="([^"]+)"/.exec(html) || [])[1] || "",
    (/<h1[^>]*>([\s\S]*?)<\/h1>/.exec(html) || [])[1] || "",
    (/<title>([^<]*)<\/title>/.exec(html) || [])[1] || "",
  ];
  for (const raw of sources) {
    const text = raw.replace(/<[^>]+>/g, " ").trim();
    const match = pattern.exec(text);
    if (match) return match[1].trim();
  }
  try {
    const fromQuery = new URL(target).searchParams.get("f");
    if (fromQuery) return fromQuery;
  } catch {}
  return "download";
}

async function resolveFilekeeper(target) {
  const pageUrl = new URL(target);
  let cookies = "";
  let fileName = "";
  for (let attempt = 0; attempt < 2; attempt++) {
    // The countdown is client-side only, so the token can be posted at once;
    // if the page wants a newer one, a fresh page after the wait is tried.
    if (attempt > 0) await new Promise((done) => setTimeout(done, 5500));
    const page = await request(target, {
      headers: { "User-Agent": BROWSER_UA, Accept: "text/html", ...(cookies ? { Cookie: cookies } : {}) },
    });
    if (page.status !== 200) throw new Error(`filekeeper answered HTTP ${page.status}`);
    const fresh = [].concat(page.headers["set-cookie"] || []).map((cookie) => String(cookie).split(";")[0]).join("; ");
    if (fresh) cookies = fresh;
    const html = page.body;
    if (!fileName) fileName = fileNameFromPage(html, target);
    const anchor = html.indexOf("data-dl-token");
    if (anchor < 0) {
      const notice = (/class="[^"]*(?:text-red|error)[^"]*"[^>]*>([^<]+)</i.exec(html) || [])[1];
      if (notice) throw new Error("filekeeper: " + notice.trim());
      continue;
    }
    const tag = html.slice(html.lastIndexOf("<", anchor), html.indexOf(">", anchor) + 1);
    const fields = new URLSearchParams({
      op: "download2",
      id: attrOf(tag, "data-code"),
      rand: attrOf(tag, "data-rand"),
      dl_token: attrOf(tag, "data-dl-token"),
      referer: attrOf(tag, "data-referer"),
      method_free: attrOf(tag, "data-method") || "Free download",
      down_direct: "1",
    }).toString();
    const post = await request(target, {
      method: "POST",
      headers: {
        "User-Agent": BROWSER_UA,
        "Content-Type": "application/x-www-form-urlencoded",
        "Content-Length": String(Buffer.byteLength(fields)),
        ...(cookies ? { Cookie: cookies } : {}),
        Referer: target,
        Origin: pageUrl.origin,
      },
      body: fields,
    });
    const location = post.headers.location;
    if (location) {
      const direct = new URL(location, target).toString();
      return { url: "/petros-download/api/media?url=" + encodeURIComponent(direct), filename: fileName };
    }
  }
  throw new Error("filekeeper did not hand out a direct link");
}

// File-hosting download pages: similar sites share the same pattern (a
// token/countdown page that posts a form or links the file from script), so
// the resolver tries three things in order and learns what worked:
//   1. a rule this host taught before (hosts.json)
//   2. a generic token-form attempt (XFileSharing-style op=download2)
//   3. AI from the Petros gateway (petros-ai-api), whose answer is stored as
//      that host's rule for the next time. AI only runs when 1 and 2 miss,
//      i.e. when a download would otherwise fail.
const AI_URL = process.env.PETROS_AI_URL || "https://aipetros.xyz/v1/chat/completions";
const AI_MODEL = process.env.PETROS_AI_MODEL || "petros-auto";
const HOSTS_FILE = process.env.PETROS_HOSTS_FILE || path.join(__dirname, "hosts.json");

function mediaUrlFor(direct) {
  return "/petros-download/api/media?url=" + encodeURIComponent(direct);
}

function loadHosts() {
  try {
    const parsed = JSON.parse(fs.readFileSync(HOSTS_FILE, "utf8"));
    return parsed && typeof parsed === "object" ? parsed : {};
  } catch {
    return {};
  }
}

function saveHost(host, rule) {
  const db = loadHosts();
  db[host] = { ...rule, learnedAt: Date.now() };
  try {
    fs.writeFileSync(HOSTS_FILE, JSON.stringify(db, null, 2));
  } catch {
    // A read-only hosts file never stops a download; the rule just is not kept.
  }
}

function deleteHost(host) {
  const db = loadHosts();
  if (!(host in db)) return;
  delete db[host];
  try {
    fs.writeFileSync(HOSTS_FILE, JSON.stringify(db, null, 2));
  } catch {}
}

function cookieHeaderFrom(response) {
  return [].concat(response.headers["set-cookie"] || []).map((value) => String(value).split(";")[0]).join("; ");
}

function locationFrom(location, base) {
  try {
    return new URL(location, base).toString();
  } catch {
    return "";
  }
}

function postForm(target, fields, cookies) {
  const body = fields.toString();
  const page = new URL(target);
  return request(target, {
    method: "POST",
    headers: {
      "User-Agent": BROWSER_UA,
      "Content-Type": "application/x-www-form-urlencoded",
      "Content-Length": String(Buffer.byteLength(body)),
      ...(cookies ? { Cookie: cookies } : {}),
      Referer: target,
      Origin: page.origin,
    },
    body,
  });
}

function directFromHtml(html, base) {
  const meta = /<meta[^>]+http-equiv=["']?refresh[^"']*["']?[^>]*content=["']\s*\d+\s*;\s*url=([^"']+)["']/i.exec(html || "");
  if (meta) return locationFrom(meta[1].trim(), base);
  const js = /(?:window\.)?location(?:\.href)?\s*=\s*["']([^"']+)["']/i.exec(html || "");
  if (js) return locationFrom(js[1], base);
  return "";
}

function resolvePost(post, base) {
  if (post.headers.location) return locationFrom(post.headers.location, base);
  return directFromHtml(post.body || "", base);
}

function findFormTokens(html) {
  const attrs = {};
  for (const name of ["dl-token", "token", "code", "id", "rand", "referer", "method"]) {
    const match = new RegExp(`data-${name}="([^"]*)"`).exec(html);
    if (match) attrs[name.replace("-", "")] = match[1];
  }
  const inputs = {};
  for (const tag of html.match(/<input\b[^>]*>/gi) || []) {
    const name = attrOf(tag, "name");
    if (!name) continue;
    const type = (attrOf(tag, "type") || "hidden").toLowerCase();
    if (type !== "hidden") continue;
    inputs[name] = attrOf(tag, "value");
  }
  return { attrs, inputs };
}

async function tryGenericForm(target, html, cookies) {
  const { attrs, inputs } = findFormTokens(html);
  const fields = new URLSearchParams();
  for (const [name, value] of Object.entries(inputs)) fields.set(name, value);
  if (!fields.has("op")) fields.set("op", "download2");
  if (!fields.has("down_direct")) fields.set("down_direct", "1");
  if (!fields.has("id")) {
    let fromQuery = "";
    try {
      fromQuery = new URL(target).searchParams.get("f") || "";
    } catch {}
    fields.set("id", attrs.code || attrs.id || fromQuery);
  }
  if (attrs.token && !fields.has("dl_token")) fields.set("dl_token", attrs.token);
  if (attrs.rand && !fields.has("rand")) fields.set("rand", attrs.rand);
  if (attrs.method && !fields.has("method_free")) fields.set("method_free", attrs.method);
  if (attrs.referer && !fields.has("referer")) fields.set("referer", attrs.referer);
  const post = await postForm(target, fields, cookies);
  return resolvePost(post, target);
}

function pageSummary(html, target) {
  const forms = [];
  for (const form of (html.match(/<form\b[\s\S]*?<\/form>/gi) || []).slice(0, 6)) {
    const tag = (/<form\b[^>]*>/i.exec(form) || [""])[0];
    const inputs = [];
    for (const input of (form.match(/<(?:input|button)\b[^>]*>/gi) || []).slice(0, 24)) {
      const name = attrOf(input, "name");
      if (!name) continue;
      inputs.push({ name, type: attrOf(input, "type") || "text", value: attrOf(input, "value").slice(0, 120) });
    }
    forms.push({ action: attrOf(tag, "action") || target, method: (attrOf(tag, "method") || "GET").toUpperCase(), inputs });
  }
  const attributes = [];
  for (const match of html.matchAll(/\b(data-[a-z0-9-]+)="([^"]{1,200})"/gi)) {
    if (/token|code|rand|key|hash|method|referer/i.test(match[1])) attributes.push(match[1] + "=" + match[2]);
    if (attributes.length >= 14) break;
  }
  const links = [];
  for (const match of html.matchAll(/(?:href|src|action)="([^"]{1,300})"/gi)) {
    if (/\.(rar|zip|7z|tar\.gz|tgz|iso|mp4|mkv|apk|exe|dmg|msi|deb|rpm|pdf|bin|img)(\?|$)/i.test(match[1]) || /download/i.test(match[1])) links.push(match[1]);
    if (links.length >= 10) break;
  }
  const metas = [];
  for (const match of html.matchAll(/<meta[^>]+http-equiv=["']?refresh[^>]*content=["']([^"']+)["']/gi)) metas.push(match[1]);
  const scriptTargets = new Set();
  for (const match of html.matchAll(/(?:fetch|open)\(\s*["']([^"']{1,200})["']/gi)) scriptTargets.add(match[1]);
  return {
    forms,
    attributes,
    links,
    metas: metas.slice(0, 4),
    scriptTargets: Array.from(scriptTargets).slice(0, 8),
  };
}

function parsePlanJson(text) {
  const cleaned = String(text || "").replace(/```(?:json)?/gi, "").trim();
  const start = cleaned.indexOf("{");
  const end = cleaned.lastIndexOf("}");
  if (start < 0 || end <= start) throw new Error("AI gave no JSON plan");
  let plan;
  try {
    plan = JSON.parse(cleaned.slice(start, end + 1));
  } catch {
    throw new Error("AI plan was not valid JSON");
  }
  if (!plan || typeof plan !== "object" || !plan.mode) throw new Error("AI plan has no mode");
  return plan;
}

async function askAiPlan(target, html) {
  const summary = pageSummary(html, target);
  const prompt = [
    "A file-hosting download page did not give up its file link. Read the page summary and work out the next request that reaches the real file.",
    "PAGE URL: " + target,
    "PAGE SUMMARY: " + JSON.stringify(summary).slice(0, 6000),
    'Answer with JSON only, one of:',
    '{"mode":"post","url":"<page url>","fields":{"op":"download2","id":{"attr":"data-code"},"dl_token":{"attr":"data-dl-token"}},"reason":"..."}',
    '{"mode":"get","url":"<full url with query>","reason":"..."}',
    '{"mode":"direct","url":"<a link that is on the page>","reason":"..."}',
    '{"mode":"none","reason":"..."}',
    'Write a field value as {"attr":"data-..."} when it comes from an attribute of the page, {"param":"f"} when it comes from the query of the page URL, otherwise as a literal string.',
    "These pages usually answer a 302 to the real file after a POST back to the same page carries the token it printed (op=download2, id, dl_token, down_direct=1), so prefer mode post when the page has a token attribute or a form.",
    "Never invent a link that is not on the page; a link to another HTML page is not the file.",
  ].join("\n");
  const body = JSON.stringify({
    model: AI_MODEL,
    temperature: 0,
    max_tokens: 600,
    messages: [
      { role: "system", content: "You find the direct file link of file-hosting download pages. Answer with one JSON object only." },
      { role: "user", content: prompt },
    ],
  });
  const response = await request(AI_URL, {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: "Bearer petros-download" },
    body,
  });
  if (response.status >= 400) throw new Error("AI gateway HTTP " + response.status);
  let payload;
  try {
    payload = JSON.parse(response.body);
  } catch {
    throw new Error("AI gateway returned invalid JSON");
  }
  const choice = payload && payload.choices && payload.choices[0];
  const text = String((choice && choice.message && choice.message.content) || "");
  return parsePlanJson(text);
}

function fieldValue(spec, html, target) {
  if (typeof spec === "string") return spec;
  if (spec && typeof spec === "object") {
    if (spec.attr) {
      const match = new RegExp(spec.attr.replace(/[.*+?^${}()|[\]\\]/g, "\\$&") + '="([^"]*)"').exec(html);
      return match ? match[1] : "";
    }
    if (spec.param) {
      try {
        return new URL(target).searchParams.get(spec.param) || "";
      } catch {
        return "";
      }
    }
    if (spec.literal !== undefined) return String(spec.literal);
  }
  return "";
}

function learnFieldSpec(value, html, target) {
  const attrRe = /\b([a-z0-9:-]+)="([^"]*)"/gi;
  let match;
  while ((match = attrRe.exec(html))) {
    if (match[2] === value) return { attr: match[1] };
  }
  try {
    for (const [key, val] of new URL(target).searchParams) {
      if (key && val === value) return { param: key };
    }
  } catch {}
  return { literal: value };
}

function buildFields(specs, html, target) {
  const fields = new URLSearchParams();
  for (const [name, spec] of Object.entries(specs || {})) {
    const value = fieldValue(spec, html, target);
    if (value !== "") fields.set(name, value);
  }
  return fields;
}

async function sendPlan(plan, ctx) {
  const mode = String(plan.mode || "").toLowerCase();
  const postUrl = locationFrom(plan.url || ctx.target, ctx.target);
  const fields = buildFields(plan.fields, ctx.html, ctx.target);
  const response =
    mode === "get"
      ? await request(postUrl + (postUrl.includes("?") ? "&" : "?") + fields.toString(), {
          headers: { "User-Agent": BROWSER_UA, ...(ctx.cookies ? { Cookie: ctx.cookies } : {}), Referer: ctx.target },
        })
      : await postForm(postUrl, fields, ctx.cookies);
  return resolvePost(response, postUrl);
}

async function probeDirect(url) {
  return new Promise((resolve) => {
    let parsed;
    try {
      parsed = new URL(url);
    } catch {
      return resolve(false);
    }
    const client = parsed.protocol === "http:" ? http : https;
    const req = client.request(parsed, { method: "GET", headers: { "User-Agent": BROWSER_UA, Range: "bytes=0-0" } }, (response) => {
      const status = response.statusCode || 0;
      const type = String(response.headers["content-type"] || "");
      const isFile = status === 206 || (status === 200 && Boolean(response.headers["content-length"]) && !/html/i.test(type));
      resolve(isFile);
      response.resume();
      req.destroy();
    });
    req.on("error", () => resolve(false));
    req.setTimeout(15000, () => {
      req.destroy();
      resolve(false);
    });
    req.end();
  });
}

function learnRule(ctx, plan) {
  const mode = String(plan.mode || "").toLowerCase();
  if (mode !== "post" && mode !== "get") return;
  const specs = {};
  for (const [name, spec] of Object.entries(plan.fields || {})) {
    if (typeof spec === "string") {
      specs[name] = spec ? learnFieldSpec(spec, ctx.html, ctx.target) : { literal: "" };
    } else if (spec && typeof spec === "object") {
      if (spec.attr || spec.param) specs[name] = spec;
      else if (spec.literal !== undefined) specs[name] = { literal: String(spec.literal) };
    }
  }
  saveHost(new URL(ctx.target).hostname.toLowerCase(), { mode, fields: specs });
}

async function resolveDownloadPage(target, forceAi) {
  const page = await request(target, { headers: { "User-Agent": BROWSER_UA, Accept: "text/html,application/xhtml+xml,*/*" } });
  if (page.status >= 400) throw new Error(`page answered HTTP ${page.status}`);
  const contentType = String(page.headers["content-type"] || "").toLowerCase();
  const fileName = fileNameFromPage(page.body || "", target);
  if (contentType && !/html|xml|text\/plain/i.test(contentType)) {
    return { url: mediaUrlFor(target), filename: fileName };
  }
  const html = page.body || "";
  const host = new URL(target).hostname.toLowerCase();
  const ctx = { target, html, cookies: cookieHeaderFrom(page) };
  // A link only counts when a ranged request comes back with real file bytes,
  // so an HTML page (or an expired link) is never handed to the downloader.
  const validate = async (direct) => (direct && (await probeDirect(direct)) ? direct : "");
  if (!forceAi) {
    const rule = loadHosts()[host];
    if (rule) {
      try {
        const planned = rule.mode === "get"
          ? await sendPlan({ mode: "get", url: target, fields: rule.fields }, ctx)
          : await sendPlan({ mode: "post", url: target, fields: rule.fields }, ctx);
        const direct = await validate(planned);
        if (direct) return { url: mediaUrlFor(direct), filename: fileName };
        deleteHost(host);
      } catch {}
    }
    const generic = await validate(await tryGenericForm(target, html, ctx.cookies));
    if (generic) return { url: mediaUrlFor(generic), filename: fileName };
  }
  const plan = await askAiPlan(target, html);
  const mode = String(plan.mode || "").toLowerCase();
  let direct = "";
  if (mode === "direct" && plan.url) direct = await validate(locationFrom(plan.url, target));
  else if (mode !== "none") direct = await validate(await sendPlan(plan, ctx));
  if (direct) {
    if (mode !== "direct") learnRule(ctx, plan);
    return { url: mediaUrlFor(direct), filename: fileName };
  }
  if (forceAi) {
    const generic = await validate(await tryGenericForm(target, html, ctx.cookies));
    if (generic) return { url: mediaUrlFor(generic), filename: fileName };
  }
  throw new Error("no direct file link found on this page" + (plan && plan.reason ? ": " + plan.reason : ""));
}

function resolveWithYtdlp(target, timeoutMs = 120000) {
  return new Promise((resolve, reject) => {
    execFile(
      YTDLP,
      ["-J", "--no-playlist", "--no-warnings", target],
      { timeout: timeoutMs, maxBuffer: 64 * 1024 * 1024 },
      (error, stdout, stderr) => {
        if (error) {
          const last = String(stderr || error.message).trim().split("\n").pop();
          return reject(new Error("yt-dlp: " + last));
        }
        let info;
        try {
          info = JSON.parse(stdout);
        } catch {
          return reject(new Error("yt-dlp returned invalid JSON"));
        }
        const formats = info.formats || [];
        const progressive = formats
          .filter((f) => f.url && f.vcodec !== "none" && f.acodec !== "none")
          .sort((a, b) => (b.height || 0) - (a.height || 0));
        const hasVideo = formats.some((f) => f.url && f.vcodec !== "none" && f.acodec === "none");
        const hasAudio = formats.some((f) => f.url && f.vcodec === "none" && f.acodec !== "none");
        const title =
          String(info.title || "video")
            .replace(/[\\/:*?"<>|]+/g, " ")
            .trim()
            .slice(0, 80) || "video";

        if (hasVideo && hasAudio && FFMPEG) {
          const job = startJob(target, title);
          return resolve({
            url: `/petros-download/api/merged?id=${job.id}`,
            status: `/petros-download/api/status?id=${job.id}`,
            filename: `${title}.mkv`,
          });
        }
        if (progressive.length) {
          const pick = progressive[0];
          return resolve({
            url: "/petros-download/api/media?url=" + encodeURIComponent(pick.url),
            filename: `${title}.${pick.ext || info.ext || "mp4"}`,
          });
        }
        const audioOnly = formats
          .filter((f) => f.url && f.vcodec === "none" && f.acodec !== "none")
          .sort((a, b) => (b.filesize || b.filesize_approx || 0) - (a.filesize || a.filesize_approx || 0));
        if (audioOnly.length) {
          return resolve({
            url: "/petros-download/api/media?url=" + encodeURIComponent(audioOnly[0].url),
            filename: `${title}.${audioOnly[0].ext || "m4a"}`,
          });
        }
        reject(new Error("yt-dlp returned no downloadable format"));
      },
    );
  });
}

async function resolveAny(target, wantAi) {
  const host = new URL(target).hostname.toLowerCase();
  if (/(^|\.)(youtube\.com|youtu\.be)$/i.test(host)) return resolveWithYtdlp(target);
  if (/(^|\.)filekeeper\.net$/.test(host) && !wantAi) return resolveFilekeeper(target);
  let pageError = null;
  try {
    return await resolveDownloadPage(target, wantAi);
  } catch (error) {
    pageError = error;
  }
  if (!wantAi) {
    try {
      return await resolveWithYtdlp(target, 45000);
    } catch {}
  }
  throw pageError;
}

http
  .createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    if (url.pathname === "/media") {
      return proxyMedia(req, res, url.searchParams.get("url") || "");
    }
    if (url.pathname === "/status") {
      const job = jobs.get(url.searchParams.get("id") || "");
      if (!job) return send(res, 404, { state: "missing", error: "unknown job" });
      return send(res, 200, { state: job.state, pct: job.pct, size: job.size, error: job.error });
    }
    if (url.pathname === "/merged") {
      const job = jobs.get(url.searchParams.get("id") || "");
      if (!job) return send(res, 404, { error: "unknown job" });
      const answer = () => {
        if (job.state === "ready") return serveFile(req, res, job.file, contentFor(job.file, "video/x-matroska"));
        if (job.state === "error") return send(res, 502, { error: job.error || "merge failed" });
        return send(res, 202, { state: job.state, pct: job.pct });
      };
      if (job.state !== "running") return answer();
      job.promise.then(answer);
      return;
    }
    if (url.pathname === "/hosts") {
      return send(res, 200, { hosts: Object.keys(loadHosts()) });
    }
    if (url.pathname !== "/resolve") return send(res, 404, { error: "not found" });
    const target = url.searchParams.get("url") || "";
    if (!/^https?:\/\//i.test(target)) return send(res, 400, { error: "url required" });
    const wantAi = url.searchParams.get("ai") === "1";

    return resolveAny(target, wantAi)
      .then((media) => send(res, 200, media))
      .catch((error) => send(res, 502, { error: String(error.message || error) }));
  })
  .listen(PORT, "127.0.0.1", () => console.log(`petros-download resolver on ${PORT}`));
