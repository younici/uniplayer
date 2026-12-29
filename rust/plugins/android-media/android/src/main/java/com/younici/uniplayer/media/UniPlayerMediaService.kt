package com.younici.uniplayer.media

import android.content.Context
import android.content.Intent
import android.media.audiofx.Equalizer
import android.media.audiofx.LoudnessEnhancer
import android.os.Handler
import android.os.Looper
import kotlin.math.ln
import kotlin.math.roundToInt
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.audio.AudioProcessor
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.audio.TeeAudioProcessor
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService

/**
 * Foreground MediaSessionService owning the single ExoPlayer instance on Android.
 *
 * Handles audio focus, Bluetooth/headphone unplug pause (`setHandleAudioBecomingNoisy`),
 * lockscreen/notification metadata, HLS and progressive playback, and screen-off continuity.
 */
@OptIn(UnstableApi::class)
class UniPlayerMediaService : MediaSessionService() {

    private var player: ExoPlayer? = null
    private var mediaSession: MediaSession? = null
    private var loudnessEnhancer: LoudnessEnhancer? = null
    private var equalizer: Equalizer? = null
    private val mainHandler = Handler(Looper.getMainLooper())
    private val fftTap = AudioFftTap()

    override fun onCreate() {
        super.onCreate()
        activeService = this

        val audioAttributes = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.CONTENT_TYPE_MUSIC)
            .build()

        // Tap ExoPlayer's decoded PCM stream via TeeAudioProcessor without requiring RECORD_AUDIO.
        val renderersFactory = object : DefaultRenderersFactory(this) {
            override fun buildAudioSink(
                context: Context,
                enableFloatOutput: Boolean,
                enableAudioTrackPlaybackParams: Boolean,
            ): AudioSink {
                return DefaultAudioSink.Builder(context)
                    .setAudioProcessors(arrayOf<AudioProcessor>(TeeAudioProcessor(fftTap)))
                    .setEnableFloatOutput(enableFloatOutput)
                    .setEnableAudioTrackPlaybackParams(enableAudioTrackPlaybackParams)
                    .build()
            }
        }

        val exoPlayer = ExoPlayer.Builder(this, renderersFactory)
            .setAudioAttributes(audioAttributes, /* handleAudioFocus = */ true)
            .setHandleAudioBecomingNoisy(true)
            .setWakeMode(C.WAKE_MODE_NETWORK)
            .build()

        exoPlayer.addListener(object : Player.Listener {
            override fun onPlayerError(error: PlaybackException) {
                val (code, message) = classifyPlaybackError(error)
                errorListener?.invoke(code, message)
            }
        })

        exoPlayer.addAnalyticsListener(object : AnalyticsListener {
            override fun onAudioSessionIdChanged(
                eventTime: AnalyticsListener.EventTime,
                audioSessionId: Int,
            ) {
                attachAudioEffects(audioSessionId)
            }
        })

        attachAudioEffects(exoPlayer.audioSessionId)

        // Route hardware/lockscreen skip buttons back to Rust's queue controller rather than
        // letting ExoPlayer attempt to advance inside a single-item playlist.
        val forwardingPlayer = object : ForwardingPlayer(exoPlayer) {
            override fun getAvailableCommands(): Player.Commands {
                return super.getAvailableCommands()
                    .buildUpon()
                    .add(Player.COMMAND_SEEK_TO_NEXT)
                    .add(Player.COMMAND_SEEK_TO_PREVIOUS)
                    .add(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM)
                    .add(Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM)
                    .build()
            }

            override fun isCommandAvailable(command: Int): Boolean {
                return when (command) {
                    Player.COMMAND_SEEK_TO_NEXT,
                    Player.COMMAND_SEEK_TO_PREVIOUS,
                    Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM,
                    Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM -> true
                    else -> super.isCommandAvailable(command)
                }
            }

            override fun seekToNext() {
                remoteActionListener?.invoke("next")
            }

            override fun seekToNextMediaItem() {
                remoteActionListener?.invoke("next")
            }

            override fun seekToPrevious() {
                remoteActionListener?.invoke("previous")
            }

            override fun seekToPreviousMediaItem() {
                remoteActionListener?.invoke("previous")
            }
        }

