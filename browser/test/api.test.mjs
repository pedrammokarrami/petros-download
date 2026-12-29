import test from "node:test";
import assert from "node:assert/strict";

import {
  apiFetch,
  authHeaders,
  describeUrl,
  listDownloads,
  saveSettings,
  serviceBase,
  startDownload,
  verifyTask,
} from "../shared/api.js";

const options = { serviceUrl: "http://127.0.0.1:8737/", token: "secret-token-123456" };

function fakeFetch(response, calls = []) {
  return async (url, init) => {
    calls.push([url, init]);
    return new Response(JSON.stringify(response.body ?? {}), {
      status: response.status ?? 200,
      headers: { "content-type": "application/json" },
    });
  };
}

test("only talks to loopback services", () => {
  assert.equal(serviceBase("http://127.0.0.1:8737/"), "http://127.0.0.1:8737");
  assert.equal(serviceBase("http://localhost:8737/v1/"), "http://localhost:8737/v1");
  assert.throws(() => serviceBase("http://example.com"), /loopback/);
  assert.throws(() => serviceBase("https://127.0.0.1:8737"), /http/);
});

test("builds authenticated download requests", async () => {
  const calls = [];
  const result = await startDownload(
    fakeFetch({ status: 201, body: { id: "t1" } }, calls),
    options,
    "https://example.com/file.zip",
    { filename: "file.zip", priority: "high" },
  );
  assert.equal(result.id, "t1");
  assert.equal(calls[0][0], "http://127.0.0.1:8737/downloads");
  assert.equal(calls[0][1].method, "POST");
  assert.equal(calls[0][1].headers.Authorization, "Bearer secret-token-123456");
  assert.deepEqual(JSON.parse(calls[0][1].body), {
    url: "https://example.com/file.zip",
    filename: "file.zip",
    priority: "high",
  });
  assert.equal(authHeaders("token").Authorization, "Bearer token");
});

test("surfaces the service error message", async () => {
  const fetchImpl = fakeFetch({ status: 401, body: { error: "missing or invalid bearer token" } });
  await assert.rejects(() => listDownloads(fetchImpl, options), /bearer token/);
});

test("lists tasks and verifies downloads", async () => {
  const listCalls = [];
  const tasks = await listDownloads(
    fakeFetch({ body: { tasks: [{ id: "a", status: "completed" }] } }, listCalls),
    options,
  );
  assert.equal(tasks.length, 1);
  assert.equal(listCalls[0][0], "http://127.0.0.1:8737/downloads");

  const verifyCalls = [];
  const report = await verifyTask(
    fakeFetch({ body: { matches: true } }, verifyCalls),
    options,
    "a",
  );
  assert.equal(report.matches, true);
  assert.equal(verifyCalls[0][0], "http://127.0.0.1:8737/downloads/a/verify");
  assert.equal(verifyCalls[0][1].method, "POST");
});

test("classifies urls before queuing", () => {
  assert.equal(describeUrl("https://cdn.example.com/live/index.m3u8").kind, "stream");
  assert.equal(describeUrl("https://cdn.example.com/movie/manifest.mpd").kind, "stream");
  assert.equal(describeUrl("https://example.com/releases/app.zip").kind, "file");
  assert.equal(describeUrl("https://example.com/watch?v=1").kind, "page");
  assert.equal(describeUrl("not a url").kind, "invalid");
});

test("saves normalized settings", async () => {
  const store = new Map();
  const storage = {
    get: async (keys) => Object.fromEntries(keys.filter((k) => store.has(k)).map((k) => [k, store.get(k)])),
    set: async (values) => {
      for (const [k, v] of Object.entries(values)) store.set(k, v);
    },
  };
  const saved = await saveSettings(storage, { serviceUrl: "http://localhost:8737/", token: 42 });
  assert.deepEqual(saved, { serviceUrl: "http://localhost:8737", token: "42" });
  assert.equal(store.get("token"), "42");
  const fetched = await apiFetch(
    fakeFetch({ body: { ok: true } }),
    { serviceUrl: "http://127.0.0.1:8737", token: "x" },
    "/health",
  );
  assert.equal(fetched.ok, true);
});
