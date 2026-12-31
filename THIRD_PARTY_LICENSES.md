# Third-party licences

The Universal Download Engine itself is MIT licensed (see `LICENSE`). This file lists every
third-party component the **current build** depends on, plus the optional components the
architecture reserves a place for. Licences were read from each project's `LICENSE` file or
GitHub API metadata during Phase 0.

## Linked dependencies of the current workspace

| Crate | Licence | Used by | Notes |
| --- | --- | --- | --- |
| `tokio` | MIT | all crates | async runtime |
| `tokio-util` | MIT | `ude-engine` | cancellation token |
| `reqwest` | MIT OR Apache-2.0 | `ude-net` | HTTP/1.1 + HTTP/2 client |
| `hyper` (via reqwest) | MIT | `ude-net` | protocol implementation |
| `rustls`, `webpki-roots` (via reqwest) | MIT OR Apache-2.0, MPL-2.0 (webpki-roots data) | `ude-net` | TLS |
| `ring` (via rustls) | ISC, MIT, OpenSSL licence for some assembly | `ude-net` | crypto primitives |
| `futures-util` | MIT OR Apache-2.0 | `ude-net`, `ude-engine` | stream adapters |
| `bytes` | MIT | `ude-net` | byte buffers |
| `serde`, `serde_json` | MIT OR Apache-2.0 | all crates | serialization |
| `url`, `idna` | MIT OR Apache-2.0 | `ude-security`, `ude-net` | URL parsing |
| `thiserror` | MIT OR Apache-2.0 | all crates | error derive |
| `async-trait` | MIT OR Apache-2.0 | `ude-protocols` | async trait objects |
| `rusqlite` (bundled) | MIT | `ude-storage` | database driver; `libsqlite3-sys` bundles SQLite (public domain) |
| `sha2` | MIT OR Apache-2.0 | `ude-integrity` | SHA-256/SHA-512 |
| `blake3` | CC0-1.0 OR Apache-2.0 | `ude-integrity` | BLAKE3 |

All of the above are permissive and compatible with shipping the engine under MIT, including
inside closed-source applications. An exact, version-pinned inventory (SBOM) is generated in
CI from `cargo metadata`/`cargo deny` once the dependency set grows beyond this list.

## Optional components (architecture ready, not in the current build)

| Component | Licence | Integration plan | Licence impact |
| --- | --- | --- | --- |
| `librqbit` | Apache-2.0 | optional crate behind `ProtocolAdapter` for BitTorrent and magnet links | none (permissive, linked) |
| `libcurl` | curl licence (MIT/X-style) | optional adapter for FTP/FTPS/HTTP3 experiments | none (permissive, linked) |
| `yt-dlp` | Unlicense (public domain) | optional **external process** invoked by a media adapter | none (separate process, unmodified) |
| FFmpeg | LGPL-2.1-or-later (LGPL build) or GPL-2.0-or-later (GPL build, e.g. with `--enable-gpl`) | optional **external binary** used to merge separate audio/video streams | none for our MIT code; we do not link FFmpeg. Distributors must honour the licence of whichever FFmpeg build they ship or point users to |
| OpenSSH / `russh` (SFTP) | BSD / Apache-2.0 | optional adapter for SFTP | none |
| [dzhng/deep-research](https://github.com/dzhng/deep-research) | MIT | the iterative query → search → learn → deepen loop in `deploy/petros-download-resolver.js` was adapted from it (no code from its dependencies is linked; the repository is cloned beside this project as `deep-research/`) | none (permissive; attribution kept here and in the resolver source) |

Notes on copyleft:

- aria2 (GPL-2.0) and Gopeed (GPL-3.0) are **reference implementations and benchmark
  subjects only**; no code from them is linked or copied into the engine.
- Process isolation (calling `yt-dlp` or `ffmpeg`) keeps GPL/LGPL code out of the linked
  graph, but it does not by itself settle every obligation for a *shipped* FFmpeg binary.
  The engine ships neither binary; the desktop/mobile apps will either download them on
  demand or ask the user to point at an installed copy, and will record which licence that
  copy carries.

## Trademarks

Product names (YouTube, Vimeo, BitTorrent, etc.) are used descriptively only. Nothing in
this project implies endorsement, and media extraction is designed to respect platform
terms, copyright, authentication requirements and regional restrictions without bypassing
DRM or paywalls.
