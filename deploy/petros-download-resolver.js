// petros-download resolver: runs on the aipetros.xyz server, bound to
// 127.0.0.1:8097 behind nginx at /petros-download/api/.
// GET /resolve?url=...  -> runs yt-dlp and answers { url, filename } where url
//                          is this server's /media proxy for the direct stream.
// GET /media?url=...    -> streams that direct URL through this server with
//                          Range support (googlevideo URLs are tied to the
//                          server's IP, so the browser cannot fetch them).
const http = require("http");
const https = require("https");
const { execFile } = require("child_process");

const PORT = Number(process.env.PORT || 8097);
const YTDLP = process.env.YTDLP || "/usr/local/bin/yt-dlp";

function send(res, code, body) {
  const text = JSON.stringify(body);
  res.writeHead(code, {
    "Content-Type": "application/json",
    "Access-Control-Allow-Origin": "*",
    "Cache-Control": "no-store",
  });
  res.end(text);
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
    if (url.pathname !== "/resolve") return send(res, 404, { error: "not found" });
    const target = url.searchParams.get("url") || "";
    if (!/^https?:\/\//i.test(target)) return send(res, 400, { error: "url required" });

    execFile(
      YTDLP,
      ["-J", "--no-playlist", "--no-warnings", target],
      { timeout: 90000, maxBuffer: 64 * 1024 * 1024 },
      (error, stdout, stderr) => {
        if (error) {
          const last = String(stderr || error.message)
            .trim()
            .split("\n")
            .pop();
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
        const audioOnly = formats
          .filter((f) => f.url && f.vcodec === "none" && f.acodec !== "none")
          .sort((a, b) => (b.filesize || 0) - (a.filesize || 0));
        const pick = progressive[0] || audioOnly[0];
        if (!pick) {
          return send(res, 422, { error: "only separate video and audio streams; needs ffmpeg merge" });
        }
        const extension = pick.ext || info.ext || "mp4";
        const title =
          String(info.title || "video")
            .replace(/[\\/:*?"<>|]+/g, " ")
            .trim()
            .slice(0, 80) || "video";
        const media =
          "/petros-download/api/media?url=" + encodeURIComponent(pick.url);
        send(res, 200, { url: media, filename: `${title}.${extension}` });
      },
    );
  })
  .listen(PORT, "127.0.0.1", () => console.log(`petros-download resolver on ${PORT}`));
