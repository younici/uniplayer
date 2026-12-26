# Keep Tauri plugin entry points and InvokeArg data classes under R8/ProGuard.
-keep @app.tauri.annotation.TauriPlugin class com.younici.uniplayer.media.** { *; }
-keep @app.tauri.annotation.InvokeArg class com.younici.uniplayer.media.** { *; }
-keep class com.younici.uniplayer.media.UniPlayerMediaService { *; }
