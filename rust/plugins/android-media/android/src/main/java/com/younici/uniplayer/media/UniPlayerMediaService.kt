package com.younici.uniplayer.media

import android.content.Intent
import android.media.audiofx.LoudnessEnhancer
import android.os.Handler
import android.os.Looper
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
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
    private val mainHandler = Handler(Looper.getMainLooper())

    override fun onCreate() {
        super.onCreate()
        activeService = this

        val audioAttributes = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.CONTENT_TYPE_MUSIC)
            .build()

        val exoPlayer = ExoPlayer.Builder(this)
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
                attachLoudnessEnhancer(audioSessionId)
            }
        })

        attachLoudnessEnhancer(exoPlayer.audioSessionId)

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
        releaseLoudnessEnhancer()
        mediaSession?.run {
            player.release()
            release()
        }
        mediaSession = null
        player = null
        super.onDestroy()
    }

    /**
     * Attaches a [LoudnessEnhancer] to the active ExoPlayer audio session and reapplies
     * the saved normalization settings.
     */
    private fun attachLoudnessEnhancer(audioSessionId: Int) {
        releaseLoudnessEnhancer()
        if (audioSessionId == C.AUDIO_SESSION_ID_UNSET || audioSessionId <= 0) {
            return
        }
        runCatching {
            loudnessEnhancer = LoudnessEnhancer(audioSessionId)
            applyNormalization(normalizationEnabled, normalizationLevel)
        }
    }

    private fun releaseLoudnessEnhancer() {
        runCatching {
            loudnessEnhancer?.release()
        }
        loudnessEnhancer = null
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
        @Volatile
        private var activeService: UniPlayerMediaService? = null

        @Volatile
        var normalizationEnabled: Boolean = false

        @Volatile
        var normalizationLevel: String = "normal"

        @Volatile
        var remoteActionListener: ((String) -> Unit)? = null

        @Volatile
        var errorListener: ((code: String, message: String) -> Unit)? = null

        @Volatile
        var normalizationScaleListener: ((Float) -> Unit)? = null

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
    }
}
