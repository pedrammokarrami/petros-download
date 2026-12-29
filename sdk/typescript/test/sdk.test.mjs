import test from "node:test";
import assert from "node:assert/strict";

import { DownloadEngine, normalizeBase, progressOf } from "../index.js";

const TOKEN = "secret-token-123456";

function makeService(handlers) {
  const calls = [];
  const fetchImpl = async (url, init = {}) => {
    const path = url.replace("http://127.0.0.1:8737", "");
    calls.push({ path, method: init.method ?? "GET", body: init.body ? JSON.parse(init.body) : undefined, headers: init.headers });
    const key = `${init.method ?? "GET"} ${path.split("?")[0]}`;
    const handler = handlers[key] ?? handlers["*"];
    const result = handler ? handler({ path, body: init.body ? JSON.parse(init.body) : undefined }) : { body: {} };
    return new Response(JSON.stringify(result.body ?? {}), {
      status: result.status ?? 200,
      headers: { "content-type": "application/json" },
    });
  };
  return { calls, fetchImpl };
}

test("rejects non-loopback service urls", () => {
  assert.equal(normalizeBase("http://127.0.0.1:8737/"), "http://127.0.0.1:8737");
  assert.equal(normalizeBase("http://localhost:9000"), "http://localhost:9000");
  assert.throws(() => normalizeBase("http://example.com"), /loopback/);
});

test("download returns a task that drives the service", async () => {
  let status = "queued";
  const service = makeService({
    "POST /downloads": () => ({ status: 201, body: { id: "task-1" } }),
    "GET /downloads/task-1": () => ({
      body: {
        id: "task-1",
        status,
        downloaded: 512,
        total_size: 1024,
        speed_bps: 256,
        eta_secs: 2,
        connections: 4,
      },
    }),
    "POST /downloads/task-1/pause": () => ({ body: { ok: true } }),
    "POST /downloads/task-1/resume": () => ({ body: { ok: true } }),
    "POST /downloads/task-1/priority": () => ({ body: { ok: true } }),
    "POST /downloads/task-1/verify": () => ({ body: { matches: true, algorithm: "sha256" } }),
    "DELETE /downloads/task-1": () => ({ body: { deleted: "task-1" } }),
  });
  const engine = await DownloadEngine.create({ baseUrl: "http://127.0.0.1:8737", token: TOKEN, fetchImpl: service.fetchImpl });
  const task = await engine.download({ url: "https://example.com/file.zip", filename: "file.zip", priority: "high" });
  assert.equal(task.id, "task-1");
  assert.equal(service.calls[0].headers.Authorization, `Bearer ${TOKEN}`);
  assert.deepEqual(service.calls[0].body, { url: "https://example.com/file.zip", filename: "file.zip", priority: "high" });

  const progress = await task.progress();
  assert.equal(progress.percentage, 50);
  assert.equal(progress.speedBps, 256);
  assert.equal(progress.etaSeconds, 2);

  await task.pause();
  assert.equal(service.calls.at(-1).path, "/downloads/task-1/pause");

  status = "completed";
  const finished = await task.wait({ timeoutMs: 2000, pollMs: 5 });
  assert.equal(finished.status, "completed");
  assert.ok(service.calls.some((c) => c.path === "/downloads/task-1/pause"));

  await task.resume();
  await task.setPriority("low");
  assert.equal((await task.verify()).matches, true);
  await task.delete(true);
  const deleteCall = service.calls.at(-1);
  assert.equal(deleteCall.method, "DELETE");
  assert.equal(deleteCall.path, "/downloads/task-1?delete_file=1");
});

test("surfaces service errors", async () => {
  const service = makeService({
    "GET /downloads": () => ({ status: 401, body: { error: "missing or invalid bearer token" } }),
  });
  const engine = await DownloadEngine.create({ baseUrl: "http://127.0.0.1:8737", token: "wrong", fetchImpl: service.fetchImpl });
  await assert.rejects(() => engine.listTasks(), /bearer token/);
});

test("subscribe forwards websocket events to listeners", async () => {
  class FakeSocket {
    constructor(url) {
      this.url = url;
      this.listeners = {};
      FakeSocket.last = this;
    }
    addEventListener(name, fn) {
      this.listeners[name] = fn;
    }
    emit(payload) {
      this.listeners.message({ data: JSON.stringify(payload) });
    }
    close() {
      this.closed = true;
    }
  }
  const engine = await DownloadEngine.create({
    baseUrl: "http://127.0.0.1:8737",
    token: TOKEN,
    fetchImpl: async () => new Response("{}"),
    WebSocketImpl: FakeSocket,
  });
  const seen = [];
  const subscription = engine.subscribe((event) => seen.push(event));
  assert.equal(FakeSocket.last.url, `ws://127.0.0.1:8737/events?token=${TOKEN}`);
  FakeSocket.last.emit({ type: "progress", id: "task-1", progress: { percentage: 10 } });
  subscription.addListener((event) => seen.push({ second: event.type }));
  FakeSocket.last.emit({ type: "updated", task: { id: "task-1" } });
  assert.equal(seen.length, 3);
  assert.equal(seen[0].type, "progress");
  assert.equal(seen[2].second, "updated");
  subscription.close();
  assert.equal(FakeSocket.last.closed, true);
});

test("progressOf handles unknown totals", () => {
  assert.deepEqual(progressOf({ downloaded: 10, total_size: null, speed_bps: 0, eta_secs: null, connections: 1 }), {
    downloaded: 10,
    total: null,
    percentage: 0,
    speedBps: 0,
    etaSeconds: null,
    connections: 1,
  });
});
