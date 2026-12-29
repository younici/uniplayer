package com.younici.uniplayer.media

import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.audio.TeeAudioProcessor
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * Zero-permission Media3 [TeeAudioProcessor.AudioBufferSink] that taps ExoPlayer's decoded PCM
 * audio stream and computes 64 log-spaced spectrum bands (`0..255`) matching the desktop
 * `FftAnalyzer` in `uniplayer-audio`.
 *
 * All FFT scratch arrays and lookup tables are pre-allocated at construction time so the audio
 * thread performs zero heap allocations while computing frames, and returns immediately when
 * backgrounded (`!UniPlayerMediaService.fftEnabled`) or when no listener is attached.
 */
@OptIn(UnstableApi::class)
internal class AudioFftTap : TeeAudioProcessor.AudioBufferSink {

    @Volatile
    var isActiveSource: Boolean = true

    private var sampleRateHz: Int = DEFAULT_SAMPLE_RATE_HZ
    private var channelCount: Int = 2
    private var encoding: Int = C.ENCODING_PCM_16BIT

    private val ring = FloatArray(FFT_SIZE)
    private var writePos: Int = 0
    private var lastEmitNs: Long = 0L

    private val re = FloatArray(FFT_SIZE)
    private val im = FloatArray(FFT_SIZE)
    private val window = FloatArray(FFT_SIZE)
    private val windowGain: Double
    private val bitRev = IntArray(FFT_SIZE)
    private val cosTable = FloatArray(FFT_SIZE / 2)
    private val sinTable = FloatArray(FFT_SIZE / 2)
    private val edgeStart = IntArray(FFT_BANDS)
    private val edgeEnd = IntArray(FFT_BANDS)
    private val prevBands = FloatArray(FFT_BANDS)
    private val outBands = IntArray(FFT_BANDS)

    init {
        val denom = (FFT_SIZE - 1).toDouble()
        var windowSum = 0.0
        for (i in 0 until FFT_SIZE) {
            val w = 0.5 * (1.0 - cos(2.0 * PI * i.toDouble() / denom))
            window[i] = w.toFloat()
            windowSum += w

            var x = i
            var rev = 0
            for (bit in 0 until FFT_BITS) {
                rev = (rev shl 1) or (x and 1)
                x = x ushr 1
            }
            bitRev[i] = rev
        }
        // Coherent gain for a full-scale sine wave under the Hann window.
        windowGain = (windowSum * 0.5).coerceAtLeast(1.0)

        for (k in 0 until FFT_SIZE / 2) {
            val angle = -2.0 * PI * k.toDouble() / FFT_SIZE.toDouble()
            cosTable[k] = cos(angle).toFloat()
            sinTable[k] = sin(angle).toFloat()
        }

        computeBandEdges(DEFAULT_SAMPLE_RATE_HZ.toDouble())
    }

    override fun flush(sampleRateHz: Int, channelCount: Int, encoding: Int) {
        synchronized(this) {
            val validRate = if (sampleRateHz > 0) sampleRateHz else DEFAULT_SAMPLE_RATE_HZ
            this.sampleRateHz = validRate
            this.channelCount = channelCount
            this.encoding = encoding
            computeBandEdges(validRate.toDouble())
            ring.fill(0f)
            prevBands.fill(0f)
            writePos = 0
            lastEmitNs = 0L
        }
    }

    override fun handleBuffer(buffer: ByteBuffer) {
        val listener = UniPlayerMediaService.fftListener
        if (!isActiveSource || !UniPlayerMediaService.fftEnabled || listener == null) {
            return
        }

        synchronized(this) {
            val chCount = channelCount
            val bytesPerSample = bytesPerSampleForEncoding(encoding)
            if (chCount <= 0 || bytesPerSample <= 0) {
                return
            }
            val frameBytes = chCount * bytesPerSample
            val remaining = buffer.remaining()
            val frameCount = remaining / frameBytes
            if (frameCount <= 0) {
                return
            }

            // Read from an independent read-only view so ExoPlayer's buffer pointers remain intact.
            val ro = buffer.asReadOnlyBuffer().order(ByteOrder.LITTLE_ENDIAN)
            val framesToSkip = (frameCount - FFT_SIZE).coerceAtLeast(0)
            if (framesToSkip > 0) {
                ro.position(ro.position() + framesToSkip * frameBytes)
            }
            val framesToRead = frameCount - framesToSkip
            val invChannels = 1.0f / chCount.toFloat()

            when (encoding) {
                C.ENCODING_PCM_16BIT -> {
                    for (f in 0 until framesToRead) {
                        var sum = 0f
                        for (c in 0 until chCount) {
                            sum += ro.getShort().toFloat() * INV_PCM_16
                        }
                        pushMono(sum * invChannels)
                    }
                }
                C.ENCODING_PCM_FLOAT -> {
                    for (f in 0 until framesToRead) {
                        var sum = 0f
                        for (c in 0 until chCount) {
                            val s = ro.getFloat()
                            sum += if (s.isFinite()) s else 0f
                        }
                        pushMono(sum * invChannels)
                    }
                }
                C.ENCODING_PCM_8BIT -> {
                    for (f in 0 until framesToRead) {
                        var sum = 0f
                        for (c in 0 until chCount) {
                            val unsigned = ro.get().toInt() and 0xFF
                            sum += (unsigned - 128).toFloat() * INV_PCM_8
                        }
                        pushMono(sum * invChannels)
                    }
                }
                C.ENCODING_PCM_24BIT -> {
                    for (f in 0 until framesToRead) {
                        var sum = 0f
                        for (c in 0 until chCount) {
                            val b0 = ro.get().toInt() and 0xFF
                            val b1 = ro.get().toInt() and 0xFF
                            val b2 = ro.get().toInt()
                            val sample24 = (b2 shl 16) or (b1 shl 8) or b0
                            sum += sample24.toFloat() * INV_PCM_24
                        }
                        pushMono(sum * invChannels)
                    }
                }
                C.ENCODING_PCM_32BIT -> {
                    for (f in 0 until framesToRead) {
                        var sum = 0f
                        for (c in 0 until chCount) {
                            sum += ro.getInt().toFloat() * INV_PCM_32
                        }
                        pushMono(sum * invChannels)
                    }
                }
                else -> return
            }

            val nowNs = System.nanoTime()
            if (lastEmitNs != 0L && nowNs - lastEmitNs < EMIT_INTERVAL_NS) {
                return
            }
            lastEmitNs = nowNs

            computeBandsInto(outBands)
            listener.invoke(outBands.copyOf())
        }
    }

