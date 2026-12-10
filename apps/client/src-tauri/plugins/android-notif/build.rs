const COMMANDS: &[&str] = &[
    "checkPermission",
    "requestPermission",
    "configureBackgroundSync",
    "getDebugStatus",
    "openOriginalNotification",
    "replyToNotification",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