        val sessionCallback = object : MediaSession.Callback {
            override fun onConnect(
                session: MediaSession,
                controller: MediaSession.ControllerInfo,
            ): MediaSession.ConnectionResult {
                val isOwnApp = controller.uid == android.os.Process.myUid()
                val isTrustedSystem = session.isMediaNotificationController(controller) ||
                    session.isAutoCompanionController(controller)
                if (isOwnApp || isTrustedSystem) {
                    return MediaSession.ConnectionResult.AcceptedResultBuilder(session).build()
                }
                // Strip media-mutation commands for external controllers so third-party apps
                // cannot swap stream items or hijack playback state.
                val restrictedCommands = MediaSession.ConnectionResult.DEFAULT_PLAYER_COMMANDS
                    .buildUpon()
                    .remove(Player.COMMAND_SET_MEDIA_ITEM)
                    .remove(Player.COMMAND_SET_PLAYLIST_METADATA)
                    .remove(Player.COMMAND_CHANGE_MEDIA_ITEMS)
                    .remove(Player.COMMAND_PREPARE)
                    .build()
                return MediaSession.ConnectionResult.AcceptedResultBuilder(session)
                    .setAvailablePlayerCommands(restrictedCommands)
                    .build()
            }
        }

        player = exoPlayer
        mediaSession = MediaSession.Builder(this, forwardingPlayer)
            .setId("uniplayer-media-session")
            .setCallback(sessionCallback)
            .build()
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? {
        return mediaSession
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        val activePlayer = player
        if (activePlayer == null || !activePlayer.playWhenReady || activePlayer.mediaItemCount == 0) {
            stopSelf()
        }
    }

    override fun onDestroy() {
        if (activeService === this) {
            activeService = null
        }
        releaseAudioEffects()
        mediaSession?.run {
            player.release()
            release()
        }
        mediaSession = null
        player = null
        super.onDestroy()
    }

    /**
     * Attaches [LoudnessEnhancer] and [Equalizer] to the active ExoPlayer audio session and
     * reapplies saved normalization and EQ settings. Each effect is isolated so a missing
     * platform effect does not disable the other.
     */
    private fun attachAudioEffects(audioSessionId: Int) {
        releaseAudioEffects()
        if (audioSessionId == C.AUDIO_SESSION_ID_UNSET || audioSessionId <= 0) {
            return
        }
        runCatching {
            loudnessEnhancer = LoudnessEnhancer(audioSessionId)
            applyNormalization(normalizationEnabled, normalizationLevel)
        }
        runCatching {
            equalizer = Equalizer(0, audioSessionId)
            applyEq(eqEnabled, eqGains)
        }
    }

    private fun releaseAudioEffects() {
        runCatching {
            loudnessEnhancer?.release()
        }
        loudnessEnhancer = null
        runCatching {
            equalizer?.release()
        }
        equalizer = null
    }

    /**
     * Applies the 10-band equalizer curve to the device hardware [Equalizer] on the main
     * Looper, interpolating dB gains in log-frequency space across hardware band center
     * frequencies.
     */
    fun applyEq(enabled: Boolean, gains: FloatArray) {
        val copy = gains.copyOf()
        eqEnabled = enabled
        eqGains = copy
        val applyEffect = {
            runCatching {
                equalizer?.let { eq ->
                    val bandCount = eq.numberOfBands.toInt()
                    val range = eq.bandLevelRange
                    val rawMinMb = if (range != null && range.size >= 2) range[0].toInt() else -1500
                    val rawMaxMb = if (range != null && range.size >= 2) range[1].toInt() else 1500
                    val minMb = minOf(rawMinMb, rawMaxMb)
                    val maxMb = maxOf(rawMinMb, rawMaxMb)
                    for (b in 0 until bandCount) {
                        val mb = if (!enabled) {
                            0.coerceIn(minMb, maxMb)
                        } else {
                            val centerHz = (eq.getCenterFreq(b.toShort()).toDouble() / 1000.0)
                                .coerceAtLeast(1.0)
                            val db = interpolateEqGainDb(centerHz, copy)
                            val safeDb = if (db.isFinite()) db else 0.0
                            (safeDb * 100.0).roundToInt().coerceIn(minMb, maxMb)
                        }
                        eq.setBandLevel(b.toShort(), mb.toShort())
                    }
                    eq.enabled = enabled
                }
            }
        }
        if (Looper.myLooper() == Looper.getMainLooper()) {
            applyEffect()
        } else {
            mainHandler.post { applyEffect() }
        }
    }

    private fun interpolateEqGainDb(centerHz: Double, gains: FloatArray): Double {
        val count = minOf(gains.size, EQ_BAND_HZ.size)
        if (count == 0) return 0.0
        if (count == 1 || centerHz <= EQ_BAND_HZ[0]) return gains[0].toDouble()
        if (centerHz >= EQ_BAND_HZ[count - 1]) return gains[count - 1].toDouble()

        val logCenter = ln(centerHz)
        for (i in 0 until count - 1) {
            val f0 = EQ_BAND_HZ[i]
            val f1 = EQ_BAND_HZ[i + 1]
            if (centerHz <= f1) {
                val log0 = ln(f0)
                val log1 = ln(f1)
                val t = if (log1 > log0) (logCenter - log0) / (log1 - log0) else 0.0
                val g0 = gains[i].toDouble()
                val g1 = gains[i + 1].toDouble()
                return g0 + t * (g1 - g0)
            }
        }
        return gains[count - 1].toDouble()
    }

