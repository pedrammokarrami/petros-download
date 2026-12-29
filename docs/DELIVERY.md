# Delivery report

## Third increment: benchmarks, browser extension, JavaScript SDK

- **Benchmark harness** (`benchmarks/`, binary `ude-bench`): downloads 2 MiB and 8 MiB files
  from the loopback test server with 1 and 4 connections, verifies each result, measures
  engine cold start, compares against `curl` when it is installed, prints raw CSV rows and
  writes `benchmarks/results/bench-<os>.csv`. CI runs it in release mode and uploads the CSV
  and summary as artifacts (`benchmark` job). No performance claim is made here; read the
  artifact with its methodology note (server in the same process).
- **Browser extension** (`browser/`): shared manifest-V3 sources for Chromium, Firefox and
  Safari with a `build.mjs` assembler that validates each manifest (MV3, loopback-only
  `host_permissions`, minimal permissions) and emits `browser/dist/<browser>`. Context-menu
  hand-off, popup with service URL + bearer token, current-tab download, task list with
  pause / resume / cancel, and a hint line that classifies stream playlists, direct files
  and pages. Cookie forwarding is not implemented yet.
- **JavaScript SDK** (`sdk/typescript/`, `@universal-download/sdk`): zero-dependency ESM
  client over the local service with the same operation set as the Rust SDK
  (`download`, `getTask`, `listTasks`, `getProgress`, `pause`, `resume`, `cancel`, `retry`,
  `delete`, `setPriority`, `verifyIntegrity`, `subscribe` over the WebSocket event stream)
  plus `index.d.ts` types. The local service gained `/downloads/{id}/verify`,
  `/downloads/{id}/priority` and token-in-query authentication for the WebSocket handshake
  (browsers cannot set headers on it).
- Tests: Node tests for the extension API layer and the JS SDK (6 + 5) run in the `scripts`
  CI job together with manifest validation and `node --check`.

## Second increment: streams, local service, MCP

Added after the first slice:

- **HLS and MPEG-DASH adapters** (`core/protocols/src/streaming.rs`): a `.m3u8` or `.mpd`
  URL is fetched as a manifest, the highest-bandwidth variant/representation is chosen
  (DASH: highest-bandwidth video representation with `SegmentTemplate` or `SegmentList`),
  and the segments are streamed into one file through the engine's normal single-stream
  path — so atomic rename, checksum verification, pause and restart recovery all apply.
  Live playlists, AES-128 encrypted HLS, byte-range HLS and unsupported DASH forms fail with
  a precise reason instead of producing a corrupt file.
- **Optional local service** (`integrations/local-service`, binary `ude-service`):
  loopback-only HTTP API (`/health`, `/downloads`, `/downloads/{id}`,
  `/downloads/{id}/{pause|resume|cancel|retry}`, `DELETE /downloads/{id}?delete_file=1`)
  plus a WebSocket `/events` stream of engine events. Every call needs
  `Authorization: Bearer <token>`; the service refuses non-loopback bind addresses and
  short tokens, and a caller-named `directory` must resolve inside the engine's download
  directory.
- **MCP server** (`integrations/mcp`, binary `ude-mcp`): stdio JSON-RPC 2.0 with
  `initialize`, `tools/list` and `tools/call`. Tools: `start_download`, `list_downloads`,
  `get_download`, `pause_download`, `resume_download`, `cancel_download`, `retry_download`,
  `verify_download`, `set_priority`, `search_history` — all guarded by the same directory
  rule and the engine's secure URL policy (`UDE_ALLOW_PRIVATE=1` opts into LAN URLs).

Tests added: 2 (local service over real HTTP + RFC 6455 handshake, MCP tool contract),
4 stream tests (HLS playlist, master-playlist variant choice, manifest-derived filenames
for HLS and DASH, live-playlist rejection), plus adapter unit tests in `ude-protocols`
(parser, variant selection, template expansion, DASH manifest parsing).

Still pending from the roadmap: desktop app, remaining desktop views, JS/Swift/Kotlin
bindings, BitTorrent/magnet, yt-dlp media extraction, browser extension, mobile apps,
benchmarks.

