# Media extraction: what the project uses from the open-source ecosystem

Checked before adopting anything. The engine stays MIT and keeps every copyleft or heavy tool
outside its linked dependency graph.

## What the engine actually uses

| Tool / project | Licence | How it is used here | Why |
| --- | --- | --- | --- |
| [yt-dlp/yt-dlp](https://github.com/yt-dlp/yt-dlp) | Unlicense | optional external process (`UDE_YTDLP`), JSON output via `-J` | still the broadest extractor; runs as a process, so no Python in the core |
| [FFmpeg](https://ffmpeg.org) | LGPL-2.1+ or GPL-2.0+ (build dependent) | optional external process (`UDE_FFMPEG`) to merge separate video/audio streams with `-c copy` | never linked; the distributor chooses the build |
| HLS / DASH | — | built in (`core/protocols/src/streaming.rs`), no external tool | playlists are plain text and the engine already streams |

The Rust adapter (`core/protocols/src/media.rs`) never bundles these tools. It finds them on
`PATH` (or the env vars above), reads yt-dlp's format list, picks the best single-file format
or merges split streams with FFmpeg, and downloads the reported media URL through the normal
HTTP adapter so byte ranges, resume and checksums still apply. Any failure falls back to a
plain HTTP download of the URL.

## YouTube in 2026: SABR and PO tokens

YouTube's server-side adaptive streaming and proof-of-origin tokens broke the older simple
download paths. In practice a working installation now needs, next to yt-dlp itself:

- **FFmpeg** — merging separate video and audio streams (already supported here).
- **A JavaScript runtime, Deno by default** — used by yt-dlp's EJS challenge solver
  (`yt-dlp-ejs`); set with `--js-runtimes deno` or `deno` on `PATH`.
- **A PO-token provider** such as `bgutil-ytdlp-pot-provider` on cloud servers, passed through
  extractor arguments (for example `--extractor-args youtube:player_client=web`).

Because these evolve quickly, the adapter forwards any extra arguments given in
`UDE_YTDLP_ARGS` to every yt-dlp call instead of hard-coding a client or extractor:

```bash
export UDE_YTDLP=/usr/local/bin/yt-dlp
export UDE_YTDLP_ARGS="--js-runtimes deno --extractor-args youtube:player_client=web"
export UDE_FFMPEG=/usr/bin/ffmpeg
```

`UDE_YTDLP_ARGS` is split on whitespace; quote-free simple flags only.

## What the web page uses (aipetros.xyz/petros-download)

The page runs in a browser, so it cannot run yt-dlp itself. For YouTube links it asks a small
resolver that runs on the same server (`deploy/petros-download-resolver.js`, Node, behind nginx
at `/petros-download/api/`). The resolver runs `yt-dlp -J` to pick a format and then lets
**yt-dlp itself** download — and, for split video/audio, merge — the streams: the signed
googlevideo URLs in yt-dlp's JSON are tied to the server's IP and expire, and fetching them by
hand answers `403`. Split streams become a job: `/resolve` returns `/merged?id=…` plus a
`/status?id=…` endpoint the page polls, showing the server's percentage, and `/merged` serves
the finished Matroska file with Range support so the page's four ranged connections still work.
Progressive formats are proxied straight through `/media` with Range.

Because the download is finished on the server before the first byte reaches the browser, a
video takes roughly twice its own download time end to end (server fetch, then browser fetch).
The [imputnet/cobalt](https://github.com/imputnet/cobalt) API and a Piped instance remain as
fallbacks for when our own API is unreachable; cobalt is AGPL-3.0 and is only called over HTTP,
never linked or redistributed here.

## Evaluated and deliberately not used in the core

| Project | Licence | Verdict |
| --- | --- | --- |
| aria2 | GPL-2.0 | used only as a benchmark baseline (`aria2c`), never linked |
| rclone | MIT | useful for cloud remotes, out of scope for the engine; a mirror bot could call `rclone` later |
| mirror-leech Telegram bots (anasty17, WZML-X) | GPL-3.0 family | Leech/Mirror bots for a personal server; they wrap aria2/rclone, not embeddable libraries — the CLI + local service already give the same automation surface |
| cobalt (self-hosted) | AGPL-3.0 | an alternative resolver to run on one's own server; not linked because of its licence |

## Not yet verified here

No live end-to-end YouTube download has been run from this project's CI: it depends on
YouTube's current challenges and on third-party resolvers. The adapter is covered by tests
against fake `yt-dlp` and `ffmpeg` binaries only, which check the integration (arguments,
format choice, merge, fallback), not YouTube's behaviour of the day.
