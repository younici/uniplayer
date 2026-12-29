package com.younici.uniplayer.media

import android.app.Activity
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.view.View
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.appcompat.app.AppCompatActivity
import androidx.browser.customtabs.CustomTabsIntent
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.common.util.concurrent.ListenableFuture
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.ceil

@InvokeArg
class TrackMetaArg {
    var id: Long = 0
    var title: String = ""
    var artist: String = ""
    var artworkUrl: String? = null
    var durationMs: Long = 0
}

@InvokeArg
class LoadArgs {
    var url: String = ""
    var protocol: String = "progressive"
    var startAtSec: Double = 0.0
    var autoplay: Boolean = true
    var meta: TrackMetaArg? = null
}

@InvokeArg
class PrefetchArgs {
    var url: String = ""
    var protocol: String = "progressive"
    var meta: TrackMetaArg? = null
    var transitionId: Long? = null
}

@InvokeArg
class CrossfadeArgs {
    var seconds: Double = 0.0
}

@InvokeArg
class SeekArgs {
    var positionSec: Double = 0.0
}

@InvokeArg
class VolumeArgs {
    var volume: Float = 1.0f
}

@InvokeArg
class MutedArgs {
    var muted: Boolean = false
}

@InvokeArg
class NormalizationArgs {
    var enabled: Boolean = false
    var level: String = "normal"
}

@InvokeArg
class EqArgs {
    var enabled: Boolean = false
    var gains: DoubleArray = DoubleArray(0)
}

@InvokeArg
class UpdateMetadataArgs {
    var meta: TrackMetaArg? = null
}

@InvokeArg
class DispatchCommandArgs {
    var command: JSObject? = null
}

@InvokeArg
class OpenCustomTabArgs {
    var url: String = ""
}

@InvokeArg
class KeystoreKeyArgs {
    var key: String = ""
}

@InvokeArg
class KeystoreSetArgs {
    var key: String = ""
    var value: String = ""
}

@InvokeArg
class OpenSoundCloudSignInArgs {
    var prevToken: String? = null
    var clearExisting: Boolean = true
}

/**
 * Tauri v2 Android plugin bridging `uniplayer-core` to:
 * 1. AndroidX Media3 / ExoPlayer (`UniPlayerMediaService`) via `MediaController`,
 * 2. AES-256-GCM `EncryptedSharedPreferences` backed by Android Keystore,
 * 3. Chrome Custom Tabs for mobile OAuth authorization,
 * 4. SAF / MediaStore local audio picking.
 */
@TauriPlugin
class UniPlayerMediaPlugin(private val activity: Activity) : Plugin(activity) {

    private val mainHandler = Handler(Looper.getMainLooper())
    private val pendingCommands = ArrayDeque<() -> Unit>()
    private var controllerFuture: ListenableFuture<MediaController>? = null
    private var controller: MediaController? = null
    private var savedVolume: Float = 1.0f
    private var normalizationScale: Float = 1.0f
    private var isMuted: Boolean = false
    private var pendingDurationMs: Long = -1L
    private var hostWebView: WebView? = null
    private var layoutChangeListener: View.OnLayoutChangeListener? = null
    private var lastWindowInsets: WindowInsetsCompat? = null
    private val safeAreaReapplyRunnables = mutableListOf<Runnable>()
    @Volatile
    private var isActivityPaused: Boolean = false
    private var activityLifecycleObserver: DefaultLifecycleObserver? = null
    private var transitionWakeLock: PowerManager.WakeLock? = null
    private val latestFftBands = AtomicReference<IntArray?>(null)
    private val fftPostScheduled = AtomicBoolean(false)

    private val fftEmitRunnable = Runnable {
        fftPostScheduled.set(false)
        val bands = latestFftBands.getAndSet(null) ?: return@Runnable
        if (!UniPlayerMediaService.fftEnabled || isActivityPaused) {
            return@Runnable
        }
        emitFftFrame(bands)
    }

    private val backgroundWebViewPauseRunnable = Runnable {
        if (isActivityPaused && !isPlaybackActive()) {
            hostWebView?.let { webView ->
                runCatching { webView.onPause() }
            }
            releaseTransitionWakeLock()
        }
    }

    private val encryptedPrefs by lazy {
        val masterKey = MasterKey.Builder(activity)
            .setKeyScheme(MasterKey.KeyScheme.AES256_GCM)
            .build()
        EncryptedSharedPreferences.create(
            activity,
            KEYSTORE_PREFS_NAME,
            masterKey,
            EncryptedSharedPreferences.PrefKeyEncryptionScheme.AES256_SIV,
            EncryptedSharedPreferences.PrefValueEncryptionScheme.AES256_GCM,
        )
    }

    private val positionTicker = object : Runnable {
        override fun run() {
            val snapshot = UniPlayerMediaService.activeService?.currentPlaybackSnapshot()
            if (snapshot != null) {
                if (snapshot.playing) {
                    emitEvent(JSObject().apply {
                        put("time", JSObject().apply { put("positionSec", snapshot.positionSec) })
                    })
                    val durMs = (snapshot.durationSec * 1000.0).toLong()
                    if (durMs > 0L && durMs != pendingDurationMs) {
                        pendingDurationMs = durMs
                        emitEvent(JSObject().apply {
                            put("duration", JSObject().apply { put("durationSec", snapshot.durationSec) })
                        })
                    }
                    val intervalMs = if (isActivityPaused) {
                        BACKGROUND_POSITION_INTERVAL_MS
                    } else {
                        POSITION_INTERVAL_MS
                    }
                    mainHandler.postDelayed(this, intervalMs)
                }
                return
            }
            val active = controller
            if (active != null && active.isPlaying) {
                val posSec = (active.currentPosition.coerceAtLeast(0L)) / 1000.0
                emitEvent(JSObject().apply {
                    put("time", JSObject().apply { put("positionSec", posSec) })
                })
                val durMs = active.duration
                if (durMs > 0L && durMs != pendingDurationMs) {
                    pendingDurationMs = durMs
                    emitEvent(JSObject().apply {
                        put("duration", JSObject().apply { put("durationSec", durMs / 1000.0) })
                    })
                }
                val intervalMs = if (isActivityPaused) {
                    BACKGROUND_POSITION_INTERVAL_MS
                } else {
                    POSITION_INTERVAL_MS
                }
                mainHandler.postDelayed(this, intervalMs)
            }
        }
    }