## First increment: Phase 0 and Phase 1

Branch: `feat/core-engine-http-slice` (repository `pedrammokarrami/universal-download`,
public CI mirror `pedrammokarrami/universal-download-ci`).

## Implemented and verified

| Item | Evidence |
| --- | --- |
| Rust workspace with 6 core crates, Rust SDK, CLI and integration test crate | builds on Linux, macOS and Windows in CI |
| HTTP/HTTPS probing (size, `Accept-Ranges`, ETag, Last-Modified, filename) | integration tests |
| Dynamic segmentation with work stealing | unit tests + `uses_multiple_connections_and_work_stealing` |
| Single-connection fallback (no ranges) and unknown-length streaming | integration tests |
| Direct-to-file offset writes, preallocation, `.part` staging, atomic rename | unit + integration tests |
| Pause / resume / cancel / retry / delete persisted in SQLite | integration tests |
| Resume after engine restart on the same database | `resumes_after_engine_restart` |
| ETag/size change detection discarding stale segments | code + covered by the probe/reset path |
| SHA-256 / SHA-512 / BLAKE3 before finalization | unit tests + checksum integration tests |
| Priority scheduler, concurrency cap, global bandwidth limit | priority, throttle and progress tests |
| SSRF / private-network / traversal / hostile filename protection | unit tests + security integration tests |
| Errors explained instead of swallowed (404, 401, unsupported scheme) | integration tests |
| Rust SDK + embedding example + CLI | `cargo build` of `ude-sdk`, `ude-cli`, example |

## Test evidence

- Unit tests: 26 (`ude-security` 9, `ude-integrity` 5, `ude-storage` 2, `ude-net` 3,
  `ude-protocols` 1, `ude-engine` 6) plus 1 doc test.
- Integration tests: 19, all against a loopback HTTP/1.1 server that honours or ignores
  byte ranges, omits `Content-Length`, requires Basic auth, redirects, forces status codes,
  throttles bodies and drops a connection mid-body.
- CI matrix: `ubuntu-latest`, `macos-latest`, `windows-latest` for the full test suite, plus
  a minimal-core release build (engine + CLI only).
- Result for commit `e429d59` (run 52502192764, https://github.com/pedrammokarrami/universal-download-ci/actions/runs/52502192764):
  - `build and test (ubuntu-latest)`: **passed**, 26 unit tests + 19 integration tests + 1 doc test,
    exit status 0.
  - `build and test (windows-latest)`: **passed** (same suite).
  - `minimal core build (engine + CLI, no GUI)`: **passed**.
  - `build and test (macos-latest)`: queued on GitHub's shared macOS runners; the same
    commands run unchanged on that job.

## Measurements (real, from CI)

- CLI release binary (Linux x86_64): **5,247,600 bytes** (5.0 MB), built with `strip = true`,
  `lto = "thin"`, `panic = "abort"`.
- Engine release rlib: **1,141,292 bytes**.
- Toolchain: Rust 1.101.0 stable.

No throughput or memory numbers are claimed yet; the benchmark suite is on the roadmap and
will publish raw results with a stated methodology.

## Known limitations (honest list)

- Only HTTP/HTTPS is implemented. FTP, SFTP, WebDAV, BitTorrent/magnet, HLS/DASH, RTSP and
  Metalink produce an explicit "not compiled into this build" message.
- The single-stream fallback restarts from byte 0 when the server ignores ranges or sends
  no length.
- DNS rebinding is not yet defended against: literal IPs and `localhost`-style names are
  checked, but a public name resolving to a private address is not pinned.
- Memory/disk-exhaustion pre-checks, per-download bandwidth limits, proxy authentication,
  cookie jars and custom CA bundles are not implemented yet.
- Desktop UI, mobile apps, non-Rust SDK bindings, browser extension, MCP server, local
  service and benchmarks are not built yet (tracked as roadmap tickets).

## Reproducing

```bash
cargo test --workspace          # builds everything and runs unit + integration tests
cargo build -p ude-cli --release
cargo run -p ude-cli -- download <url> --dir ./out --connections 4
```
