package dev.ferry.android

import android.companion.CompanionDeviceService
import android.companion.DevicePresenceEvent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.annotation.RequiresApi

/**
 * After a reboot (or an app update) nothing of Ferry runs until something starts it. Re-arm the
 * Bluetooth presence scan (a PendingIntent scan, so it needs no process) and, on Android 16+,
 * the companion presence observation; either one starts the service when the Mac is near, with
 * no need to open the app (P4.2).
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        Log.w(BLE_TAG, "boot: re-arming presence (${intent.action})")
        Ble.armFromBackground(ctx)
        Cdm.observeAll(ctx)
    }
}

/**
 * Android 16+: the system binds this while an associated Mac is present and calls
 * [onDevicePresenceEvent] when it appears. Starting the foreground service from here is allowed
 * for a companion app. (Before 16 the Bluetooth scan alone does this.)
 */
@RequiresApi(31)
class FerryCompanion : CompanionDeviceService() {
    @RequiresApi(36)
    override fun onDevicePresenceEvent(event: DevicePresenceEvent) {
        Log.w(BLE_TAG, "companion presence event ${event.event}")
        when (event.event) {
            DevicePresenceEvent.EVENT_BLE_APPEARED, DevicePresenceEvent.EVENT_BT_CONNECTED -> {
                if (Ferry.node.value != null) return
                try {
                    FerryService.start(applicationContext)
                } catch (e: Exception) {
                    Log.w(BLE_TAG, "companion start failed: ${e.text()}")
                }
            }
            else -> {}
        }
    }
}
