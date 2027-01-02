#!/usr/bin/env node
// End-to-end test of the automatic pipeline in deploy/petros-download-resolver.js.
//
// Spawns three things on loopback: a mock file host (a real ranged file, a
// XFileSharing-style token page, and a CAPTCHA page that only answers its 302
// to a correct answer with the session cookie), a fake yt-dlp (search entries,
// progressive formats, split formats, a download that writes its output file,
// and a bot-check download that fails with a sign-in wall) and the resolver
// itself pointed at all of them. Then it drives the whole chain over HTTP:
//
//   resolve      a direct file, a token page
//   /run?q=URL   → resolving → download started (stream link or server job)
//   /run?q=TEXT  → searching → best link picked → download started
//   bot-check    → job pauses as needs_human with a small /view
//   CAPTCHA run  → needs_human → /view shows the image → /run/answer → started
//   wrong answer → run ends with an error, not a hang
//   split video  → server job downloads and merges → /merged serves the bytes
//
// Everything external (search engines, archive.org, Firecrawl, the AI gateway,
// the link engine) is switched off with env vars, so the test is deterministic.

const { spawn } = require("child_process");
const http = require("http");
const fs = require("fs");
const os = require("os");
const path = require("path");

if (process.platform === "win32") {
  console.log("skip: the test drives sh shell shims");
  process.exit(0);
}

const RESOLVER = path.join(__dirname, "petros-download-resolver.js");

let failed = 0;
function check(name, ok, detail) {
  if (ok) {
    console.log("ok   - " + name);
  } else {
    failed += 1;
    console.log("FAIL - " + name + (detail !== undefined ? " :: " + JSON.stringify(detail).slice(0, 400) : ""));
  }
}

function sleep(ms) {
  return new Promise((done) => setTimeout(done, ms));
}

function freePort() {
  return new Promise((resolve, reject) => {
    const server = http.createServer(() => {});
    server.listen(0, "127.0.0.1", () => {
      const port = server.address().port;
      server.close(() => resolve(port));
    });
    server.on("error", reject);
  });
}

function request(port, pathname, params = {}, options = {}) {
  return new Promise((resolve, reject) => {
    const search = new URLSearchParams(params).toString();
    const target = "http://127.0.0.1:" + port + pathname + (search ? "?" + search : "");
    const req = http.request(
      target,
      { method: options.method || "GET", headers: options.headers || {} },
      (response) => {
        const chunks = [];
        response.on("data", (chunk) => chunks.push(chunk));
        response.on("end", () => {
          const body = Buffer.concat(chunks);
          const type = String(response.headers["content-type"] || "");
          resolve({
            status: response.statusCode,
            type,
            location: response.headers.location || "",
            json: () => {
              try {
                return JSON.parse(body.toString("utf8"));
              } catch {
                return null;
              }
            },
            text: () => body.toString("utf8"),
            bytes: body,
          });
        });
      },
    );
    req.on("error", reject);
    req.setTimeout(options.timeout || 30000, () => req.destroy(new Error("test request timeout")));
    if (options.body) req.write(options.body);
    req.end();
  });
}

async function until(label, probe, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  while (Date.now() < deadline) {
    try {
      last = await probe();
      if (last.done) return last.value;
    } catch {}
    await sleep(200);
  }
  throw new Error("timed out waiting for " + label + (last ? " :: " + JSON.stringify(last.value).slice(0, 200) : ""));
}

// ------------------------------------------------------------------ mock host
const FILE_BYTES = Buffer.alloc(4096);
for (let i = 0; i < FILE_BYTES.length; i += 1) FILE_BYTES[i] = i % 251;

const TOKEN_PAGE = `<!doctype html><html><head><title>OK File</title></head><body>
<h1>ok.bin</h1>
<form method="post" action="/page/ok">
<input type="hidden" name="op" value="download2">
<input type="hidden" name="id" value="abc123">
<input type="hidden" name="dl_token" value="tok1">
<input type="hidden" name="rand" value="r1">
<button data-dl-token="tok1" data-code="abc123" data-rand="r1" data-referer="" data-method="Free download">Download</button>
</form></body></html>`;

