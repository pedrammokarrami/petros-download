# SDK surface

The engine exposes one operation set everywhere, so an application written against the Rust
SDK maps one-to-one onto the planned Swift, Kotlin, TypeScript, Flutter and C/C++ bindings.

## Operations

| Operation | Rust (implemented) | Notes |
| --- | --- | --- |
| initialize | `DownloadEngine::create()` / `create_with(EngineConfig)` | in-process; no daemon required |
| download | `engine.download(DownloadRequest)` → `DownloadTask` | returns the existing task for an identical target |
| pause | `task.pause()` | bytes and segments are kept |
| resume | `task.resume()` | continues from the exact byte |
| cancel | `task.cancel()` | keeps the `.part` file until deleted |
| retry | `task.retry()` | requeues a failed/canceled task |
| delete | `task.delete(delete_file)` | removes state and optionally the files |
| getTask | `engine.get_task(id)` | `TaskSnapshot` |
| listTasks | `engine.list_tasks()` | ordered by creation |
| setPriority | `engine.set_priority(id, Priority)` | `low` / `normal` / `high` |
| setDownloadDirectory | `engine.set_download_directory(dir)` | applies to new downloads |
| setBandwidthLimit | `engine.set_bandwidth_limit(bps)` | global, `None` = unlimited |
| verifyIntegrity | `task.verify()` / `engine.verify_integrity(id)` | re-hashes the final file |
| getSpeed | `task.speed()` | measured bytes/second, smoothed |
| getETA | `task.eta()` | seconds, `None` when unknown |
| getProgress | `task.progress()` | bytes, percentage, speed, ETA, connections |
| subscribeToEvents | `engine.subscribe()` | `Added` / `Updated` / `Progress` / `Removed` |
| shutdown | `engine.shutdown()` | pauses running tasks, keeps all state |

## Rust (implemented — `sdk/rust`)

```rust
use ude_sdk::{DownloadEngine, DownloadRequest, EngineConfig, Priority};

let engine = DownloadEngine::create_with(
    EngineConfig::default()
        .with_download_dir("/tmp/downloads")
        .with_db("/tmp/downloads/ude.sqlite")
        .allow_private_networks(true),
).await?;

let task = engine.download(
    DownloadRequest::new("https://example.com/file.zip")
        .with_filename("file.zip")
        .with_connections(4)
        .with_priority(Priority::High)
        .with_checksum("sha256:..."),
).await?;

task.pause().await?;
task.resume().await?;
task.cancel().await?;
```

See `sdk/rust/examples/embed_app.rs` for a complete embedding application that prints live
progress and never opens a window.

## TypeScript / JavaScript (planned)

Planned shape (wasm-bindgen for the browser and Node, or the local service for full disk
access). The API is intentionally identical to the Rust one:

```ts
import { DownloadEngine } from "@universal-download/sdk";

const engine = await DownloadEngine.create({
  downloadDirectory: "/downloads",
  allowPrivateNetworks: true,
});

const task = await engine.download({
  url: "https://example.com/file.zip",
  filename: "file.zip",
  connections: "auto",
});

task.on("progress", (progress) => console.log(progress.percentage));
await task.pause();
await task.resume();
await task.cancel();
```

## Swift / Kotlin / Dart / C++ (planned)

Planned mechanisms: UniFFI for Swift and Kotlin, FFI over the same C ABI for Flutter/Dart
and C/C++, with a generated header and an ownership rule of "engine outlives tasks". The
operation table above is the contract those bindings must satisfy.

**Not yet built.** Only the Rust SDK exists and passes tests; the other bindings are on the
roadmap and will not be described as available until they build and pass tests on their
platforms.
