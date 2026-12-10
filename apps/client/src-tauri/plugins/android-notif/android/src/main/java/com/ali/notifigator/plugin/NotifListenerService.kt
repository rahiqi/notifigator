package com.ali.notifigator.plugin

import android.app.Notification
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Parcelable
import android.provider.Telephony
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import okhttp3.*
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest
import java.text.SimpleDateFormat
import java.util.ArrayDeque
import java.util.Date
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit

data class CachedNotifAction(
    val sbnKey: String,
    val contentIntent: PendingIntent?,
    val replyAction: Notification.Action?,
    val remoteInput: RemoteInput?
)

class NotifListenerService : NotificationListenerService() {

    companion object {
        private const val TAG = "NotifigatorAndroid"
        const val PREFS_NAME = "notifigator_bg_prefs"

        @Volatile
        var instance: NotifListenerService? = null

        @Volatile
        var wsConnected: Boolean = false

        @Volatile
        var capturedCount: Int = 0

        val cachedActions = ConcurrentHashMap<String, CachedNotifAction>()
        private val recentLogs = ArrayDeque<String>(20)

        fun recordLog(entry: String) {
            val ts = SimpleDateFormat("HH:mm:ss", Locale.US).format(Date())
            val line = "$ts | $entry"
            Log.i(TAG, line)
            synchronized(recentLogs) {
                if (recentLogs.size >= 15) {
                    recentLogs.removeFirst()
                }
                recentLogs.addLast(line)
            }
        }

        fun getRecentLogsText(): String = synchronized(recentLogs) {
            if (recentLogs.isEmpty()) "No events captured yet." else recentLogs.joinToString("\n")
        }
    }

    private val httpClient = OkHttpClient.Builder()
        .pingInterval(25, TimeUnit.SECONDS)
        .connectTimeout(10, TimeUnit.SECONDS)
        .build()

    private val mainHandler = Handler(Looper.getMainLooper())
    private var hubWebSocket: WebSocket? = null
    private val reconnectRunnable = Runnable { connectNodeWebSocket() }

    override fun onCreate() {
        super.onCreate()
        instance = this
        recordLog("NotifListenerService created")
        connectNodeWebSocket()
    }

    override fun onListenerConnected() {
        super.onListenerConnected()
        recordLog("Android OS bound listener")
        if (!wsConnected) {
            connectNodeWebSocket()
        }
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(reconnectRunnable)
        hubWebSocket?.close(1000, "Service stopping")
        wsConnected = false
        instance = null
        recordLog("NotifListenerService destroyed")
        super.onDestroy()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        val item = sbn ?: return
        val pkg = item.packageName ?: return

        // Ignore our own app notifications and ongoing foreground banners (music players, VPN status)
        if (pkg == applicationContext.packageName || item.isOngoing) return

        val notification = item.notification ?: return

        // Ignore Android group summary banners (e.g., WhatsApp "5 messages from 2 chats")
        if ((notification.flags and Notification.FLAG_GROUP_SUMMARY) != 0) return

        // Only forward phone-native platforms (WhatsApp, SMS, Missed Calls) so noisy system/game apps don't flood the Hub
        val platformSlug = mapPackageToSlug(pkg)
        if (platformSlug != "whatsapp" && platformSlug != "sms" && platformSlug != "phone_call") {
            return
        }

        val extras = notification.extras ?: return
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()?.trim().orEmpty()
        val subText = extras.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString()?.trim()
            ?: extras.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE)?.toString()?.trim()

        val previewLines = extractStackedLines(extras)
        if (title.isEmpty() && previewLines.isEmpty()) return

        // Cache PendingIntent + RemoteInput WITHOUT calling cancelNotification() so Quick Reply token stays valid!
        var foundAction: Notification.Action? = null
        var foundRemoteInput: RemoteInput? = null
        notification.actions?.forEach { act ->
            val inputs = act.remoteInputs
            if (!inputs.isNullOrEmpty() && foundAction == null) {
                foundAction = act
                foundRemoteInput = inputs[0]
            }
        }
        cachedActions[item.key] = CachedNotifAction(
            sbnKey = item.key,
            contentIntent = notification.contentIntent,
            replyAction = foundAction,
            remoteInput = foundRemoteInput
        )

        val platformObj = mapPackageToPlatformJson(platformSlug)
        val createdMs = if (item.postTime > 0) item.postTime else System.currentTimeMillis()
        val dedupKey = computeDedupKey(platformSlug, title, subText, previewLines, createdMs)
        val nodeId = getNodeId()

