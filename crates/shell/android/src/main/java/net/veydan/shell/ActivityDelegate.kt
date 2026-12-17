// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

package net.veydan.shell

import android.app.UiModeManager
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Color
import android.graphics.Rect
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.TypedValue
import android.view.ViewTreeObserver
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.webkit.ScriptHandler
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import org.json.JSONArray

/**
 * What the MainActivity of every product does (internal/platform-spec.md 13.4):
 * edge-to-edge drawing, the insets of the system bars and the keyboard
 * handed to the page as CSS variables, and the bridge `VeydanChrome` the
 * page sets the look of the bars through, and the first screen: the window
 * is not drawn until the page says it has drawn its own (`pageShown`), so
 * the system's splash (the icon, Android 12+) or the theme's background
 * stays instead of an empty white WebView. A base class is impossible —
 * `TauriActivity` is generated into the package of each product —, so the
 * activity passes `onCreate` and `onWebViewCreate` here.
 */
class ActivityDelegate(private val activity: ComponentActivity) {
  private var lastBars: Insets = Insets.NONE
  private var lastImeBottom: Int = 0
  private var insetsScriptHandler: ScriptHandler? = null
  private var webView: WebView? = null

  /** The window is not drawn until the page has shown its first screen, or `HOLD_MAX_MS` has passed. */
  private var holding = true
  private val main = Handler(Looper.getMainLooper())
  private val holdFirstFrame = ViewTreeObserver.OnPreDrawListener { !holding }

  /** Whether the page takes pictures a keyboard inserts (the composer of a chat is focused): set through the bridge. */
  @Volatile private var takesPictures: Boolean = false

