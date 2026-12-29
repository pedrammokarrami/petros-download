// petros-download resolver: runs on the aipetros.xyz server, bound to
// 127.0.0.1:8391 behind nginx at /petros-download/api/.
// GET /resolve?url=...  -> runs yt-dlp and answers { url, filename }:
//                          a progressive stream through the /media proxy, or a
//                          /merged job when only separate video and audio exist
//                          and ffmpeg is installed.
// GET /media?url=...    -> streams that direct URL through this server with
//                          Range support (googlevideo URLs are tied to the
//                          server's IP, so the browser cannot fetch them).
// GET /merged?id=...    -> downloads video + audio once, merges them with
//                          ffmpeg -c copy into one Matroska file, then serves
//                          it with Range support.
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
  ["/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg"].find((p) => fs.existsSync(p)) ||
  "";

const jobs = new Map();
const building = new Map();

function send(res, code, body) {
  res.writeHead(code, {
    "Content-Type": "application/json",
    "Access-Control-Allow-Origin": "*",
    "Cache-Control": "no-store",
  });
  res.end(JSON.stringify(body));
}

function fetchToFile(target, dest, redirects = 3) {
  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = new URL(target);
    } catch {
      return reject(new Error("bad url"));
    }
    const client = parsed.protocol === "http:" ? http : https;
    const req = client.get(
      parsed,
      { headers: { "User-Agent": "Mozilla/5.0 (petros-download)" } },
      (response) => {
        const code = response.statusCode || 0;
        if (code >= 300 && code < 400 && response.headers.location && redirects > 0) {
          response.resume();
          return fetchToFile(new URL(response.headers.location, parsed).toString(), dest, redirects - 1).then(resolve, reject);
        }
        if (code !== 200 && code !== 206) {
          response.resume();
          return reject(new Error(`upstream ${code}`));
        }
        const out = fs.createWriteStream(dest);
        response.pipe(out);
        out.on("finish", () => out.close(() => resolve(dest)));
        out.on("error", reject);
      },
    );
    req.on("error", reject);
    req.setTimeout(600000, () => req.destroy(new Error("upstream timeout")));
  });
}

function runFfmpeg(args) {
  return new Promise((resolve, reject) => {
    const child = spawn(FFMPEG, args);
    let errors = "";
    child.stderr.on("data", (chunk) => {
      errors += chunk;
    });
    child.on("error", reject);
    child.on("close", (code) => {
      if (code === 0) resolve();
      else reject(new Error(errors.trim().split("\n").pop() || `ffmpeg exit ${code}`));
    });
  });
}

function ensureMerged(id) {
  if (building.has(id)) return building.get(id);
  const job = jobs.get(id);
  if (!job) return Promise.reject(new Error("unknown job"));
  const work = (async () => {
    const out = path.join(os.tmpdir(), `petros-${id}.mkv`);
    if (fs.existsSync(out) && fs.statSync(out).size > 0) return out;
    const videoPart = path.join(os.tmpdir(), `petros-${id}-v`);
    const audioPart = path.join(os.tmpdir(), `petros-${id}-a`);
    await fetchToFile(job.video, videoPart);
    await fetchToFile(job.audio, audioPart);
    await runFfmpeg(["-y", "-loglevel", "error", "-i", videoPart, "-i", audioPart, "-c", "copy", out]);
    fs.rmSync(videoPart, { force: true });
    fs.rmSync(audioPart, { force: true });
    return out;
  })();
  building.set(id, work);
  work.finally(() => building.delete(id)).catch(() => {});
  return work;
}

function serveFile(req, res, file, type) {
  const size = fs.statSync(file).size;
  const headers = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Expose-Headers": "content-length,content-range,accept-ranges,content-type,content-disposition",
    "Content-Type": type || "video/x-matroska",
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

http
  .createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    if (url.pathname === "/media") {
      return proxyMedia(req, res, url.searchParams.get("url") || "");
    }
    if (url.pathname === "/merged") {
      const id = url.searchParams.get("id") || "";
      return ensureMerged(id)
        .then((file) => serveFile(req, res, file, "video/x-matroska"))
        .catch((error) => send(res, 502, { error: String(error.message || error) }));
    }
    if (url.pathname !== "/resolve") return send(res, 404, { error: "not found" });
    const target = url.searchParams.get("url") || "";
    if (!/^https?:\/\//i.test(target)) return send(res, 400, { error: "url required" });

    execFile(
      YTDLP,
      ["-J", "--no-playlist", "--no-warnings", target],
      { timeout: 120000, maxBuffer: 64 * 1024 * 1024 },
      (error, stdout, stderr) => {
        if (error) {
          const last = String(stderr || error.message).trim().split("\n").pop();
          return send(res, 502, { error: "yt-dlp: " + last });
        }
        let info;
        try {
          info = JSON.parse(stdout);
        } catch {
          return send(res, 502, { error: "yt-dlp returned invalid JSON" });
        }
        const formats = info.formats || [];
        const progressive = formats
          .filter((f) => f.url && f.vcodec !== "none" && f.acodec !== "none")
          .sort((a, b) => (b.height || 0) - (a.height || 0));
        // Merging means downloading both streams on the server first, so for the
        // split-stream case pick the smallest video-only stream up to 720p:
        // that is the fastest to fetch and merge (a 1080p hour-long video is
        // over a gigabyte and takes minutes before the first byte is served).
        const videoCandidates = formats.filter((f) => f.url && f.vcodec !== "none" && f.acodec === "none");
        const capped = videoCandidates.filter((f) => (f.height || 0) > 0 && (f.height || 0) <= 720);
        const videoOnly = (capped.length ? capped : videoCandidates).sort(
          (a, b) => (a.filesize || a.filesize_approx || 0) - (b.filesize || b.filesize_approx || 0),
        );
        const audioOnly = formats
          .filter((f) => f.url && f.vcodec === "none" && f.acodec !== "none")
          .sort((a, b) => (b.filesize || b.filesize_approx || 0) - (a.filesize || a.filesize_approx || 0));
        const title =
          String(info.title || "video")
            .replace(/[\\/:*?"<>|]+/g, " ")
            .trim()
            .slice(0, 80) || "video";

        if (progressive.length) {
          const pick = progressive[0];
          return send(res, 200, {
            url: "/petros-download/api/media?url=" + encodeURIComponent(pick.url),
            filename: `${title}.${pick.ext || info.ext || "mp4"}`,
          });
        }
        if (videoOnly.length && audioOnly.length && FFMPEG) {
          const id = crypto.randomBytes(8).toString("hex");
          jobs.set(id, { video: videoOnly[0].url, audio: audioOnly[0].url });
          return send(res, 200, {
            url: `/petros-download/api/merged?id=${id}`,
            filename: `${title}.mkv`,
          });
        }
        if (audioOnly.length) {
          return send(res, 200, {
            url: "/petros-download/api/media?url=" + encodeURIComponent(audioOnly[0].url),
            filename: `${title}.${audioOnly[0].ext || "m4a"}`,
          });
        }
        send(res, 422, { error: "yt-dlp returned no downloadable format" });
      },
    );
  })
  .listen(PORT, "127.0.0.1", () => console.log(`petros-download resolver on ${PORT}`));
