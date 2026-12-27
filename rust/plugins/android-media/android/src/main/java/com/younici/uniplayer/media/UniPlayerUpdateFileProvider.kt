package com.younici.uniplayer.media

import androidx.core.content.FileProvider

/**
 * Dedicated FileProvider subclass for serving verified downloaded APK updates to Android's
 * system package installer without colliding with Tauri's default FileProvider authority.
 */
class UniPlayerUpdateFileProvider : FileProvider()
