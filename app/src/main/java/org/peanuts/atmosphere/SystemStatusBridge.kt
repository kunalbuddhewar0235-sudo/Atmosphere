package org.peanuts.atmosphere

import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.input.InputManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.BatteryManager
import android.os.Build
import android.view.InputDevice
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import java.util.Calendar

/**
 * Minimal event-driven Android bridge pushing system state (Wi-Fi, Bluetooth,
 * Battery, clock, gamepad presence, key/driver flags) into Rust's lock-free
 * atomic `SystemStatus` struct strictly on change — never polled in the render loop.
 */
class SystemStatusBridge(
    private val context: Context,
    private val keysAndDriverProvider: () -> Triple<Boolean, Boolean, Boolean>,
) {
    private var registered = false
    private var lastPacked = Long.MIN_VALUE

    private var wifiState = 0 // 0=Off, 1=Connecting, 2=Connected
    private var wifiBars = 0  // 0..3
    private var btState = 0   // 0=Off, 1=OnIdle, 2=Connected
    private var batteryPct = 100
    private var batteryCharging = false
    private var clockMinutes = 720
    private var gamepadConnected = false

    private val connectivityManager =
        context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
    private val inputManager =
        context.getSystemService(Context.INPUT_SERVICE) as? InputManager

    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            wifiState = 1
            pushIfChanged()
            refreshNetworkState()
        }

        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            applyNetworkCapabilities(caps)
            pushIfChanged()
        }

        override fun onLost(network: Network) {
            wifiState = 0
            wifiBars = 0
            pushIfChanged()
        }
    }

    private val inputDeviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) = refreshGamepads()
        override fun onInputDeviceRemoved(deviceId: Int) = refreshGamepads()
        override fun onInputDeviceChanged(deviceId: Int) = refreshGamepads()
    }

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context?, intent: Intent?) {
            when (intent?.action) {
                Intent.ACTION_BATTERY_CHANGED -> applyBatteryIntent(intent)
                Intent.ACTION_TIME_TICK,
                Intent.ACTION_TIME_CHANGED,
                Intent.ACTION_TIMEZONE_CHANGED -> refreshClock()
                BluetoothAdapter.ACTION_STATE_CHANGED,
                BluetoothAdapter.ACTION_CONNECTION_STATE_CHANGED -> refreshBluetooth()
            }
            pushIfChanged()
        }
    }

    fun start() {
        if (registered) return
        registered = true
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_BATTERY_CHANGED)
            addAction(Intent.ACTION_TIME_TICK)
            addAction(Intent.ACTION_TIME_CHANGED)
            addAction(Intent.ACTION_TIMEZONE_CHANGED)
            addAction(BluetoothAdapter.ACTION_STATE_CHANGED)
            addAction(BluetoothAdapter.ACTION_CONNECTION_STATE_CHANGED)
        }
        val stickyBattery = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("DEPRECATION")
            context.registerReceiver(receiver, filter)
        }
        stickyBattery?.let { applyBatteryIntent(it) }
        runCatching {
            val req = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .build()
            connectivityManager?.registerNetworkCallback(req, networkCallback)
        }
        runCatching { inputManager?.registerInputDeviceListener(inputDeviceListener, null) }
        refreshClock()
        refreshNetworkState()
        refreshBluetooth()
        refreshGamepads()
        lastPacked = Long.MIN_VALUE
        pushIfChanged()
    }

    fun stop() {
        if (!registered) return
        registered = false
        runCatching { context.unregisterReceiver(receiver) }
        runCatching { connectivityManager?.unregisterNetworkCallback(networkCallback) }
        runCatching { inputManager?.unregisterInputDeviceListener(inputDeviceListener) }
    }

    fun notifyMetadataChanged() {
        pushIfChanged()
    }

    private fun applyBatteryIntent(intent: Intent) {
        val level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, 100).coerceAtLeast(1)
        if (level >= 0) {
            batteryPct = ((level * 100) / scale).coerceIn(0, 100)
        }
        val status = intent.getIntExtra(BatteryManager.EXTRA_STATUS, BatteryManager.BATTERY_STATUS_UNKNOWN)
        batteryCharging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
            status == BatteryManager.BATTERY_STATUS_FULL
    }

    private fun refreshClock() {
        val cal = Calendar.getInstance()
        clockMinutes = cal.get(Calendar.HOUR_OF_DAY) * 60 + cal.get(Calendar.MINUTE)
    }

    private fun refreshNetworkState() {
        runCatching {
            val cm = connectivityManager ?: return
            val caps = cm.getNetworkCapabilities(cm.activeNetwork)
            if (caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
                applyNetworkCapabilities(caps)
            } else {
                wifiState = 0
                wifiBars = 0
            }
        }
    }

    private fun applyNetworkCapabilities(caps: NetworkCapabilities) {
        if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
            wifiState = 0
            wifiBars = 0
            return
        }
        wifiState = if (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) 2 else 1
        wifiBars = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val rssi = caps.signalStrength
            if (rssi == NetworkCapabilities.SIGNAL_STRENGTH_UNSPECIFIED) {
                3
            } else {
                WifiManager.calculateSignalLevel(rssi, 4).coerceIn(1, 3)
            }
        } else {
            3
        }
    }

    private fun refreshBluetooth() {
        btState = runCatching {
            val mgr = context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
            val adapter = mgr?.adapter ?: return@runCatching 0
            if (!adapter.isEnabled) {
                0
            } else if (gamepadConnected) {
                // Active wireless controller connected (no BLUETOOTH_CONNECT runtime prompt needed).
                2
            } else {
                1
            }
        }.getOrDefault(0)
    }

    private fun refreshGamepads() {
        gamepadConnected = runCatching {
            InputDevice.getDeviceIds().any { id ->
                val dev = InputDevice.getDevice(id) ?: return@any false
                val src = dev.sources
                (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                    (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            }
        }.getOrDefault(false)
        refreshBluetooth()
        pushIfChanged()
    }

    private fun pushIfChanged() {
        if (!NativeVulkanProbe.isLoaded) return
        val (prodLoaded, titleLoaded, isTurnip) = keysAndDriverProvider()
        val packed = (wifiState.toLong() and 0x3) or
            ((wifiBars.toLong() and 0x3) shl 2) or
            ((btState.toLong() and 0x3) shl 4) or
            ((batteryPct.toLong() and 0x7f) shl 6) or
            ((if (batteryCharging) 1L else 0L) shl 13) or
            ((clockMinutes.toLong() and 0x7ff) shl 14) or
            ((if (prodLoaded) 1L else 0L) shl 25) or
            ((if (titleLoaded) 1L else 0L) shl 26) or
            ((if (isTurnip) 1L else 0L) shl 27) or
            ((if (gamepadConnected) 1L else 0L) shl 28)
        if (packed == lastPacked) return
        lastPacked = packed
        runCatching {
            NativeVulkanProbe.updateRustShellSystemStatus(
                wifiState, wifiBars, btState, batteryPct, batteryCharging,
                clockMinutes, prodLoaded, titleLoaded, isTurnip, gamepadConnected,
            )
        }
    }
}
