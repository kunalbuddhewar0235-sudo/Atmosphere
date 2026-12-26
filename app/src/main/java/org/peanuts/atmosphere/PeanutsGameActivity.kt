package org.peanuts.atmosphere

import android.app.NativeActivity
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.drawable.GradientDrawable
import android.hardware.input.InputManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import kotlin.math.hypot

/**
 * Minimal Kotlin overlay host wrapping `android.app.NativeActivity` (backed by
 * the pure-Rust `libpeanuts_android_shell.so` runtime). Adds Nothing Phone 3a
 * display-cutout safe-area handling, immersive fullscreen, a toggleable
 * Switch-style on-screen touch controller, live FPS/audio HUD, and a clean
 * Pause / Mute / Resume / Exit menu.
 */
class PeanutsGameActivity : NativeActivity() {
    companion object {
        const val PREFS_GAME_UI = "peanuts.game-ui"
        const val KEY_TOUCH_CONTROLS = "touch_controls_enabled"
        const val KEY_AUDIO_MUTED = "audio_muted"
        const val KEY_SHOW_HUD = "show_fps_hud"
        private const val VIRTUAL_DEVICE_ID = 0x5054
    }

    private val handler = Handler(Looper.getMainLooper())
    private var sessionHandle: Long = 0L
    private var touchControlsEnabled = true
    private var audioMuted = false
    private var showHud = true
    private var pauseVisible = false
    private var lastHatX = 0
    private var lastHatY = 0
    private var lx = 0f
    private var ly = 0f
    private var rx = 0f
    private var ry = 0f
    private var lt = 0f
    private var rt = 0f

    private lateinit var overlayRoot: FrameLayout
    private lateinit var gameStage: FrameLayout
    private lateinit var touchLayer: FrameLayout
    private lateinit var hudPill: TextView
    private lateinit var pausePanel: LinearLayout
    private lateinit var touchToggleBtn: Button
    private lateinit var muteToggleBtn: Button
    private lateinit var hudToggleBtn: Button

    private val hudUpdater = object : Runnable {
        override fun run() {
            if (isFinishing || isDestroyed) return
            updateHud()
            handler.postDelayed(this, 600L)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        PeanutsLogStore.installCrashHandler(this)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        val gameModeLabel = PeanutsLogStore.gameModeLabel(this)
        // Prefer 120 Hz for Android overlay/UI animation in performance mode.
        // Guest rendering cadence remains controlled by the title and is never unlocked here.
        val targetHz = if (gameModeLabel == "BATTERY") 60f else 120f
        runCatching {
            val activeDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) display else @Suppress("DEPRECATION") windowManager.defaultDisplay
            val currentMode = activeDisplay?.mode
            if (activeDisplay != null && currentMode != null) {
                val sameSizeModes = activeDisplay.supportedModes
                    .filter { it.physicalWidth == currentMode.physicalWidth && it.physicalHeight == currentMode.physicalHeight }
                val targetMode = sameSizeModes
                    .minByOrNull { kotlin.math.abs(it.refreshRate - targetHz) }
                    ?.takeIf { it.refreshRate <= targetHz + 1f }
                    ?: sameSizeModes
                        .minByOrNull { kotlin.math.abs(it.refreshRate - 60f) }
                        ?.takeIf { it.refreshRate <= 61f }
                if (targetMode != null) {
                    window.attributes = window.attributes.apply {
                        preferredDisplayModeId = targetMode.modeId
                    }
                    PeanutsLogStore.info("Display mode locked to ${targetMode.physicalWidth}x${targetMode.physicalHeight} @ ${"%.1f".format(targetMode.refreshRate)} Hz (gameMode=$gameModeLabel)")
                }
            }
        }
        val prefs = getSharedPreferences(PREFS_GAME_UI, Context.MODE_PRIVATE)
        touchControlsEnabled = prefs.getBoolean(KEY_TOUCH_CONTROLS, true)
        audioMuted = prefs.getBoolean(KEY_AUDIO_MUTED, false)
        showHud = prefs.getBoolean(KEY_SHOW_HUD, true)
        if (NativeVulkanProbe.isLoaded) {
            sessionHandle = NativeVulkanProbe.activeTitleSessionHandle()
            NativeVulkanProbe.setRustShellAudioMuted(audioMuted)
            NativeVulkanProbe.setRustShellPaused(false)
        }
        PeanutsLogStore.info("PeanutsGameActivity started (session=$sessionHandle, muted=$audioMuted, touch=$touchControlsEnabled, gameMode=$gameModeLabel)")
        installOverlay()
        applyImmersiveMode()
    }

