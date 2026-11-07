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
        // staying connected in the background (see KeepAliveService, lib/background_service.dart)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "zellij_remote/keep_alive")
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

    private fun batteryUnrestricted(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
        val power = getSystemService(POWER_SERVICE) as PowerManager
        return power.isIgnoringBatteryOptimizations(packageName)
    }
}
