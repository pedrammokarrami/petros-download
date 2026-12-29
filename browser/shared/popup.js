import {
  DEFAULT_SERVICE,
  describeUrl,
  listDownloads,
  loadSettings,
  saveSettings,
  startDownload,
  taskAction,
} from "./api.js";

const $ = (id) => document.getElementById(id);

async function currentTab() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  return tab;
}

async function render() {
  const settings = await loadSettings(chrome.storage.local);
  $("serviceUrl").value = settings.serviceUrl ?? DEFAULT_SERVICE;
  $("token").value = settings.token ?? "";
  const tab = await currentTab();
  const url = tab?.url ?? "";
  const described = describeUrl(url);
  $("pageUrl").textContent = url;
  $("pageHint").textContent = described.hint;
  $("download").disabled = described.kind === "invalid" || !settings.token;

  const status = $("status");
  if (!settings.token) {
    status.textContent = "Paste the bearer token printed by ude-service and press Save.";
    $("tasks").replaceChildren();
    return;
  }
  try {
    const tasks = await listDownloads(fetch, settings);
    status.textContent = `${tasks.length} download(s) in the engine`;
    $("tasks").replaceChildren(
      ...tasks.slice(0, 8).map((task) => {
        const row = document.createElement("li");
        const percent = task.total_size ? Math.floor((task.downloaded / task.total_size) * 100) : 0;
        row.textContent = `${task.filename} — ${task.status} ${percent}%`;
        for (const [label, action] of [["Pause", "pause"], ["Resume", "resume"], ["Cancel", "cancel"]]) {
          const button = document.createElement("button");
          button.textContent = label;
          button.addEventListener("click", async () => {
            await taskAction(fetch, settings, task.id, action).catch(() => {});
            await render();
          });
          row.append(" ", button);
        }
        return row;
      }),
    );
  } catch (error) {
    status.textContent = `service error: ${error.message ?? error}`;
    $("tasks").replaceChildren();
  }
}

$("save").addEventListener("click", async () => {
  try {
    await saveSettings(chrome.storage.local, {
      serviceUrl: $("serviceUrl").value,
      token: $("token").value.trim(),
    });
    $("status").textContent = "Saved.";
  } catch (error) {
    $("status").textContent = String(error.message ?? error);
  }
  await render();
});

$("download").addEventListener("click", async () => {
  const settings = await loadSettings(chrome.storage.local);
  const tab = await currentTab();
  if (!tab?.url) return;
  const name = tab.title
    ? `${tab.title.substring(0, 80).replace(/[^\w\-. ]+/g, "_")}.download`
    : undefined;
  try {
    await startDownload(fetch, settings, tab.url, name ? { filename: name } : {});
    $("status").textContent = "Queued in the engine.";
  } catch (error) {
    $("status").textContent = `could not queue: ${error.message ?? error}`;
  }
  await render();
});

void render();
