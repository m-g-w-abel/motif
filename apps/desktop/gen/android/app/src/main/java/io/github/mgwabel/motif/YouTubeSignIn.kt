package io.github.mgwabel.motif

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Dialog
import android.webkit.CookieManager
import android.webkit.WebView
import android.webkit.WebViewClient

/**
 * YouTube's sign-in page (#404) in a full-screen dialog over the app, for when YouTube asks the phone to
 * prove it isn't a bot. Once a page loads signed in (YouTube's `SAPISID` cookie set), it closes and hands
 * YouTube's cookies back as a cookies.txt, which the UI passes to the engine's yt-dlp as its sign-in;
 * null if closed first. Nothing here keeps or logs them.
 */
object YouTubeSignIn {
  private const val START =
    "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F"

  @SuppressLint("SetJavaScriptEnabled")
  fun show(activity: Activity, done: (String?) -> Unit) {
    val dialog = Dialog(activity, android.R.style.Theme_DeviceDefault_NoActionBar)
    val web = WebView(activity)
    var told = false
    fun tell(cookies: String?) {
      if (!told) done(cookies)
      told = true
    }
    web.settings.javaScriptEnabled = true
    web.settings.domStorageEnabled = true
    // Google refuses to sign in a page that says it is a WebView ("; wv").
    web.settings.userAgentString = web.settings.userAgentString.replace("; wv", "")
    web.webViewClient = object : WebViewClient() {
      override fun onPageFinished(view: WebView, url: String) {
        tell(cookiesTxt() ?: return)
        dialog.dismiss()
      }
    }
    dialog.setContentView(web)
    dialog.setOnDismissListener {
      tell(null)
      web.destroy()
    }
    web.loadUrl(START)
    dialog.show()
  }

  /** YouTube's cookies as a cookies.txt, once signed in; null before. */
  private fun cookiesTxt(): String? {
    val header = CookieManager.getInstance().getCookie("https://www.youtube.com") ?: return null
    val pairs = header.split("; ").map { it.split("=", limit = 2) }.filter { it.size == 2 }
    if (pairs.none { it[0] == "SAPISID" || it[0] == "__Secure-3PAPISID" }) return null
    // The WebView doesn't say when they expire: a year, as YouTube's sign-in lasts.
    val expires = System.currentTimeMillis() / 1000 + 365L * 24 * 3600
    return pairs.joinToString("\n", "# Netscape HTTP Cookie File\n", "\n") { (name, value) ->
      ".youtube.com\tTRUE\t/\tTRUE\t$expires\t$name\t$value"
    }
  }
}
