// Shared logic between the popup and the background worker.
// Every request goes to a loopback service and carries the bearer token.

export const DEFAULT_SERVICE = "http://127.0.0.1:8737";
export const STREAM_EXTENSIONS = [".m3u8", ".mpd"];
export const FILE_EXTENSIONS = [
  ".zip", ".7z", ".rar", ".tar", ".gz", ".xz", ".iso", ".dmg", ".exe", ".msi", ".deb", ".rpm",
  ".apk", ".ipa", ".pdf", ".mp4", ".mkv", ".webm", ".mov", ".mp3", ".flac", ".wav", ".png",
  ".jpg", ".jpeg", ".webp", ".svg", ".torrent", ".bin", ".img", ".json", ".csv",
];

/** Normalize and validate a service base URL. Only loopback hosts are allowed. */
export function serviceBase(baseUrl) {
  const text = String(baseUrl ?? DEFAULT_SERVICE).trim();
  let url;
  try {
    url = new URL(text);
  } catch {
    throw new Error(`invalid service URL: ${text}`);
  }
  if (url.protocol !== "http:") throw new Error("the extension only talks to http:// loopback services");
  if (!["127.0.0.1", "localhost", "[::1]", "::1"].includes(url.hostname)) {
    throw new Error("the extension only talks to a loopback address (127.0.0.1 or localhost)");
  }
  return `${url.protocol}//${url.host}${url.pathname.replace(/\/+$/, "")}`;
}

export function authHeaders(token) {
  return {
    Authorization: `Bearer ${token ?? ""}`,
    "Content-Type": "application/json",
  };
}

/** One JSON request to the local service; throws an Error with the service's message. */
export async function apiFetch(fetchImpl, options, path, init = {}) {
  const base = serviceBase(options.serviceUrl ?? options.baseUrl);
  const response = await fetchImpl(`${base}${path}`, {
    ...init,
    headers: { ...authHeaders(options.token), ...(init.headers ?? {}) },
  });
  const text = await response.text();
  let payload = null;
  try {
    payload = text ? JSON.parse(text) : null;
  } catch {
    payload = null;
  }
  if (!response.ok) {
    const message = payload?.error ?? `service answered ${response.status}`;
    throw new Error(message);
  }
  return payload;
}

export async function startDownload(fetchImpl, options, url, extra = {}) {
  const body = { url, ...extra };
  return apiFetch(fetchImpl, options, "/downloads", { method: "POST", body: JSON.stringify(body) });
}

export async function listDownloads(fetchImpl, options) {
  const payload = await apiFetch(fetchImpl, options, "/downloads");
  return payload?.tasks ?? [];
}

export async function getTask(fetchImpl, options, id) {
  return apiFetch(fetchImpl, options, `/downloads/${encodeURIComponent(id)}`);
}

export async function taskAction(fetchImpl, options, id, action) {
  return apiFetch(fetchImpl, options, `/downloads/${encodeURIComponent(id)}/${action}`, { method: "POST" });
}

export async function verifyTask(fetchImpl, options, id) {
  return taskAction(fetchImpl, options, id, "verify");
}

/** What kind of resource a URL looks like, for the popup's hint line. */
export function describeUrl(url) {
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return { kind: "invalid", hint: "not a valid URL" };
  }
  const path = parsed.pathname.toLowerCase();
  if (STREAM_EXTENSIONS.some((extension) => path.endsWith(extension))) {
    return { kind: "stream", hint: "media playlist — the engine will fetch every segment" };
  }
  if (FILE_EXTENSIONS.some((extension) => path.endsWith(extension))) {
    return { kind: "file", hint: "direct file download" };
  }
  return { kind: "page", hint: "web page — a server filename, not the page itself, will be saved" };
}

export async function loadSettings(storage) {
  const stored = await storage.get(["serviceUrl", "token"]);
  return {
    serviceUrl: stored.serviceUrl ?? DEFAULT_SERVICE,
    token: stored.token ?? "",
  };
}

export async function saveSettings(storage, settings) {
  const clean = { serviceUrl: serviceBase(settings.serviceUrl), token: String(settings.token ?? "") };
  await storage.set(clean);
  return clean;
}
