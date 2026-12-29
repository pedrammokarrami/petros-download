import { loadSettings, startDownload } from "./api.js";

const MENU_LINK = "ude-download-link";
const MENU_PAGE = "ude-download-page";

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({
    id: MENU_LINK,
    title: "Download link with Universal Download Engine",
    contexts: ["link"],
  });
  chrome.contextMenus.create({
    id: MENU_PAGE,
    title: "Download this page with Universal Download Engine",
    contexts: ["page"],
  });
});

chrome.contextMenus.onClicked.addListener((info) => {
  const url = info.menuItemId === MENU_LINK ? info.linkUrl : info.pageUrl;
  if (url) void queue(url);
});

async function queue(url) {
  const settings = await loadSettings(chrome.storage.local);
  try {
    await startDownload(fetch, settings, url);
    await chrome.action.setBadgeText({ text: "OK" });
    await chrome.action.setBadgeBackgroundColor({ color: "#1f7a4d" });
  } catch (error) {
    await chrome.action.setBadgeText({ text: "!" });
    await chrome.action.setBadgeBackgroundColor({ color: "#8a1f1f" });
    await chrome.storage.local.set({ lastError: String(error?.message ?? error) });
  }
}
