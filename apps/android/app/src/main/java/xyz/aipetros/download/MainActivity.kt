package xyz.aipetros.download

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ContentValues
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.MediaStore
import android.util.Base64
import android.webkit.JavascriptInterface
import android.webkit.WebChromeClient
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

        web = WebView(this)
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
        }
        web.addJavascriptInterface(Bridge(), "PetrosAndroid")
        web.webChromeClient = WebChromeClient()
        web.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val target = request.url.toString()
                return !(target.startsWith("https://aipetros.xyz/") || target.startsWith("https://github.com/"))
            }

            override fun onPageFinished(view: WebView, url: String) {
                view.evaluateJavascript(SAVE_HOOK, null)
            }
        }
        if (savedInstanceState != null) web.restoreState(savedInstanceState)
        else web.loadUrl("https://aipetros.xyz/petros-download/")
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
    }
}
