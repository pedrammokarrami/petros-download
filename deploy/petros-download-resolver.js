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
        const hasVideo = formats.some((f) => f.url && f.vcodec !== "none" && f.acodec === "none");
        const hasAudio = formats.some((f) => f.url && f.vcodec === "none" && f.acodec !== "none");
        const title =
          String(info.title || "video")
            .replace(/[\\/:*?"<>|]+/g, " ")
            .trim()
            .slice(0, 80) || "video";

        if (hasVideo && hasAudio && FFMPEG) {
          const job = startJob(target, title);
          return send(res, 200, {
            url: `/petros-download/api/merged?id=${job.id}`,
            status: `/petros-download/api/status?id=${job.id}`,
            filename: `${title}.mkv`,
          });
        }
        if (progressive.length) {
          const pick = progressive[0];
          return send(res, 200, {
            url: "/petros-download/api/media?url=" + encodeURIComponent(pick.url),
            filename: `${title}.${pick.ext || info.ext || "mp4"}`,
          });
        }
        const audioOnly = formats
          .filter((f) => f.url && f.vcodec === "none" && f.acodec !== "none")
          .sort((a, b) => (b.filesize || b.filesize_approx || 0) - (a.filesize || a.filesize_approx || 0));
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
