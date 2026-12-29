// JavaScript client for the Universal Download Engine local service
// (ude-service). It talks to a loopback service only and mirrors the Rust
// SDK's operation set; nothing here downloads bytes itself.

const LOOPBACK_HOSTS = ["127.0.0.1", "localhost", "[::1]", "::1"];

export function normalizeBase(baseUrl) {
  const text = String(baseUrl ?? "http://127.0.0.1:8737").trim();
  let url;
  try {
    url = new URL(text);
  } catch {
    throw new Error(`invalid service URL: ${text}`);
  }
  if (url.protocol !== "http:") throw new Error("the SDK only talks to http:// loopback services");
  if (!LOOPBACK_HOSTS.includes(url.hostname)) {
    throw new Error("the SDK only talks to a loopback address (127.0.0.1 or localhost)");
  }
  return `${url.protocol}//${url.host}${url.pathname.replace(/\/+$/, "")}`;
}

/** Map a TaskSnapshot from the service into the SDK's progress shape. */
export function progressOf(task) {
  const total = task.total_size ?? null;
  return {
    downloaded: task.downloaded,
    total,
    percentage: total ? Math.min(100, (task.downloaded / total) * 100) : 0,
    speedBps: task.speed_bps,
    etaSeconds: task.eta_secs,
    connections: task.connections,
  };
}

export class DownloadEngine {
  constructor({ baseUrl, token, fetchImpl, WebSocketImpl } = {}) {
    this.baseUrl = normalizeBase(baseUrl);
    this.token = token ?? "";
    this.fetchImpl = fetchImpl ?? globalThis.fetch;
    this.WebSocketImpl = WebSocketImpl ?? globalThis.WebSocket;
  }

  static async create(options = {}) {
    return new DownloadEngine(options);
  }

  async #request(method, path, body) {
    const response = await this.fetchImpl(`${this.baseUrl}${path}`, {
      method,
      headers: {
        Authorization: `Bearer ${this.token}`,
        "Content-Type": "application/json",
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    let payload = null;
    try {
      payload = text ? JSON.parse(text) : null;
    } catch {
      payload = null;
    }
    if (!response.ok) {
      throw new Error(payload?.error ?? `service answered ${response.status}`);
    }
    return payload;
  }

  async download(request) {
    const created = await this.#request("POST", "/downloads", request);
    return new DownloadTask(this, created.id);
  }

  async getTask(id) {
    return this.#request("GET", `/downloads/${encodeURIComponent(id)}`);
  }

  async listTasks() {
    const payload = await this.#request("GET", "/downloads");
    return payload?.tasks ?? [];
  }

  async getProgress(id) {
    const task = await this.getTask(id);
    return task ? progressOf(task) : null;
  }

  async pause(id) {
    await this.#request("POST", `/downloads/${encodeURIComponent(id)}/pause`);
  }

  async resume(id) {
    await this.#request("POST", `/downloads/${encodeURIComponent(id)}/resume`);
  }

  async cancel(id) {
    await this.#request("POST", `/downloads/${encodeURIComponent(id)}/cancel`);
  }

  async retry(id) {
    await this.#request("POST", `/downloads/${encodeURIComponent(id)}/retry`);
  }

  async delete(id, deleteFile = false) {
    const suffix = deleteFile ? "?delete_file=1" : "";
    await this.#request("DELETE", `/downloads/${encodeURIComponent(id)}${suffix}`);
  }

  async setPriority(id, priority) {
    await this.#request("POST", `/downloads/${encodeURIComponent(id)}/priority`, { priority });
  }

  async verifyIntegrity(id) {
    return this.#request("POST", `/downloads/${encodeURIComponent(id)}/verify`);
  }

  /** Subscribe to engine events over the service's WebSocket stream. */
  subscribe(onEvent) {
    const url = `${this.baseUrl.replace(/^http/, "ws")}/events?token=${encodeURIComponent(this.token)}`;
    const socket = new this.WebSocketImpl(url);
    const listeners = new Set([onEvent]);
    const dispatch = (raw) => {
      let event = null;
      try {
        event = JSON.parse(typeof raw === "string" ? raw : String(raw));
      } catch {
        return;
      }
      for (const listener of listeners) listener(event);
    };
    if (typeof socket.addEventListener === "function") {
      socket.addEventListener("message", (event) => dispatch(event.data));
    } else if ("onmessage" in socket) {
      socket.onmessage = (event) => dispatch(event.data);
    }
    return {
      addListener: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      close: () => socket.close(),
    };
  }
}

export class DownloadTask {
  constructor(engine, id) {
    this.engine = engine;
    this.id = id;
  }

  async snapshot() {
    return this.engine.getTask(this.id);
  }

  async progress() {
    const task = await this.snapshot();
    return task ? progressOf(task) : null;
  }

  async pause() {
    await this.engine.pause(this.id);
  }

  async resume() {
    await this.engine.resume(this.id);
  }

  async cancel() {
    await this.engine.cancel(this.id);
  }

  async retry() {
    await this.engine.retry(this.id);
  }

  async verify() {
    return this.engine.verifyIntegrity(this.id);
  }

  async setPriority(priority) {
    await this.engine.setPriority(this.id, priority);
  }

  async delete(deleteFile = false) {
    await this.engine.delete(this.id, deleteFile);
  }

  /** Wait until the task leaves the queued/active states. */
  async wait({ timeoutMs = 0, pollMs = 100 } = {}) {
    const started = Date.now();
    for (;;) {
      const task = await this.snapshot();
      if (!task) return null;
      if (["completed", "failed", "canceled", "paused"].includes(task.status)) return task;
      if (timeoutMs > 0 && Date.now() - started > timeoutMs) {
        throw new Error(`download ${this.id} is still ${task.status} after ${timeoutMs} ms`);
      }
      await new Promise((resolve) => setTimeout(resolve, pollMs));
    }
  }
}