  /**
   * Before `super.onCreate`: the icons of the bars by the system's theme (the background of
   * the window follows it, values-night) until the page reports its own; the first frame held.
   */
  fun onCreate() {
    activity.enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT),
    )
    // After the activity's own onCreate: the window and its views exist, nothing is drawn yet.
    activity.lifecycle.addObserver(object : DefaultLifecycleObserver {
      override fun onCreate(owner: LifecycleOwner) {
        owner.lifecycle.removeObserver(this)
        if (!holding) return
        activity.window.decorView.viewTreeObserver.addOnPreDrawListener(holdFirstFrame)
        main.postDelayed({ showWindow() }, HOLD_MAX_MS)
      }
    })
  }

  /** The window is drawn from now on. Once; on the UI thread. */
  private fun showWindow() {
    if (!holding) return
    holding = false
    main.removeCallbacksAndMessages(null)
    val decor = activity.window.decorView
    decor.viewTreeObserver.removeOnPreDrawListener(holdFirstFrame)
    decor.invalidate()
  }

  /** The background of the theme (`colorBackground`: the page's `--bg`), for what the page has not drawn yet. */
  private fun themeBackground(): Int {
    val value = TypedValue()
    return if (activity.theme.resolveAttribute(android.R.attr.colorBackground, value, true) &&
      value.type >= TypedValue.TYPE_FIRST_COLOR_INT && value.type <= TypedValue.TYPE_LAST_COLOR_INT
    ) value.data else Color.TRANSPARENT
  }

  fun onWebViewCreate(webView: WebView) {
    this.webView = webView
    // Not the white of a WebView where the page has not drawn yet.
    webView.setBackgroundColor(themeBackground())
    webView.addJavascriptInterface(ChromeBridge(), "VeydanChrome")
    receivePictures(webView)

    ViewCompat.setOnApplyWindowInsetsListener(webView) { v, windowInsets ->
      lastBars = windowInsets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
      )
      lastImeBottom = windowInsets.getInsets(WindowInsetsCompat.Type.ime()).bottom
      injectInsets(v as WebView, lastBars, lastImeBottom)
      windowInsets
    }
    ViewCompat.requestApplyInsets(webView)
  }

  /**
   * Pictures a keyboard inserts (Gboard's clipboard, stickers, GIFs) or a
   * paste hands over: while the page takes them (`setTakesPictures`), their
   * `content://` URIs go to the page as the event `veydan-received-content`
   * and the rest of the payload (text) goes on as before; otherwise the
   * WebView handles all of it itself (the notes take pasted pictures their
   * own way). The URIs stay readable: the keyboard's grant lasts until it is
   * released, which nothing here does.
   */
  private fun receivePictures(webView: WebView) {
    ViewCompat.setOnReceiveContentListener(webView, arrayOf("image/*")) { view, payload ->
      // A keyboard's commit comes on the thread of the input connection, not the UI's: the
      // WebView is read and told only on the UI thread. `takesPictures` was set by its own page.
      if (!takesPictures) return@setOnReceiveContentListener payload
      val split = payload.partition { it.uri != null }
      val taken = split.first ?: return@setOnReceiveContentListener split.second
      val uris = JSONArray()
      val clip = taken.clip
      for (i in 0 until clip.itemCount) clip.getItemAt(i).uri?.let { uris.put(it.toString()) }
      val web = view as WebView
      if (uris.length() > 0) {
        web.post {
          if (ownPage(web)) {
            web.evaluateJavascript("window.dispatchEvent(new CustomEvent('veydan-received-content',{detail:$uris}))", null)
          }
        }
      }
      split.second
    }
  }

  /** The URI of the picture on the clipboard, if it holds one. Reading the clip itself makes Android 12+ say so in a toast: only on the user's tap. */
  private fun clipboardPicture(): Uri? {
    val cm = activity.getSystemService(ClipboardManager::class.java) ?: return null
    if (cm.primaryClipDescription?.hasMimeType("image/*") != true) return null
    val clip = cm.primaryClip ?: return null
    for (i in 0 until clip.itemCount) clip.getItemAt(i).uri?.let { return it }
    return null
  }

  /** `block` on the UI thread (the WebView is read only there), for a bridge call that answers; `fallback` after half a second. */
  private fun <T> onUi(fallback: T, block: (WebView) -> T): T {
    val out = AtomicReference(fallback)
    val done = CountDownLatch(1)
    activity.runOnUiThread {
      try {
        webView?.let { out.set(block(it)) }
      } finally {
        done.countDown()
      }
    }
    return if (done.await(500, TimeUnit.MILLISECONDS)) out.get() else fallback
  }

  private fun injectInsets(webView: WebView, bars: Insets, imeBottom: Int) {
    val d = webView.resources.displayMetrics.density
    val top = bars.top / d
    val right = bars.right / d
    val bottom = bars.bottom / d
    val left = bars.left / d
    val kb = imeBottom / d
    val script =
      """
      (function(){
        var s=document.documentElement.style;
        s.setProperty('--sat','${top}px');
        s.setProperty('--sar','${right}px');
        s.setProperty('--sab','${bottom}px');
        s.setProperty('--sal','${left}px');
        s.setProperty('--kb','${kb}px');
        window.dispatchEvent(new Event('veydan-keyboard'));
      })();
      """.trimIndent()

    if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
      insetsScriptHandler?.remove()
      insetsScriptHandler = WebViewCompat.addDocumentStartJavaScript(webView, script, OWN_ORIGINS)
    }
    webView.evaluateJavascript(script, null)
  }

  /**
   * The app's own theme (its setting, not the system's) as the night mode of the app, for the
   * next start: Android 12+ draws the splash before any code of the app runs, by that mode, and
   * the window's background follows it (values-night). Only when it changes: the system keeps it.
   * `uiMode` is in the activity's `configChanges`, so the change does not recreate it.
   */
  private fun rememberAppTheme(light: Boolean) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
    val prefs = activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    val mode = if (light) UiModeManager.MODE_NIGHT_NO else UiModeManager.MODE_NIGHT_YES
    if (prefs.getInt(KEY_NIGHT_MODE, -1) == mode) return
    activity.getSystemService(UiModeManager::class.java)?.setApplicationNightMode(mode) ?: return
    prefs.edit().putInt(KEY_NIGHT_MODE, mode).apply()
  }

  private fun applyLightBars(light: Boolean) {
    val window = activity.window
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    controller.isAppearanceLightStatusBars = light
    controller.isAppearanceLightNavigationBars = light
  }

  /**
   * The page in the window is the app's own: the bridge is in every frame
   * of whatever the WebView shows, and only the app may set the bars and
   * take the edge of the screen from "back". Read on the UI thread.
   */
  private fun ownPage(view: WebView): Boolean {
    val uri = view.url?.let(Uri::parse) ?: return false
    return (uri.scheme == "http" || uri.scheme == "https") && uri.host == HOST && uri.port == -1
  }

  inner class ChromeBridge {
    /** Whether the clipboard holds a picture: only its description is read, which Android does not announce. */
    @JavascriptInterface
    fun clipboardHasImage(): Boolean = onUi(false) { view ->
      ownPage(view) &&
        activity.getSystemService(ClipboardManager::class.java)?.primaryClipDescription?.hasMimeType("image/*") == true
    }

    /** The `content://` URI of the picture on the clipboard, read when the user asks for it; null without one. */
    @JavascriptInterface
    fun clipboardImage(): String? = onUi(null) { view -> if (ownPage(view)) clipboardPicture()?.toString() else null }

    /** Whether pictures a keyboard inserts go to the page (`veydan-received-content`): the composer of a chat, while it is focused. */
    @JavascriptInterface
    fun setTakesPictures(takes: Boolean) {
      takesPictures = takes && onUi(false) { view -> ownPage(view) }
    }

    /**
     * The page has put its first screen in the document: the window is drawn once that
     * state is ready to draw (`postVisualStateCallback`), so the splash gives way to the
     * page, not to an empty WebView. Later calls change nothing.
     */
    @JavascriptInterface
    fun pageShown() {
      activity.runOnUiThread {
        val view = webView ?: return@runOnUiThread
        if (!holding || !ownPage(view)) return@runOnUiThread
        view.postVisualStateCallback(0, object : WebView.VisualStateCallback() {
          override fun onComplete(requestId: Long) = showWindow()
        })
        // The callback comes only with a frame of the WebView; should none come, not for long.
        main.postDelayed({ showWindow() }, VISUAL_STATE_MAX_MS)
      }
    }

    @JavascriptInterface
    fun setLightBars(light: Boolean) {
      activity.runOnUiThread {
        val view = webView ?: return@runOnUiThread
        if (!ownPage(view)) return@runOnUiThread
        applyLightBars(light)
        rememberAppTheme(light)
      }
    }

    /**
     * Where the page handles a drag that starts at the edge of the screen
     * itself (CSS pixels of the page); the system does not take it for
     * "back" there. An empty rectangle gives the edge back.
     */
    @JavascriptInterface
    fun setGestureExclusion(left: Double, top: Double, width: Double, height: Double) {
      activity.runOnUiThread {
        val view = webView ?: return@runOnUiThread
        if (!ownPage(view)) return@runOnUiThread
        val d = view.resources.displayMetrics.density
        val rects = if (width <= 0 || height <= 0) emptyList() else listOf(
          Rect((left * d).toInt(), (top * d).toInt(), ((left + width) * d).toInt(), ((top + height) * d).toInt()),
        )
        ViewCompat.setSystemGestureExclusionRects(view, rects)
      }
    }
  }

  private companion object {
    /** Where Tauri serves the pages on Android, a dev build too (it proxies the dev server). */
    const val HOST = "tauri.localhost"
    val OWN_ORIGINS = setOf("http://$HOST", "https://$HOST")

    /** The longest the window waits for the page's first screen (a slow phone, a page that failed). */
    const val HOLD_MAX_MS = 5_000L

    /** The night mode last given to the system (`rememberAppTheme`). */
    const val PREFS = "veydan.shell"
    const val KEY_NIGHT_MODE = "app_night_mode"

    /** The longest it waits for the WebView once the page said its screen is there. */
    const val VISUAL_STATE_MAX_MS = 500L
  }
}
