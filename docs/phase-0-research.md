# Phase 0 research notes

Evidence collected before writing engine code. Licences were read from each project's
`LICENSE` file or GitHub API metadata on the dates noted (see the repository history).

## Reference implementations

| Project | Language | Licence | What we reuse (as a design, not as code) | What we deliberately do differently |
| --- | --- | --- | --- | --- |
| aria2 | C++ | GPL-2.0 | segment model, RPC notion, Metalink support | Rust, library-first API, embeddable, no daemon required |
| Gopeed | Go + Flutter | GPL-3.0 | protocol breadth (HTTP, BT, magnet, HLS, FTP), UI expectations | Rust core that any app links; no Flutter requirement; MIT licence |
| Motrix | JS/Electron | MIT | queue/priority UX ideas | no Electron runtime (size target 5–15 MB) |
| XDM | Java | GPL-2.0/3.0 | browser-extension-to-engine handoff pattern | in-process embedding, no JVM |
| IDM | closed | proprietary | the segmented-download UX bar | open source, cross-platform |
| yt-dlp | Python | Unlicense | media extraction (optional external tool) | not bundled into the core; invoked as an optional adapter |
| librqbit | Rust | Apache-2.0 | BitTorrent engine (optional crate) | isolated behind the protocol adapter trait |
| libcurl | C | curl licence (MIT/X-style) | optional advanced networking backend | not the default stack — one networking layer (`reqwest`) in the core |

## Dependency evaluation (core slice)

| Crate | Licence | Why adopted | Why not replaced |
| --- | --- | --- | --- |
| `tokio` | MIT | async runtime | standard, small feature flags |
| `reqwest` | MIT/Apache-2.0 | HTTP/1.1 + HTTP/2, connection pooling, redirect hooks | battle-tested hyper stack; writing our own HTTP client is not justified |
| `rustls` (via reqwest) | MIT/Apache-2.0/ISC | TLS without OpenSSL | identical behaviour on Linux/macOS/Windows |
| `rusqlite` (bundled) | MIT + SQLite public domain | persistent queue/segments | `bundled` removes the system SQLite dependency |
| `sha2`, `blake3` | MIT/Apache-2.0, CC0/Apache-2.0 | integrity checks | RustCrypto / official BLAKE3 |
| `serde`, `serde_json` | MIT/Apache-2.0 | snapshots and manifests | standard |
| `url` | MIT/Apache-2.0 | WHATWG URL parsing | same parser the HTTP stack uses |
| `thiserror` | MIT/Apache-2.0 | error types | no runtime cost |
| `async-trait` | MIT/Apache-2.0 | object-safe async protocol trait | one macro, no runtime layer |
| `futures-util` | MIT/Apache-2.0 | stream combinators over response bodies | part of the `futures` family already in the tree |
| `tokio-util` | MIT | `CancellationToken` for pause/cancel | canonical cancellation primitive |

Deliberately **not** adopted in the core: `uuid` (task ids are timestamp+counter hex),
`clap` (the CLI parses its handful of flags by hand), `anyhow` (typed errors instead),
`libtorrent`, `openssl`, `hyper` used directly.

## Platform constraints recorded in Phase 0

- **iOS**: no arbitrary background execution. A download continues only while the app may
  run (`URLSession` background sessions or a foreground/`beginBackgroundTask` window). The
  engine therefore keeps all state persisted and makes `pause`/`shutdown` cheap, and the
  iOS app will drive background transfers through `URLSession` with the engine owning the
  plan and verification once data arrives. Downloads over cellular and low-power mode need
  explicit user consent in the UI.
- **Android**: foreground service + `DOWNLOAD_WIFI_ONLY` style constraints; the engine can
  run in-process in the service. Scoped storage means the download directory must come from
  the platform APIs, never a hardcoded path (the engine has no platform paths at all).
- **Desktop**: no restrictions beyond disk space and permissions.
- **WebAssembly**: the engine's storage/network code is not wasm-friendly without a browser
  fetch adapter (no positioned writes); wasm bindings target the *planning/verification*
  surface and a browser-side adapter rather than the full engine.

## Verification strategy

- Unit tests per crate: security policy, checksum vectors, SQLite round trips, positioned
  writes, segmentation planning, segment-pool work stealing, protocol registry errors.
- Integration tests: a loopback HTTP/1.1 server in the test crate that can honour or ignore
  ranges, omit `Content-Length`, require Basic auth, redirect, force status codes, throttle
  bodies and cut a connection mid-body. Tests assert bytes on disk.
- CI: `.github/workflows/ci.yml` builds and tests the workspace on `ubuntu-latest`,
  `macos-latest` and `windows-latest`, plus a minimal-core release build that reports the
  CLI binary size.

## Performance targets vs. claims

Targets from the brief (installer 5–15 MB, idle 30–60 MB, fast start) are **targets**. The
CLI is built in release mode in CI and its size reported there; no throughput or memory
claim will be published until the benchmark suite (Phase 7) produces raw results with a
stated methodology.
