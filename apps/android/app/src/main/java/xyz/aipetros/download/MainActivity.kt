package xyz.aipetros.download

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ContentValues
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.MediaStore
import android.util.Base64
import android.view.View
import android.view.WindowManager
import android.webkit.JavascriptInterface
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import java.io.File

class MainActivity : Activity() {
    private lateinit var web: WebView

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.P) {
            requestPermissions(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), 1)
        }

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val isTV = packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
        if (isTV) {
            window.decorView.systemUiVisibility =
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
                    View.SYSTEM_UI_FLAG_FULLSCREEN or
                    View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
        }

        web = WebView(this)
        web.setBackgroundColor(Color.parseColor("#07080b"))
        setContentView(web)
        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            databaseEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mediaPlaybackRequiresUserGesture = false
            cacheMode = WebSettings.LOAD_DEFAULT
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            // The page is responsive: let it take the real device width on a
            // phone, a tablet, a resized window and a TV alike.
            useWideViewPort = true
            loadWithOverviewMode = false
            setSupportZoom(false)
            builtInZoomControls = false
            displayZoomControls = false
            textZoom = 100
        }
        web.addJavascriptInterface(Bridge(), "PetrosAndroid")
        web.webChromeClient = WebChromeClient()
        web.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val target = request.url.toString()
                if (target.startsWith(HOME) || target.startsWith("https://github.com/")) return false
                return try {
                    startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(target)))
                    true
                } catch (_: Exception) {
                    true
                }
            }

            override fun onPageFinished(view: WebView, url: String) {
                view.evaluateJavascript(SAVE_HOOK, null)
                view.evaluateJavascript(REMOTE_HOOK, null)
            }

            override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                if (request.isForMainFrame) view.loadDataWithBaseURL(HOME, OFFLINE_PAGE, "text/html", "utf-8", HOME)
            }
        }
        if (savedInstanceState != null) web.restoreState(savedInstanceState)
        else web.loadUrl(HOME)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        web.saveState(outState)
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        if (web.canGoBack()) web.goBack() else super.onBackPressed()
    }

    inner class Bridge {
        @JavascriptInterface
        fun saveFile(name: String, mime: String, base64: String) {
            runOnUiThread {
                try {
                    val safeName = name.replace(Regex("[\\\\/:*?\"<>|]"), "_").take(120).ifBlank { "download.bin" }
                    val bytes = Base64.decode(base64, Base64.DEFAULT)
                    val type = mime.ifBlank { "application/octet-stream" }
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        val values = ContentValues().apply {
                            put(MediaStore.Downloads.DISPLAY_NAME, safeName)
                            put(MediaStore.Downloads.MIME_TYPE, type)
                            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
                        }
                        val uri = contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                        if (uri != null) contentResolver.openOutputStream(uri)?.use { it.write(bytes) }
                    } else {
                        @Suppress("DEPRECATION")
                        val dir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
                        dir.mkdirs()
                        File(dir, safeName).outputStream().use { it.write(bytes) }
                    }
                } catch (_: Exception) {
                }
            }
        }
    }

    companion object {
        private const val HOME = "https://aipetros.xyz/petros-download/"

        // Intercept blob downloads from the page and save them through the Android Downloads store.
        private const val SAVE_HOOK = """
            (function () {
              if (window.__petrosNativeSave) return;
              window.__petrosNativeSave = true;
              var originalClick = HTMLAnchorElement.prototype.click;
              HTMLAnchorElement.prototype.click = function () {
                var anchor = this;
                var href = anchor.href || '';
                if (href.indexOf('blob:') === 0 && anchor.download) {
                  fetch(href).then(function (response) { return response.blob(); }).then(function (blob) {
                    var reader = new FileReader();
                    reader.onloadend = function () {
                      var result = String(reader.result || '');
                      var comma = result.indexOf(',');
                      if (comma >= 0) PetrosAndroid.saveFile(anchor.download || 'download.bin', blob.type || 'application/octet-stream', result.slice(comma + 1));
                    };
                    reader.readAsDataURL(blob);
                  }).catch(function () {});
                  return;
                }
                return originalClick.call(anchor);
              };
            })();
        """

        // A TV remote (or a keyboard) walks the page's own controls: arrows move
        // the highlight, the centre button presses it.
        private const val REMOTE_HOOK = """
            (function () {
              if (window.__petrosRemote) return;
              window.__petrosRemote = true;
              var selector = 'button, a[href], input, select, [role="switch"], [tabindex]:not([tabindex="-1"])';
              function items() {
                return Array.prototype.slice.call(document.querySelectorAll(selector)).filter(function (el) {
                  return el.offsetParent !== null && !el.disabled && el.getAttribute('aria-disabled') !== 'true';
                });
              }
              window.addEventListener('keydown', function (event) {
                var key = event.key;
                if (key === 'Enter') {
                  var active = document.activeElement;
                  if (active && active !== document.body && active.click) { active.click(); event.preventDefault(); }
                  return;
                }
                if (['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight'].indexOf(key) < 0) return;
                var tag = (document.activeElement && document.activeElement.tagName) || '';
                if (tag === 'INPUT' || tag === 'SELECT') return;
                var list = items();
                if (!list.length) return;
                var forward = key === 'ArrowDown' || key === 'ArrowRight';
                var at = list.indexOf(document.activeElement);
                var next = at < 0 ? (forward ? 0 : list.length - 1) : (at + (forward ? 1 : -1) + list.length) % list.length;
                list[next].focus();
                list[next].scrollIntoView({ block: 'center', inline: 'center' });
                event.preventDefault();
              }, true);
            })();
        """

        private val OFFLINE_PAGE = """
            <!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1">
            <style>
              html,body{margin:0;height:100%;background:#07080b;color:#f4f5f7;font-family:system-ui,sans-serif}
              main{min-height:100%;display:grid;place-items:center;text-align:center;padding:24px;gap:12px}
              a{display:inline-block;margin-top:14px;padding:12px 26px;border-radius:999px;border:1px solid rgba(242,190,107,.65);
                color:#ffe9c4;text-decoration:none;background:linear-gradient(180deg,#2e261b,#121114)}
            </style></head><body><main><div>
              <h1 style="font-size:20px;margin:0">Aipetros-Download</h1>
              <p style="color:#9ca3af;margin:10px 0 0">No connection to the download server.</p>
              <a href="$HOME">Try again</a>
            </div></main></body></html>
        """
    }
}
