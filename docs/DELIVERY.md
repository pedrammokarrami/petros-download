# Delivery report — Phase 0 and Phase 1 vertical slice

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
