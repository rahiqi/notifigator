use tauri::{
    plugin::{Builder, TauriPlugin},
    Runtime,
};

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "com.ali.notifigator.plugin";

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("android-notif")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let _handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "AndroidNotifPlugin")?;
                let _ = app;
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}