    private fun isPlaybackActive(): Boolean {
        val active = controller ?: return false
        return active.isPlaying ||
            active.playWhenReady ||
            active.playbackState == Player.STATE_BUFFERING
    }

    private fun ensureWebViewActive() {
        mainHandler.removeCallbacks(backgroundWebViewPauseRunnable)
        hostWebView?.let { webView ->
            runCatching {
                webView.onResume()
                webView.resumeTimers()
            }
        }
    }

    private fun scheduleBackgroundWebViewPauseIfIdle() {
        mainHandler.removeCallbacks(backgroundWebViewPauseRunnable)
        if (isActivityPaused && !isPlaybackActive()) {
            mainHandler.postDelayed(backgroundWebViewPauseRunnable, BACKGROUND_PAUSE_GRACE_MS)
        }
    }

    private fun acquireTransitionWakeLock() {
        runCatching {
            val lock = transitionWakeLock ?: run {
                val pm = activity.applicationContext.getSystemService(Context.POWER_SERVICE) as? PowerManager
                pm?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, TRANSITION_WAKELOCK_TAG)?.also {
                    it.setReferenceCounted(false)
                    transitionWakeLock = it
                }
            }
            lock?.acquire(TRANSITION_WAKELOCK_MS)
        }
    }

    private fun releaseTransitionWakeLock() {
        runCatching {
            val lock = transitionWakeLock
            if (lock != null && lock.isHeld) {
                lock.release()
            }
        }
    }

    /**
     * Re-activates the WebView and holds a short partial WakeLock when a background track ends,
     * auto-advances, errors, or receives a lockscreen/headset remote action so JS queue logic runs
     * immediately even while the screen is locked.
     */
    private fun wakeWebViewForBackgroundEvent() {
        if (isActivityPaused) {
            acquireTransitionWakeLock()
            ensureWebViewActive()
        }
    }

    private fun keepWebViewAwakeIfPlaying() {
        mainHandler.post {
            if (isActivityPaused && isPlaybackActive()) {
                ensureWebViewActive()
            }
        }
    }

    private val playerListener = object : Player.Listener {
        override fun onPlaybackStateChanged(playbackState: Int) {
            when (playbackState) {
                Player.STATE_BUFFERING -> {
                    if (controller?.playWhenReady == true) {
                        emitEvent("loading")
                    } else {
                        stopPositionTicker()
                        emitEmptyFftFrame()
                        emitEvent("paused")
                    }
                }
                Player.STATE_READY -> {
                    val active = controller
                    val durMs = active?.duration ?: -1L
                    if (durMs > 0L && durMs != pendingDurationMs) {
                        pendingDurationMs = durMs
                        emitEvent(JSObject().apply {
                            put("duration", JSObject().apply { put("durationSec", durMs / 1000.0) })
                        })
                    }
                    if (active?.isPlaying == true) {
                        emitEvent("playing")
                        startPositionTicker()
                    } else if (active?.playWhenReady == false) {
                        stopPositionTicker()
                        emitEmptyFftFrame()
                        emitEvent("paused")
                        scheduleBackgroundWebViewPauseIfIdle()
                    }
                }
                Player.STATE_ENDED -> {
                    stopPositionTicker()
                    emitEmptyFftFrame()
                    wakeWebViewForBackgroundEvent()
                    emitEvent("ended")
                }
                Player.STATE_IDLE -> {
                    stopPositionTicker()
                    emitEmptyFftFrame()
                    scheduleBackgroundWebViewPauseIfIdle()
                }
            }
        }

        override fun onIsPlayingChanged(isPlaying: Boolean) {
            if (isPlaying) {
                mainHandler.removeCallbacks(backgroundWebViewPauseRunnable)
                // ExoPlayer's own WAKE_MODE_NETWORK lock now keeps playback alive.
                releaseTransitionWakeLock()
                controller?.let { active ->
                    if (active.mediaItemCount > 0) {
                        val posSec = active.currentPosition.coerceAtLeast(0L) / 1000.0
                        emitEvent(JSObject().apply {
                            put("time", JSObject().apply { put("positionSec", posSec) })
                        })
                    }
                }
                emitEvent("playing")
                startPositionTicker()
            } else {
                stopPositionTicker()
                val active = controller
                val state = active?.playbackState ?: Player.STATE_IDLE
                // Suppress phantom "paused" flicker when ExoPlayer buffers mid-seek/track-switch
                // or swaps MediaSession players while playWhenReady is true.
                if (state == Player.STATE_BUFFERING && active?.playWhenReady == true) {
                    emitEvent("loading")
                } else if (
                    state == Player.STATE_READY &&
                    active?.playWhenReady == true &&
                    active.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE
                ) {
                    // Player promotion or audio sink restart with playWhenReady=true is not a pause.
                } else if (state == Player.STATE_READY || state == Player.STATE_BUFFERING) {
                    emitEmptyFftFrame()
                    emitEvent("paused")
                    if (active?.playWhenReady == false) {
                        scheduleBackgroundWebViewPauseIfIdle()
                    }
                }
            }
        }

        override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
            if (playWhenReady) {
                mainHandler.removeCallbacks(backgroundWebViewPauseRunnable)
                if (isActivityPaused) ensureWebViewActive()
            } else {
                stopPositionTicker()
                val state = controller?.playbackState ?: Player.STATE_IDLE
                if (state == Player.STATE_READY || state == Player.STATE_BUFFERING) {
                    emitEmptyFftFrame()
                    emitEvent("paused")
                }
                scheduleBackgroundWebViewPauseIfIdle()
            }
        }

        override fun onPlayerError(error: PlaybackException) {
            stopPositionTicker()
            // UniPlayerMediaService classifies and emits playback errors via errorListener.
        }
    }

    override fun load(webView: WebView) {
        super.load(webView)
        clearSafeAreaHooks()
        hostWebView = webView
        ViewCompat.setOnApplyWindowInsetsListener(webView) { _, insets ->
            lastWindowInsets = insets
            applySafeAreaInsets(webView, insets)
            insets
        }
        val listener = View.OnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            applySafeAreaInsets(webView)
        }
        layoutChangeListener = listener
        webView.addOnLayoutChangeListener(listener)
        ViewCompat.requestApplyInsets(webView)
        scheduleSafeAreaReapply(webView, 400L)
        scheduleSafeAreaReapply(webView, 1500L)
        scheduleSafeAreaReapply(webView, 3500L)

        // WryActivity.onPause() calls WebView.onPause(), which freezes JS queue advancement when
        // the screen locks or another app is opened. Observe the Activity lifecycle directly so we
        // immediately resume the WebView whenever background playback is active.
        (activity as? LifecycleOwner)?.let { owner ->
            val observer = object : DefaultLifecycleObserver {
                override fun onPause(owner: LifecycleOwner) {
                    isActivityPaused = true
                    UniPlayerMediaService.fftEnabled = false
                    clearPendingFftFrame()
                    keepWebViewAwakeIfPlaying()
                }

                override fun onStop(owner: LifecycleOwner) {
                    isActivityPaused = true
                    UniPlayerMediaService.fftEnabled = false
                    clearPendingFftFrame()
                    keepWebViewAwakeIfPlaying()
                }

                override fun onResume(owner: LifecycleOwner) {
                    isActivityPaused = false
                    UniPlayerMediaService.fftEnabled = true
                    ensureWebViewActive()
                    if (controller?.isPlaying == true) {
                        startPositionTicker()
                    }
                }
            }
            activityLifecycleObserver = observer
            if (Looper.myLooper() == Looper.getMainLooper()) {
                owner.lifecycle.addObserver(observer)
            } else {
                mainHandler.post { owner.lifecycle.addObserver(observer) }
            }
        }

        UniPlayerMediaService.remoteActionListener = { action ->
            mainHandler.post {
                wakeWebViewForBackgroundEvent()
                emitEvent(JSObject().apply { put("remoteAction", action) })
            }
        }
        UniPlayerMediaService.errorListener = { code, message ->
            mainHandler.post {
                wakeWebViewForBackgroundEvent()
                emitEvent(JSObject().apply {
                    put("error", JSObject().apply {
                        put("code", code)
                        put("message", message)
                    })
                })
            }
        }
        UniPlayerMediaService.advancedListener = { trackId, transitionId, positionSec ->
            val emitAdvanced = {
                pendingDurationMs = -1L
                wakeWebViewForBackgroundEvent()
                emitEvent(JSObject().apply {
                    put("advanced", JSObject().apply {
                        put("trackId", trackId)
                        if (transitionId != null && transitionId >= 0L) {
                            put("transitionId", transitionId)
                        }
                        if (positionSec.isFinite() && positionSec >= 0.0) {
                            put("positionSec", positionSec)
                        }
                    })
                })
                val snapshot = UniPlayerMediaService.activeService?.currentPlaybackSnapshot()
                val durMs = if (snapshot != null && snapshot.durationSec > 0.0) {
                    (snapshot.durationSec * 1000.0).toLong()
                } else {
                    controller?.duration ?: -1L
                }
                if (durMs > 0L) {
                    pendingDurationMs = durMs
                    emitEvent(JSObject().apply {
                        put("duration", JSObject().apply { put("durationSec", durMs / 1000.0) })
                    })
                }
                val playing = snapshot?.playing ?: (controller?.isPlaying == true)
                if (playing) {
                    emitEvent("playing")
                    startPositionTicker()
                }
            }
            if (Looper.myLooper() == Looper.getMainLooper()) {
                emitAdvanced()
            } else {
                mainHandler.post { emitAdvanced() }
            }
        }
        UniPlayerMediaService.normalizationScaleListener = { scale ->
            mainHandler.post {
                normalizationScale = scale.coerceIn(0.0f, 1.0f)
                UniPlayerMediaService.updateVolume(savedVolume, isMuted)
            }
        }
        UniPlayerMediaService.fftEnabled = !isActivityPaused
        // Dispatch FFT frames through the main Looper so Plugin.listeners access stays single-threaded.
        UniPlayerMediaService.fftListener = { bands ->
            latestFftBands.set(bands)
            if (fftPostScheduled.compareAndSet(false, true)) {
                mainHandler.post(fftEmitRunnable)
            }
        }
        savedVolume = UniPlayerMediaService.savedVolume
        isMuted = UniPlayerMediaService.isMuted
        normalizationScale = UniPlayerMediaService.normalizationVolumeScale(
            UniPlayerMediaService.normalizationEnabled,
            UniPlayerMediaService.normalizationLevel,
        )
        connectController()
    }

    private fun connectController() {
        val token = SessionToken(activity, ComponentName(activity, UniPlayerMediaService::class.java))
        val future = MediaController.Builder(activity, token).buildAsync()
        controllerFuture = future
        future.addListener({
            runCatching {
                val mediaController = future.get()
                controller = mediaController
                mediaController.addListener(playerListener)
                UniPlayerMediaService.updateVolume(savedVolume, isMuted)
                while (pendingCommands.isNotEmpty()) {
                    pendingCommands.removeFirst().invoke()
                }
                syncControllerState(mediaController)
            }.onFailure { err ->
                pendingCommands.clear()
                emitEvent(JSObject().apply {
                    put("error", JSObject().apply {
                        put("code", "unavailable")
                        put("message", "Failed to bind MediaController: ${err.message}")
                    })
                })
            }
        }, ContextCompat.getMainExecutor(activity))
    }

    /**
     * Runs [action] on the main Looper against the active [MediaController], or queues it until
     * [connectController] completes.
     */
    private fun runWithController(action: (MediaController) -> Unit) {
        mainHandler.post {
            val active = controller
            if (active != null) {
                action(active)
            } else {
                pendingCommands.addLast {
                    controller?.let(action)
                }
            }
        }
    }

    /**
     * Runs [action] on the main Looper against the bound [UniPlayerMediaService], queuing until
     * [connectController] has started and bound the foreground service.
     */
    private fun runWithService(action: (UniPlayerMediaService) -> Unit) {
        runWithController {
            UniPlayerMediaService.activeService?.let(action)
        }
    }

    /**
     * Pushes the controller's current duration, timeline position, and playback state to Rust
     * so reattaching to a running foreground service or resuming from background stays in sync.
     */
    private fun syncControllerState(active: MediaController) {
        val sync = {
            val snapshot = UniPlayerMediaService.activeService?.currentPlaybackSnapshot()
            if (snapshot != null) {
                val durMs = (snapshot.durationSec * 1000.0).toLong()
                if (durMs > 0L && durMs != pendingDurationMs) {
                    pendingDurationMs = durMs
                    emitEvent(JSObject().apply {
                        put("duration", JSObject().apply { put("durationSec", snapshot.durationSec) })
                    })
                }
                emitEvent(JSObject().apply {
                    put("time", JSObject().apply { put("positionSec", snapshot.positionSec) })
                })
                when {
                    snapshot.playing -> {
                        emitEvent("playing")
                        startPositionTicker()
                    }
                    snapshot.buffering -> {
                        stopPositionTicker()
                        emitEvent("loading")
                    }
                    !snapshot.ended -> {
                        stopPositionTicker()
                        emitEmptyFftFrame()
                        emitEvent("paused")
                    }
                    else -> stopPositionTicker()
                }
            } else {
                val durMs = active.duration
                if (durMs > 0L && durMs != pendingDurationMs) {
                    pendingDurationMs = durMs
                    emitEvent(JSObject().apply {
                        put("duration", JSObject().apply { put("durationSec", durMs / 1000.0) })
                    })
                }
                if (active.mediaItemCount > 0) {
                    val posSec = active.currentPosition.coerceAtLeast(0L) / 1000.0
                    emitEvent(JSObject().apply {
                        put("time", JSObject().apply { put("positionSec", posSec) })
                    })
                }
                when {
                    active.isPlaying -> {
                        emitEvent("playing")
                        startPositionTicker()
                    }
                    active.playbackState == Player.STATE_BUFFERING && active.playWhenReady -> {
                        stopPositionTicker()
                        emitEvent("loading")
                    }
                    active.playbackState == Player.STATE_READY || active.playbackState == Player.STATE_BUFFERING -> {
                        stopPositionTicker()
                        emitEmptyFftFrame()
                        emitEvent("paused")
                    }
                    else -> stopPositionTicker()
                }
            }
        }
        if (Looper.myLooper() == Looper.getMainLooper()) {
            sync()
        } else {
            mainHandler.post { sync() }
        }
    }

    private fun startPositionTicker() {
        mainHandler.removeCallbacks(positionTicker)
        mainHandler.post(positionTicker)
    }

    private fun stopPositionTicker() {
        mainHandler.removeCallbacks(positionTicker)
    }

    private fun executeSetNormalization(enabled: Boolean, level: String) {
        // `updateNormalization` updates LoudnessEnhancer and reapplies master volume across active
        // and fading-out players on the main Looper.
        UniPlayerMediaService.updateNormalization(enabled, level)
    }

    private fun executeSetCrossfade(seconds: Double) {
        val clamped = if (seconds.isFinite()) seconds.toFloat().coerceIn(0.0f, 12.0f) else 0.0f
        UniPlayerMediaService.updateCrossfade(clamped)
    }

    private fun executeSeek(positionSec: Double) {
        val posMs = (positionSec.coerceAtLeast(0.0) * 1000.0).toLong()
        runWithController { active ->
            val service = UniPlayerMediaService.activeService
            if (service != null) {
                service.handleSeek(positionSec)
            } else {
                active.seekTo(posMs)
            }
            emitEvent(JSObject().apply {
                put("time", JSObject().apply { put("positionSec", posMs / 1000.0) })
            })
        }
    }

    private fun executeStop() {
        runWithController { active ->
            stopPositionTicker()
            releaseTransitionWakeLock()
            val service = UniPlayerMediaService.activeService
            if (service != null) {
                service.handleStop()
            } else {
                active.stop()
                active.clearMediaItems()
            }
            emitEmptyFftFrame()
            emitEvent("stopped")
            scheduleBackgroundWebViewPauseIfIdle()
        }
    }

    private fun emitEvent(event: Any) {
        val payload = JSObject().apply {
            put("event", event)
        }
        trigger("audioEvent", payload)
    }

    private fun emitFftFrame(bands: IntArray) {
        emitEvent(JSObject().apply {
            put("fftFrame", JSObject().apply {
                val arr = JSArray()
                for (b in bands) arr.put(b)
                put("bands", arr)
            })
        })
    }

    private fun clearPendingFftFrame() {
        mainHandler.removeCallbacks(fftEmitRunnable)
        fftPostScheduled.set(false)
        latestFftBands.set(null)
    }

    private fun emitEmptyFftFrame() {
        clearPendingFftFrame()
        emitEvent(JSObject().apply {
            put("fftFrame", JSObject().apply {
                put("bands", JSArray())
            })
        })
    }

    private fun parseTrackMeta(obj: JSObject?): TrackMetaArg? {
        if (obj == null) return null
        return TrackMetaArg().apply {
            id = obj.optLong("id", 0L)
            title = if (obj.isNull("title")) "" else obj.optString("title", "")
            artist = if (obj.isNull("artist")) "" else obj.optString("artist", "")
            artworkUrl = if (obj.isNull("artworkUrl")) {
                null
            } else {
                obj.optString("artworkUrl", "").takeIf { it.isNotBlank() }
            }
            durationMs = obj.optLong("durationMs", 0L)
        }
    }

    private fun executeLoad(url: String, protocol: String, startAtSec: Double, autoplay: Boolean, meta: TrackMetaArg?) {
        runWithService { service ->
            if (isActivityPaused && autoplay) {
                acquireTransitionWakeLock()
                ensureWebViewActive()
            }
            pendingDurationMs = -1L
            service.handleLoad(url, protocol, startAtSec, autoplay, meta)
        }
    }

    /**
     * Prepares (or clears, when [url] is blank) the upcoming track inside [UniPlayerMediaService]
     * so gapless (`crossfadeSec == 0`) or dual-player crossfade (`crossfadeSec > 0`) transitions
     * execute natively even when the screen is locked.
     */
    private fun executePrefetch(url: String, protocol: String, meta: TrackMetaArg?, transitionId: Long?) {
        runWithService { service ->
            service.handlePrefetch(url, protocol, meta, transitionId)
        }
    }

    /**
     * Unified dispatcher accepting a serialized Rust `AudioCommand` JSON object.
     */
    @Command
    fun dispatchCommand(invoke: Invoke) {
        val args = invoke.parseArgs(DispatchCommandArgs::class.java)
        val cmd = args.command
        if (cmd == null) {
            invoke.reject("Missing command payload")
            return
        }

        when {
            cmd.has("load") -> {
                val loadObj = cmd.getJSObject("load")
                if (loadObj == null) {
                    invoke.reject("Invalid load payload")
                    return
                }
                val url = if (loadObj.isNull("url")) "" else loadObj.optString("url", "")
                if (url.isBlank()) {
                    invoke.reject("Stream URL cannot be empty")
                    return
                }
                val protocol = if (loadObj.isNull("protocol")) {
                    "progressive"
                } else {
                    loadObj.optString("protocol", "progressive")
                }
                val meta = parseTrackMeta(loadObj.getJSObject("meta"))
                executeLoad(
                    url = url,
                    protocol = protocol,
                    startAtSec = loadObj.optDouble("startAtSec", 0.0),
                    autoplay = loadObj.optBoolean("autoplay", true),
                    meta = meta,
                )
            }
            cmd.has("seek") -> {
                val seekObj = cmd.getJSObject("seek")
                executeSeek(seekObj?.optDouble("positionSec", 0.0) ?: 0.0)
            }
            cmd.has("setVolume") -> {
                val volObj = cmd.getJSObject("setVolume")
                val volume = (volObj?.optDouble("volume", 1.0) ?: 1.0).toFloat().coerceIn(0.0f, 1.0f)
                mainHandler.post {
                    savedVolume = volume
                    UniPlayerMediaService.updateVolume(savedVolume, isMuted)
                }
            }
            cmd.has("setMuted") -> {
                val muteObj = cmd.getJSObject("setMuted")
                val muted = muteObj?.optBoolean("muted", false) ?: false
                mainHandler.post {
                    isMuted = muted
                    UniPlayerMediaService.updateVolume(savedVolume, isMuted)
                }
            }
            cmd.has("setCrossfade") -> {
                val cfObj = cmd.getJSObject("setCrossfade")
                val seconds = cfObj?.optDouble("seconds", 0.0) ?: 0.0
                executeSetCrossfade(seconds)
            }
            cmd.has("setNormalization") -> {
                val normObj = cmd.getJSObject("setNormalization")
                val enabled = normObj?.optBoolean("enabled", false) ?: false
                val level = if (normObj == null || normObj.isNull("level")) {
                    "normal"
                } else {
                    normObj.optString("level", "normal")
                }
                executeSetNormalization(enabled, level)
            }
            cmd.has("setEq") -> {
                val eqObj = cmd.getJSObject("setEq")
                val enabled = eqObj?.optBoolean("enabled", false) ?: false
                val gainsArr = eqObj?.optJSONArray("gains")
                val gains = if (gainsArr != null) {
                    FloatArray(gainsArr.length()) { idx ->
                        val v = gainsArr.optDouble(idx, 0.0)
                        if (v.isFinite()) v.toFloat() else 0.0f
                    }
                } else {
                    FloatArray(0)
                }
                UniPlayerMediaService.updateEq(enabled, gains)
            }
            cmd.has("prefetch") -> {
                val prefObj = cmd.getJSObject("prefetch")
                val url = if (prefObj == null || prefObj.isNull("url")) "" else prefObj.optString("url", "")
                val protocol = if (prefObj == null || prefObj.isNull("protocol")) {
                    "progressive"
                } else {
                    prefObj.optString("protocol", "progressive")
                }
                val meta = parseTrackMeta(prefObj?.getJSObject("meta"))
                val transitionId = if (prefObj != null && prefObj.has("transitionId") && !prefObj.isNull("transitionId")) {
                    prefObj.optLong("transitionId", -1L).takeIf { it >= 0L }
                } else {
                    null
                }
                executePrefetch(url, protocol, meta, transitionId)
            }
            cmd.has("updateMetadata") -> {
                val meta = parseTrackMeta(cmd.getJSObject("updateMetadata"))
                runWithController { active ->
                    val service = UniPlayerMediaService.activeService
                    if (service != null) {
                        service.handleUpdateMetadata(meta)
                    } else {
                        val current = active.currentMediaItem ?: return@runWithController
                        val updated = current.buildUpon()
                            .setMediaMetadata(UniPlayerMediaService.buildMediaMetadata(meta))
                            .build()
                        active.replaceMediaItem(active.currentMediaItemIndex, updated)
                    }
                }
            }
            cmd.has("play") -> runWithController { it.play() }
            cmd.has("pause") -> runWithController { it.pause() }
            cmd.has("stop") -> executeStop()
            else -> {
                // Accept unit-variant strings ("play", "pause", "stop") passed as JSON values.
                val raw = cmd.toString()
                when {
                    raw.contains("\"play\"") -> runWithController { it.play() }
                    raw.contains("\"pause\"") -> runWithController { it.pause() }
                    raw.contains("\"stop\"") -> executeStop()
                }
            }
        }
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun load(invoke: Invoke) {
        val args = invoke.parseArgs(LoadArgs::class.java)
        if (args.url.isBlank()) {
            invoke.reject("Stream URL cannot be empty")
            return
        }
        executeLoad(args.url, args.protocol, args.startAtSec, args.autoplay, args.meta)
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun prefetch(invoke: Invoke) {
        val args = invoke.parseArgs(PrefetchArgs::class.java)
        executePrefetch(args.url, args.protocol, args.meta, args.transitionId)
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun setCrossfade(invoke: Invoke) {
        val args = invoke.parseArgs(CrossfadeArgs::class.java)
        executeSetCrossfade(args.seconds)
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    /** Reads the actual Media3 clock after a missed ticker event or a WebView resume. */
    @Command
    fun playbackPosition(invoke: Invoke) {
        mainHandler.post {
            val snapshot = UniPlayerMediaService.activeService?.currentPlaybackSnapshot()
            if (snapshot != null) {
                invoke.resolve(JSObject().apply {
                    put("mediaId", snapshot.mediaId)
                    put("positionSec", snapshot.positionSec)
                    put("durationSec", snapshot.durationSec)
                    put("playing", snapshot.playing)
                    put("buffering", snapshot.buffering)
                    put("ended", snapshot.ended)
                })
                if (snapshot.playing) startPositionTicker()
                return@post
            }
            val active = controller
            if (active == null || active.mediaItemCount == 0) {
                invoke.resolve(JSObject())
                return@post
            }
            invoke.resolve(JSObject().apply {
                put("mediaId", active.currentMediaItem?.mediaId.orEmpty())
                put("positionSec", active.currentPosition.coerceAtLeast(0L) / 1000.0)
                put("durationSec", active.duration.coerceAtLeast(0L) / 1000.0)
                put("playing", active.isPlaying)
                put("buffering", active.playbackState == Player.STATE_BUFFERING && active.playWhenReady)
                put("ended", active.playbackState == Player.STATE_ENDED)
            })
            // Restart a ticker that stopped while the controller was temporarily unready.
            if (active.isPlaying) startPositionTicker()
        }
    }

    @Command
    fun play(invoke: Invoke) {
        runWithController { it.play() }
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun pause(invoke: Invoke) {
        runWithController { it.pause() }
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun stop(invoke: Invoke) {
        executeStop()
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun seek(invoke: Invoke) {
        val args = invoke.parseArgs(SeekArgs::class.java)
        executeSeek(args.positionSec)
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun setVolume(invoke: Invoke) {
        val args = invoke.parseArgs(VolumeArgs::class.java)
        val volume = args.volume.coerceIn(0.0f, 1.0f)
        mainHandler.post {
            savedVolume = volume
            UniPlayerMediaService.updateVolume(savedVolume, isMuted)
        }
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun setMuted(invoke: Invoke) {
        val args = invoke.parseArgs(MutedArgs::class.java)
        val muted = args.muted
        mainHandler.post {
            isMuted = muted
            UniPlayerMediaService.updateVolume(savedVolume, isMuted)
        }
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun setNormalization(invoke: Invoke) {
        val args = invoke.parseArgs(NormalizationArgs::class.java)
        executeSetNormalization(args.enabled, args.level)
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun setEq(invoke: Invoke) {
        val args = invoke.parseArgs(EqArgs::class.java)
        val gains = FloatArray(args.gains.size) { args.gains[it].toFloat() }
        UniPlayerMediaService.updateEq(args.enabled, gains)
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun updateMetadata(invoke: Invoke) {
        val args = invoke.parseArgs(UpdateMetadataArgs::class.java)
        runWithController { active ->
            val service = UniPlayerMediaService.activeService
            if (service != null) {
                service.handleUpdateMetadata(args.meta)
            } else {
                val current = active.currentMediaItem ?: return@runWithController
                val updated = current.buildUpon()
                    .setMediaMetadata(UniPlayerMediaService.buildMediaMetadata(args.meta))
                    .build()
                active.replaceMediaItem(active.currentMediaItemIndex, updated)
            }
        }
        invoke.resolve(JSObject().apply { put("ok", true) })
    }

    @Command
    fun keystoreGet(invoke: Invoke) {
        val args = invoke.parseArgs(KeystoreKeyArgs::class.java)
        runCatching {
            val value = encryptedPrefs.getString(args.key, null)
            invoke.resolve(JSObject().apply { put("value", value) })
        }.onFailure { err ->
            invoke.reject("Keystore read failed: ${err.message}")
        }
    }

    @Command
    fun keystoreSet(invoke: Invoke) {
        val args = invoke.parseArgs(KeystoreSetArgs::class.java)
        runCatching {
            val committed = encryptedPrefs.edit().putString(args.key, args.value).commit()
            if (committed) {
                invoke.resolve(JSObject().apply { put("ok", true) })
            } else {
                invoke.reject("Keystore write failed: commit returned false")
            }
        }.onFailure { err ->
            invoke.reject("Keystore write failed: ${err.message}")
        }
    }

    @Command
    fun keystoreDelete(invoke: Invoke) {
        val args = invoke.parseArgs(KeystoreKeyArgs::class.java)
        runCatching {
            val committed = encryptedPrefs.edit().remove(args.key).commit()
            if (committed) {
                invoke.resolve(JSObject().apply { put("ok", true) })
            } else {
                invoke.reject("Keystore delete failed: commit returned false")
            }
        }.onFailure { err ->
            invoke.reject("Keystore delete failed: ${err.message}")
        }
    }

    @Command
    fun keystoreKeys(invoke: Invoke) {
        runCatching {
            val keysArray = JSArray()
            for (key in encryptedPrefs.all.keys) {
                keysArray.put(key)
            }
            invoke.resolve(JSObject().apply { put("keys", keysArray) })
        }.onFailure { err ->
            invoke.reject("Keystore keys listing failed: ${err.message}")
        }
    }

    @Command
    fun openCustomTab(invoke: Invoke) {
        val args = invoke.parseArgs(OpenCustomTabArgs::class.java)
        val uri = runCatching { Uri.parse(args.url.trim()) }.getOrNull()
        val scheme = uri?.scheme?.lowercase()
        val host = uri?.host?.lowercase()
        val isAllowedLoopback = scheme == "http" && (host == "127.0.0.1" || host == "localhost")
        val hasUserInfo = !uri?.userInfo.isNullOrEmpty()
        if (uri == null || hasUserInfo || (scheme != "https" && !isAllowedLoopback)) {
            invoke.reject("Refused to open Custom Tab for unsupported URL scheme or host")
            return
        }
        mainHandler.post {
            runCatching {
                CustomTabsIntent.Builder()
                    .setShowTitle(true)
                    .build()
                    .launchUrl(activity, uri)
                invoke.resolve(JSObject().apply { put("ok", true) })
            }.onFailure { err ->
                invoke.reject("Failed to launch Custom Tab: ${err.message}")
            }
        }
    }

    @Command
    fun openSoundCloudSignIn(invoke: Invoke) {
        val args = invoke.parseArgs(OpenSoundCloudSignInArgs::class.java)
        val intent = Intent(activity, SoundCloudSignInActivity::class.java).apply {
            if (!args.prevToken.isNullOrBlank()) {
                putExtra(SoundCloudSignInActivity.EXTRA_PREV_TOKEN, args.prevToken)
            }
            putExtra(SoundCloudSignInActivity.EXTRA_CLEAR_EXISTING, args.clearExisting)
        }
        startActivityForResult(invoke, intent, "onSoundCloudSignInResult")
    }

    @ActivityCallback
    private fun onSoundCloudSignInResult(invoke: Invoke, result: ActivityResult) {
        val token = if (result.resultCode == Activity.RESULT_OK) {
            result.data?.getStringExtra(SoundCloudSignInActivity.EXTRA_OAUTH_TOKEN)
                ?.trim()
                ?.takeIf { it.isNotEmpty() }
        } else {
            null
        }
        invoke.resolve(JSObject().apply { put("token", token) })
    }

    @Command
    fun pickLocalAudio(invoke: Invoke) {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "audio/*"
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        }
        startActivityForResult(invoke, intent, "onLocalAudioPicked")
    }

    @ActivityCallback
    private fun onLocalAudioPicked(invoke: Invoke, result: ActivityResult) {
        val files = JSArray()
        if (result.resultCode == Activity.RESULT_OK) {
            val data = result.data
            val uris = mutableListOf<Uri>()
            val clip = data?.clipData
            if (clip != null) {
                for (i in 0 until clip.itemCount) {
                    clip.getItemAt(i)?.uri?.let { uris.add(it) }
                }
            } else {
                data?.data?.let { uris.add(it) }
            }

            val resolver = activity.contentResolver
            for (uri in uris) {
                runCatching {
                    resolver.takePersistableUriPermission(
                        uri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION,
                    )
                }
                var name = uri.lastPathSegment ?: "audio"
                var size: Long? = null
                resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)
                    ?.use { cursor ->
                        if (cursor.moveToFirst()) {
                            val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                            val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                            if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                                name = cursor.getString(nameIdx)
                            }
                            if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                                size = cursor.getLong(sizeIdx)
                            }
                        }
                    }
                files.put(JSObject().apply {
                    put("uri", uri.toString())
                    put("name", name)
                    if (size != null) put("size", size)
                })
            }
        }
        invoke.resolve(JSObject().apply { put("files", files) })
    }

    /**
     * Queries indexed audio files from Android MediaStore for library import views.
     */
    @Command
    fun listLocalAudio(invoke: Invoke) {
        val files = JSArray()
        val projection = arrayOf(
            MediaStore.Audio.Media._ID,
            MediaStore.Audio.Media.DISPLAY_NAME,
            MediaStore.Audio.Media.SIZE,
        )
        runCatching {
            activity.contentResolver.query(
                MediaStore.Audio.Media.EXTERNAL_CONTENT_URI,
                projection,
                "${MediaStore.Audio.Media.IS_MUSIC} != 0",
                null,
                "${MediaStore.Audio.Media.DATE_ADDED} DESC",
            )?.use { cursor ->
                val idIdx = cursor.getColumnIndex(MediaStore.Audio.Media._ID)
                val nameIdx = cursor.getColumnIndex(MediaStore.Audio.Media.DISPLAY_NAME)
                val sizeIdx = cursor.getColumnIndex(MediaStore.Audio.Media.SIZE)
                while (cursor.moveToNext()) {
                    val id = if (idIdx >= 0) cursor.getLong(idIdx) else continue
                    val uri = Uri.withAppendedPath(MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, id.toString())
                    val name = if (nameIdx >= 0 && !cursor.isNull(nameIdx)) cursor.getString(nameIdx) else "audio"
                    val size = if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) cursor.getLong(sizeIdx) else null
                    files.put(JSObject().apply {
                        put("uri", uri.toString())
                        put("name", name)
                        if (size != null) put("size", size)
                    })
                }
            }
            invoke.resolve(JSObject().apply { put("files", files) })
        }.onFailure { err ->
            invoke.reject("MediaStore query failed: ${err.message}")
        }
    }

    private fun scheduleSafeAreaReapply(webView: WebView, delayMs: Long) {
        val task = Runnable {
            if (hostWebView === webView) {
                applySafeAreaInsets(webView)
            }
        }
        safeAreaReapplyRunnables.add(task)
        mainHandler.postDelayed(task, delayMs)
    }

    private fun applySafeAreaInsets(webView: WebView, insets: WindowInsetsCompat? = null) {
        val resolved = insets ?: ViewCompat.getRootWindowInsets(webView) ?: lastWindowInsets ?: return
        val bars = resolved.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
        val loc = IntArray(2)
        webView.getLocationInWindow(loc)
        val decor = activity.window?.decorView
        val topOverlapPx = (bars.top - loc[1]).coerceAtLeast(0)
        val bottomOverlapPx = if (decor != null && decor.height > 0 && webView.height > 0) {
            ((loc[1] + webView.height) - (decor.height - bars.bottom)).coerceAtLeast(0)
        } else {
            bars.bottom
        }
        val leftOverlapPx = (bars.left - loc[0]).coerceAtLeast(0)
        val rightOverlapPx = if (decor != null && decor.width > 0 && webView.width > 0) {
            ((loc[0] + webView.width) - (decor.width - bars.right)).coerceAtLeast(0)
        } else {
            bars.right
        }
        val density = activity.resources.displayMetrics.density.coerceAtLeast(1f)
        val top = ceil(topOverlapPx / density).toInt()
        val right = ceil(rightOverlapPx / density).toInt()
        val bottom = ceil(bottomOverlapPx / density).toInt()
        val left = ceil(leftOverlapPx / density).toInt()
        val js = "(function(){var s=document.documentElement&&document.documentElement.style;if(!s)return;" +
            "s.setProperty('--safe-top','${top}px');" +
            "s.setProperty('--safe-right','${right}px');" +
            "s.setProperty('--safe-bottom','${bottom}px');" +
            "s.setProperty('--safe-left','${left}px');})();"
        mainHandler.post {
            if (hostWebView === webView) {
                runCatching { webView.evaluateJavascript(js, null) }
            }
        }
    }

    private fun clearSafeAreaHooks() {
        mainHandler.removeCallbacks(backgroundWebViewPauseRunnable)
        val observer = activityLifecycleObserver
        activityLifecycleObserver = null
        if (observer != null) {
            (activity as? LifecycleOwner)?.let { owner ->
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    owner.lifecycle.removeObserver(observer)
                } else {
                    mainHandler.post { owner.lifecycle.removeObserver(observer) }
                }
            }
        }
        for (task in safeAreaReapplyRunnables) {
            mainHandler.removeCallbacks(task)
        }
        safeAreaReapplyRunnables.clear()
        hostWebView?.let { webView ->
            layoutChangeListener?.let { webView.removeOnLayoutChangeListener(it) }
            ViewCompat.setOnApplyWindowInsetsListener(webView, null)
        }
        layoutChangeListener = null
        hostWebView = null
        lastWindowInsets = null
    }

    override fun onPause() {
        super.onPause()
        isActivityPaused = true
        UniPlayerMediaService.fftEnabled = false
        clearPendingFftFrame()
        keepWebViewAwakeIfPlaying()
    }

    override fun onStop() {
        super.onStop()
        isActivityPaused = true
        UniPlayerMediaService.fftEnabled = false
        clearPendingFftFrame()
        keepWebViewAwakeIfPlaying()
    }

    override fun onResume() {
        super.onResume()
        isActivityPaused = false
        UniPlayerMediaService.fftEnabled = true
        ensureWebViewActive()
        hostWebView?.let { webView ->
            ViewCompat.requestApplyInsets(webView)
            applySafeAreaInsets(webView)
        }
        mainHandler.post {
            controller?.let { syncControllerState(it) }
        }
    }

    override fun onDestroy(activity: AppCompatActivity) {
        clearSafeAreaHooks()
        stopPositionTicker()
        releaseTransitionWakeLock()
        pendingCommands.clear()
        UniPlayerMediaService.fftEnabled = false
        UniPlayerMediaService.fftListener = null
        clearPendingFftFrame()
        UniPlayerMediaService.remoteActionListener = null
        UniPlayerMediaService.errorListener = null
        UniPlayerMediaService.advancedListener = null
        UniPlayerMediaService.normalizationScaleListener = null
        controller?.removeListener(playerListener)
        controllerFuture?.let { MediaController.releaseFuture(it) }
        controllerFuture = null
        controller = null
        super.onDestroy(activity)
    }

    companion object {
        private const val KEYSTORE_PREFS_NAME = "uniplayer_secure_secrets"
        private const val POSITION_INTERVAL_MS = 250L
        private const val BACKGROUND_POSITION_INTERVAL_MS = 2_000L
        private const val BACKGROUND_PAUSE_GRACE_MS = 3_000L
        private const val TRANSITION_WAKELOCK_MS = 15_000L
        private const val TRANSITION_WAKELOCK_TAG = "com.younici.uniplayer:track_transition"
    }
}