    override fun onResume() {
        super.onResume()
        applyImmersiveMode()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            runCatching {
                getSystemService(android.app.GameManager::class.java)?.setGameState(
                    android.app.GameState(false, android.app.GameState.MODE_GAMEPLAY_INTERRUPTIBLE)
                )
            }
        }
        if (NativeVulkanProbe.isLoaded) {
            sessionHandle = NativeVulkanProbe.activeTitleSessionHandle()
            if (!pauseVisible) {
                NativeVulkanProbe.setRustShellPaused(false)
            }
        }
        handler.post(hudUpdater)
    }

    override fun onPause() {
        handler.removeCallbacks(hudUpdater)
        releaseVirtualInputs()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            runCatching {
                getSystemService(android.app.GameManager::class.java)?.setGameState(
                    android.app.GameState(false, android.app.GameState.MODE_NONE)
                )
            }
        }
        if (NativeVulkanProbe.isLoaded) {
            NativeVulkanProbe.setRustShellPaused(true)
        }
        super.onPause()
    }

    override fun onDestroy() {
        handler.removeCallbacks(hudUpdater)
        releaseVirtualInputs()
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) applyImmersiveMode()
    }

    @Suppress("DEPRECATION")
    override fun onBackPressed() {
        setPauseMenuVisible(!pauseVisible)
    }

    @Suppress("DEPRECATION")
    private fun applyImmersiveMode() {
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                window.setDecorFitsSystemWindows(false)
                window.insetsController?.let { ctl ->
                    ctl.hide(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
                    ctl.systemBarsBehavior =
                        WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                }
            } else {
                window.decorView.systemUiVisibility = (
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_FULLSCREEN
                    )
            }
        }
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    private fun installOverlay() {
        overlayRoot = FrameLayout(this)
        gameStage = object : FrameLayout(this) {
            override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
                val maxWidth = MeasureSpec.getSize(widthMeasureSpec)
                val maxHeight = MeasureSpec.getSize(heightMeasureSpec)
                val (stageWidth, stageHeight) = if (maxWidth * 9L > maxHeight * 16L) {
                    ((maxHeight * 16L) / 9L).toInt() to maxHeight
                } else {
                    maxWidth to ((maxWidth * 9L + 8L) / 16L).toInt()
                }
                super.onMeasure(
                    MeasureSpec.makeMeasureSpec(stageWidth.coerceAtLeast(1), MeasureSpec.EXACTLY),
                    MeasureSpec.makeMeasureSpec(stageHeight.coerceAtLeast(1), MeasureSpec.EXACTLY),
                )
            }
        }
        overlayRoot.addView(
            gameStage,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
                Gravity.CENTER,
            ),
        )
        touchLayer = FrameLayout(this)
        gameStage.addView(
            touchLayer,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )

        // Safe-area insets adjust controls inside the fixed 16:9 stage without
        // moving the stage away from the Vulkan viewport's centered origin.
        gameStage.setOnApplyWindowInsetsListener { view, insets ->
            val left = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                insets.getInsets(WindowInsets.Type.displayCutout() or WindowInsets.Type.systemBars()).left
            } else {
                @Suppress("DEPRECATION") insets.systemWindowInsetLeft
            }
            val right = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                insets.getInsets(WindowInsets.Type.displayCutout() or WindowInsets.Type.systemBars()).right
            } else {
                @Suppress("DEPRECATION") insets.systemWindowInsetRight
            }
            val top = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                insets.getInsets(WindowInsets.Type.displayCutout()).top
            } else 0
            view.setPadding(left, top, right, 0)
            insets
        }

        buildTouchControls()

        hudPill = TextView(this).apply {
            text = "16:9 · -- FPS"
            textSize = 11f
            setTextColor(Color.WHITE)
            setPadding(dp(10), dp(4), dp(10), dp(4))
            background = GradientDrawable().apply {
                setColor(0x99161A20.toInt())
                cornerRadius = dp(12).toFloat()
                setStroke(dp(1), 0x55FFFFFF)
            }
            visibility = if (showHud) View.VISIBLE else View.GONE
        }
        gameStage.addView(
            hudPill,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START,
            ).apply {
                setMargins(dp(14), dp(10), dp(14), dp(10))
            },
        )

        val menuBtn = TextView(this).apply {
            text = "II"
            textSize = 13f
            gravity = Gravity.CENTER
            setTextColor(Color.WHITE)
            typeface = android.graphics.Typeface.DEFAULT_BOLD
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(0xAA1B2028.toInt())
                setStroke(dp(1), 0x88FFFFFF.toInt())
            }
            contentDescription = "Pause Game Menu"
            setOnClickListener { setPauseMenuVisible(!pauseVisible) }
        }
        gameStage.addView(
            menuBtn,
            FrameLayout.LayoutParams(dp(40), dp(40), Gravity.TOP or Gravity.END).apply {
                setMargins(dp(14), dp(10), dp(14), dp(10))
            },
        )

        pausePanel = buildPausePanel()
        pausePanel.visibility = View.GONE
        gameStage.addView(
            pausePanel,
            FrameLayout.LayoutParams(dp(290), ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER),
        )

        touchLayer.visibility = if (touchControlsEnabled && sessionHandle > 0L) View.VISIBLE else View.GONE
        window.addContentView(
            overlayRoot,
            ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )
    }

    private fun buildPausePanel(): LinearLayout {
        val prefs = getSharedPreferences(PREFS_GAME_UI, Context.MODE_PRIVATE)
        val panel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(18), dp(20), dp(18))
            background = GradientDrawable().apply {
                setColor(0xEE262A30.toInt())
                cornerRadius = dp(18).toFloat()
                setStroke(dp(2), 0xFF47EBF5.toInt())
            }
        }
        panel.addView(TextView(this).apply {
            text = "Game Menu"
            textSize = 18f
            setTextColor(Color.WHITE)
            typeface = android.graphics.Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            setPadding(0, 0, 0, dp(10))
        })
        panel.addView(Button(this).apply {
            text = "Resume"
            setOnClickListener { setPauseMenuVisible(false) }
        })
        touchToggleBtn = Button(this).apply {
            text = if (touchControlsEnabled) "Touch Controls: ON" else "Touch Controls: OFF"
            setOnClickListener {
                touchControlsEnabled = !touchControlsEnabled
                prefs.edit().putBoolean(KEY_TOUCH_CONTROLS, touchControlsEnabled).apply()
                text = if (touchControlsEnabled) "Touch Controls: ON" else "Touch Controls: OFF"
                touchLayer.visibility = if (touchControlsEnabled && sessionHandle > 0L) View.VISIBLE else View.GONE
            }
        }
        panel.addView(touchToggleBtn)
        muteToggleBtn = Button(this).apply {
            text = if (audioMuted) "Audio: MUTED" else "Audio: ON"
            setOnClickListener {
                audioMuted = !audioMuted
                prefs.edit().putBoolean(KEY_AUDIO_MUTED, audioMuted).apply()
                text = if (audioMuted) "Audio: MUTED" else "Audio: ON"
                if (NativeVulkanProbe.isLoaded) NativeVulkanProbe.setRustShellAudioMuted(audioMuted)
            }
        }
        panel.addView(muteToggleBtn)
        hudToggleBtn = Button(this).apply {
            text = if (showHud) "FPS Overlay: ON" else "FPS Overlay: OFF"
            setOnClickListener {
                showHud = !showHud
                prefs.edit().putBoolean(KEY_SHOW_HUD, showHud).apply()
                text = if (showHud) "FPS Overlay: ON" else "FPS Overlay: OFF"
                hudPill.visibility = if (showHud) View.VISIBLE else View.GONE
            }
        }
        panel.addView(hudToggleBtn)
        panel.addView(Button(this).apply {
            text = "Exit to Home Menu"
            setTextColor(0xFFFF8888.toInt())
            setOnClickListener {
                PeanutsLogStore.info("User selected Exit to Home Menu")
                if (NativeVulkanProbe.isLoaded) {
                    NativeVulkanProbe.requestRustShellExit()
                }
                finish()
            }
        })
        return panel
    }

    private fun setPauseMenuVisible(visible: Boolean) {
        pauseVisible = visible
        pausePanel.visibility = if (visible) View.VISIBLE else View.GONE
        if (visible) releaseVirtualInputs()
        if (NativeVulkanProbe.isLoaded) {
            NativeVulkanProbe.setRustShellPaused(visible)
        }
    }

    private fun buildTouchControls() {
        // Shoulder triggers (top row inset cleanly below HUD)
        touchLayer.addView(
            makeRoundButton("ZL", KeyEvent.KEYCODE_BUTTON_L2, 54, 34, 0x88323842.toInt()),
            FrameLayout.LayoutParams(dp(54), dp(34), Gravity.TOP or Gravity.START).apply {
                setMargins(dp(18), dp(52), 0, 0)
            },
        )
        touchLayer.addView(
            makeRoundButton("L", KeyEvent.KEYCODE_BUTTON_L1, 54, 34, 0x88323842.toInt()),
            FrameLayout.LayoutParams(dp(54), dp(34), Gravity.TOP or Gravity.START).apply {
                setMargins(dp(80), dp(52), 0, 0)
            },
        )
        touchLayer.addView(
            makeRoundButton("R", KeyEvent.KEYCODE_BUTTON_R1, 54, 34, 0x88323842.toInt()),
            FrameLayout.LayoutParams(dp(54), dp(34), Gravity.TOP or Gravity.END).apply {
                setMargins(0, dp(52), dp(80), 0)
            },
        )
        touchLayer.addView(
            makeRoundButton("ZR", KeyEvent.KEYCODE_BUTTON_R2, 54, 34, 0x88323842.toInt()),
            FrameLayout.LayoutParams(dp(54), dp(34), Gravity.TOP or Gravity.END).apply {
                setMargins(0, dp(52), dp(18), 0)
            },
        )

        // D-pad (bottom left)
        val dpadSize = dp(42)
        val dpadWrap = FrameLayout(this)
        dpadWrap.addView(makeRoundButton("▲", KeyEvent.KEYCODE_DPAD_UP, 42, 42), FrameLayout.LayoutParams(dpadSize, dpadSize, Gravity.TOP or Gravity.CENTER_HORIZONTAL))
        dpadWrap.addView(makeRoundButton("▼", KeyEvent.KEYCODE_DPAD_DOWN, 42, 42), FrameLayout.LayoutParams(dpadSize, dpadSize, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL))
        dpadWrap.addView(makeRoundButton("◀", KeyEvent.KEYCODE_DPAD_LEFT, 42, 42), FrameLayout.LayoutParams(dpadSize, dpadSize, Gravity.START or Gravity.CENTER_VERTICAL))
        dpadWrap.addView(makeRoundButton("▶", KeyEvent.KEYCODE_DPAD_RIGHT, 42, 42), FrameLayout.LayoutParams(dpadSize, dpadSize, Gravity.END or Gravity.CENTER_VERTICAL))
        touchLayer.addView(
            dpadWrap,
            FrameLayout.LayoutParams(dp(124), dp(124), Gravity.BOTTOM or Gravity.START).apply {
                setMargins(dp(18), 0, 0, dp(18))
            },
        )

        // Left analog stick
        touchLayer.addView(
            VirtualStickView(this) { nx, ny ->
                lx = nx
                ly = ny
                sendAxes()
            },
            FrameLayout.LayoutParams(dp(92), dp(92), Gravity.BOTTOM or Gravity.START).apply {
                setMargins(dp(152), 0, 0, dp(24))
            },
        )

        // ABXY diamond (bottom right)
        val faceSize = dp(44)
        val faceWrap = FrameLayout(this)
        faceWrap.addView(makeRoundButton("X", KeyEvent.KEYCODE_BUTTON_X, 44, 44, 0x99344050.toInt()), FrameLayout.LayoutParams(faceSize, faceSize, Gravity.TOP or Gravity.CENTER_HORIZONTAL))
        faceWrap.addView(makeRoundButton("B", KeyEvent.KEYCODE_BUTTON_B, 44, 44, 0x99344050.toInt()), FrameLayout.LayoutParams(faceSize, faceSize, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL))
        faceWrap.addView(makeRoundButton("Y", KeyEvent.KEYCODE_BUTTON_Y, 44, 44, 0x99344050.toInt()), FrameLayout.LayoutParams(faceSize, faceSize, Gravity.START or Gravity.CENTER_VERTICAL))
        faceWrap.addView(makeRoundButton("A", KeyEvent.KEYCODE_BUTTON_A, 44, 44, 0xAA007A99.toInt()), FrameLayout.LayoutParams(faceSize, faceSize, Gravity.END or Gravity.CENTER_VERTICAL))
        touchLayer.addView(
            faceWrap,
            FrameLayout.LayoutParams(dp(132), dp(132), Gravity.BOTTOM or Gravity.END).apply {
                setMargins(0, 0, dp(18), dp(16))
            },
        )

        // Right analog stick
        touchLayer.addView(
            VirtualStickView(this) { nx, ny ->
                rx = nx
                ry = ny
                sendAxes()
            },
            FrameLayout.LayoutParams(dp(92), dp(92), Gravity.BOTTOM or Gravity.END).apply {
                setMargins(0, 0, dp(158), dp(24))
            },
        )

        // Minus / Plus centered at bottom
        val centerRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        centerRow.addView(
            makeRoundButton("−", KeyEvent.KEYCODE_BUTTON_SELECT, 44, 30, 0x882E333B.toInt()),
            LinearLayout.LayoutParams(dp(44), dp(30)).apply { rightMargin = dp(18) },
        )
        centerRow.addView(
            makeRoundButton("+", KeyEvent.KEYCODE_BUTTON_START, 44, 30, 0x882E333B.toInt()),
            LinearLayout.LayoutParams(dp(44), dp(30)),
        )
        touchLayer.addView(
            centerRow,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL,
            ).apply { bottomMargin = dp(16) },
        )
    }

    private fun makeRoundButton(
        caption: String,
        keyCode: Int,
        widthDp: Int,
        heightDp: Int,
        bgColor: Int = 0x883A414C.toInt(),
    ): TextView {
        val bg = GradientDrawable().apply {
            setColor(bgColor)
            cornerRadius = dp(minOf(widthDp, heightDp) / 2).toFloat()
            setStroke(dp(1), 0x77FFFFFF)
        }
        return TextView(this).apply {
            text = caption
            textSize = 13f
            gravity = Gravity.CENTER
            setTextColor(Color.WHITE)
            typeface = android.graphics.Typeface.DEFAULT_BOLD
            background = bg
            setOnTouchListener { v, event ->
                val handle = currentSessionHandle()
                when (event.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                        bg.setColor(0xCC47EBF5.toInt())
                        if (handle > 0L) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, VIRTUAL_DEVICE_ID, keyCode, true)
                        true
                    }
                    MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                        bg.setColor(bgColor)
                        if (handle > 0L) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, VIRTUAL_DEVICE_ID, keyCode, false)
                        true
                    }
                    else -> true
                }
            }
        }
    }

    private fun currentSessionHandle(): Long {
        if (sessionHandle <= 0L && NativeVulkanProbe.isLoaded) {
            sessionHandle = NativeVulkanProbe.activeTitleSessionHandle()
        }
        return sessionHandle
    }

    private fun sendAxes() {
        val handle = currentSessionHandle()
        if (handle > 0L && NativeVulkanProbe.isLoaded) {
            NativeVulkanProbe.updateAuthenticatedTitleHidAxes(handle, VIRTUAL_DEVICE_ID, lx, ly, rx, ry, lt, rt)
        }
    }

    private fun releaseVirtualInputs() {
        val handle = sessionHandle
        if (handle > 0L && NativeVulkanProbe.isLoaded) {
            NativeVulkanProbe.removeAuthenticatedTitleHidInputDevice(handle, VIRTUAL_DEVICE_ID)
            NativeVulkanProbe.clearAuthenticatedTitleHidTouches(handle)
        }
        lx = 0f; ly = 0f; rx = 0f; ry = 0f; lt = 0f; rt = 0f
        lastHatX = 0; lastHatY = 0
    }

    private fun updateHud() {
        if (!NativeVulkanProbe.isLoaded) return
        val status = runCatching { JSONObject(NativeVulkanProbe.getRustShellStatus()) }.getOrNull() ?: return
        val fps = status.optDouble("fps", 0.0)
        val isTurnip = status.optBoolean("isTurnip", false)
        val drv = if (isTurnip) "Turnip" else "Vulkan"
        val sw = status.optInt("swapchainWidth", 0)
        val sh = status.optInt("swapchainHeight", 0)
        val mutedTag = if (status.optBoolean("audioMuted", false)) " · MUTED" else ""
        hudPill.text = if (sw > 0 && sh > 0) {
            "16:9 · $drv · %.1f FPS · ${sw}×${sh}$mutedTag".format(fps)
        } else {
            "16:9 · $drv · %.1f FPS$mutedTag".format(fps)
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val handle = currentSessionHandle()
        val src = event.source
        val isPadOrKey = (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (src and InputDevice.SOURCE_DPAD) == InputDevice.SOURCE_DPAD ||
            (src and InputDevice.SOURCE_KEYBOARD) == InputDevice.SOURCE_KEYBOARD
        if (handle > 0L && isPadOrKey && event.keyCode != KeyEvent.KEYCODE_BACK &&
            (event.action == KeyEvent.ACTION_DOWN || event.action == KeyEvent.ACTION_UP)
        ) {
            val handled = NativeVulkanProbe.updateAuthenticatedTitleHidKey(
                handle, event.deviceId, event.keyCode, event.action == KeyEvent.ACTION_DOWN,
            )
            if (handled) return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
        val handle = currentSessionHandle()
        val src = event.source
        val isController = (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK ||
            (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
        if (handle > 0L && isController && event.action == MotionEvent.ACTION_MOVE) {
            val device = event.device
            val hasRx = device?.getMotionRange(MotionEvent.AXIS_RX, src) != null
            val hasRy = device?.getMotionRange(MotionEvent.AXIS_RY, src) != null
            val rAxisX = if (hasRx) event.getAxisValue(MotionEvent.AXIS_RX) else event.getAxisValue(MotionEvent.AXIS_Z)
            val rAxisY = if (hasRy) event.getAxisValue(MotionEvent.AXIS_RY) else event.getAxisValue(MotionEvent.AXIS_RZ)
            val lTrig = maxOf(event.getAxisValue(MotionEvent.AXIS_LTRIGGER), event.getAxisValue(MotionEvent.AXIS_BRAKE))
            val rTrig = maxOf(event.getAxisValue(MotionEvent.AXIS_RTRIGGER), event.getAxisValue(MotionEvent.AXIS_GAS))
            NativeVulkanProbe.updateAuthenticatedTitleHidAxes(
                handle,
                event.deviceId,
                event.getAxisValue(MotionEvent.AXIS_X),
                event.getAxisValue(MotionEvent.AXIS_Y),
                rAxisX,
                rAxisY,
                lTrig,
                rTrig,
            )
            val hatX = when {
                event.getAxisValue(MotionEvent.AXIS_HAT_X) < -0.5f -> -1
                event.getAxisValue(MotionEvent.AXIS_HAT_X) > 0.5f -> 1
                else -> 0
            }
            val hatY = when {
                event.getAxisValue(MotionEvent.AXIS_HAT_Y) < -0.5f -> -1
                event.getAxisValue(MotionEvent.AXIS_HAT_Y) > 0.5f -> 1
                else -> 0
            }
            if (hatX != lastHatX) {
                if (lastHatX == -1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_LEFT, false)
                if (lastHatX == 1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_RIGHT, false)
                if (hatX == -1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_LEFT, true)
                if (hatX == 1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_RIGHT, true)
                lastHatX = hatX
            }
            if (hatY != lastHatY) {
                if (lastHatY == -1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_UP, false)
                if (lastHatY == 1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_DOWN, false)
                if (hatY == -1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_UP, true)
                if (hatY == 1) NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle, event.deviceId, KeyEvent.KEYCODE_DPAD_DOWN, true)
                lastHatY = hatY
            }
            return true
        }
        return super.dispatchGenericMotionEvent(event)
    }

    private class VirtualStickView(
        context: Context,
        private val onMove: (Float, Float) -> Unit,
    ) : View(context) {
        private val ringPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0x5522272F
            style = Paint.Style.FILL
        }
        private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0x77FFFFFF
            style = Paint.Style.STROKE
            strokeWidth = 2f * resources.displayMetrics.density
        }
        private val knobPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xAA4A5362.toInt()
            style = Paint.Style.FILL
        }
        private var knobX = 0f
        private var knobY = 0f

        override fun onDraw(canvas: Canvas) {
            val cx = width / 2f
            val cy = height / 2f
            val outer = minOf(cx, cy) - 3f
            val knob = outer * 0.42f
            canvas.drawCircle(cx, cy, outer, ringPaint)
            canvas.drawCircle(cx, cy, outer, strokePaint)
            canvas.drawCircle(cx + knobX * (outer - knob), cy + knobY * (outer - knob), knob, knobPaint)
        }

        override fun onTouchEvent(event: MotionEvent): Boolean {
            val cx = width / 2f
            val cy = height / 2f
            val maxDist = (minOf(cx, cy) * 0.65f).coerceAtLeast(1f)
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> {
                    val dx = (event.x - cx) / maxDist
                    val dy = (event.y - cy) / maxDist
                    val mag = hypot(dx.toDouble(), dy.toDouble()).toFloat()
                    if (mag > 1f) {
                        knobX = dx / mag
                        knobY = dy / mag
                    } else {
                        knobX = dx
                        knobY = dy
                    }
                    knobPaint.color = 0xCC47EBF5.toInt()
                    onMove(knobX, knobY)
                    invalidate()
                    return true
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    knobX = 0f
                    knobY = 0f
                    knobPaint.color = 0xAA4A5362.toInt()
                    onMove(0f, 0f)
                    invalidate()
                    return true
                }
            }
            return super.onTouchEvent(event)
        }
    }
}