const captchaPage = () => `<!doctype html><html><head><title>Protected File</title></head><body>
<h1>movie-pack.zip</h1>
<form method="post" action="/page/captcha">
<input type="hidden" name="op" value="download2">
<input type="hidden" name="id" value="cap1">
<input type="text" name="captcha" value="">
<img src="/img/captcha.png" alt="code">
<button>Download</button>
</form></body></html>`;

const wrongPage = () => `<!doctype html><html><head><title>Wrong code</title></head><body>
<p class="text-red">Wrong security code</p>${captchaPage()}</body></html>`;

const watchPage = () => "<!doctype html><html><head><title>Watch</title></head><body>player here</body></html>";

function startMockHost() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const url = new URL(req.url, "http://mock");
      let body = "";
      req.on("data", (chunk) => (body += chunk));
      req.on("end", () => {
        const answer = (code, headers, data) => {
          res.writeHead(code, { "Access-Control-Allow-Origin": "*", ...headers });
          res.end(data);
        };
        const html = (text) =>
          answer(200, { "Content-Type": "text/html; charset=utf-8", "Content-Length": String(Buffer.byteLength(text)) }, text);
        const cookies = String(req.headers.cookie || "");

        if (url.pathname === "/files/ok.bin") {
          const range = /bytes=(\d*)-(\d*)/.exec(String(req.headers.range || ""));
          if (range && (range[1] !== "" || range[2] !== "")) {
            const start = range[1] === "" ? 0 : Number(range[1]);
            const end = Math.min(range[2] === "" ? FILE_BYTES.length - 1 : Number(range[2]), FILE_BYTES.length - 1);
            return answer(start > 0 || end < FILE_BYTES.length - 1 ? 206 : 200, {
              "Content-Type": "application/octet-stream",
              "Accept-Ranges": "bytes",
              "Content-Range": `bytes ${start}-${end}/${FILE_BYTES.length}`,
              "Content-Length": String(end - start + 1),
            }, FILE_BYTES.subarray(start, end + 1));
          }
          return answer(200, {
            "Content-Type": "application/octet-stream",
            "Accept-Ranges": "bytes",
            "Content-Length": String(FILE_BYTES.length),
          }, FILE_BYTES);
        }
        if (url.pathname === "/page/ok" && req.method === "GET") return html(TOKEN_PAGE);
        if (url.pathname === "/page/ok" && req.method === "POST") {
          const fields = new URLSearchParams(body);
          if (fields.get("op") === "download2" && fields.get("dl_token") === "tok1" && fields.get("id") === "abc123") {
            return answer(302, { Location: "/files/ok.bin", "Content-Length": "0" }, "");
          }
          return html(wrongPage());
        }
        if (url.pathname === "/page/captcha" && req.method === "GET") {
          return answer(200, {
            "Content-Type": "text/html; charset=utf-8",
            "Set-Cookie": "sid=" + Math.random().toString(36).slice(2),
            "Content-Length": String(Buffer.byteLength(captchaPage())),
          }, captchaPage());
        }
        if (url.pathname === "/page/captcha" && req.method === "POST") {
          const fields = new URLSearchParams(body);
          if (cookies.includes("sid=") && fields.get("captcha") === "1234" && fields.get("op") === "download2") {
            return answer(302, { Location: "/files/ok.bin", "Content-Length": "0" }, "");
          }
          return html(wrongPage());
        }
        if (url.pathname === "/img/captcha.png") {
          return answer(200, { "Content-Type": "image/png", "Content-Length": "8" }, Buffer.from([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]));
        }
        if (url.pathname.startsWith("/watch")) return html(watchPage());
        return answer(404, { "Content-Length": "0" }, "");
      });
    });
    server.listen(0, "127.0.0.1", () => resolve(server));
  });
}

