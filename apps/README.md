# Petros Download apps

The web download manager (`index.html`) is also wrapped as small native apps that
open the same page in the platform's system web view:

| Platform | Language | Source | Release asset |
| --- | --- | --- | --- |
| Android | Kotlin | `apps/android` (product flavor `phone`) | `petros-download-android.apk` |
| Android TV | Kotlin | `apps/android` (product flavor `tv`) | `petros-download-android-tv.apk` |
| macOS | Swift | `apps/apple` | `petros-download-macos.zip` |
| iOS | Swift | `apps/apple` | `petros-download-ios.ipa` |
| Windows | C++ | `apps/desktop-cpp` | `petros-download-windows-x64.zip` |
| Linux | C++ | `apps/desktop-cpp` | `petros-download-linux-x64.tar.gz` |
| Web | HTML/CSS/JS | `index.html` | — (open the page) |

`.github/workflows/release-apps.yml` builds each platform on GitHub's runners and
publishes every file to the rolling `apps-latest` release. The per-platform
buttons on the web page read that release through the GitHub API and enable a
download only for assets that actually exist.

Notes:

- The iOS IPA is unsigned (no Apple signing certificate is configured); it needs
  a sideloading tool or your own signing to install on a device.
- The Android APKs are debug-signed.
- Linux needs GTK 3 and WebKitGTK 4.1 installed; Windows needs the WebView2
  runtime (present on Windows 11 and most Windows 10 machines).
- macOS builds are unsigned; open them with the usual Gatekeeper confirmation.
