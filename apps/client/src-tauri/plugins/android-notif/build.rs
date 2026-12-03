const COMMANDS: &[&str] = &[
    "check_permission",
    "request_permission",
    "configure_background_sync",
    "open_original_notification",
    "reply_to_notification",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