// ----------------------------------------------------------------- fake tools
const fakeYtdlp = (base) => `#!/bin/sh
mode=info
prev=""
for a in "$@"; do
  if [ "$prev" = "-o" ]; then mode=download; out="$a"; fi
  prev="$a"
done
base="\${MOCK_BASE:-${base}}"
if [ "$mode" = download ]; then
  case "$*" in
    *v=botcheck*) echo "ERROR: Sign in to confirm you're not a bot" >&2; exit 1 ;;
  esac
  file=$(printf '%s' "$out" | sed 's/%(ext)s/mkv/')
  printf 'MERGED-MKV-CONTENT' > "$file"
  echo "[download] 100.0% of ~ 0.01MiB"
  echo "[Merger] Merging formats into \\"$file\\""
  exit 0
fi
target=""
for a in "$@"; do case "$a" in -*) ;; *) target="$a" ;; esac; done
case "$target" in
  ytsearch*)
    cat <<JSON
{"_type":"playlist","entries":[
 {"id":"v1","title":"Sample Video 2024 1080p","url":"$base/watch?v=v1","duration":600,"view_count":1000},
 {"id":"v2","title":"Sample Video trailer","url":"$base/watch?v=v2","duration":60,"view_count":9000}
]}
JSON
    ;;
  *v=botcheck*|*v=split*)
    title=Split
    case "$target" in *v=botcheck*) title=Locked ;; esac
    cat <<JSON
{"title":"$title Clip","ext":"mp4","formats":[
 {"format_id":"137","ext":"mp4","height":1080,"vcodec":"avc1","acodec":"none","url":"$base/files/ok.bin?part=v"},
 {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":2048,"url":"$base/files/ok.bin?part=a"}]}
JSON
    ;;
  *v=*)
    cat <<JSON
{"title":"Sample Video","ext":"mp4","formats":[
 {"format_id":"18","ext":"mp4","height":720,"vcodec":"avc1","acodec":"mp4a","url":"$base/files/ok.bin?whole=1","filesize":4096}]}
JSON
    ;;
  *) echo "ERROR: unsupported: $target" >&2; exit 1 ;;
esac
`;

const fakeFfmpeg = `#!/bin/sh
if [ "$1" = "-version" ]; then echo "ffmpeg fake 1.0"; exit 0; fi
inputs=""
last=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "-i" ]; then inputs="$inputs $arg"; fi
  last="$arg"
  prev="$arg"
done
cat $inputs > "$last"
`;

async function waitFor(port, pathname) {
  return until("resolver to answer " + pathname, async () => {
    const response = await request(port, pathname);
    return { done: response.status === 200, value: response.status };
  });
}

