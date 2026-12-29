# ADR-0001 — Architecture of the Universal Download Engine

- Status: accepted
- Date: Phase 0
- Scope: engine core, protocol layer, storage, bindings, optional components

## Context

We need one download engine that can be embedded in-process by any application
(AIGAMERIA, Petros, browsers, AI agents, installers, file managers) and also power a
standalone download manager. The brief fixes the priorities: lightweight, fast, secure,
cross-platform, modular, open-source, and honest about what is not implemented.

Hard constraints discovered during Phase 0:

1. The engine must not require IDM, XDM, aria2 or any external binary at runtime.
2. Mobile background execution is an OS decision, not an engine feature; on iOS a download
   only continues while the process is scheduled, so the engine API must make
   pause/persist/resume cheap and explicit (`shutdown()` keeps every byte).
3. The engine runs on the device we already have (iOS, no shell). Verification therefore
   happens in CI on Linux, macOS and Windows, and tests must not depend on the internet.

## Decision 1 — Language and runtime

Rust (edition 2021) on Tokio, one shared `reqwest` client (`hyper` + `rustls`).

- Rejected: Go (Gopeed's choice) — heavier binaries and a runtime/GC in every embedding app.
- Rejected: C++ (aria2's choice) — memory safety of a parser-heavy, network-facing library.
- Rejected: libcurl as the default backend. libcurl (curl licence, permissive) is a sound
  optional adapter for protocols `reqwest` does not cover, but two networking layers would
  duplicate connection pools, DNS caching and TLS state. One layer (`reqwest`) for the core;
  libcurl stays an optional feature, not a default dependency.
- TLS uses `rustls` (no OpenSSL build dependency, identical behaviour on all three OSes).

## Decision 2 — Segmentation: work stealing, not fixed splits

A file is planned into at most `connections` segments (never below `min_segment_size *
2`... see `plan_segments`). Workers claim segments from a `SegmentPool`. If a worker has no
work while another connection is draining a segment that is still worth splitting, the pool
halves that segment's *remaining* range and hands the tail to the idle worker. The victim
never writes past its new end because it re-reads the end after every chunk and clamps.

Why not a static split with a retry queue (the classic IDM approach): a slow connection
keeps its whole slice, and a fast one sits idle at the end. Why not one byte-range queue of
tiny chunks (aria2's model): request overhead and complexity grow, and small chunks are
worse than a few big ones on high-latency links. Work stealing gets most of the benefit of
both with an order of magnitude less machinery, and it degrades to a single segment for
small files (no extra connections, no extra round trips).

Connection count is capped (`default_connections = 4`, `max_connections = 8`), and the
engine never assumes more connections is faster: a server without range support automatically
runs one stream.

## Decision 3 — Direct-to-final-file writing with `.part` staging

Bytes are written with positioned writes (`FileExt::write_at` on Unix,
`FileExt::seek_write` on Windows) into a preallocated `<name>.part` file, and renamed to
`<name>` only when complete. This gives:

- no temporary-file concatenation step,
- safe concurrent writers at disjoint offsets,
- no partial or corrupt file at the final name (a failed checksum leaves the `.part` behind),
- cheap resume: the segment table plus each segment's `written` counter is the resume state.

Preallocation uses `set_len`, which reserves space on the filesystems that support sparse
files without forcing zeros to be written first.

## Decision 4 — State in SQLite, one row per segment

`ude-storage` keeps tasks and segments in SQLite (`rusqlite`, bundled). Progress counters
are persisted about once per second, and always on pause/cancel/completion. On resume the
engine probes again and compares `ETag` and total size; if either changed, the old segments
are discarded and the file restarts instead of being glued together from two versions.

Rejected: a JSON sidecar per download — requires its own atomic-rename dance, breaks under
concurrency, and is slower to scan for `list`.

## Decision 5 — Protocol adapters behind one trait

```rust
#[async_trait]
pub trait ProtocolAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn supports(&self, url: &Url) -> bool;
    async fn probe(&self, url: &Url) -> Result<ProbeInfo, ProtocolError>;
    async fn fetch(&self, url: &Url, range: Option<(u64, u64)>) -> Result<Fetched, ProtocolError>;
}
```

The engine only ever sees this trait. A protocol that is not compiled in produces an
accurate explanation (`protocol 'ftp' cannot be downloaded by this build: the FTP adapter is
optional and not compiled into this build`) instead of a generic failure. That is what makes
optional components genuinely removable: a minimal build is `ude-engine` + `ude-protocols`
with only `HttpAdapter` registered, and it links no torrent, media or multimedia code.

## Decision 6 — Security defaults for untrusted URLs

`ude-security` validates URLs *before* the engine reads anything (and on every redirect hop
through reqwest's custom redirect policy):

- only `http`/`https`; `file:`, `javascript:` and unknown schemes are rejected at the API,
- with the default policy, loopback, RFC1918, CGNAT, link-local, multicast, documentation
  and IPv4-mapped-IPv6 addresses are refused (SSRF), and `https → http` redirects are
  blocked; embedders on a LAN opt in with `allow_private_networks(true)`,
- filenames are reduced to one path component: separators, control characters, Windows
  device names, leading/trailing dots are handled; `safe_join` re-checks,
- `Accept-Encoding: identity` is always sent so byte offsets in ranged requests stay true,
- downloaded files are never executed.

Known limitation, recorded rather than hidden: DNS names are checked by name (`localhost`,
`*.localhost`) and literal IPs are checked directly; a public hostname that resolves to a
private address is not yet resolved-and-pinned before connecting. That needs a resolver hook
and is on the security follow-up list.

## Decision 7 — Bindings strategy

- Rust SDK (`ude-sdk`) is the reference surface and the only one implemented today.
- The stable boundary for other languages is the same `DownloadEngine` surface:
  `initialize`, `download`, `pause`, `resume`, `cancel`, `retry`, `delete`, `getTask`,
  `listTasks`, `setPriority`, `setDownloadDirectory`, `setBandwidthLimit`,
  `verifyIntegrity`, `getSpeed`, `getETA`, `getProgress`, `subscribeToEvents`, `shutdown`.
- Planned binding mechanics: UniFFI for Swift/Kotlin, wasm-bindgen for JavaScript, C ABI
  header for C/C++ and Flutter FFI. None of this is claimed until it builds and passes tests
  on the target platform.

## Decision 8 — Optional components and licence isolation

| Component | Licence | How it is integrated | Effect on our licence |
| --- | --- | --- | --- |
| `reqwest`/`hyper`/`rustls` | MIT/Apache-2.0, ISC | linked dependency | none |
| `rusqlite` (bundled SQLite) | MIT, SQLite public domain | linked dependency | none |
| `sha2`, `blake3` | MIT/Apache-2.0, CC0/Apache-2.0 | linked dependency | none |
| `librqbit` (BitTorrent) | Apache-2.0 | optional crate, linked | none |
| `libcurl` (optional backend) | curl licence (MIT/X-style) | optional crate, linked | none |
| `yt-dlp` | Unlicense | optional **external process**, JSON/CLI protocol | none (process isolation) |
| FFmpeg | LGPL-2.1+ or GPL-2.0+ depending on build flags | optional external binary | none if we ship/point at an LGPL build; a GPL FFmpeg build is the user's choice, we never link it |
| aria2 / Gopeed (reference implementations only) | GPL-2.0 / GPL-3.0 | **not linked**, used for benchmarking only | none |

Process isolation does not automatically remove GPL obligations, so the design keeps every
GPL-licensed tool out of the linked dependency graph: `yt-dlp` and FFmpeg are invoked as
optional external programs by a media adapter that is not part of the minimal build.

## Consequences

- The engine is one binary-friendly library with no global state; embedding apps pay only
  for the adapters they enable.
- Correctness of resume/corruption handling lives in one place (the segment pool + store),
  not in each protocol adapter.
- Adding a protocol means adding one adapter crate; adding a platform means adding bindings
  over the same surface.
- The trade-off: the HTTP path uses one networking stack, so HTTP/3 support depends on the
  `reqwest`/`hyper` stack rather than a system library. If HTTP/3 becomes a hard requirement
  the QUIC adapter can be added behind the same trait.
