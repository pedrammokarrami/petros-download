# Security policy

Downloaded URLs are untrusted input. This document states the protections that are
implemented today, the ones planned, and how to report a problem.

## Reporting

Open a private security advisory on the repository (GitHub → Security → Report a
vulnerability). Include the version, the platform, a minimal reproduction and the impact.

## Implemented protections

- **Scheme allow-list** — only `http` and `https` reach the network; `file:`, `javascript:`
  and everything else is rejected at the API with an explicit message.
- **SSRF guard** — with the default policy, loopback (`127.0.0.0/8`, `::1`), RFC1918,
  CGNAT (`100.64.0.0/10`), link-local (`169.254.0.0/16`, `fe80::/10`), unique-local
  (`fc00::/7`), `0.0.0.0/8`, multicast, documentation and reserved ranges are refused, as
  are `localhost`, `*.localhost` and IPv4-mapped IPv6 forms. Embedders on a LAN opt in with
  `allow_private_networks(true)`.
- **Redirect validation** — every redirect hop is re-validated by the same policy inside
  reqwest's redirect callback; more than 10 hops fails the request; `https → http`
  downgrades are refused by default.
- **Path traversal and hostile filenames** — filenames from URLs, `Content-Disposition`
  headers or API callers are reduced to a single path component: separators, control
  characters, Windows-reserved characters and device names (`CON`, `NUL`, `COM1`…),
  leading dots and trailing dots/spaces are handled; length is capped while keeping the
  extension. `safe_join` re-checks the final component before any file is opened.
- **No auto-execution** — a downloaded file is written and renamed; nothing is executed or
  opened by the engine.
- **Integrity before finalization** — the `.part` file is renamed to its final name only
  after the byte count matches and, when a checksum was given, after SHA-256/SHA-512/BLAKE3
  verification passes. A mismatch leaves the `.part` file and marks the task failed.
- **TLS** — verified by default through rustls; verification is never disabled by the engine.
- **Corruption on resume** — a changed `ETag` or size on resume discards the old segments
  and restarts, instead of joining bytes from two versions of a file.
- **Rate / retry control** — bounded retries with exponential backoff (250 ms → 8 s) and a
  bounded connection count avoid hammering a server or a metered connection.
- **Hostile headers** — `Content-Disposition` parsing does not trust the server; the
  filename is sanitized exactly like a URL-derived one.

## Local service and MCP permission model

- `ude-service` refuses to bind anything but a loopback address and refuses tokens shorter than
  16 characters. Every route, including the WebSocket `/events` stream, requires
  `Authorization: Bearer <token>`.
- Callers may name a download `directory`, but it must resolve inside the engine's download
  directory (`is_within_directory` folds `.` and `..` lexically first). There is no route
  that reads, lists or deletes arbitrary paths: `DELETE` only removes a task's own files.
- `ude-mcp` (stdio JSON-RPC) exposes the same guarded operations as tools; it applies the same
  directory rule and otherwise works only on task ids. It allows private-network URLs only
  when `UDE_ALLOW_PRIVATE=1` is set, keeping the secure default.
- Neither surface starts automatically: an embedding application that does not spawn them
  has no network listener at all.

## Known gaps (planned, tracked, not claimed as done)

- A public hostname that resolves to a private address is not pinned after DNS resolution
  yet (name-based checks and literal-IP checks only). Embedders exposing arbitrary URLs to
  untrusted users should keep the default policy and treat DNS rebinding as an open item.
- Disk-exhaustion handling is reported as an ordinary write failure; a pre-flight free-space
  check against `Content-Length` is planned.
- Archive extraction (ZIP traversal) is out of scope until an archive feature exists.
- Proxy authentication beyond basic credentials, cookie jars and custom CA bundles are not
  implemented yet.

## Permissions model for future surfaces

The planned local service and MCP server are intended to bind to loopback only, require a
token for every request, and expose the engine's download operations — never arbitrary
filesystem access and never unrestricted remote management.