async function main() {
  const mock = await startMockHost();
  const mockPort = mock.address().port;
  const base = "http://127.0.0.1:" + mockPort;

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "resolver-test-"));
  const write = (name, body) => {
    const file = path.join(dir, name);
    fs.writeFileSync(file, body);
    fs.chmodSync(file, 0o755);
    return file;
  };
  const ytdlp = write("fake-yt-dlp.sh", fakeYtdlp(base));
  const ffmpeg = write("fake-ffmpeg.sh", fakeFfmpeg);
  fs.writeFileSync(path.join(dir, "hosts.json"), "{}");

  const resolverPort = await freePort();
  const child = spawn(
    process.execPath,
    [RESOLVER],
    {
      env: {
        ...process.env,
        PORT: String(resolverPort),
        YTDLP: ytdlp,
        FFMPEG: ffmpeg,
        PETROS_AI_URL: "http://127.0.0.1:9/v1/chat/completions",
        PETROS_NO_NET: "1",
        PETROS_ENGINE_PORT: "9",
        PETROS_HOSTS_FILE: path.join(dir, "hosts.json"),
        MOCK_BASE: base,
      },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  let resolverLog = "";
  child.stdout.on("data", (chunk) => (resolverLog += chunk));
  child.stderr.on("data", (chunk) => (resolverLog += chunk));

  try {
    await waitFor(resolverPort, "/hosts");

    // 1. A direct file answers with a byte-confirmed proxy link.
    const direct = await request(resolverPort, "/resolve", { url: base + "/files/ok.bin" });
    const directJson = direct.json();
    check(
      "resolve: direct file gives a confirmed link and filename",
      direct.status === 200 && directJson && !directJson.error && /\/media\?url=/.test(directJson.url) && directJson.direct === base + "/files/ok.bin" && directJson.filename === "ok.bin",
      directJson,
    );

    // 2. A token download page is posted back the way its own button does.
    const token = await request(resolverPort, "/resolve", { url: base + "/page/ok" });
    const tokenJson = token.json();
    check(
      "resolve: token page → generic form → 302 → direct link",
      tokenJson && !tokenJson.error && tokenJson.direct === base + "/files/ok.bin" && tokenJson.filename === "ok.bin",
      tokenJson,
    );

    // 3. A URL run: resolve → download started (a confirmed stream link).
    const runUrl = await request(resolverPort, "/run", { q: base + "/watch?v=v1" });
    const runUrlJson = runUrl.json();
    check("run: a URL run is created and answers an id", runUrl.status === 200 && !!runUrlJson.id, runUrlJson);
    const finishedUrl = await until("url run to finish", async () => {
      const snapshot = (await request(resolverPort, "/run", { id: runUrlJson.id })).json();
      return { done: snapshot.state !== "running", value: snapshot };
    });
    check(
      "run: URL → resolved → download started with a media link",
      finishedUrl.state === "started" && finishedUrl.result && finishedUrl.result.kind === "file" && /\/media\?url=/.test(finishedUrl.result.url) && finishedUrl.result.filename === "Sample Video.mp4",
      finishedUrl,
    );
    check(
      "run: the automatic steps are reported",
      finishedUrl.steps.some((step) => /resolving/.test(step)) && finishedUrl.steps.some((step) => /download started/.test(step)),
      finishedUrl.steps,
    );

    // 4. A search run: the sources are searched, the best link wins, the
    //    download starts — no human touch anywhere.
    const runSearch = await request(resolverPort, "/run", { q: "Sample Video 2024" });
    const runSearchJson = runSearch.json();
    const finishedSearch = await until("search run to finish", async () => {
      const snapshot = (await request(resolverPort, "/run", { id: runSearchJson.id })).json();
      return { done: snapshot.state !== "running", value: snapshot };
    });
    check(
      "run: search → best link (the film, not its trailer) → started",
      finishedSearch.state === "started" && finishedSearch.result && finishedSearch.result.filename === "Sample Video.mp4",
      finishedSearch,
    );
    check(
      "run: the search steps name the best pick",
      finishedSearch.steps.some((step) => /searching/.test(step)) && finishedSearch.steps.some((step) => /best video/.test(step)),
      finishedSearch.steps,
    );

    // 5. A download that hits a bot wall pauses as needs_human with a view.
    const runBot = await request(resolverPort, "/run", { q: base + "/watch?v=botcheck" });
    const runBotJson = runBot.json();
    const botStatus = await until("bot-check job to pause", async () => {
      const snapshot = (await request(resolverPort, "/run", { id: runBotJson.id })).json();
      const jobId = snapshot.result && snapshot.result.status ? new URLSearchParams(snapshot.result.status.split("?")[1]).get("id") : "";
      if (!jobId) return { done: false, value: snapshot };
      const status = (await request(resolverPort, "/status", { id: jobId })).json();
      return { done: status.state === "needs_human", value: { snapshot, status, jobId } };
    });
    check(
      "run: bot-check download → needs_human with a reason",
      botStatus.status.state === "needs_human" && /sign in/i.test(botStatus.status.human.reason),
      botStatus.status,
    );
    const botView = await request(resolverPort, "/view", { id: botStatus.jobId });
    check(
      "run: the small view opens for the human step",
      botView.status === 200 && /text\/html/.test(botView.type) && botView.text().includes(botStatus.status.human.reason.slice(0, 20)),
      botView.text().slice(0, 200),
    );

    // 6. A CAPTCHA page: the run pauses, the view serves the image, the
    //    answer continues the run automatically to a started download.
    const runCaptcha = await request(resolverPort, "/run", { q: base + "/page/captcha" });
    const runCaptchaJson = runCaptcha.json();
    const paused = await until("captcha run to pause", async () => {
      const snapshot = (await request(resolverPort, "/run", { id: runCaptchaJson.id })).json();
      return { done: snapshot.state !== "running", value: snapshot };
    });
    check(
      "run: captcha page → needs_human with a small view",
      paused.state === "needs_human" && /\/view\?id=/.test(paused.view),
      paused,
    );
    const view = await request(resolverPort, "/view", { id: runCaptchaJson.id });
    const viewHtml = view.text();
    check(
      "view: shows the challenge image and the answer field",
      view.status === 200 && viewHtml.includes("/challenge?id=") && viewHtml.includes('id="answer"') && viewHtml.includes("ادامه"),
      viewHtml.slice(0, 300),
    );
    const image = await request(resolverPort, "/challenge", { id: runCaptchaJson.id });
    check(
      "challenge: the image is fetched through the server",
      image.status === 200 && /image\//.test(image.type) && image.bytes.length === 8,
      { status: image.status, type: image.type, bytes: image.bytes.length },
    );
    const answered = await request(resolverPort, "/run/answer", { id: runCaptchaJson.id, answer: "1234" });
    const answeredJson = answered.json();
    check(
      "run: the human answer resumes the run automatically",
      answeredJson && (answeredJson.state === "started" || answeredJson.state === "running"),
      answeredJson,
    );
    const finishedCaptcha = await until("answered run to finish", async () => {
      const snapshot = (await request(resolverPort, "/run", { id: runCaptchaJson.id })).json();
      return { done: snapshot.state !== "running", value: snapshot };
    });
    check(
      "run: after the answer the file is confirmed and download starts",
      finishedCaptcha.state === "started" && finishedCaptcha.result && finishedCaptcha.result.direct === base + "/files/ok.bin" && finishedCaptcha.result.filename === "movie-pack.zip",
      finishedCaptcha,
    );

    // 7. A wrong answer ends the run with a clear error, never a hang.
    const runWrong = await request(resolverPort, "/run", { q: base + "/page/captcha" });
    const runWrongJson = runWrong.json();
    await until("wrong-answer run to pause", async () => {
      const snapshot = (await request(resolverPort, "/run", { id: runWrongJson.id })).json();
      return { done: snapshot.state !== "running", value: snapshot };
    });
    const wrong = await request(resolverPort, "/run/answer", { id: runWrongJson.id, answer: "9999" });
    const wrongJson = wrong.json();
    check(
      "run: a rejected answer ends the run with an error",
      wrongJson && wrongJson.state === "error" && /not accepted/.test(wrongJson.error),
      wrongJson,
    );

    // 8. A split video: the server itself downloads and merges, /merged serves
    //    the finished bytes with Range support.
    const merged = await request(resolverPort, "/resolve", { url: base + "/watch?v=split" });
    const mergedJson = merged.json();
    check(
      "resolve: split video → server job started with status",
      mergedJson && !mergedJson.error && /\/merged\?id=/.test(mergedJson.url) && /\/status\?id=/.test(mergedJson.status) && mergedJson.filename === "Split Clip.mkv",
      mergedJson,
    );
    const mergedId = new URLSearchParams(mergedJson.url.split("?")[1]).get("id");
    const mergedStatus = await until("merge job to finish", async () => {
      const status = (await request(resolverPort, "/status", { id: mergedId })).json();
      return { done: status.state === "ready" || status.state === "error", value: status };
    });
    check("job: the server download reaches ready", mergedStatus.state === "ready", mergedStatus);
    const mergedFile = await request(resolverPort, "/merged", { id: mergedId });
    check(
      "job: the merged file is served with its bytes",
      mergedFile.status === 200 && mergedFile.text() === "MERGED-MKV-CONTENT",
      mergedFile.text().slice(0, 60),
    );

    // 9. Housekeeping answers.
    const noQuery = await request(resolverPort, "/run", {});
    check("run: a run without q is rejected", noQuery.status === 400, noQuery.json());
    const missing = await request(resolverPort, "/run", { id: "nobody" });
    check("run: an unknown run id is reported", missing.status === 404, missing.json());
    const badStatus = await request(resolverPort, "/status", { id: "nobody" });
    check("status: an unknown job id is reported", badStatus.status === 404, badStatus.json());
  } finally {
    child.kill("SIGKILL");
    mock.close();
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch {}
  }

  if (resolverLog.trim()) {
    console.log("\n--- resolver log ---\n" + resolverLog.trim().slice(0, 2000));
  }
  if (failed) {
    console.log(`\n${failed} check(s) failed`);
    process.exit(1);
  }
  console.log("\nall checks passed");
}

main().catch((error) => {
  console.error("test crashed:", error);
  process.exit(1);
});