        val eventJson = JSONObject().apply {
            put("id", UUID.randomUUID().toString())
            put("dedup_key", dedupKey)
            put("platform", platformObj)
            put("origin_node_id", nodeId)
            put("native_ref", item.key)
            put("sender_name", title.ifEmpty { pkg })
            put("sender_handle", JSONObject.NULL)
            put("thread_title", subText ?: JSONObject.NULL)
            put("preview_lines", JSONArray(previewLines))
            put("summary_markdown", JSONObject.NULL)
            put("priority", "normal")
            put("can_quick_reply", foundRemoteInput != null)
            put("can_deep_link", notification.contentIntent != null)
            put("unread", true)
            put("archived", false)
            put("created_at_ms", createdMs)
        }

        capturedCount += 1
        recordLog("Captured [$platformSlug] from '${title.take(24)}'")
        pushEventToHub(eventJson, platformSlug)
    }

    private fun extractStackedLines(extras: Bundle): List<String> {
        val lines = mutableListOf<String>()
        @Suppress("DEPRECATION")
        val parcelables = extras.getParcelableArray(Notification.EXTRA_MESSAGES)
        if (!parcelables.isNullOrEmpty()) {
            for (p: Parcelable in parcelables) {
                if (p is Bundle) {
                    val text = p.getCharSequence("text")?.toString()?.trim()
                    if (!text.isNullOrEmpty()) {
                        lines.add(text)
                    }
                }
            }
        }
        if (lines.isEmpty()) {
            val big = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString()?.trim()
            val std = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString()?.trim()
            val chosen = if (!big.isNullOrEmpty()) big else std
            if (!chosen.isNullOrEmpty()) {
                chosen.lines().map { it.trim() }.filter { it.isNotEmpty() }.forEach { lines.add(it) }
            }
        }
        return lines
    }

    fun executeReply(sbnKey: String, replyText: String): Boolean {
        val cached = cachedActions[sbnKey] ?: return false
        val action = cached.replyAction ?: return false
        val remoteInput = cached.remoteInput ?: return false

        return try {
            val fillIntent = Intent()
            val bundle = Bundle().apply {
                putCharSequence(remoteInput.resultKey, replyText)
            }
            RemoteInput.addResultsToIntent(arrayOf(remoteInput), fillIntent, bundle)
            // Crucial: send PendingIntent FIRST before canceling so Android preserves RemoteInput context
            action.actionIntent.send(this, 0, fillIntent)
            cancelNotification(sbnKey)
            cachedActions.remove(sbnKey)
            recordLog("Quick Reply sent via Android RemoteInput")
            true
        } catch (e: Exception) {
            recordLog("RemoteInput reply failed: ${e.message}")
            false
        }
    }

    fun openDeepLink(sbnKey: String): Boolean {
        val cached = cachedActions[sbnKey] ?: return false
        val pending = cached.contentIntent ?: return false
        return try {
            pending.send()
            true
        } catch (e: Exception) {
            recordLog("contentIntent launch failed: ${e.message}")
            false
        }
    }

    fun reconnectHub() {
        mainHandler.removeCallbacks(reconnectRunnable)
        hubWebSocket?.close(1000, "Reconfiguring")
        hubWebSocket = null
        wsConnected = false
        connectNodeWebSocket()
    }

    private fun scheduleReconnect() {
        mainHandler.removeCallbacks(reconnectRunnable)
        mainHandler.postDelayed(reconnectRunnable, 5_000L)
    }

    private fun pushEventToHub(eventJson: JSONObject, platformSlug: String) {
        val ws = hubWebSocket
        if (ws != null && wsConnected) {
            val batchMsg = JSONObject().apply {
                put("type", "ingest_batch")
                put("events", JSONArray().put(eventJson))
            }
            if (ws.send(batchMsg.toString())) {
                recordLog("Sent [$platformSlug] via Hub WS")
                return
            }
        }

        // Fallback to direct HTTP POST /api/ingest when WebSocket is reconnecting
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val httpBase = prefs.getString("hub_http_url", null)
        if (httpBase.isNullOrBlank()) {
            recordLog("Skipped send: Hub URL not configured yet")
            return
        }
        val secret = prefs.getString("cluster_secret", "dev-cluster-secret") ?: "dev-cluster-secret"

        val body = JSONArray().put(eventJson).toString()
            .toRequestBody("application/json".toMediaType())
        val req = Request.Builder()
            .url("${httpBase.trimEnd('/')}/api/ingest")
            .addHeader("Authorization", "Bearer $secret")
            .post(body)
            .build()

        httpClient.newCall(req).enqueue(object : Callback {
            override fun onFailure(call: Call, e: java.io.IOException) {
                recordLog("HTTP ingest failed: ${e.message}")
            }

            override fun onResponse(call: Call, response: Response) {
                val code = response.code
                response.close()
                recordLog("Sent [$platformSlug] via HTTP ($code)")
            }
        })
    }

    private fun connectNodeWebSocket() {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val wsUrl = prefs.getString("hub_node_ws_url", null)
        if (wsUrl.isNullOrBlank()) {
            wsConnected = false
            return
        }
        val secret = prefs.getString("cluster_secret", "dev-cluster-secret") ?: "dev-cluster-secret"
        val nodeId = getNodeId()

        val request = runCatching { Request.Builder().url(wsUrl).build() }.getOrElse {
            recordLog("Invalid WS URL: $wsUrl")
            wsConnected = false
            return
        }

        hubWebSocket = httpClient.newWebSocket(request, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                val register = JSONObject().apply {
                    put("type", "register")
                    put("node_id", nodeId)
                    put("cluster_secret", secret)
                    put("roles", JSONArray().put("agent"))
                    put("connectors", JSONArray())
                }
                webSocket.send(register.toString())
                wsConnected = true
                recordLog("Connected to Hub WS ($nodeId)")
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                val msg = runCatching { JSONObject(text) }.getOrNull() ?: return
                val type = msg.optString("type")
                if (type == "register_ack" && !msg.optBoolean("accepted", true)) {
                    wsConnected = false
                    recordLog("Hub rejected auth: ${msg.optString("reason")}")
                    return
                }
                if (type == "execute_action") {
                    val actionId = msg.optString("action_id")
                    val action = msg.optJSONObject("action") ?: return
                    val kind = action.optString("kind")
                    if (kind == "quick_reply") {
                        val sbnKey = action.optString("native_ref")
                        val replyText = action.optString("reply_text")
                        val eventId = action.optString("event_id")
                        val ok = executeReply(sbnKey, replyText)
                        val done = JSONObject().apply {
                            put("type", "action_completed")
                            put("action_id", actionId)
                            put("event_id", eventId)
                            put("success", ok)
                            put("message", if (ok) "Sent via Android Quick Reply" else "Notification expired on phone")
                            put("summary_markdown", JSONObject.NULL)
                        }
                        webSocket.send(done.toString())
                    }
                }
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                wsConnected = false
                hubWebSocket = null
                recordLog("Hub WS closed ($code); retrying...")
                scheduleReconnect()
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                wsConnected = false
                hubWebSocket = null
                recordLog("Hub WS error: ${t.message}; retrying...")
                scheduleReconnect()
            }
        })
    }

    private fun getNodeId(): String {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getString("node_id", "android-phone") ?: "android-phone"
    }

    private fun mapPackageToSlug(pkg: String): String {
        val defaultSmsPkg = runCatching { Telephony.Sms.getDefaultSmsPackage(this) }.getOrNull()
        if (!defaultSmsPkg.isNullOrEmpty() && pkg == defaultSmsPkg) {
            return "sms"
        }
        return when (pkg) {
            "com.whatsapp", "com.whatsapp.w4b" -> "whatsapp"
            "org.telegram.messenger", "org.thunderdog.challegram" -> "telegram"
            "ir.eitaa.messenger" -> "eitaa"
            "ir.nasim" -> "bale"
            "com.twitter.android" -> "x"
            "com.google.android.apps.messaging",
            "com.samsung.android.messaging",
            "com.android.mms",
            "com.miui.mms" -> "sms"
            "com.google.android.dialer",
            "com.samsung.android.dialer",
            "com.android.server.telecom" -> "phone_call"
            else -> pkg
        }
    }

    private fun mapPackageToPlatformJson(slug: String): JSONObject = when (slug) {
        "whatsapp", "telegram", "eitaa", "bale", "x", "sms", "phone_call" ->
            JSONObject().put("kind", slug)
        else -> JSONObject().put("kind", "custom").put("name", slug)
    }

    private fun computeDedupKey(
        slug: String,
        sender: String,
        thread: String?,
        lines: List<String>,
        createdMs: Long
    ): String {
        val bucket = Math.floorDiv(createdMs, 60_000L)
        val joined = lines.joinToString("\n") { it.trim() }
        val digest = MessageDigest.getInstance("SHA-256")
        digest.update("$slug|${sender.lowercase()}|${(thread ?: "").lowercase()}|$joined|".toByteArray())
        val leBucket = ByteArray(8) { i -> ((bucket shr (8 * i)) and 0xFF).toByte() }
        digest.update(leBucket)
        return digest.digest().take(16).joinToString("") { "%02x".format(it) }
    }
}
