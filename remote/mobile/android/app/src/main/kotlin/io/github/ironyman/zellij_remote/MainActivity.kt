package io.github.ironyman.zellij_remote

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // opening links in other apps, eg. a forwarded port in the browser (see lib/system.dart)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "zellij_remote/system")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "openUrl" -> result.success(openUrl(call.argument<String>("url") ?: ""))
                    else -> result.notImplemented()
                }
            }
        // staying connected in the background (see KeepAliveService, lib/background_service.dart)
        val keepAlive = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "zellij_remote/keep_alive")
        // (the notification's Disconnect button; the service calls it on the main thread)
        KeepAliveService.onDisconnect = { keepAlive.invokeMethod("disconnect", null) }
        keepAlive
            .setMethodCallHandler { call, result ->
                try {
                    when (call.method) {
                        "show" -> {
                            KeepAliveService.show(
                                this,
                                call.argument<String>("title") ?: "Zellij Remote",
                                call.argument<String>("text") ?: "",
                            )
                            result.success(null)
                        }
                        "stop" -> {
                            KeepAliveService.stop(this)
                            result.success(null)
                        }
                        "batteryUnrestricted" -> result.success(batteryUnrestricted())
                        "askBatteryUnrestricted" -> {
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                                startActivity(
                                    Intent(
                                        Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                                        Uri.parse("package:$packageName"),
                                    ),
                                )
                            }
                            result.success(null)
                        }
                        else -> result.notImplemented()
                    }
                } catch (e: Exception) {
                    // (eg. not allowed to start a foreground service from the background)
                    result.error("keep_alive", e.message, null)
                }
            }
    }

    override fun onDestroy() {
        KeepAliveService.onDisconnect = null
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // Back from the background, the keyboard may have been hidden without Flutter being told
        // (its room stays at the bottom, and nothing takes it away): the insets are sent again.
        if (hasFocus) window.decorView.post { window.decorView.requestApplyInsets() }
    }

    /** Opens the URL in the app that handles it (the browser); false if none does. */
    private fun openUrl(url: String): Boolean {
        if (url.isEmpty()) return false
        return try {
            startActivity(
                Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE),
            )
            true
        } catch (e: android.content.ActivityNotFoundException) {
            false
        }
    }

    private fun batteryUnrestricted(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
        val power = getSystemService(POWER_SERVICE) as PowerManager
        return power.isIgnoringBatteryOptimizations(packageName)
    }
}
