package com.ali.notifigator.plugin

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.provider.Settings
import androidx.core.app.NotificationManagerCompat
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class SyncConfigArgs {
    var hubHttpUrl: String = ""
    var hubNodeWsUrl: String = ""
    var clusterSecret: String = "dev-cluster-secret"
    var nodeId: String = "android-phone"
}

@InvokeArg
class NativeRefArgs {
    var nativeRef: String = ""
}

@InvokeArg
class ReplyArgs {
    var nativeRef: String = ""
    var replyText: String = ""
}

@TauriPlugin
class AndroidNotifPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun checkPermission(invoke: Invoke) {
        val enabled = NotificationManagerCompat
            .getEnabledListenerPackages(activity)
            .contains(activity.packageName)
        val res = JSObject().apply {
            put("granted", enabled)
        }
        invoke.resolve(res)
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        val intent = Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        activity.startActivity(intent)
        invoke.resolve()
    }

    @Command
    fun configureBackgroundSync(invoke: Invoke) {
        val args = invoke.parseArgs(SyncConfigArgs::class.java)
        val prefs = activity.getSharedPreferences(NotifListenerService.PREFS_NAME, Context.MODE_PRIVATE)
        prefs.edit()
            .putString("hub_http_url", args.hubHttpUrl)
            .putString("hub_node_ws_url", args.hubNodeWsUrl)
            .putString("cluster_secret", args.clusterSecret)
            .putString("node_id", args.nodeId)
            .apply()

        NotifListenerService.recordLog("Config saved -> ${args.hubNodeWsUrl}")
        NotifListenerService.instance?.reconnectHub()
        invoke.resolve(JSObject().put("saved", true))
    }

    @Command
    fun getDebugStatus(invoke: Invoke) {
        val granted = NotificationManagerCompat
            .getEnabledListenerPackages(activity)
            .contains(activity.packageName)
        val prefs = activity.getSharedPreferences(NotifListenerService.PREFS_NAME, Context.MODE_PRIVATE)
        val res = JSObject().apply {
            put("permissionGranted", granted)
            put("serviceRunning", NotifListenerService.instance != null)
            put("wsConnected", NotifListenerService.wsConnected)
            put("savedHubWsUrl", prefs.getString("hub_node_ws_url", "") ?: "")
            put("savedHubHttpUrl", prefs.getString("hub_http_url", "") ?: "")
            put("capturedCount", NotifListenerService.capturedCount)
            put("recentLogs", NotifListenerService.getRecentLogsText())
        }
        invoke.resolve(res)
    }

    @Command
    fun openOriginalNotification(invoke: Invoke) {
        val args = invoke.parseArgs(NativeRefArgs::class.java)
        val ok = NotifListenerService.instance?.openDeepLink(args.nativeRef) ?: false
        invoke.resolve(JSObject().put("opened", ok))
    }

    @Command
    fun replyToNotification(invoke: Invoke) {
        val args = invoke.parseArgs(ReplyArgs::class.java)
        val ok = NotifListenerService.instance?.executeReply(args.nativeRef, args.replyText) ?: false
        invoke.resolve(JSObject().put("sent", ok))
    }
}
