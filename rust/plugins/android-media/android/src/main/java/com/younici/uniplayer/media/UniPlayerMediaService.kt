package com.younici.uniplayer.media

import android.content.Context
import android.content.Intent
import android.media.audiofx.Equalizer
import android.media.audiofx.LoudnessEnhancer
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.util.IdentityHashMap
import kotlin.math.ln
import kotlin.math.roundToInt
import kotlin.math.roundToLong
import androidx.annotation.OptIn
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.MimeTypes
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
 * Foreground MediaSessionService owning ExoPlayer playback on Android.
 *
 * Uses a single ExoPlayer gapless playlist when `crossfadeSec <= 0` and a dual-ExoPlayer
 * crossfade pipeline behind a single swapped [MediaSession] when `crossfadeSec > 0`. Handles
 * audio focus, Bluetooth/headphone unplug pause (`setHandleAudioBecomingNoisy`),
 * lockscreen/notification metadata, HLS and progressive playback, and screen-off continuity.
 */
@OptIn(UnstableApi::class)
class UniPlayerMediaService : MediaSessionService() {

    private data class QueuedTrack(
        val url: String,
        val protocol: String,
        val meta: TrackMetaArg,
        val transitionId: Long?,
    )

    data class PlaybackSnapshot(
        val mediaId: String,
        val positionSec: Double,
        val durationSec: Double,
        val playing: Boolean,
        val buffering: Boolean,
        val ended: Boolean,
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var audioAttributes: AudioAttributes
    private var activePlayer: ExoPlayer? = null
    private var preparedPlayer: ExoPlayer? = null
    private var fadingOutPlayer: ExoPlayer? = null
    private val playerFftTaps = IdentityHashMap<ExoPlayer, AudioFftTap>()
    private var mediaSession: MediaSession? = null
    private var loudnessEnhancer: LoudnessEnhancer? = null
    private var equalizer: Equalizer? = null

    private var pendingQueueTransition: QueuedTrack? = null
    private var pendingPreparedTransition: QueuedTrack? = null
    private var activeFadeDurationMs: Long = 0L
    private var fadeElapsedMs: Long = 0L
    private var lastFadeTickRealtimeMs: Long = 0L
    private var fadeProgress: Float = 0f
    private var isFadeAdvancing: Boolean = false
    private var monitorScheduled: Boolean = false

    private val monitorRunnable = object : Runnable {
        override fun run() {
            monitorScheduled = false
            tickMonitor()
        }
    }

    override fun onCreate() {
        super.onCreate()
        activeService = this

        audioAttributes = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.CONTENT_TYPE_MUSIC)
            .build()

        val initialPlayer = createExoPlayer(handleAudioFocus = true, isActiveFft = true)
        activePlayer = initialPlayer
        attachAudioEffects(initialPlayer.audioSessionId)
        applyMasterVolume()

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

        mediaSession = MediaSession.Builder(this, wrapForwardingPlayer(initialPlayer))
            .setId("uniplayer-media-session")
            .setCallback(sessionCallback)
            .build()
    }

    private fun createExoPlayer(handleAudioFocus: Boolean, isActiveFft: Boolean): ExoPlayer {
        val tap = AudioFftTap().apply { isActiveSource = isActiveFft }
        // Tap ExoPlayer's decoded PCM stream via TeeAudioProcessor without requiring RECORD_AUDIO.
        val renderersFactory = object : DefaultRenderersFactory(this) {
            override fun buildAudioSink(
                context: Context,
                enableFloatOutput: Boolean,
                enableAudioTrackPlaybackParams: Boolean,
            ): AudioSink {
                return DefaultAudioSink.Builder(context)
                    .setAudioProcessors(arrayOf<AudioProcessor>(TeeAudioProcessor(tap)))
                    .setEnableFloatOutput(enableFloatOutput)
                    .setEnableAudioTrackPlaybackParams(enableAudioTrackPlaybackParams)
                    .build()
            }
        }

        val exo = ExoPlayer.Builder(this, renderersFactory)
            .setAudioAttributes(audioAttributes, handleAudioFocus)
            .setHandleAudioBecomingNoisy(true)
            .setWakeMode(C.WAKE_MODE_NETWORK)
            .build()

        playerFftTaps[exo] = tap
        attachPlayerListeners(exo)
        return exo
    }

