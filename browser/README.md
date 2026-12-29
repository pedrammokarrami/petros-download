# Browser extension

Hands links and media pages to a running `ude-service` (the loopback local service,
`cargo run -p ude-local-service -- --token <token>`). No browsing data is collected; the
extension only talks to `http://127.0.0.1` / `http://localhost` and requests `contextMenus`,
`storage` and `activeTab` only.

```bash
node browser/build.mjs        # assembles browser/dist/{chromium,firefox,safari}
node --test browser/test      # unit tests for the shared logic
```

- **Chrome / Edge**: load `browser/dist/chromium` as an unpacked extension.
- **Firefox**: load `browser/dist/firefox` temporarily from `about:debugging`
  (`browser_specific_settings.gecko.id` is already set).
- **Safari**: wrap `browser/dist/safari` with `xcrun safari-web-extension-converter`
  (needs a Mac; not built in CI).

In the popup, paste the service URL and the bearer token printed by `ude-service`: right-click
a link → “Download link with Universal Download Engine”, or use the popup's “Download this
page” button. The popup also lists the engine's downloads with pause / resume / cancel.

Not implemented yet: forwarding browser cookies for the requested URL (the engine's per-task
cookie/header support is still on the roadmap).