    private fun pushMono(sample: Float) {
        ring[writePos] = if (sample.isFinite()) sample else 0f
        writePos = (writePos + 1) and FFT_MASK
    }

    private fun computeBandEdges(sampleRate: Double) {
        val hzPerBin = sampleRate / FFT_SIZE.toDouble()
        val maxHz = FFT_MAX_HZ.coerceAtMost(sampleRate * 0.49).coerceAtLeast(FFT_MIN_HZ + 1.0)
        val ratio = maxHz / FFT_MIN_HZ
        val maxBin = (FFT_SIZE / 2) - 1

        for (idx in 0 until FFT_BANDS) {
            val lo = FFT_MIN_HZ * ratio.pow(idx.toDouble() / FFT_BANDS.toDouble())
            val hi = FFT_MIN_HZ * ratio.pow((idx + 1).toDouble() / FFT_BANDS.toDouble())
            val a = floor(lo / hzPerBin).toInt().coerceIn(1, maxBin)
            val b = ceil(hi / hzPerBin).toInt().coerceIn(a, maxBin)
            edgeStart[idx] = a
            edgeEnd[idx] = b
        }
    }

    private fun computeBandsInto(out: IntArray) {
        for (i in 0 until FFT_SIZE) {
            val rev = bitRev[i]
            val sampleIdx = (writePos + i) and FFT_MASK
            re[rev] = ring[sampleIdx] * window[i]
            im[rev] = 0f
        }

        // In-place radix-2 decimation-in-time Cooley-Tukey FFT.
        var len = 2
        while (len <= FFT_SIZE) {
            val half = len ushr 1
            val stride = FFT_SIZE / len
            var blockStart = 0
            while (blockStart < FFT_SIZE) {
                var twIdx = 0
                for (k in 0 until half) {
                    val evenIdx = blockStart + k
                    val oddIdx = evenIdx + half
                    val wr = cosTable[twIdx]
                    val wi = sinTable[twIdx]
                    val or = re[oddIdx]
                    val oi = im[oddIdx]
                    val tr = wr * or - wi * oi
                    val ti = wr * oi + wi * or
                    val er = re[evenIdx]
                    val ei = im[evenIdx]
                    re[evenIdx] = er + tr
                    im[evenIdx] = ei + ti
                    re[oddIdx] = er - tr
                    im[oddIdx] = ei - ti
                    twIdx += stride
                }
                blockStart += len
            }
            len = len shl 1
        }

        val dbSpan = FFT_MAX_DB - FFT_MIN_DB
        for (band in 0 until FFT_BANDS) {
            val start = edgeStart[band]
            val end = edgeEnd[band]
            var peak = 0.0
            for (bin in start..end) {
                val br = re[bin].toDouble()
                val bi = im[bin].toDouble()
                val mag = sqrt(br * br + bi * bi) / windowGain
                if (mag > peak) {
                    peak = mag
                }
            }
            val db = if (peak > 1e-10) 20.0 * log10(peak) else FFT_MIN_DB
            val normalized = ((db - FFT_MIN_DB) / dbSpan).coerceIn(0.0, 1.0).toFloat()
            val prev = prevBands[band]
            // Fast attack with Web Audio-style release smoothing matching desktop FftAnalyzer.
            val smoothed = if (normalized > prev) {
                normalized
            } else {
                prev * FFT_SMOOTHING + normalized * (1.0f - FFT_SMOOTHING)
            }
            prevBands[band] = smoothed
            out[band] = (smoothed * 255.0f).roundToInt().coerceIn(0, 255)
        }
    }

    private fun bytesPerSampleForEncoding(encoding: Int): Int {
        return when (encoding) {
            C.ENCODING_PCM_8BIT -> 1
            C.ENCODING_PCM_16BIT -> 2
            C.ENCODING_PCM_24BIT -> 3
            C.ENCODING_PCM_32BIT, C.ENCODING_PCM_FLOAT -> 4
            else -> 0
        }
    }

    companion object {
        private const val DEFAULT_SAMPLE_RATE_HZ = 48_000
        private const val FFT_SIZE = 1024
        private const val FFT_BITS = 10
        private const val FFT_MASK = FFT_SIZE - 1
        private const val FFT_BANDS = 64
        private const val FFT_MIN_HZ = 40.0
        private const val FFT_MAX_HZ = 14_000.0
        private const val FFT_MIN_DB = -80.0
        private const val FFT_MAX_DB = 0.0
        private const val FFT_SMOOTHING = 0.3f
        private const val EMIT_INTERVAL_NS = 33_000_000L

        private const val INV_PCM_8 = 1.0f / 128.0f
        private const val INV_PCM_16 = 1.0f / 32768.0f
        private const val INV_PCM_24 = 1.0f / 8388608.0f
        private const val INV_PCM_32 = 1.0f / 2147483648.0f
    }
}
