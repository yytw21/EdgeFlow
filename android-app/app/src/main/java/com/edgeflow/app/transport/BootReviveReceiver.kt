package com.edgeflow.app.transport

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Starts EdgeFlowConnectionService immediately after device reboot so WRITE_SECURE_SETTINGS
 * automatically revives wireless ADB + /dev/uhid native cursor without user intervention.
 */
class BootReviveReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED) {
            EdgeFlowConnectionService.start(context)
        }
    }
}