    private fun attachPlayerListeners(exo: ExoPlayer) {
        exo.addListener(object : Player.Listener {
            override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
                if (exo !== activePlayer) return
                if (reason != Player.MEDIA_ITEM_TRANSITION_REASON_AUTO || mediaItem == null) return
                if (exo.currentMediaItemIndex > 0) {
                    // Drop the finished item so the Media3 playlist stays bounded to [current, next].
                    exo.removeMediaItems(0, exo.currentMediaItemIndex)
                }
                val trackId = mediaItem.mediaId.toLongOrNull()
                val queued = pendingQueueTransition
                pendingQueueTransition = null
                val transitionId = if (queued != null && trackId != null && queued.meta.id == trackId) {
                    queued.transitionId
                } else {
                    null
                }
                if (trackId != null && trackId > 0L) {
                    advancedListener?.invoke(trackId, transitionId, 0.0)
                }
            }

            override fun onPlaybackStateChanged(playbackState: Int) {
                when {
                    exo === activePlayer -> {
                        if (playbackState == Player.STATE_READY) {
                            scheduleMonitorIfNeeded()
                        } else if (playbackState == Player.STATE_ENDED) {
                            stopAndReleaseFadingOutPlayer()
                            releasePreparedPlayer()
                            pendingQueueTransition = null
                            pendingPreparedTransition = null
                            stopMonitor()
                        }
                    }
                    exo === preparedPlayer -> {
                        if (playbackState == Player.STATE_READY) {
                            scheduleMonitorIfNeeded(immediate = true)
                        }
                    }
                    exo === fadingOutPlayer -> {
                        if (playbackState == Player.STATE_ENDED) {
                            completeFade()
                        }
                    }
                }
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                if (exo !== activePlayer) return
                if (isPlaying) {
                    if (fadingOutPlayer != null) {
                        isFadeAdvancing = true
                        lastFadeTickRealtimeMs = SystemClock.elapsedRealtime()
                        fadingOutPlayer?.let { outgoing ->
                            if (!outgoing.playWhenReady) {
                                outgoing.playWhenReady = true
                                outgoing.play()
                            }
                        }
                    }
                    scheduleMonitorIfNeeded()
                } else {
                    syncFadePauseIfNeeded()
                }
            }

            override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
                if (exo !== activePlayer) return
                syncFadePauseIfNeeded()
                if (playWhenReady) {
                    scheduleMonitorIfNeeded()
                }
            }

            override fun onPlaybackSuppressionReasonChanged(playbackSuppressionReason: Int) {
                if (exo !== activePlayer) return
                syncFadePauseIfNeeded()
                if (playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE && exo.isPlaying) {
                    scheduleMonitorIfNeeded()
                }
            }

            override fun onPlayerError(error: PlaybackException) {
                when {
                    exo === activePlayer -> {
                        stopAndReleaseFadingOutPlayer()
                        releasePreparedPlayer()
                        pendingQueueTransition = null
                        pendingPreparedTransition = null
                        stopMonitor()
                        val (code, message) = classifyPlaybackError(error)
                        errorListener?.invoke(code, message)
                    }
                    exo === fadingOutPlayer -> {
                        completeFade()
                    }
                    exo === preparedPlayer -> {
                        handlePreparedPlayerError(error)
                    }
                }
            }
        })

        exo.addAnalyticsListener(object : AnalyticsListener {
            override fun onAudioSessionIdChanged(
                eventTime: AnalyticsListener.EventTime,
                audioSessionId: Int,
            ) {
                if (exo === activePlayer) {
                    attachAudioEffects(audioSessionId)
                }
            }
        })
    }

    /**
     * Wraps [exo] in a [ForwardingPlayer] so lockscreen/notification transport buttons route
     * skips through Rust's queue controller and pause/resume/seek/stop stay synchronized across
     * both players during an active crossfade.
     */
    private fun wrapForwardingPlayer(exo: ExoPlayer): ForwardingPlayer {
        return object : ForwardingPlayer(exo) {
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

            override fun play() {
                super.play()
                syncFadePauseIfNeeded()
            }

            override fun pause() {
                super.pause()
                syncFadePauseIfNeeded()
            }

            override fun setPlayWhenReady(playWhenReady: Boolean) {
                super.setPlayWhenReady(playWhenReady)
                syncFadePauseIfNeeded()
            }

            override fun stop() {
                stopAndReleaseFadingOutPlayer()
                releasePreparedPlayer()
                pendingQueueTransition = null
                pendingPreparedTransition = null
                stopMonitor()
                super.stop()
                applyMasterVolume()
            }

            override fun seekTo(positionMs: Long) {
                cancelActiveFadeForSeek()
                super.seekTo(positionMs)
            }

            override fun seekTo(mediaItemIndex: Int, positionMs: Long) {
                cancelActiveFadeForSeek()
                super.seekTo(mediaItemIndex, positionMs)
            }

            override fun seekBack() {
                cancelActiveFadeForSeek()
                super.seekBack()
            }

            override fun seekForward() {
                cancelActiveFadeForSeek()
                super.seekForward()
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
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? {
        return mediaSession
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        val current = activePlayer
        if (current == null || !current.playWhenReady || current.mediaItemCount == 0) {
            stopSelf()
        }
    }

    override fun onDestroy() {
        if (activeService === this) {
            activeService = null
        }
        stopMonitor()
        stopAndReleaseFadingOutPlayer()
        releasePreparedPlayer()
        releaseAudioEffects()
        activePlayer?.let { playerFftTaps.remove(it)?.isActiveSource = false }
        mediaSession?.run {
            player.release()
            release()
        }
        playerFftTaps.clear()
        mediaSession = null
        activePlayer = null
        pendingQueueTransition = null
        pendingPreparedTransition = null
        super.onDestroy()
    }

    /** Returns an atomic playback snapshot of the active player on the main Looper. */
    fun currentPlaybackSnapshot(): PlaybackSnapshot? {
        val current = activePlayer ?: return null
        if (current.mediaItemCount == 0) return null
        val durMs = current.duration
        return PlaybackSnapshot(
            mediaId = current.currentMediaItem?.mediaId.orEmpty(),
            positionSec = current.currentPosition.coerceAtLeast(0L) / 1000.0,
            durationSec = if (durMs > 0L) durMs / 1000.0 else 0.0,
            playing = current.isPlaying,
            buffering = current.playbackState == Player.STATE_BUFFERING && current.playWhenReady,
            ended = current.playbackState == Player.STATE_ENDED,
        )
    }

    fun handleLoad(
        url: String,
        protocol: String,
        startAtSec: Double,
        autoplay: Boolean,
        meta: TrackMetaArg?,
    ) {
        runOnMain {
            val current = activePlayer ?: return@runOnMain
            stopAndReleaseFadingOutPlayer()
            releasePreparedPlayer()
            pendingQueueTransition = null
            pendingPreparedTransition = null
            stopMonitor()

            playerFftTaps[current]?.isActiveSource = true
            current.setAudioAttributes(audioAttributes, /* handleAudioFocus = */ true)
            applyMasterVolume()

            val item = buildMediaItem(url, protocol, meta)
            val startAtMs = (startAtSec.coerceAtLeast(0.0) * 1000.0).toLong()
            current.setMediaItem(item, startAtMs)
            current.playWhenReady = autoplay
            current.prepare()
        }
    }

    /**
     * Prepares (or clears, when [url] is blank) the upcoming track using either Media3's single
     * ExoPlayer playlist (`crossfadeSec <= 0`) or a dedicated secondary ExoPlayer (`crossfadeSec > 0`).
     */
    fun handlePrefetch(
        url: String,
        protocol: String,
        meta: TrackMetaArg?,
        transitionId: Long?,
    ) {
        runOnMain {
            val current = activePlayer ?: return@runOnMain
            if (url.isBlank() || meta == null || meta.id <= 0L || current.mediaItemCount == 0) {
                clearUpcomingItemsOnActive(current)
                pendingQueueTransition = null
                releasePreparedPlayer()
                pendingPreparedTransition = null
                if (fadingOutPlayer == null) {
                    stopMonitor()
                }
                return@runOnMain
            }

            val nextTrack = QueuedTrack(url, protocol, meta, transitionId)
            if (crossfadeSec <= 0f) {
                releasePreparedPlayer()
                pendingPreparedTransition = null
                if (fadingOutPlayer == null) {
                    stopMonitor()
                }
                trimAndQueueOnActive(current, nextTrack)
            } else {
                clearUpcomingItemsOnActive(current)
                pendingQueueTransition = null
                val existing = pendingPreparedTransition
                val secondary = preparedPlayer
                if (
                    secondary != null &&
                    secondary.playbackState != Player.STATE_IDLE &&
                    existing != null &&
                    existing.url == url &&
                    existing.protocol == protocol &&
                    existing.meta.id == meta.id
                ) {
                    pendingPreparedTransition = nextTrack
                    scheduleMonitorIfNeeded(immediate = true)
                    return@runOnMain
                }
                prepareSecondaryPlayer(nextTrack)
            }
        }
    }

    fun handleSeek(positionSec: Double) {
        runOnMain {
            val current = activePlayer ?: return@runOnMain
            cancelActiveFadeForSeek()
            val posMs = (positionSec.coerceAtLeast(0.0) * 1000.0).toLong()
            current.seekTo(posMs)
        }
    }

    fun handleStop() {
        runOnMain {
            val current = activePlayer ?: return@runOnMain
            stopAndReleaseFadingOutPlayer()
            releasePreparedPlayer()
            pendingQueueTransition = null
            pendingPreparedTransition = null
            stopMonitor()
            current.stop()
            current.clearMediaItems()
            applyMasterVolume()
        }
    }

    fun handleUpdateMetadata(meta: TrackMetaArg?) {
        runOnMain {
            val current = activePlayer ?: return@runOnMain
            val item = current.currentMediaItem ?: return@runOnMain
            val updated = item.buildUpon()
                .setMediaMetadata(buildMediaMetadata(meta))
                .build()
            current.replaceMediaItem(current.currentMediaItemIndex, updated)
        }
    }

    private fun onCrossfadeUpdated(seconds: Float) {
        runOnMain {
            val clamped = if (seconds.isFinite()) seconds.coerceIn(0f, MAX_CROSSFADE_SEC) else 0f
            crossfadeSec = clamped
            // Changing crossfade mid-fade must not alter the active transition.
            if (fadingOutPlayer != null) {
                return@runOnMain
            }
            val current = activePlayer ?: return@runOnMain
            if (clamped <= 0f) {
                val pending = pendingPreparedTransition
                releasePreparedPlayer()
                pendingPreparedTransition = null
                stopMonitor()
                if (pending != null && current.mediaItemCount > 0) {
                    trimAndQueueOnActive(current, pending)
                }
            } else {
                val queued = pendingQueueTransition
                if (queued != null && preparedPlayer == null) {
                    clearUpcomingItemsOnActive(current)
                    pendingQueueTransition = null
                    prepareSecondaryPlayer(queued)
                } else if (preparedPlayer != null) {
                    scheduleMonitorIfNeeded(immediate = true)
                }
            }
        }
    }

    private fun trimAndQueueOnActive(current: ExoPlayer, track: QueuedTrack) {
        clearUpcomingItemsOnActive(current)
        if (current.currentMediaItemIndex > 0) {
            current.removeMediaItems(0, current.currentMediaItemIndex)
        }
        pendingQueueTransition = track
        current.addMediaItem(buildMediaItem(track.url, track.protocol, track.meta))
    }

    private fun clearUpcomingItemsOnActive(current: ExoPlayer) {
        val currentIdx = current.currentMediaItemIndex
        val nextStart = if (currentIdx >= 0) currentIdx + 1 else 0
        if (current.mediaItemCount > nextStart) {
            current.removeMediaItems(nextStart, current.mediaItemCount)
        }
    }

    private fun prepareSecondaryPlayer(track: QueuedTrack) {
        releasePreparedPlayer()
        pendingPreparedTransition = track
        val secondary = createExoPlayer(handleAudioFocus = false, isActiveFft = false)
        secondary.volume = 0f
        secondary.playWhenReady = false
        secondary.setMediaItem(buildMediaItem(track.url, track.protocol, track.meta))
        secondary.prepare()
        preparedPlayer = secondary
        scheduleMonitorIfNeeded()
    }

    private fun releasePreparedPlayer() {
        val secondary = preparedPlayer ?: return
        preparedPlayer = null
        releaseExoPlayer(secondary)
    }

    private fun stopAndReleaseFadingOutPlayer() {
        val outgoing = fadingOutPlayer ?: return
        fadingOutPlayer = null
        activeFadeDurationMs = 0L
        fadeElapsedMs = 0L
        fadeProgress = 0f
        isFadeAdvancing = false
        lastFadeTickRealtimeMs = 0L
        releaseExoPlayer(outgoing)
        applyMasterVolume()
    }

    private fun completeFade() {
        val outgoing = fadingOutPlayer ?: return
        fadingOutPlayer = null
        activeFadeDurationMs = 0L
        fadeElapsedMs = 0L
        fadeProgress = 0f
        isFadeAdvancing = false
        lastFadeTickRealtimeMs = 0L
        releaseExoPlayer(outgoing)
        applyMasterVolume()
        reconcilePreparedAfterFade()
    }

    private fun reconcilePreparedAfterFade() {
        if (crossfadeSec <= 0f) {
            val pending = pendingPreparedTransition
            releasePreparedPlayer()
            pendingPreparedTransition = null
            stopMonitor()
            val current = activePlayer
            if (pending != null && current != null && current.mediaItemCount > 0) {
                trimAndQueueOnActive(current, pending)
            }
        } else if (preparedPlayer != null) {
            scheduleMonitorIfNeeded(immediate = true)
        } else {
            stopMonitor()
        }
    }

    private fun cancelActiveFadeForSeek() {
        if (fadingOutPlayer != null) {
            stopAndReleaseFadingOutPlayer()
        }
        reconcilePreparedAfterFade()
    }

    private fun releaseExoPlayer(exo: ExoPlayer?) {
        if (exo == null) return
        playerFftTaps.remove(exo)?.let { it.isActiveSource = false }
        runCatching {
            exo.stop()
            exo.clearMediaItems()
            exo.release()
        }
    }

    private fun syncFadePauseIfNeeded() {
        val current = activePlayer ?: return
        val outgoing = fadingOutPlayer ?: return
        val shouldPlayOutgoing = current.playWhenReady &&
            current.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE
        if (!shouldPlayOutgoing) {
            if (isFadeAdvancing) {
                val nowMs = SystemClock.elapsedRealtime()
                fadeElapsedMs += (nowMs - lastFadeTickRealtimeMs).coerceAtLeast(0L)
                isFadeAdvancing = false
            }
            lastFadeTickRealtimeMs = SystemClock.elapsedRealtime()
            if (outgoing.playWhenReady) {
                outgoing.playWhenReady = false
            }
        } else {
            if (!outgoing.playWhenReady) {
                outgoing.playWhenReady = true
                outgoing.play()
            }
            if (current.isPlaying) {
                isFadeAdvancing = true
                lastFadeTickRealtimeMs = SystemClock.elapsedRealtime()
            } else {
                // Incoming is temporarily buffering while playWhenReady is true; keep outgoing
                // audible without advancing the fade envelope until incoming plays audio.
                if (isFadeAdvancing) {
                    val nowMs = SystemClock.elapsedRealtime()
                    fadeElapsedMs += (nowMs - lastFadeTickRealtimeMs).coerceAtLeast(0L)
                    isFadeAdvancing = false
                }
                lastFadeTickRealtimeMs = SystemClock.elapsedRealtime()
            }
            scheduleMonitorIfNeeded()
        }
    }

    private fun scheduleMonitorIfNeeded(immediate: Boolean = false) {
        if (fadingOutPlayer == null && (preparedPlayer == null || crossfadeSec <= 0f)) {
            return
        }
        if (immediate) {
            mainHandler.removeCallbacks(monitorRunnable)
            monitorScheduled = true
            mainHandler.post(monitorRunnable)
        } else if (!monitorScheduled) {
            monitorScheduled = true
            mainHandler.post(monitorRunnable)
        }
    }

    private fun scheduleMonitorDelay(delayMs: Long) {
        mainHandler.removeCallbacks(monitorRunnable)
        monitorScheduled = true
        mainHandler.postDelayed(monitorRunnable, delayMs.coerceAtLeast(10L))
    }

    private fun stopMonitor() {
        mainHandler.removeCallbacks(monitorRunnable)
        monitorScheduled = false
    }

    private fun tickMonitor() {
        val current = activePlayer ?: return
        val outgoing = fadingOutPlayer
        if (outgoing != null) {
            val nowMs = SystemClock.elapsedRealtime()
            if (current.isPlaying) {
                if (isFadeAdvancing) {
                    fadeElapsedMs += (nowMs - lastFadeTickRealtimeMs).coerceAtLeast(0L)
                } else {
                    isFadeAdvancing = true
                }
                lastFadeTickRealtimeMs = nowMs
            } else {
                if (isFadeAdvancing) {
                    fadeElapsedMs += (nowMs - lastFadeTickRealtimeMs).coerceAtLeast(0L)
                    isFadeAdvancing = false
                }
                lastFadeTickRealtimeMs = nowMs
            }

            val durationMs = activeFadeDurationMs.coerceAtLeast(1L)
            val t = (fadeElapsedMs.toFloat() / durationMs.toFloat()).coerceIn(0f, 1f)
            fadeProgress = t
            applyMasterVolume()

            if (t >= 1f || outgoing.playbackState == Player.STATE_ENDED || outgoing.playbackState == Player.STATE_IDLE) {
                completeFade()
            } else if (current.playWhenReady && current.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE) {
                scheduleMonitorDelay(FADE_TICK_MS)
            }
            return
        }

        val incoming = preparedPlayer ?: return
        val pending = pendingPreparedTransition ?: return
        val configuredFadeMs = (crossfadeSec.coerceIn(0f, MAX_CROSSFADE_SEC) * 1000f).roundToLong()
        if (configuredFadeMs <= 0L) return

        if (!current.isPlaying || current.playbackState != Player.STATE_READY) {
            return
        }
        val durA = current.duration
        if (durA == C.TIME_UNSET || durA <= 0L) {
            return
        }
        val posA = current.currentPosition.coerceAtLeast(0L)
        val remainingMs = (durA - posA).coerceAtLeast(0L)

        if (incoming.playbackState != Player.STATE_READY) {
            val pollMs = if (remainingMs <= configuredFadeMs + 1000L) 80L else 250L
            scheduleMonitorDelay(pollMs)
            return
        }

        val durB = incoming.duration
        val maxAllowedMs = if (durB != C.TIME_UNSET && durB > 0L) {
            minOf(durA / 2L, durB / 2L)
        } else {
            durA / 2L
        }
        val effectiveTargetMs = minOf(configuredFadeMs, maxAllowedMs)
        if (effectiveTargetMs < MIN_CROSSFADE_MS) {
            if (remainingMs <= HANDOFF_THRESHOLD_MS) {
                startCrossfadeOrHandoff(incoming, pending, fadeDurationMs = 0L)
            } else {
                scheduleMonitorDelay(minOf(250L, (remainingMs - HANDOFF_THRESHOLD_MS).coerceAtLeast(40L)))
            }
            return
        }

        if (remainingMs <= effectiveTargetMs) {
            if (remainingMs >= MIN_CROSSFADE_MS) {
                startCrossfadeOrHandoff(incoming, pending, fadeDurationMs = remainingMs)
            } else if (remainingMs <= HANDOFF_THRESHOLD_MS) {
                startCrossfadeOrHandoff(incoming, pending, fadeDurationMs = 0L)
            } else {
                scheduleMonitorDelay(minOf(60L, (remainingMs - HANDOFF_THRESHOLD_MS).coerceAtLeast(25L)))
            }
            return
        }

        val timeUntilTrigger = remainingMs - effectiveTargetMs
        val nextDelay = when {
            timeUntilTrigger > 1500L -> 250L
            timeUntilTrigger > 200L -> minOf(80L, timeUntilTrigger / 2L)
            else -> minOf(30L, timeUntilTrigger.coerceAtLeast(15L))
        }
        scheduleMonitorDelay(nextDelay)
    }

    private fun startCrossfadeOrHandoff(
        incoming: ExoPlayer,
        pending: QueuedTrack,
        fadeDurationMs: Long,
    ) {
        val outgoing = activePlayer ?: return
        preparedPlayer = null
        pendingPreparedTransition = null

        // Transfer FFT source ownership and audio focus before starting incoming so outgoing
        // does not receive AUDIOFOCUS_LOSS and pause itself during the fade.
        playerFftTaps[outgoing]?.isActiveSource = false
        playerFftTaps[incoming]?.isActiveSource = true

        outgoing.setAudioAttributes(audioAttributes, /* handleAudioFocus = */ false)
        incoming.setAudioAttributes(audioAttributes, /* handleAudioFocus = */ true)

        activePlayer = incoming
        if (fadeDurationMs > 0L) {
            fadingOutPlayer = outgoing
            activeFadeDurationMs = fadeDurationMs
            fadeElapsedMs = 0L
            fadeProgress = 0f
            isFadeAdvancing = true
            lastFadeTickRealtimeMs = SystemClock.elapsedRealtime()
            incoming.volume = 0f
        } else {
            fadingOutPlayer = null
            activeFadeDurationMs = 0L
            fadeElapsedMs = 0L
            fadeProgress = 0f
            isFadeAdvancing = false
            lastFadeTickRealtimeMs = 0L
            incoming.volume = effectiveMasterVolume()
        }

        incoming.playWhenReady = true
        incoming.play()

        mediaSession?.setPlayer(wrapForwardingPlayer(incoming))
        attachAudioEffects(incoming.audioSessionId)

        if (fadeDurationMs <= 0L) {
            releaseExoPlayer(outgoing)
        } else {
            applyMasterVolume()
            scheduleMonitorDelay(FADE_TICK_MS)
        }

        val posSec = incoming.currentPosition.coerceAtLeast(0L) / 1000.0
        advancedListener?.invoke(pending.meta.id, pending.transitionId, posSec)
    }

    private fun handlePreparedPlayerError(error: PlaybackException) {
        val pending = pendingPreparedTransition
        releasePreparedPlayer()
        pendingPreparedTransition = null
        if (fadingOutPlayer == null) {
            stopMonitor()
        }

        val (code, _) = classifyPlaybackError(error)
        val current = activePlayer
        if (code == "unknown" && isDecoderFailure(error) && pending != null && current != null && current.mediaItemCount > 0) {
            // Secondary decoder unavailable: fall back to queueing onto the active player's
            // single-decoder playlist without disturbing the currently playing track.
            trimAndQueueOnActive(current, pending)
        }
    }

    private fun isDecoderFailure(error: PlaybackException): Boolean {
        return when (error.errorCode) {
            PlaybackException.ERROR_CODE_DECODER_INIT_FAILED,
            PlaybackException.ERROR_CODE_DECODER_QUERY_FAILED,
            PlaybackException.ERROR_CODE_DECODING_FAILED,
            PlaybackException.ERROR_CODE_AUDIO_TRACK_INIT_FAILED -> true
            else -> false
        }
    }

    private fun effectiveMasterVolume(): Float {
        if (isMuted) return 0f
        val normScale = normalizationVolumeScale(normalizationEnabled, normalizationLevel)
        return (savedVolume * normScale).coerceIn(0f, 1f)
    }

    private fun applyMasterVolume() {
        val master = effectiveMasterVolume()
        val current = activePlayer
        val outgoing = fadingOutPlayer
        if (outgoing != null) {
            val t = fadeProgress.coerceIn(0f, 1f)
            outgoing.volume = (master * (1f - t)).coerceIn(0f, 1f)
            current?.volume = (master * t).coerceIn(0f, 1f)
        } else {
            current?.volume = master
        }
    }

    private fun applyMasterVolumeOnMain() {
        runOnMain { applyMasterVolume() }
    }

    private fun runOnMain(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            block()
        } else {
            mainHandler.post(block)
        }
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
            applyNormalizationToEnhancer(normalizationEnabled, normalizationLevel)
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

    private fun applyNormalizationToEnhancer(enabled: Boolean, normalized: String) {
        val gainMb = if (!enabled) {
            0
        } else {
            when (normalized) {
                "loud" -> 450
                "quiet" -> 0
                else -> 150
            }
        }
        runOnMain {
            runCatching {
                loudnessEnhancer?.let { enhancer ->
                    enhancer.setTargetGain(gainMb)
                    enhancer.enabled = enabled
                }
            }
        }
    }

    /**
     * Applies loudness normalization using [LoudnessEnhancer] on the main Looper (matching
     * [ExoPlayer]'s thread) and returns the linear volume scale multiplier applied on top of
     * `savedVolume`.
     */
    fun applyNormalization(enabled: Boolean, level: String): Float {
        val normalized = normalizeLevelName(level)
        normalizationEnabled = enabled
        normalizationLevel = normalized
        val scale = normalizationVolumeScale(enabled, normalized)
        applyNormalizationToEnhancer(enabled, normalized)
        applyMasterVolumeOnMain()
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
        private const val MAX_CROSSFADE_SEC = 12.0f
        private const val MIN_CROSSFADE_MS = 250L
        private const val HANDOFF_THRESHOLD_MS = 80L
        private const val FADE_TICK_MS = 40L

        private val EQ_BAND_HZ = doubleArrayOf(
            32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
        )

        @Volatile
        var activeService: UniPlayerMediaService? = null
            private set

        @Volatile
        var crossfadeSec: Float = 0f

        @Volatile
        var savedVolume: Float = 1.0f

        @Volatile
        var isMuted: Boolean = false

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
        var advancedListener: ((trackId: Long, transitionId: Long?, positionSec: Double) -> Unit)? = null

        @Volatile
        var normalizationScaleListener: ((Float) -> Unit)? = null

        @Volatile
        var fftEnabled: Boolean = true

        @Volatile
        var fftListener: ((IntArray) -> Unit)? = null

        fun buildMediaMetadata(meta: TrackMetaArg?): MediaMetadata {
            val builder = MediaMetadata.Builder()
            if (meta != null) {
                builder.setTitle(meta.title)
                builder.setArtist(meta.artist)
                meta.artworkUrl?.takeIf { it.isNotBlank() }?.let { artwork ->
                    builder.setArtworkUri(Uri.parse(artwork))
                }
            }
            return builder.build()
        }

        fun buildMediaItem(url: String, protocol: String, meta: TrackMetaArg?): MediaItem {
            val builder = MediaItem.Builder()
                .setUri(url)
                .setMediaMetadata(buildMediaMetadata(meta))
            if (protocol.equals("hls", ignoreCase = true) || url.contains(".m3u8", ignoreCase = true)) {
                builder.setMimeType(MimeTypes.APPLICATION_M3U8)
            }
            if (meta != null && meta.id > 0L) {
                builder.setMediaId(meta.id.toString())
            }
            return builder.build()
        }

        /**
         * Persists the crossfade duration (`0..12` seconds) and updates the running service for
         * upcoming transitions without altering any already-active fade.
         */
        fun updateCrossfade(seconds: Float) {
            val clamped = if (seconds.isFinite()) seconds.coerceIn(0f, MAX_CROSSFADE_SEC) else 0f
            crossfadeSec = clamped
            activeService?.onCrossfadeUpdated(clamped)
        }

        /**
         * Persists master volume and mute state and applies them proportionally across active and
         * fading-out players.
         */
        fun updateVolume(volume: Float, muted: Boolean) {
            savedVolume = volume.coerceIn(0f, 1f)
            isMuted = muted
            activeService?.applyMasterVolumeOnMain()
        }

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
