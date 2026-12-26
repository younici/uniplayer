const COMMANDS: &[&str] = &[
    "load",
    "play",
    "pause",
    "stop",
    "seek",
    "setVolume",
    "setMuted",
    "setNormalization",
    "updateMetadata",
    "dispatchCommand",
    "openCustomTab",
    "keystoreGet",
    "keystoreSet",
    "keystoreDelete",
    "keystoreKeys",
    "pickLocalAudio",
    "listLocalAudio",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
