package com.younici.uniplayer.media

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

/**
 * Dedicated in-app WebView activity for signing into SoundCloud on Android.
 *
 * Monitors `CookieManager` for SoundCloud's `oauth_token` cookie as soon as sign-in completes,
 * then returns the token via `Activity.RESULT_OK` so the Rust runtime can persist it in Android
 * Keystore without needing desktop browser bookmarklets or DevTools.
 */
class SoundCloudSignInActivity : AppCompatActivity() {

    private val mainHandler = Handler(Looper.getMainLooper())
    private var webView: WebView? = null
    private var progressBar: ProgressBar? = null
    private var prevToken: String? = null
    private var finishedWithResult = false

    private val cookiePoller = object : Runnable {
        override fun run() {
            if (finishedWithResult || isFinishing || isDestroyed) return
            if (!checkForOAuthToken()) {
                mainHandler.postDelayed(this, POLL_INTERVAL_MS)
            }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        prevToken = intent.getStringExtra(EXTRA_PREV_TOKEN)?.trim()?.takeIf { it.isNotEmpty() }
        val clearExisting = intent.getBooleanExtra(EXTRA_CLEAR_EXISTING, true)

        @Suppress("DEPRECATION")
        window.statusBarColor = COLOR_BAR_BG
        @Suppress("DEPRECATION")
        window.navigationBarColor = COLOR_PAGE_BG

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(COLOR_PAGE_BG)
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }

        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(COLOR_BAR_BG)
            setPadding(dp(8), dp(8), dp(8), dp(8))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            )
        }

        val closeBtn = TextView(this).apply {
            text = "✕"
            setTextColor(COLOR_TEXT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            gravity = Gravity.CENTER
            contentDescription = "Close"
            minWidth = dp(44)
            minHeight = dp(44)
            setOnClickListener { cancelAndFinish() }
        }

        val titleView = TextView(this).apply {
            text = "SoundCloud"
            setTextColor(COLOR_TEXT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            setTypeface(typeface, Typeface.BOLD)
            gravity = Gravity.CENTER
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }

        val reloadBtn = TextView(this).apply {
            text = "↻"
            setTextColor(COLOR_MUTED)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f)
            gravity = Gravity.CENTER
            contentDescription = "Reload"
            minWidth = dp(44)
            minHeight = dp(44)
            setOnClickListener { webView?.reload() }
        }

        topBar.addView(closeBtn)
        topBar.addView(titleView)
        topBar.addView(reloadBtn)

        val progress = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            isIndeterminate = false
            max = 100
            visibility = View.VISIBLE
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(3),
            )
        }
        progressBar = progress

        val wvContainer = FrameLayout(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
        }

        val wv = WebView(this).apply {
            setBackgroundColor(COLOR_PAGE_BG)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            )
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.databaseEnabled = true
            settings.setSupportMultipleWindows(false)
            settings.javaScriptCanOpenWindowsAutomatically = false
            settings.useWideViewPort = true
            settings.loadWithOverviewMode = true
            // Remove the `; wv` WebView marker so SoundCloud serves its normal mobile web login flow.
            settings.userAgentString = settings.userAgentString
                .replace("; wv)", ")")
                .replace(" wv)", ")")
        }
        webView = wv

        val cookieManager = CookieManager.getInstance()
        cookieManager.setAcceptCookie(true)
        cookieManager.setAcceptThirdPartyCookies(wv, true)
        if (clearExisting) {
            for (origin in SOUNDCLOUD_ORIGINS) {
                cookieManager.setCookie(
                    origin,
                    "oauth_token=; Max-Age=0; path=/; domain=.soundcloud.com; Secure",
                )
                cookieManager.setCookie(
                    origin,
                    "oauth_token=; Max-Age=0; path=/; Secure",
                )
            }
            cookieManager.flush()
        }

        wv.webChromeClient = object : WebChromeClient() {
            override fun onProgressChanged(view: WebView?, newProgress: Int) {
                progress.progress = newProgress
                progress.visibility = if (newProgress in 1..99) View.VISIBLE else View.GONE
            }
        }

        wv.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
                val uri = request?.url ?: return false
                val scheme = uri.scheme?.lowercase() ?: return true
                if (scheme == "https" || uri.toString() == "about:blank") {
                    return false
                }
                if (scheme == "http" && (uri.host == "127.0.0.1" || uri.host == "localhost")) {
                    return false
                }
                return true
            }

            override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
                super.onPageStarted(view, url, favicon)
                checkForOAuthToken()
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                super.onPageFinished(view, url)
                checkForOAuthToken()
            }

            override fun doUpdateVisitedHistory(view: WebView?, url: String?, isReload: Boolean) {
                super.doUpdateVisitedHistory(view, url, isReload)
                checkForOAuthToken()
            }
        }

        wvContainer.addView(wv)
        root.addView(topBar)
        root.addView(progress)
        root.addView(wvContainer)
        setContentView(root)

        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
            )
            topBar.setPadding(
                dp(8) + bars.left,
                dp(8) + bars.top,
                dp(8) + bars.right,
                dp(8),
            )
            wvContainer.setPadding(bars.left, 0, bars.right, bars.bottom)
            insets
        }
        ViewCompat.requestApplyInsets(root)

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    val active = webView
                    if (active != null && active.canGoBack()) {
                        active.goBack()
                    } else {
                        cancelAndFinish()
                    }
                }
            },
        )

        wv.loadUrl(SOUNDCLOUD_SIGNIN_URL)
        mainHandler.postDelayed(cookiePoller, POLL_INTERVAL_MS)
    }

    private fun checkForOAuthToken(): Boolean {
        if (finishedWithResult) return true
        val cookieManager = CookieManager.getInstance()
        for (origin in SOUNDCLOUD_ORIGINS) {
            val cookieHeader = runCatching { cookieManager.getCookie(origin) }.getOrNull() ?: continue
            val token = extractOAuthToken(cookieHeader, prevToken) ?: continue
            finishedWithResult = true
            mainHandler.removeCallbacks(cookiePoller)
            runCatching { cookieManager.flush() }
            setResult(Activity.RESULT_OK, Intent().putExtra(EXTRA_OAUTH_TOKEN, token))
            finish()
            return true
        }
        return false
    }

    private fun cancelAndFinish() {
        if (checkForOAuthToken()) return
        finishedWithResult = true
        mainHandler.removeCallbacks(cookiePoller)
        setResult(Activity.RESULT_CANCELED)
        finish()
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(cookiePoller)
        webView?.let { wv ->
            wv.stopLoading()
            (wv.parent as? ViewGroup)?.removeView(wv)
            wv.destroy()
        }
        webView = null
        progressBar = null
        super.onDestroy()
    }

    private fun dp(value: Int): Int =
        TypedValue.applyDimension(
            TypedValue.COMPLEX_UNIT_DIP,
            value.toFloat(),
            resources.displayMetrics,
        ).toInt()

    companion object {
        const val EXTRA_PREV_TOKEN = "prev_token"
        const val EXTRA_CLEAR_EXISTING = "clear_existing"
        const val EXTRA_OAUTH_TOKEN = "oauth_token"

        private const val SOUNDCLOUD_SIGNIN_URL = "https://soundcloud.com/signin"
        private const val POLL_INTERVAL_MS = 450L
        private val SOUNDCLOUD_ORIGINS = arrayOf(
            "https://soundcloud.com",
            "https://m.soundcloud.com",
            "https://secure.soundcloud.com",
        )
        private val COLOR_BAR_BG = Color.parseColor("#0E0E11")
        private val COLOR_PAGE_BG = Color.parseColor("#050506")
        private val COLOR_TEXT = Color.parseColor("#ECECEF")
        private val COLOR_MUTED = Color.parseColor("#9B9BA4")

        internal fun extractOAuthToken(cookieHeader: String, prevToken: String?): String? {
            for (part in cookieHeader.split(';')) {
                val trimmed = part.trim()
                val eq = trimmed.indexOf('=')
                if (eq <= 0) continue
                val name = trimmed.substring(0, eq).trim()
                if (name != "oauth_token") continue
                val rawValue = trimmed.substring(eq + 1).trim()
                val decoded = runCatching { Uri.decode(rawValue) }.getOrDefault(rawValue).trim()
                if (decoded.length !in 8..4096) continue
                if (decoded.equals("deleted", ignoreCase = true) || decoded.equals("null", ignoreCase = true)) {
                    continue
                }
                if (!decoded.all { ch -> ch.code in 0x21..0x7E }) continue
                if (prevToken != null && decoded == prevToken) continue
                return decoded
            }
            return null
        }
    }
}