    /**
     * Applies loudness normalization using [LoudnessEnhancer] on the main Looper (matching
     * [ExoPlayer]'s thread) and returns the linear volume scale multiplier that
     * [UniPlayerMediaPlugin] applies on top of `savedVolume`.
     */
    fun applyNormalization(enabled: Boolean, level: String): Float {
        val normalized = normalizeLevelName(level)
        normalizationEnabled = enabled
        normalizationLevel = normalized
        val scale = normalizationVolumeScale(enabled, normalized)
        val gainMb = if (!enabled) {
            0
        } else {
            when (normalized) {
                "loud" -> 450
                "quiet" -> 0
                else -> 150
            }
        }
        val applyEnhancer = {
            runCatching {
                loudnessEnhancer?.let { enhancer ->
                    enhancer.setTargetGain(gainMb)
                    enhancer.enabled = enabled
                }
            }
        }
        if (Looper.myLooper() == Looper.getMainLooper()) {
            applyEnhancer()
        } else {
            mainHandler.post { applyEnhancer() }
        }
        normalizationScaleListener?.invoke(scale)
        return scale
    }

    /**
     * Maps ExoPlayer HTTP/network failures into UniPlayer `ErrorCode` snake_case strings so Rust
     * can refresh expired signed stream URLs (401/403/410) or surface offline errors cleanly.
     */
    private fun classifyPlaybackError(error: PlaybackException): Pair<String, String> {
        val cause = error.cause
        if (cause is HttpDataSource.InvalidResponseCodeException) {
            return when (cause.responseCode) {
                401, 403 -> "unauthorized" to "Stream URL expired or rejected (HTTP ${cause.responseCode})"
                404, 410 -> "unavailable" to "Stream URL no longer available (HTTP ${cause.responseCode})"
                429 -> "rate_limited" to "Stream request rate-limited (HTTP 429)"
                else -> "unknown" to "HTTP playback error (${cause.responseCode})"
            }
        }
        if (cause is HttpDataSource.HttpDataSourceException) {
            return "offline" to (error.message ?: "Network error during playback")
        }
        return when (error.errorCode) {
            PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED,
            PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT ->
                "offline" to (error.message ?: "Network connection lost")
            PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS ->
                "unavailable" to (error.message ?: "Stream HTTP failure")
            else -> "unknown" to (error.message ?: "Playback error (${error.errorCodeName})")
        }
    }

    companion object {
        private val EQ_BAND_HZ = doubleArrayOf(
            32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
        )

        @Volatile
        private var activeService: UniPlayerMediaService? = null

        @Volatile
        var normalizationEnabled: Boolean = false

        @Volatile
        var normalizationLevel: String = "normal"

        @Volatile
        var eqEnabled: Boolean = false

        @Volatile
        var eqGains: FloatArray = FloatArray(EQ_BAND_HZ.size)

        @Volatile
        var remoteActionListener: ((String) -> Unit)? = null

        @Volatile
        var errorListener: ((code: String, message: String) -> Unit)? = null

        @Volatile
        var normalizationScaleListener: ((Float) -> Unit)? = null

        @Volatile
        var fftEnabled: Boolean = true

        @Volatile
        var fftListener: ((IntArray) -> Unit)? = null

        private fun normalizeLevelName(level: String): String {
            return when (level.lowercase()) {
                "quiet" -> "quiet"
                "loud" -> "loud"
                else -> "normal"
            }
        }

        fun normalizationVolumeScale(enabled: Boolean, level: String): Float {
            if (!enabled) return 1.0f
            return when (normalizeLevelName(level)) {
                "quiet" -> 0.70f
                "loud" -> 1.0f
                else -> 0.90f
            }
        }

        /**
         * Stores the requested normalization config, updates the running service's
         * [LoudnessEnhancer] if bound, and returns the matching linear volume scale.
         */
        fun updateNormalization(enabled: Boolean, level: String): Float {
            val normalized = normalizeLevelName(level)
            normalizationEnabled = enabled
            normalizationLevel = normalized
            val service = activeService
            return if (service != null) {
                service.applyNormalization(enabled, normalized)
            } else {
                val scale = normalizationVolumeScale(enabled, normalized)
                normalizationScaleListener?.invoke(scale)
                scale
            }
        }

        /**
         * Stores the requested equalizer config and updates the running service's [Equalizer]
         * if bound.
         */
        fun updateEq(enabled: Boolean, gains: FloatArray) {
            val copy = gains.copyOf()
            eqEnabled = enabled
            eqGains = copy
            activeService?.applyEq(enabled, copy)
        }
    }
}
