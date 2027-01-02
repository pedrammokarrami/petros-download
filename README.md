# Universal Download Engine

One embeddable download engine in Rust, and (later) a beautiful application on top of it.

The engine is the product. It is a library: an application links it in-process, queues
downloads through a small SDK, and gets segmented, resumable, integrity-checked downloads
without installing IDM, XDM, aria2 or any other external download manager.

**Status: Phase 0 (research + architecture) done, Phase 1 vertical slice working.**
HTTP/HTTPS segmented downloads, pause/resume, restart recovery, checksum verification, the
CLI and the integration test suite are implemented and exercised on Linux, macOS and Windows
in CI. Everything else in the brief (desktop UI, mobile apps, other protocols, browser
extension, MCP) is planned, not built — see [Roadmap](#roadmap-and-what-is-not-built-yet).

## What works today

| Capability | State | Where |
| --- | --- | --- |
| HTTP/HTTPS downloads (HTTP/1.1 + HTTP/2, HTTP/3 where the server offers it) | working | `core/networking`, `core/protocols` |
| Byte-range probing: size, `Accept-Ranges`, ETag, Last-Modified, Content-Disposition | working | `core/networking` |
| Dynamic segmentation with work stealing (adaptive to connection speed) | working | `core/engine/src/segmentation.rs` |
| Single-connection fallback when ranges are unsupported, and streaming for unknown size | working | `core/engine/src/runner.rs` |
| Direct-to-file writes at fixed offsets, preallocated `.part`, atomic rename | working | `core/storage` |
| Pause / resume / cancel / retry / delete, persisted in SQLite | working | `core/engine`, `core/storage` |
| Resume after application restart (segments + counters survive) | working | `core/storage` + tests |
| ETag / size change detection on resume (restarts instead of corrupting) | working | `core/engine/src/runner.rs` |
| SHA-256 / SHA-512 / BLAKE3 verification before finalizing | working | `core/integrity` |
| Priority scheduler + concurrency cap + global bandwidth limit | working | `core/engine` |
| SSRF / private-network / path-traversal / hostile filename protection | working | `core/security` |
| HLS (`.m3u8`) and MPEG-DASH (`.mpd`) playlists downloaded into one file | working | `core/protocols/src/streaming.rs` |
| Optional media pages (YouTube and hundreds of other sites) through an external yt-dlp, split streams merged with FFmpeg | working (needs yt-dlp installed; `sh tools/install-ytdlp.sh`) | `core/protocols/src/media.rs` |
| Optional loopback local service (HTTP + WebSocket events, bearer token) | working | `integrations/local-service` |
| Optional MCP server (stdio JSON-RPC) for AI agents | working | `integrations/mcp` |
| Rust SDK + CLI + third-party embedding example | working | `sdk/rust`, `integrations/cli` |
| Desktop UI, mobile apps, TypeScript/Swift/Kotlin SDKs, FTP/SFTP/BitTorrent, MCP, browser extension | **not built yet** | see roadmap |

## Quick start

```bash
# everything: build + all tests (unit + integration against a loopback HTTP server)
cargo build --workspace
cargo test --workspace

# the CLI
cargo run -p ude-cli -- download https://example.com/file.zip --dir ./out --connections 4
cargo run -p ude-cli -- list
cargo run -p ude-cli -- verify ./out/file.zip --sha256 <hex>

# optional media extraction (YouTube and other video pages): installs yt-dlp
# and FFmpeg, the engine uses them automatically when they are on PATH
sh tools/install-ytdlp.sh

# embed the engine in another Rust program (no UI, no daemon)
cargo run -p ude-sdk --example embed_app -- https://example.com/file.zip ./out
```

The CLI queues a download and prints live progress, speed, ETA and connection count; the
`.part` file is renamed only after every byte arrived and the checksum (when given) matched.

## Embedding

```rust
use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, TaskStatus};

let engine = DownloadEngine::create_with(
    EngineConfig::default()
        .with_download_dir("/tmp/downloads")
        .with_db("/tmp/downloads/ude.sqlite")
        .allow_private_networks(true),
)
.await?;

let task = engine
    .download(DownloadRequest::new("https://example.com/file.zip").with_connections(4))
    .await?;

let mut events = engine.subscribe();          // Added / Updated / Progress / Removed
let done = task.wait().await?;                // Completed | Failed | Canceled | Paused
assert_eq!(done.status, TaskStatus::Completed);
```

`Engine` owns no global state: several engines (one per app, per test) can live in one
process, and an engine can be shut down while the host keeps running.

## Repository layout

```
core/security      untrusted URL / filename policy (SSRF, traversal, sanitising)
core/integrity     SHA-256, SHA-512, BLAKE3 streaming verification
core/storage       SQLite task + segment store, positioned FileWriter
core/networking    reqwest-based HTTP client: probe, range fetch, redirect policy, backoff
core/protocols     ProtocolAdapter trait + registry + HTTP adapter
core/engine        the engine: types, scheduler, task runner, segmentation pool
sdk/rust           DownloadEngine / DownloadTask facade + embedding example
integrations/cli   `ude` command line tool
integrations/local-service  optional loopback HTTP + WebSocket service (`ude-service`)
integrations/mcp   optional MCP server over stdio (`ude-mcp`)
tests/integration  loopback HTTP test server + integration tests
docs/              architecture decision records and research
.github/workflows  cross-platform CI (Linux, macOS, Windows)
```

Optional adapters (`core/torrent`, `core/media`, FTP/SFTP) are meant to be separate crates
that are simply absent from a minimal build; the engine only knows `ProtocolAdapter`.

## Design in one paragraph

A task is probed, split into a small number of byte segments, and written straight to a
preallocated `.part` file at fixed offsets (`pwrite`/`seek_write`, no shared seek cursor).
Workers claim segments from a pool; when a worker runs out of work while another connection
is still draining a large segment, the pool cuts that segment's tail in half and hands it
over, so faster connections end up carrying more of the file and a slow connection can never
stall the download. Every segment's `written` counter is persisted, so pause, cancel and a
hard process restart all resume from the exact byte without re-downloading or corrupting
anything. The final file appears only after all bytes are on disk, fsynced, and — when a
checksum was given — verified. See [docs/ADR-0001-architecture.md](docs/ADR-0001-architecture.md).

## Roadmap and what is not built yet

Delivered: Phase 0 and the Phase 1 HTTP slice listed above. The rest is sequenced as
roadmap tickets in the app that hosts this project: desktop Tauri application, TypeScript /
Swift / Kotlin / Flutter / C++ bindings, Android and iOS apps, BitTorrent and magnet links,
HLS/DASH, FTP/SFTP/WebDAV, browser extension, MCP server, local service, benchmarks and
packaging.

Nothing is labelled supported until its integration test passes in CI.

## License

MIT — see [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
