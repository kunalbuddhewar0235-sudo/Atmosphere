package org.peanuts.atmosphere.ui

import org.peanuts.atmosphere.runtime.AndroidCpuAffinity
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import android.animation.ArgbEvaluator
import android.animation.ValueAnimator
import android.app.Activity
import android.app.AlertDialog
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.RenderEffect
import android.graphics.Shader
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.TextUtils
import android.text.format.DateFormat
import android.view.Choreographer
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.animation.AccelerateDecelerateInterpolator
import android.widget.Button
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.util.Date
import java.util.WeakHashMap
import java.util.IdentityHashMap
import java.util.concurrent.Executors
import kotlin.math.abs

/** One verified update candidate. URI is reauthenticated against CNMT at mount. */
data class GameUpdateOption(
    val uri: String,
    val version: Long,
    val label: String,
)

/**
 * One real game entry shown on the Switch-style home menu tile row.
 * Non-game items (keys, drivers, shell bring-up, empty slots) never appear here.
 */
data class GameLibraryItem(
    val uri: String,
    val displayName: String,
    val format: String,
    val sizeBytes: Long,
    val fromFolder: Boolean,
    val titleId: String = "",
    val versionTag: String = "",
    val updateCount: Int = 0,
    val latestUpdateLabel: String = "",
    val dlcCount: Int = 0,
    val verificationStatus: String = "VERIFIED",
    val publisher: String = "",
    val displayVersion: String = "",
    val iconFileName: String = "",
    /** Locator for the highest verified, supported PFS0 update; always reauthenticated at mount. */
    val latestUpdateUri: String = "",
    /** Verified, ordered update choices; the last entry is the highest version. */
    val updateOptions: List<GameUpdateOption> = emptyList(),
    /** Package locators for distinct verified DLC CNMT identities; reauthenticated at mount. */
    val dlcPackageUris: List<String> = emptyList(),
)

/**
 * Presentation snapshot mirrored from MainActivity state into SwitchHomeView.
 */
data class SwitchHomeState(
    val games: List<GameLibraryItem>,
    val activeGameUri: String,
    val packageSelected: Boolean,
    val packageFormat: String,
    val prodKeysSelected: Boolean,
    val titleKeysSelected: Boolean,
    val gameFolderLabel: String,
    val customTurnipName: String,
    val nativeLoaded: Boolean,
    val sessionActive: Boolean,
    val audioMuted: Boolean,
    val touchControlsEnabled: Boolean,
    val packageSummary: String,
    val prodKeysSummary: String,
    val titleKeysSummary: String,
    val turnipSummary: String,
    val sessionSummary: String,
    val consoleSummary: String,
    val testSummaryText: String,
    val testRunning: Boolean,
    val exportLogStatus: String,
    val deviceSummary: String,
    val appVersion: String,
    val updatesDlcSummary: String = "",
)

data class SwitchHomeActions(
    val onLaunchGame: (GameLibraryItem) -> Unit,
    val onSelectGameFolder: () -> Unit,
    val onClearGameFolder: () -> Unit,
    val onSelectUpdatesFolder: () -> Unit,
    val onClearUpdatesFolder: () -> Unit,
    val onSelectDlcFolder: () -> Unit,
    val onClearDlcFolder: () -> Unit,
    val onSelectModFolder: (GameLibraryItem) -> Unit,
    val onClearModFolder: (GameLibraryItem) -> Unit,
    val onSelectCheatFile: (GameLibraryItem) -> Unit,
    val onClearCheatFile: (GameLibraryItem) -> Unit,
    val onPauseCheats: (GameLibraryItem) -> Unit,
    val onResumeCheats: (GameLibraryItem) -> Unit,
    val onSelectPackage: () -> Unit,
    val onOpenRustShellBringUp: () -> Unit,
    val onSelectTurnipDriver: () -> Unit,
    val onUseSystemVulkan: () -> Unit,
    val onSelectProdKeys: () -> Unit,
    val onSelectTitleKeys: () -> Unit,
    val onClearTitleKeys: () -> Unit,
    val onRunAllTests: () -> Unit,
    val onExportLogs: () -> Unit,
    val onToggleAudioMute: () -> Unit,
    val onToggleTouchControls: () -> Unit,
    val onStartCpuSession: () -> Unit,
    val onStopTitleSession: () -> Unit,
)

private enum class SwitchTheme(val prefLight: Boolean) {
    DARK(false),
    LIGHT(true),
}

private data class SwitchPalette(
    val outerPillarbox: Int,
    val background: Int,
    val surface: Int,
    val cardBorder: Int,
    val circleFill: Int,
    val circleBorder: Int,
    val divider: Int,
    val textPrimary: Int,
    val textSecondary: Int,
    val iconTint: Int,
    val focusLow: Int,
    val focusHigh: Int,
    val titleCyan: Int,
    val badgeReady: Int,
    val badgeWarn: Int,
    val badgeError: Int,
    val keycapFill: Int,
    val keycapText: Int,
    val overlayBg: Int,
) {
    companion object {
        fun forTheme(theme: SwitchTheme): SwitchPalette = when (theme) {
            SwitchTheme.DARK -> SwitchPalette(
                outerPillarbox = Color.BLACK,
                background = 0xFF14161A.toInt(),
                surface = 0xB82A303A.toInt(),
                cardBorder = 0x70FFFFFF,
                circleFill = 0xA82A303A.toInt(),
                circleBorder = 0x70FFFFFF,
                divider = 0x28FFFFFF,
                textPrimary = 0xFFFFFFFF.toInt(),
                textSecondary = 0xFFB0B0B0.toInt(),
                iconTint = 0xFFF2F2F2.toInt(),
                focusLow = 0xFF00B0D8.toInt(),
                focusHigh = 0xFF00E5FF.toInt(),
                titleCyan = 0xFF00E5FF.toInt(),
                badgeReady = 0xFF28D17C.toInt(),
                badgeWarn = 0xFFF2B632.toInt(),
                badgeError = 0xFFEC5353.toInt(),
                keycapFill = 0xFFFFFFFF.toInt(),
                keycapText = 0xFF14161A.toInt(),
                overlayBg = 0xD2191C21.toInt(),
            )
            SwitchTheme.LIGHT -> SwitchPalette(
                outerPillarbox = Color.BLACK,
                background = 0xFFEBEBEB.toInt(),
                surface = 0xDFFFFFFF.toInt(),
                cardBorder = 0xA0FFFFFF.toInt(),
                circleFill = 0xCFFFFFFF.toInt(),
                circleBorder = 0xA0FFFFFF.toInt(),
                divider = 0xFFC2C2C2.toInt(),
                textPrimary = 0xFF2D2D2D.toInt(),
                textSecondary = 0xFF5F5F5F.toInt(),
                iconTint = 0xFF2D2D2D.toInt(),
                focusLow = 0xFF0096BE.toInt(),
                focusHigh = 0xFF3BE8F7.toInt(),
                titleCyan = 0xFF0095B8.toInt(),
                badgeReady = 0xFF1AA861.toInt(),
                badgeWarn = 0xFFD49217.toInt(),
                badgeError = 0xFFD13F3F.toInt(),
                keycapFill = 0xFF2D2D2D.toInt(),
                keycapText = 0xFFFFFFFF.toInt(),
                overlayBg = 0xE6F2F2F2.toInt(),
            )
        }
    }
}

private enum class CircleIcon {
    SETTINGS,
    SESSION,
    DRIVER,
    TESTS,
    THEME,
    INFO,
}

enum class OverlayMode {
    NONE,
    SETTINGS,
    CONSOLE,
    DIAGNOSTICS,
}

private data class CircleSpec(
    val label: String,
    val icon: CircleIcon,
    val onActivate: () -> Unit,
)

private class FocusBorderDrawable(
    private val cornerRadiusPx: Float,
    private val strokeWidthPx: Float,
) : Drawable() {
    var active: Boolean = false
        set(value) {
            field = value
            invalidateSelf()
        }
    var glowColor: Int = 0xFF47EBF5.toInt()
        set(value) {
            field = value
            invalidateSelf()
        }
    var isCircle: Boolean = false
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }

    override fun draw(canvas: Canvas) {
        if (!active) return
        val inset = strokeWidthPx / 2f + 1f
        val rect = RectF(bounds.left + inset, bounds.top + inset, bounds.right - inset, bounds.bottom - inset)
        // Outer soft cyan bloom
        paint.strokeWidth = strokeWidthPx * 2.1f
        paint.color = Color.argb(85, Color.red(glowColor), Color.green(glowColor), Color.blue(glowColor))
        if (isCircle) canvas.drawOval(rect, paint) else canvas.drawRoundRect(rect, cornerRadiusPx, cornerRadiusPx, paint)
        // Crisp inner Switch focus ring
        paint.strokeWidth = strokeWidthPx
        paint.color = glowColor
        if (isCircle) canvas.drawOval(rect, paint) else canvas.drawRoundRect(rect, cornerRadiusPx, cornerRadiusPx, paint)
    }

    override fun setAlpha(alpha: Int) { paint.alpha = alpha }
    override fun setColorFilter(colorFilter: ColorFilter?) { paint.colorFilter = colorFilter }
    @Deprecated("Deprecated in Java")
    override fun getOpacity(): Int = PixelFormat.TRANSLUCENT
}

private class SwitchIconView(
    context: Context,
    private val drawer: SwitchIconView.(Canvas, Float, Float, Float, Paint) -> Unit,
) : View(context) {
    var tint: Int = Color.WHITE
        set(value) {
            field = value
            invalidate()
        }
    var fillFraction: Float = 1f
    var secondaryFlag: Boolean = false
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)

    override fun onDraw(canvas: Canvas) {
        paint.color = tint
        paint.strokeCap = Paint.Cap.ROUND
        paint.strokeJoin = Paint.Join.ROUND
        this.drawer(canvas, width.toFloat(), height.toFloat(), resources.displayMetrics.density, paint)
    }
}

/**
 * Nintendo Switch 1 minimalist home menu tailored for Nothing Phone 3a (A059):
 * - Flat Dark (#2D2D2D) or Light (#EBEBEB) theme with safe-area cutout padding
 * - Horizontal scrollable row of square tiles containing ONLY real games
 * - Animated glowing cyan focus border on the active item
 * - Dedicated Settings screen (gear circle button, NOT a game tile) housing
 *   the unified Required Files Selector, single "Run All Tests" button, and
 *   structured "Export Logs to File" button.
 */
class SwitchHomeView(
    private val activity: Activity,
    private val consoleContent: View,
    private val diagnosticsContent: View,
    private val actions: SwitchHomeActions,
    initialState: SwitchHomeState,
) : FrameLayout(activity) {
    companion object {
        private const val PREFS_NAME = "peanuts.switch-ui"
        private const val KEY_THEME_LIGHT = "theme_light"
        private val TILE_COLORS = intArrayOf(
            0xFFE60012.toInt(),
            0xFF1F6FA8.toInt(),
            0xFF237A6B.toInt(),
            0xFF5D4C9E.toInt(),
            0xFFB8791A.toInt(),
            0xFF2E6B8A.toInt(),
            0xFF7D3B62.toInt(),
            0xFF3E7B3A.toInt(),
        )
    }

    private val prefs = activity.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private var theme: SwitchTheme = if (prefs.getBoolean(KEY_THEME_LIGHT, false)) SwitchTheme.LIGHT else SwitchTheme.DARK
    private var palette: SwitchPalette = SwitchPalette.forTheme(theme)
    private var state: SwitchHomeState = initialState
    private var lastGamesSignature: String = ""

    private var focusedTileIndex: Int = 0
    private var focusedCircleIndex: Int = 0
    private var focusInCircles: Boolean = false
    private var overlayMode: OverlayMode = OverlayMode.NONE

    private val uiHandler = Handler(Looper.getMainLooper())
    private val decodedIconBitmaps = IdentityHashMap<ImageView, Bitmap>()
    private var pendingIconDecodeBytes = 0L
    private var pendingBackdropBytes = 0L
    private var disposed = false
    private val appletUiSurfaceReserveBytes = 1024L * 1024L
    private val iconDecodeExecutor = Executors.newFixedThreadPool(2) { task ->
        Thread({
            AndroidCpuAffinity.bindEfficiencyThread()
            task.run()
        }, "Peanuts-Logo-Decode").apply {
            isDaemon = true
            priority = Thread.NORM_PRIORITY - 1
        }
    }
    private var statusReceiverRegistered = false
    private val systemStatusReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (isAttachedToWindow) updateClockAndBattery()
        }
    }
    private val clockRunnable = object : Runnable {
        override fun run() {
            if (!isAttachedToWindow) return
            updateClockAndBattery()
            uiHandler.postDelayed(this, 10_000L)
        }
    }

    private val focusColorEvaluator = ArgbEvaluator()
    private val focusPulseAnimator: ValueAnimator = ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 1150L
        repeatMode = ValueAnimator.REVERSE
        repeatCount = ValueAnimator.INFINITE
        interpolator = AccelerateDecelerateInterpolator()
        addUpdateListener { anim ->
            val f = anim.animatedValue as Float
            val color = focusColorEvaluator.evaluate(f, palette.focusLow, palette.focusHigh) as Int
            tileGlows.forEach { if (it.active) { it.glowColor = color; it.invalidateSelf() } }
            circleGlows.forEach { if (it.active) { it.glowColor = color; it.invalidateSelf() } }
        }
    }

    private val homeContainer = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        clipChildren = false
        clipToPadding = false
    }
    private val topStatusDot = View(activity)
    private val topStatusText = TextView(activity)
    private val clockText = TextView(activity)
    private val batteryText = TextView(activity)
    private val themePillText = TextView(activity)
    private val themePill = LinearLayout(activity)
    private lateinit var wifiIconView: SwitchIconView
    private lateinit var batteryIconView: SwitchIconView

    private val activeTitleText = TextView(activity)
    private val activeSubtitleText = TextView(activity)
    private val tileScrollView = HorizontalScrollView(activity).apply {
        isHorizontalScrollBarEnabled = false
        clipChildren = false
        clipToPadding = false
    }
    private val tileRow = LinearLayout(activity).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        clipChildren = false
        clipToPadding = false
    }
    private val emptyLibraryPanel = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER
    }
    private val emptyTitleText = TextView(activity)
    private val emptySubtitleText = TextView(activity)
    private val emptyActionBtn = Button(activity)

    private val tileWrappers = mutableListOf<FrameLayout>()
    private val tileGlows = mutableListOf<FocusBorderDrawable>()
    private val tileCards = mutableListOf<FrameLayout>()
    private val tileMonograms = mutableListOf<TextView>()
    private val tileBadges = mutableListOf<TextView>()

    private val circleRow = LinearLayout(activity).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER
        clipChildren = false
        clipToPadding = false
    }
    private val circleWrappers = mutableListOf<FrameLayout>()
    private val circleGlows = mutableListOf<FocusBorderDrawable>()
    private val circleButtons = mutableListOf<FrameLayout>()
    private val circleIcons = mutableListOf<SwitchIconView>()

    private val dividerLine = View(activity)
    private val footerLeftText = TextView(activity)
    private val footerHintText = TextView(activity)
    private val footerBadges = mutableListOf<TextView>()
    private val footerLabels = mutableListOf<TextView>()
    private lateinit var footerDeviceIcon: SwitchIconView

    // Overlays
    private val settingsOverlay = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        visibility = View.GONE
    }
    private val settingsHeader = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
    private val settingsTitleText = TextView(activity)
    private val settingsCloseBtn = Button(activity)
    private val settingsBody = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }

    private val consoleOverlay = buildLegacyOverlay("Test Console", consoleContent)
    private val diagnosticsOverlay = buildLegacyOverlay("Archived Diagnostics", diagnosticsContent)

    private val circleSpecs = listOf(
        CircleSpec("Settings", CircleIcon.SETTINGS) { showOverlay(OverlayMode.SETTINGS) },
        CircleSpec("Game Session", CircleIcon.SESSION) { showSessionDialog() },
        CircleSpec("Vulkan Driver", CircleIcon.DRIVER) { showTurnipDialog() },
        CircleSpec("Readiness Check", CircleIcon.TESTS) {
            showOverlay(OverlayMode.SETTINGS)
            actions.onRunAllTests()
        },
        CircleSpec("Light / Dark Theme", CircleIcon.THEME) { toggleTheme() },
        CircleSpec("System Info", CircleIcon.INFO) { showSystemInfoDialog() },
    )

    // Safe-area inset margins for Nothing Phone 3a punch-hole cutout & system bars
    private var safeLeftPx = 0
    private var safeRightPx = 0
    private var safeTopPx = 0
    private var safeBottomPx = 0
    private var settingsBackdropBitmap: Bitmap? = null
    private val springCallbacks = WeakHashMap<View, Choreographer.FrameCallback>()
    private val settingsBackdrop = ImageView(activity).apply {
        visibility = View.GONE
        scaleType = ImageView.ScaleType.FIT_XY
    }

    private val stageContainer = object : FrameLayout(activity) {
        override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
            val maxW = MeasureSpec.getSize(widthMeasureSpec)
            val maxH = MeasureSpec.getSize(heightMeasureSpec)
            val (w, h) = if (maxW * 9L > maxH * 16L) {
                ((maxH * 16L) / 9L).toInt() to maxH
            } else {
                maxW to ((maxW * 9L + 8L) / 16L).toInt()
            }
            super.onMeasure(
                MeasureSpec.makeMeasureSpec(w.coerceAtLeast(1), MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(h.coerceAtLeast(1), MeasureSpec.EXACTLY),
            )
        }
    }.apply {
        clipChildren = false
        clipToPadding = false
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        layoutParams = LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        setOnApplyWindowInsetsListener { _, insets ->
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val cut = insets.getInsets(WindowInsets.Type.displayCutout())
                safeLeftPx = cut.left
                safeRightPx = cut.right
                safeTopPx = cut.top
                safeBottomPx = cut.bottom
            } else {
                @Suppress("DEPRECATION")
                safeLeftPx = insets.systemWindowInsetLeft
                @Suppress("DEPRECATION")
                safeRightPx = insets.systemWindowInsetRight
                @Suppress("DEPRECATION")
                safeTopPx = insets.systemWindowInsetTop
                @Suppress("DEPRECATION")
                safeBottomPx = insets.systemWindowInsetBottom
            }
            applySafeInsets()
            insets
        }
        buildHomeLayout()
        buildSettingsOverlay()
        stageContainer.addView(homeContainer, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        stageContainer.addView(settingsBackdrop, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        stageContainer.addView(settingsOverlay, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        stageContainer.addView(consoleOverlay, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        stageContainer.addView(diagnosticsOverlay, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        addView(stageContainer, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER))
        rebuildGameTiles()
        applyTheme()
        updateState(initialState)
        updateClockAndBattery()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        applySafeInsets()
    }

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()
    private fun dpF(value: Float): Float = value * resources.displayMetrics.density

    private fun tileSizePx(): Int {
        val h = resources.displayMetrics.heightPixels
        val target = (h * 0.35f).toInt()
        return target.coerceIn(dp(106), dp(148))
    }

    private fun applySafeInsets() {
        val totalW = width.takeIf { it > 0 } ?: resources.displayMetrics.widthPixels
        val totalH = height.takeIf { it > 0 } ?: resources.displayMetrics.heightPixels
        val stageW = if (totalW * 9L > totalH * 16L) ((totalH * 16L) / 9L).toInt() else totalW
        val pillarboxX = ((totalW - stageW) / 2).coerceAtLeast(0)
        val effLeft = (safeLeftPx - pillarboxX).coerceAtLeast(0)
        val effRight = (safeRightPx - pillarboxX).coerceAtLeast(0)
        val padL = maxOf(dp(22), effLeft + dp(10))
        val padR = maxOf(dp(22), effRight + dp(10))
        val padT = maxOf(dp(12), safeTopPx + dp(4))
        val padB = maxOf(dp(10), safeBottomPx + dp(4))
        homeContainer.setPadding(padL, padT, padR, padB)
        settingsOverlay.setPadding(padL, padT, padR, padB)
    }

    private fun buildHomeLayout() {
        applySafeInsets()

        // 1. Minimal top status bar
        val topBar = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val avatar = FrameLayout(activity).apply {
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(0xFFE60012.toInt())
            }
        }
        avatar.addView(
            TextView(activity).apply {
                text = "P"
                textSize = 14f
                setTextColor(Color.WHITE)
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
            },
            LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
        )
        topBar.addView(avatar, LinearLayout.LayoutParams(dp(30), dp(30)).apply { rightMargin = dp(10) })
        topBar.addView(topStatusDot, LinearLayout.LayoutParams(dp(8), dp(8)).apply { rightMargin = dp(6) })
        topStatusText.apply {
            textSize = 11f
            typeface = Typeface.DEFAULT_BOLD
            letterSpacing = 0.06f
        }
        topBar.addView(topStatusText)
        topBar.addView(View(activity), LinearLayout.LayoutParams(0, 1, 1f))

        clockText.apply { textSize = 13f; typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL) }
        topBar.addView(clockText, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { rightMargin = dp(12) })

        wifiIconView = SwitchIconView(activity) { c, w, h, d, p ->
            val cx = w / 2f
            val dotY = h * 0.72f
            p.style = Paint.Style.STROKE
            p.strokeWidth = 1.65f * d
            p.alpha = if (secondaryFlag) 255 else 95
            val r3 = 9.2f * d
            val r2 = 6.2f * d
            val r1 = 3.2f * d
            c.drawArc(RectF(cx - r3, dotY - r3, cx + r3, dotY + r3), 225f, 90f, false, p)
            c.drawArc(RectF(cx - r2, dotY - r2, cx + r2, dotY + r2), 225f, 90f, false, p)
            c.drawArc(RectF(cx - r1, dotY - r1, cx + r1, dotY + r1), 225f, 90f, false, p)
            p.style = Paint.Style.FILL
            c.drawCircle(cx, dotY, 1.3f * d, p)
            if (!secondaryFlag) {
                p.style = Paint.Style.STROKE
                p.strokeWidth = 1.45f * d
                p.alpha = 210
                c.drawLine(cx - 6.8f * d, dotY - 9.2f * d, cx + 6.8f * d, dotY + 1.4f * d, p)
            }
        }
        topBar.addView(wifiIconView, LinearLayout.LayoutParams(dp(22), dp(20)).apply { rightMargin = dp(10) })

        batteryText.apply { textSize = 12f; typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL) }
        topBar.addView(batteryText, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { rightMargin = dp(4) })

        batteryIconView = SwitchIconView(activity) { c, w, h, d, p ->
            p.style = Paint.Style.STROKE
            p.strokeWidth = 1.5f * d
            val body = RectF(2f * d, h * 0.25f, w - 4.5f * d, h * 0.75f)
            c.drawRoundRect(body, 2f * d, 2f * d, p)
            p.style = Paint.Style.FILL
            c.drawRect(body.right, h * 0.40f, w - 1.5f * d, h * 0.60f, p)
            val fillPad = 2f * d
            val maxW = (body.width() - fillPad * 2f).coerceAtLeast(1f)
            val fillColor = when {
                secondaryFlag -> 0xFF28D17C.toInt()
                fillFraction <= 0.2f -> 0xFFEC5353.toInt()
                else -> tint
            }
            p.color = fillColor
            c.drawRect(body.left + fillPad, body.top + fillPad, body.left + fillPad + maxW * fillFraction.coerceIn(0f, 1f), body.bottom - fillPad, p)
        }
        topBar.addView(batteryIconView, LinearLayout.LayoutParams(dp(26), dp(20)).apply { rightMargin = dp(12) })

        themePill.apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            setPadding(dp(10), dp(4), dp(10), dp(4))
            setOnClickListener { toggleTheme() }
        }
        themePillText.apply { textSize = 11f; typeface = Typeface.DEFAULT_BOLD }
        themePill.addView(themePillText)
        topBar.addView(themePill)
        homeContainer.addView(topBar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))

        // 2. Active title caption (above tile row)
        activeTitleText.apply {
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        activeSubtitleText.apply {
            textSize = 12f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        val titleWrap = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(6), dp(10), dp(6), dp(6))
        }
        titleWrap.addView(activeTitleText)
        titleWrap.addView(activeSubtitleText)
        homeContainer.addView(
            titleWrap,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                bottomMargin = dp(12)
            },
        )

        // 3. Center games-only horizontal row (or clean empty state)
        val centerArea = FrameLayout(activity).apply {
            clipChildren = false
            clipToPadding = false
        }
        tileRow.setPadding(dp(10), dp(10), dp(24), dp(10))
        tileScrollView.addView(tileRow, ViewGroup.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        centerArea.addView(tileScrollView, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL))

        emptyTitleText.apply {
            text = "No games added yet"
            textSize = 20f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
        }
        emptySubtitleText.apply {
            text = "Open Settings (gear icon below) to choose a game folder or add an .nsp / .xci file."
            textSize = 13f
            gravity = Gravity.CENTER
            setPadding(dp(16), dp(6), dp(16), dp(14))
        }
        emptyActionBtn.apply {
            text = "OPEN SETTINGS & ADD GAMES"
            setOnClickListener { showOverlay(OverlayMode.SETTINGS) }
        }
        emptyLibraryPanel.addView(emptyTitleText)
        emptyLibraryPanel.addView(emptySubtitleText)
        emptyLibraryPanel.addView(emptyActionBtn)
        centerArea.addView(emptyLibraryPanel, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER))
        homeContainer.addView(centerArea, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))

        // 4. Bottom row of circular icon buttons
        circleSpecs.forEachIndexed { index, spec ->
            val wrapper = FrameLayout(activity).apply {
                clipChildren = false
                clipToPadding = false
            }
            val size = dp(46)
            val glow = FocusBorderDrawable(size / 2f, dpF(2.5f)).apply { isCircle = true }
            val btn = FrameLayout(activity).apply {
                contentDescription = spec.label
                setOnClickListener {
                    focusInCircles = true
                    focusedCircleIndex = index
                    updateFocusVisuals(false)
                    spec.onActivate()
                }
            }
            val icon = SwitchIconView(activity) { c, w, h, d, p -> drawCircleIcon(c, w, h, d, p, spec.icon) }
            btn.addView(icon, LayoutParams(dp(21), dp(21), Gravity.CENTER))
            wrapper.addView(btn, LayoutParams(size, size, Gravity.CENTER))
            wrapper.foreground = glow
            circleRow.addView(
                wrapper,
                LinearLayout.LayoutParams(size + dp(8), size + dp(8)).apply {
                    if (index > 0) leftMargin = dp(10)
                },
            )
            circleWrappers += wrapper
            circleGlows += glow
            circleButtons += btn
            circleIcons += icon
        }
        homeContainer.addView(
            circleRow,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dp(10)
                bottomMargin = dp(10)
            },
        )

        // 5. Thin divider line + minimal Switch footer
        homeContainer.addView(dividerLine, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, maxOf(1, dp(1))).apply { bottomMargin = dp(8) })
        val footer = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        footerDeviceIcon = SwitchIconView(activity) { c, w, h, d, p ->
            p.style = Paint.Style.STROKE
            p.strokeWidth = 1.6f * d
            c.drawRoundRect(RectF(2f * d, h * 0.25f, w - 2f * d, h * 0.75f), 3f * d, 3f * d, p)
            c.drawLine(w * 0.26f, h * 0.25f, w * 0.26f, h * 0.75f, p)
            c.drawLine(w * 0.74f, h * 0.25f, w * 0.74f, h * 0.75f, p)
        }
        footer.addView(footerDeviceIcon, LinearLayout.LayoutParams(dp(26), dp(20)).apply { rightMargin = dp(8) })
        footerLeftText.apply { textSize = 11f; typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL) }
        footer.addView(footerLeftText)
        footer.addView(View(activity), LinearLayout.LayoutParams(0, 1, 1f))
        addFooterHint(footer, "+", "Theme")
        val hintLabel = addFooterHint(footer, "A", "Open")
        footerHintText.apply {
            text = "Open"
            textSize = 11f
            setPadding(dp(5), 0, dp(4), 0)
        }
        hintLabel.visibility = View.GONE
        footer.addView(footerHintText)
        homeContainer.addView(footer, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
    }

    private fun addFooterHint(parent: LinearLayout, keycap: String, caption: String): TextView {
        val cap = TextView(activity).apply {
            text = keycap
            textSize = 10f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            minWidth = dp(20)
            setPadding(dp(5), dp(1), dp(5), dp(1))
        }
        val lbl = TextView(activity).apply {
            text = caption
            textSize = 11f
            setPadding(dp(5), 0, dp(12), 0)
        }
        footerBadges += cap
        footerLabels += lbl
        parent.addView(cap)
        parent.addView(lbl)
        return lbl
    }

    private fun cleanDisplayTitle(raw: String): String =
        raw.replace(Regex("\\s*\\[[0-9A-Fa-f]{16}\\]"), "")
            .replace(Regex("\\s*\\[[vV]\\d+\\]"), "")
            .replace(Regex("\\s+"), " ")
            .trim()
            .ifBlank { raw.trim() }

    private fun gameMonogram(raw: String): String {
        val normalized = cleanDisplayTitle(raw)
            .replace("'", "")
            .replace("\u2019", "")
            .replace("`", "")
        return normalized
            .split(Regex("[^A-Za-z0-9]+"))
            .filter { it.isNotBlank() }
            .take(2)
            .joinToString("") { it.first().uppercaseChar().toString() }
            .ifBlank { "SW" }
    }

    private fun rebuildGameTiles() {
        clearDecodedGameArtwork()
        tileRow.removeAllViews()
        tileWrappers.clear()
        tileGlows.clear()
        tileCards.clear()
        tileMonograms.clear()
        tileBadges.clear()
        publishAppletPoolUsage()

        val games = state.games
        if (games.isEmpty()) {
            tileScrollView.visibility = View.GONE
            emptyLibraryPanel.visibility = View.VISIBLE
            focusInCircles = true
            focusedTileIndex = 0
            return
        }
        tileScrollView.visibility = View.VISIBLE
        emptyLibraryPanel.visibility = View.GONE
        if (focusedTileIndex >= games.size) focusedTileIndex = games.lastIndex
        val size = tileSizePx()

        games.forEachIndexed { index, game ->
            val wrapper = FrameLayout(activity).apply {
                clipChildren = false
                clipToPadding = false
            }
            val glow = FocusBorderDrawable(dpF(6f), dpF(3.5f))
            val cleanName = cleanDisplayTitle(game.displayName)
            val color = TILE_COLORS[abs(cleanName.hashCode()) % TILE_COLORS.size]
            val card = FrameLayout(activity).apply {
                // Liquid-glass tile: translucent tinted gradient, fine specular
                // edge and restrained elevation. The 16:9 stage remains the
                // layout authority; these tiles only adapt within that viewport.
                val glassTop = Color.argb(218, Color.red(color), Color.green(color), Color.blue(color))
                val glassBottom = Color.argb(176, Color.red(color) / 2, Color.green(color) / 2, Color.blue(color) / 2)
                background = GradientDrawable(
                    GradientDrawable.Orientation.TL_BR,
                    intArrayOf(glassTop, glassBottom),
                ).apply {
                    cornerRadius = dpF(10f)
                    setStroke(maxOf(1, dp(1)), 0x66FFFFFF)
                }
                foreground = GradientDrawable().apply {
                    cornerRadius = dpF(10f)
                    setColor(Color.TRANSPARENT)
                    setStroke(maxOf(1, dp(1)), 0x44FFFFFF)
                }
                elevation = dpF(5f)
                setOnClickListener {
                    if (!focusInCircles && focusedTileIndex == index) {
                        actions.onLaunchGame(game)
                    } else {
                        focusInCircles = false
                        focusedTileIndex = index
                        updateFocusVisuals(true)
                    }
                }
            }
            card.clipToOutline = true
            val monogram = TextView(activity).apply {
                text = gameMonogram(cleanName)
                textSize = 32f
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.argb(235, 255, 255, 255))
                gravity = Gravity.CENTER
            }
            card.addView(
                monogram,
                LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
            )
            val cachedIcon = game.iconFileName.takeIf { it.isNotBlank() }
                ?.let { GameLibraryStore.iconFile(activity, it) }
            if (cachedIcon != null) {
                val iconKey = cachedIcon.name
                val artwork = ImageView(activity).apply {
                    alpha = 0f
                    scaleType = ImageView.ScaleType.CENTER_CROP
                    contentDescription = cleanName
                    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                    tag = iconKey
                }
                card.addView(
                    artwork,
                    LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
                )
                // Reserve the worst-case 512x512 ARGB bitmap before decoding so
                // concurrent workers cannot create unaccounted UI allocations.
                val decodeReservationBytes = 512L * 512L * 4L
                pendingIconDecodeBytes = (pendingIconDecodeBytes + decodeReservationBytes)
                    .coerceAtMost(Long.MAX_VALUE)
                if (disposed || !publishAppletPoolUsage()) {
                    pendingIconDecodeBytes = (pendingIconDecodeBytes - decodeReservationBytes).coerceAtLeast(0L)
                    publishAppletPoolUsage()
                } else {
                    runCatching {
                        iconDecodeExecutor.execute {
                            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                            runCatching { BitmapFactory.decodeFile(cachedIcon.absolutePath, bounds) }
                            val width = bounds.outWidth
                            val height = bounds.outHeight
                            val decoded = if (width in 1..8192 && height in 1..8192) {
                                var sample = 1
                                while (width / sample > 512 || height / sample > 512) {
                                    sample *= 2
                                }
                                runCatching {
                                    BitmapFactory.decodeFile(
                                        cachedIcon.absolutePath,
                                        BitmapFactory.Options().apply {
                                            inSampleSize = sample
                                            inPreferredConfig = Bitmap.Config.ARGB_8888
                                        },
                                    )
                                }.getOrNull()
                            } else null
                            uiHandler.post {
                                pendingIconDecodeBytes =
                                    (pendingIconDecodeBytes - decodeReservationBytes).coerceAtLeast(0L)
                                if (!disposed && decoded != null
                                    && artwork.isAttachedToWindow && artwork.tag == iconKey) {
                                    artwork.setImageBitmap(decoded)
                                    decodedIconBitmaps[artwork] = decoded
                                    if (publishAppletPoolUsage()) {
                                        artwork.animate().alpha(1f).setDuration(160L).start()
                                        monogram.visibility = View.GONE
                                    } else {
                                        decodedIconBitmaps.remove(artwork)
                                        artwork.setImageDrawable(null)
                                        decoded.recycle()
                                        publishAppletPoolUsage()
                                    }
                                } else {
                                    decoded?.recycle()
                                    publishAppletPoolUsage()
                                }
                            }
                        }
                    }.onFailure {
                        pendingIconDecodeBytes =
                            (pendingIconDecodeBytes - decodeReservationBytes).coerceAtLeast(0L)
                        publishAppletPoolUsage()
                    }
                }
            }
            val specularHighlight = View(activity).apply {
                isClickable = false
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                background = GradientDrawable(
                    GradientDrawable.Orientation.TOP_BOTTOM,
                    intArrayOf(0x38FFFFFF, 0x00FFFFFF),
                ).apply { cornerRadius = dpF(10f) }
            }
            card.addView(
                specularHighlight,
                LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, (size * 0.38f).toInt(), Gravity.TOP),
            )

            if (game.verificationStatus != "VERIFIED") {
                val diagnosticBadge = TextView(activity).apply {
                    text = game.verificationStatus
                    textSize = 8f
                    typeface = Typeface.DEFAULT_BOLD
                    setTextColor(Color.WHITE)
                    setPadding(dp(6), dp(3), dp(6), dp(3))
                    background = GradientDrawable().apply {
                        cornerRadius = dpF(4f)
                        setColor(0xE0B3261E.toInt())
                    }
                }
                card.addView(
                    diagnosticBadge,
                    LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.END).apply {
                        setMargins(0, 0, dp(6), dp(34))
                    },
                )
            }

            if (game.updateCount > 0 || game.dlcCount > 0) {
                val extraLabel = buildString {
                    if (game.latestUpdateLabel.isNotBlank()) append(game.latestUpdateLabel)
                    else if (game.updateCount > 0) append("UPDATE")
                    if (game.dlcCount > 0) {
                        if (isNotEmpty()) append(" · ")
                        append("${game.dlcCount} DLC")
                    }
                }
                val extraBadge = TextView(activity).apply {
                    text = extraLabel
                    textSize = 9f
                    typeface = Typeface.DEFAULT_BOLD
                    setTextColor(Color.WHITE)
                    setPadding(dp(6), dp(2), dp(6), dp(2))
                    background = GradientDrawable().apply {
                        cornerRadius = dpF(4f)
                        setColor(0xCC007E99.toInt())
                    }
                }
                card.addView(
                    extraBadge,
                    LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.START).apply {
                        setMargins(dp(7), dp(7), 0, 0)
                    },
                )
            }

            val badge = TextView(activity).apply {
                text = game.format.uppercase()
                textSize = 10f
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.WHITE)
                setPadding(dp(7), dp(2), dp(7), dp(2))
                background = GradientDrawable().apply {
                    cornerRadius = dpF(4f)
                    setColor(if (game.format.equals("XCI", true)) 0xAA8B5A00.toInt() else 0xAA000000.toInt())
                }
            }
            card.addView(
                badge,
                LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.END).apply {
                    setMargins(0, dp(7), dp(7), 0)
                },
            )
            val footerBar = TextView(activity).apply {
                text = cleanName
                textSize = 11f
                maxLines = 1
                ellipsize = TextUtils.TruncateAt.END
                setTextColor(Color.WHITE)
                setPadding(dp(8), dp(5), dp(8), dp(5))
                background = GradientDrawable().apply {
                    setColor(0x99000000.toInt())
                    cornerRadii = floatArrayOf(0f, 0f, 0f, 0f, dpF(6f), dpF(6f), dpF(6f), dpF(6f))
                }
            }
            card.addView(
                footerBar,
                LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM),
            )

            wrapper.addView(card, LayoutParams(size, size, Gravity.CENTER))
            wrapper.foreground = glow
            tileRow.addView(
                wrapper,
                LinearLayout.LayoutParams(size + dp(10), size + dp(10)).apply {
                    if (index > 0) leftMargin = dp(10)
                },
            )
            tileWrappers += wrapper
            tileGlows += glow
            tileCards += card
            tileMonograms += monogram
            tileBadges += badge
        }
        updateFocusVisuals(false)
    }

    private fun buildSettingsOverlay() {
        settingsHeader.apply { setPadding(0, 0, 0, dp(10)) }
        settingsTitleText.apply {
            text = "Settings"
            textSize = 20f
            typeface = Typeface.DEFAULT_BOLD
        }
        settingsHeader.addView(settingsTitleText, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        settingsCloseBtn.apply {
            text = "Back to Home"
            setOnClickListener { showOverlay(OverlayMode.NONE) }
        }
        settingsHeader.addView(settingsCloseBtn)
        settingsOverlay.addView(settingsHeader, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))

        val scroll = ScrollView(activity).apply { isVerticalScrollBarEnabled = true }
        settingsBody.setPadding(0, dp(4), 0, dp(24))
        scroll.addView(settingsBody, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        settingsOverlay.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
    }

    private fun rebuildSettingsContent() {
        settingsBody.removeAllViews()
        settingsOverlay.setBackgroundColor(palette.overlayBg)
        settingsTitleText.setTextColor(palette.textPrimary)

        fun sectionHeader(title: String) {
            settingsBody.addView(TextView(activity).apply {
                text = title
                textSize = 12f
                typeface = Typeface.DEFAULT_BOLD
                letterSpacing = 0.08f
                setTextColor(palette.titleCyan)
                setPadding(dp(2), dp(12), dp(2), dp(6))
            })
        }

        fun makeCard(): LinearLayout = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(14), dp(12), dp(14), dp(12))
            background = GradientDrawable().apply {
                setColor(palette.surface)
                cornerRadius = dpF(10f)
                setStroke(maxOf(1, dp(1)), palette.cardBorder)
            }
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                bottomMargin = dp(8)
            }
        }

        fun fileRow(
            title: String,
            statusLabel: String,
            statusColor: Int,
            detail: String,
            primaryLabel: String,
            onPrimary: () -> Unit,
            secondaryLabel: String? = null,
            onSecondary: (() -> Unit)? = null,
        ) {
            val card = makeCard()
            val top = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
            top.addView(TextView(activity).apply {
                text = title
                textSize = 14f
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(palette.textPrimary)
            }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            top.addView(TextView(activity).apply {
                text = statusLabel
                textSize = 10f
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.WHITE)
                setPadding(dp(8), dp(2), dp(8), dp(2))
                background = GradientDrawable().apply {
                    cornerRadius = dpF(10f)
                    setColor(statusColor)
                }
            })
            card.addView(top)
            card.addView(TextView(activity).apply {
                text = detail
                textSize = 12f
                setTextColor(palette.textSecondary)
                setPadding(0, dp(4), 0, dp(8))
            })
            val buttons = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL }
            buttons.addView(Button(activity).apply {
                text = primaryLabel
                setOnClickListener { onPrimary() }
            })
            if (secondaryLabel != null && onSecondary != null) {
                buttons.addView(Button(activity).apply {
                    text = secondaryLabel
                    setOnClickListener { onSecondary() }
                }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    leftMargin = dp(8)
                })
            }
            card.addView(buttons)
            settingsBody.addView(card)
        }

        // Section 1: Required Files Selector
        sectionHeader("REQUIRED FILES")
        val folderLoaded = state.gameFolderLabel.isNotBlank()
        fileRow(
            title = "Game Library Folder (.nsp / .xci)",
            statusLabel = if (folderLoaded) "LOADED (${state.games.count { it.fromFolder }})" else "MISSING",
            statusColor = if (folderLoaded) palette.badgeReady else palette.badgeWarn,
            detail = if (folderLoaded) state.gameFolderLabel else "Choose a folder containing your legally dumped .nsp or .xci games.",
            primaryLabel = if (folderLoaded) "Change Folder" else "Choose Folder",
            onPrimary = actions.onSelectGameFolder,
            secondaryLabel = if (folderLoaded) "Clear" else null,
            onSecondary = if (folderLoaded) actions.onClearGameFolder else null,
        )
        fileRow(
            title = "Add Single Game Package (.nsp / .xci)",
            statusLabel = if (state.packageSelected) "LOADED (${state.packageFormat})" else "OPTIONAL",
            statusColor = if (state.packageSelected) palette.badgeReady else palette.badgeWarn,
            detail = state.packageSummary,
            primaryLabel = "Browse .nsp / .xci",
            onPrimary = actions.onSelectPackage,
        )
        fileRow(
            title = "prod.keys (Header Key)",
            statusLabel = if (state.prodKeysSelected) "LOADED" else "MISSING",
            statusColor = if (state.prodKeysSelected) palette.badgeReady else palette.badgeError,
            detail = state.prodKeysSummary,
            primaryLabel = "Select prod.keys",
            onPrimary = actions.onSelectProdKeys,
        )
        fileRow(
            title = "title.keys",
            statusLabel = if (state.titleKeysSelected) "LOADED" else "OPTIONAL",
            statusColor = if (state.titleKeysSelected) palette.badgeReady else palette.badgeWarn,
            detail = state.titleKeysSummary,
            primaryLabel = "Select title.keys",
            onPrimary = actions.onSelectTitleKeys,
            secondaryLabel = if (state.titleKeysSelected) "Clear" else null,
            onSecondary = if (state.titleKeysSelected) actions.onClearTitleKeys else null,
        )
        fileRow(
            title = "GPU Driver (Turnip / System Vulkan)",
            statusLabel = if (state.customTurnipName.isNotBlank()) "TURNIP" else "SYSTEM",
            statusColor = if (state.customTurnipName.isNotBlank()) palette.titleCyan else palette.badgeReady,
            detail = state.turnipSummary,
            primaryLabel = "Select .zip / .so",
            onPrimary = actions.onSelectTurnipDriver,
            secondaryLabel = if (state.customTurnipName.isNotBlank()) "Use System Vulkan" else null,
            onSecondary = if (state.customTurnipName.isNotBlank()) actions.onUseSystemVulkan else null,
        )
        fileRow(
            title = "Firmware / Shared Fonts (pl:u)",
            statusLabel = "NOT REQUIRED YET",
            statusColor = palette.textSecondary,
            detail = "Current pure-Rust core synthesizes system version 17.0.0 and does not yet load external firmware archives or shared fonts.",
            primaryLabel = "System Info",
            onPrimary = { showSystemInfoDialog() },
        )

        // Section 1b: Updates & DLC Status
        sectionHeader("UPDATES & DLC")
        val addonCard = makeCard()
        addonCard.addView(TextView(activity).apply {
            text = "Updates & DLC Auto-Grouping"
            textSize = 14f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(palette.textPrimary)
        })
        addonCard.addView(TextView(activity).apply {
            text = state.updatesDlcSummary.ifBlank {
                "Choose separate Games, Updates and DLC folders. Put base NSP/XCI titles in Games, Patch packages in Updates, and AddOnContent in DLC. Binary CNMT authentication validates type, title identity and version; misplaced, corrupted or orphaned packages are shown with diagnostic badges."
            }
            textSize = 12f
            setTextColor(palette.textSecondary)
            setPadding(0, dp(4), 0, 0)
        })
        settingsBody.addView(addonCard)
        val updateFolderActions = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            addView(Button(activity).apply {
                text = "Choose Updates Folder"
                isAllCaps = false
                setOnClickListener { actions.onSelectUpdatesFolder() }
            })
            addView(Button(activity).apply {
                text = "Clear Updates Folder"
                isAllCaps = false
                setOnClickListener { actions.onClearUpdatesFolder() }
            })
            addView(Button(activity).apply {
                text = "Choose DLC Folder"
                isAllCaps = false
                setOnClickListener { actions.onSelectDlcFolder() }
            })
            addView(Button(activity).apply {
                text = "Clear DLC Folder"
                isAllCaps = false
                setOnClickListener { actions.onClearDlcFolder() }
            })
            addView(Button(activity).apply {
                text = "Choose LayeredFS Mods Folder for Selected Game"
                isAllCaps = false
                isEnabled = state.games.getOrNull(focusedTileIndex)?.titleId?.isNotBlank() == true
                setOnClickListener {
                    state.games.getOrNull(focusedTileIndex)?.let(actions.onSelectModFolder)
                }
            })
            addView(Button(activity).apply {
                text = "Clear LayeredFS Mods for Selected Game"
                isAllCaps = false
                isEnabled = state.games.getOrNull(focusedTileIndex)?.titleId?.isNotBlank() == true
                setOnClickListener {
                    state.games.getOrNull(focusedTileIndex)?.let(actions.onClearModFolder)
                }
            })
            addView(Button(activity).apply {
                text = "Choose Atmosphère Cheat File for Selected Game"
                isAllCaps = false
                isEnabled = state.games.getOrNull(focusedTileIndex)?.titleId?.isNotBlank() == true
                setOnClickListener {
                    state.games.getOrNull(focusedTileIndex)?.let(actions.onSelectCheatFile)
                }
            })
            addView(Button(activity).apply {
                text = "Clear Cheat File for Selected Game"
                isAllCaps = false
                isEnabled = state.games.getOrNull(focusedTileIndex)?.titleId?.isNotBlank() == true
                setOnClickListener {
                    state.games.getOrNull(focusedTileIndex)?.let(actions.onClearCheatFile)
                }
            })
            addView(Button(activity).apply {
                text = "Pause Atmosphère Cheats for Active Game"
                isAllCaps = false
                setOnClickListener {
                    state.games.getOrNull(focusedTileIndex)?.let(actions.onPauseCheats)
                }
            })
            addView(Button(activity).apply {
                text = "Resume Atmosphère Cheats for Active Game"
                isAllCaps = false
                setOnClickListener {
                    state.games.getOrNull(focusedTileIndex)?.let(actions.onResumeCheats)
                }
            })
        }
        settingsBody.addView(updateFolderActions)

        // Section 2: Diagnostics & Log Export
        sectionHeader("TESTS & LOG EXPORT")
        val testCard = makeCard()
        testCard.addView(TextView(activity).apply {
            text = "Gameplay Readiness Check (All-in-One)"
            textSize = 14f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(palette.textPrimary)
        })
        testCard.addView(TextView(activity).apply {
            text = state.testSummaryText.ifBlank {
                "Single four-stage readiness report; elapsed time is recorded. It avoids full multi-GB NCA payload hashing and checks CPU/SVC, kernel/memory, Vulkan draw/resource retirement, and selected-title crypto/ExeFS."
            }
            textSize = 12f
            setTextColor(palette.textSecondary)
            setPadding(0, dp(4), 0, dp(8))
        })
        val testRow = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL }
        testRow.addView(Button(activity).apply {
            text = if (state.testRunning) "Running Check…" else "Run Gameplay Readiness Check"
            isEnabled = !state.testRunning
            setOnClickListener { actions.onRunAllTests() }
        })
        testRow.addView(Button(activity).apply {
            text = "Export Logs to File"
            setOnClickListener { actions.onExportLogs() }
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            leftMargin = dp(8)
        })
        testCard.addView(testRow)
        if (state.exportLogStatus.isNotBlank()) {
            testCard.addView(TextView(activity).apply {
                text = state.exportLogStatus
                textSize = 11f
                setTextColor(palette.titleCyan)
                setPadding(0, dp(6), 0, 0)
            })
        }
        settingsBody.addView(testCard)

        // Section 3: Gameplay Preferences
        sectionHeader("GAMEPLAY & VIEWPORT")
        val gpCard = makeCard()
        gpCard.addView(TextView(activity).apply {
            text = "Viewport: 16:9 Aspect Fit (centered, no stretch/clip)\nAudio Mute: ${if (state.audioMuted) "ON" else "OFF"} · On-Screen Touch Controls: ${if (state.touchControlsEnabled) "ON" else "OFF"}"
            textSize = 12f
            setTextColor(palette.textSecondary)
            setPadding(0, 0, 0, dp(8))
        })
        val gpRow = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL }
        gpRow.addView(Button(activity).apply {
            text = if (state.audioMuted) "Unmute Audio" else "Mute Audio"
            setOnClickListener { actions.onToggleAudioMute() }
        })
        gpRow.addView(Button(activity).apply {
            text = if (state.touchControlsEnabled) "Hide Touch Controls" else "Show Touch Controls"
            setOnClickListener { actions.onToggleTouchControls() }
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { leftMargin = dp(8) })
        gpCard.addView(gpRow)
        settingsBody.addView(gpCard)

        // Section 4: Advanced tools
        sectionHeader("ADVANCED TOOLS")
        val advCard = makeCard()
        val advRow = LinearLayout(activity).apply { orientation = LinearLayout.HORIZONTAL }
        advRow.addView(Button(activity).apply {
            text = "Gameplay Readiness"
            setOnClickListener { showOverlay(OverlayMode.CONSOLE) }
        })
        advRow.addView(Button(activity).apply {
            text = "Shell Bring-Up"
            setOnClickListener { actions.onOpenRustShellBringUp() }
        }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { leftMargin = dp(8) })
        advCard.addView(advRow)
        settingsBody.addView(advCard)
    }

    private fun buildLegacyOverlay(title: String, content: View): LinearLayout {
        val wrapper = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(0xFF14181F.toInt())
            visibility = View.GONE
        }
        val header = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(18), dp(12), dp(18), dp(10))
            setBackgroundColor(0xFF1F252E.toInt())
        }
        header.addView(TextView(activity).apply {
            text = title
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
        }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        header.addView(Button(activity).apply {
            text = "Back to Settings"
            setOnClickListener { showOverlay(OverlayMode.SETTINGS) }
        })
        wrapper.addView(header)
        val scroll = ScrollView(activity)
        (content.parent as? ViewGroup)?.removeView(content)
        scroll.addView(content, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        wrapper.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        return wrapper
    }

    private fun captureSettingsBackdrop() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S
            || stageContainer.width <= 0 || stageContainer.height <= 0) {
            releaseSettingsBackdrop()
            return
        }
        val source = when {
            homeContainer.visibility == View.VISIBLE -> homeContainer
            consoleOverlay.visibility == View.VISIBLE -> consoleOverlay
            diagnosticsOverlay.visibility == View.VISIBLE -> diagnosticsOverlay
            else -> homeContainer
        }
        val bitmapWidth = (stageContainer.width / 4).coerceAtLeast(1)
        val bitmapHeight = (stageContainer.height / 4).coerceAtLeast(1)
        pendingBackdropBytes = bitmapWidth.toLong() * bitmapHeight.toLong() * 4L
        if (!publishAppletPoolUsage()) {
            pendingBackdropBytes = 0L
            releaseSettingsBackdrop()
            return
        }
        val bitmap = runCatching {
            Bitmap.createBitmap(bitmapWidth, bitmapHeight, Bitmap.Config.ARGB_8888)
        }.getOrNull() ?: run {
            pendingBackdropBytes = 0L
            releaseSettingsBackdrop()
            return
        }
        runCatching {
            val canvas = Canvas(bitmap)
            canvas.scale(
                bitmapWidth.toFloat() / stageContainer.width,
                bitmapHeight.toFloat() / stageContainer.height,
            )
            source.draw(canvas)
        }.onFailure {
            bitmap.recycle()
            releaseSettingsBackdrop()
            return
        }
        settingsBackdropBitmap?.recycle()
        settingsBackdropBitmap = bitmap
        pendingBackdropBytes = 0L
        settingsBackdrop.setImageBitmap(bitmap)
        settingsBackdrop.setRenderEffect(
            RenderEffect.createBlurEffect(6f, 6f, Shader.TileMode.CLAMP),
        )
        settingsBackdrop.visibility = View.VISIBLE
        if (!publishAppletPoolUsage()) releaseSettingsBackdrop()
    }

    private fun releaseSettingsBackdrop() {
        settingsBackdrop.visibility = View.GONE
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            settingsBackdrop.setRenderEffect(null)
        }
        settingsBackdrop.setImageDrawable(null)
        settingsBackdropBitmap?.recycle()
        settingsBackdropBitmap = null
        pendingBackdropBytes = 0L
        publishAppletPoolUsage()
    }

    private fun clearDecodedGameArtwork() {
        decodedIconBitmaps.forEach { (view, bitmap) ->
            view.setImageDrawable(null)
            if (!bitmap.isRecycled) bitmap.recycle()
        }
        decodedIconBitmaps.clear()
        publishAppletPoolUsage()
    }

    private fun publishAppletPoolUsage(): Boolean {
        if (!NativeVulkanProbe.isLoaded) return true
        val iconBytes = decodedIconBitmaps.values.fold(0L) { total, bitmap ->
            val bytes = bitmap.allocationByteCount.toLong()
            if (bytes > 0 && total > Long.MAX_VALUE - bytes) Long.MAX_VALUE else total + bytes
        }
        val tileAllowance = tileWrappers.size.toLong() * (4L * 1024L)
        val backdropBytes = settingsBackdropBitmap?.allocationByteCount?.toLong() ?: 0L
        val requested = appletUiSurfaceReserveBytes + tileAllowance + iconBytes
            + pendingIconDecodeBytes + backdropBytes + pendingBackdropBytes
        return runCatching { NativeVulkanProbe.setRustShellAppletPoolUsage(requested) == 0 }
            .getOrDefault(false)
    }

    fun refreshAppletPoolUsage() {
        publishAppletPoolUsage()
    }

    fun dispose() {
        disposed = true
        pendingIconDecodeBytes = 0L
        pendingBackdropBytes = 0L
        iconDecodeExecutor.shutdownNow()
        releaseTransientUiResources()
        clearDecodedGameArtwork()
        stopAnimations()
        NativeVulkanProbe.setRustShellAppletPoolUsage(appletUiSurfaceReserveBytes)
    }

    fun releaseTransientUiResources() {
        releaseSettingsBackdrop()
        springCallbacks.values.forEach { Choreographer.getInstance().removeFrameCallback(it) }
        springCallbacks.clear()
    }

    private fun animateScaleSpring(view: View, target: Float) {
        val choreographer = Choreographer.getInstance()
        springCallbacks.remove(view)?.let(choreographer::removeFrameCallback)
        view.animate().cancel()
        var scale = view.scaleX
        var velocity = 0f
        var previousFrameNanos = 0L
        lateinit var callback: Choreographer.FrameCallback
        callback = Choreographer.FrameCallback { frameTimeNanos ->
            val deltaSeconds = if (previousFrameNanos == 0L) {
                1f / 120f
            } else {
                ((frameTimeNanos - previousFrameNanos) / 1_000_000_000.0)
                    .toFloat().coerceIn(1f / 240f, 1f / 30f)
            }
            previousFrameNanos = frameTimeNanos
            val acceleration = (target - scale) * 560f - velocity * 40f
            velocity += acceleration * deltaSeconds
            scale += velocity * deltaSeconds
            view.scaleX = scale
            view.scaleY = scale
            if (abs(target - scale) < 0.001f && abs(velocity) < 0.01f) {
                view.scaleX = target
                view.scaleY = target
                springCallbacks.remove(view)
            } else {
                choreographer.postFrameCallback(callback)
            }
        }
        springCallbacks[view] = callback
        choreographer.postFrameCallback(callback)
    }

    fun showOverlay(mode: OverlayMode) {
        if (mode == OverlayMode.SETTINGS) {
            captureSettingsBackdrop()
        } else {
            releaseSettingsBackdrop()
        }
        overlayMode = mode
        homeContainer.visibility = if (mode == OverlayMode.NONE) View.VISIBLE else View.GONE
        settingsOverlay.visibility = if (mode == OverlayMode.SETTINGS) View.VISIBLE else View.GONE
        consoleOverlay.visibility = if (mode == OverlayMode.CONSOLE) View.VISIBLE else View.GONE
        diagnosticsOverlay.visibility = if (mode == OverlayMode.DIAGNOSTICS) View.VISIBLE else View.GONE
        if (mode == OverlayMode.SETTINGS) {
            rebuildSettingsContent()
        } else if (mode == OverlayMode.NONE) {
            requestFocus()
            updateFocusVisuals(false)
        }
    }

    fun handleBackPressed(): Boolean = when (overlayMode) {
        OverlayMode.CONSOLE, OverlayMode.DIAGNOSTICS -> {
            showOverlay(OverlayMode.SETTINGS)
            true
        }
        OverlayMode.SETTINGS -> {
            showOverlay(OverlayMode.NONE)
            true
        }
        OverlayMode.NONE -> false
    }

    fun updateState(newState: SwitchHomeState) {
        state = newState
        val sig = newState.games.joinToString("|") {
            "${it.uri}:${it.displayName}:${it.format}:${it.fromFolder}:${it.updateCount}:${it.dlcCount}:${it.latestUpdateLabel}"
        }
        if (sig != lastGamesSignature) {
            lastGamesSignature = sig
            rebuildGameTiles()
        }
        updateStatusAndHeader()
        if (overlayMode == OverlayMode.SETTINGS) {
            rebuildSettingsContent()
        }
    }

    private fun toggleTheme() {
        theme = if (theme == SwitchTheme.DARK) SwitchTheme.LIGHT else SwitchTheme.DARK
        prefs.edit().putBoolean(KEY_THEME_LIGHT, theme.prefLight).apply()
        palette = SwitchPalette.forTheme(theme)
        applyTheme()
        updateStatusAndHeader()
        if (overlayMode == OverlayMode.SETTINGS) rebuildSettingsContent()
    }

    private fun applyTheme() {
        setBackgroundColor(Color.BLACK)
        stageContainer.setBackgroundColor(palette.background)
        homeContainer.setBackgroundColor(palette.background)
        activeTitleText.setTextColor(palette.titleCyan)
        activeSubtitleText.setTextColor(palette.textSecondary)
        topStatusText.setTextColor(palette.textSecondary)
        clockText.setTextColor(palette.textPrimary)
        batteryText.setTextColor(palette.textPrimary)
        wifiIconView.tint = palette.iconTint
        batteryIconView.tint = palette.iconTint
        footerDeviceIcon.tint = palette.textSecondary
        footerLeftText.setTextColor(palette.textSecondary)
        footerHintText.setTextColor(palette.textPrimary)
        dividerLine.setBackgroundColor(palette.divider)
        emptyTitleText.setTextColor(palette.textPrimary)
        emptySubtitleText.setTextColor(palette.textSecondary)
        themePillText.text = if (theme == SwitchTheme.DARK) "DARK" else "LIGHT"
        themePillText.setTextColor(palette.textPrimary)
        themePill.background = GradientDrawable().apply {
            cornerRadius = dpF(12f)
            setColor(palette.circleFill)
            setStroke(maxOf(1, dp(1)), palette.circleBorder)
        }
        circleButtons.forEach { btn ->
            btn.background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(palette.circleFill)
                setStroke(maxOf(1, dp(1)), palette.circleBorder)
            }
        }
        circleIcons.forEach { it.tint = palette.iconTint }
        footerBadges.forEach { cap ->
            cap.setTextColor(palette.keycapText)
            cap.background = GradientDrawable().apply {
                cornerRadius = dpF(10f)
                setColor(palette.keycapFill)
            }
        }
        footerLabels.forEach { it.setTextColor(palette.textPrimary) }
        applySystemBarAppearance()
    }

    @Suppress("DEPRECATION")
    private fun applySystemBarAppearance() {
        if (!isAttachedToWindow || activity.isFinishing || activity.isDestroyed) return
        val window = activity.window ?: return
        runCatching {
            window.statusBarColor = palette.outerPillarbox
            window.navigationBarColor = palette.outerPillarbox
            val lightBars = theme == SwitchTheme.LIGHT
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                window.setDecorFitsSystemWindows(false)
                window.insetsController?.let { ctl ->
                    ctl.hide(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
                    ctl.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                    ctl.setSystemBarsAppearance(
                        if (lightBars) {
                            WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                                WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
                        } else 0,
                        WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                            WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
                    )
                }
            } else {
                var flags = View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
                    View.SYSTEM_UI_FLAG_LAYOUT_STABLE or
                    View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION or
                    View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or
                    View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
                    View.SYSTEM_UI_FLAG_FULLSCREEN
                if (lightBars) {
                    flags = flags or View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
                }
                window.decorView.systemUiVisibility = flags
            }
        }
    }

    private fun updateStatusAndHeader() {
        val dotColor = when {
            !state.nativeLoaded -> palette.badgeError
            state.sessionActive -> palette.titleCyan
            state.games.isNotEmpty() && state.prodKeysSelected -> palette.badgeReady
            else -> palette.badgeWarn
        }
        topStatusDot.background = GradientDrawable().apply { shape = GradientDrawable.OVAL; setColor(dotColor) }
        topStatusText.text = when {
            !state.nativeLoaded -> "RUNTIME BLOCKED"
            state.sessionActive -> "GAME ACTIVE"
            state.games.isEmpty() -> "NO GAMES"
            !state.prodKeysSelected -> "KEYS MISSING"
            state.customTurnipName.isNotBlank() -> "TURNIP READY"
            else -> "${state.games.size} GAME${if (state.games.size == 1) "" else "S"}"
        }
        footerLeftText.text = if (state.customTurnipName.isNotBlank()) "Turnip · ${state.customTurnipName} · 16:9" else "System Vulkan · 16:9"
        updateActiveHeader()
    }

    private fun updateFocusVisuals(animateScroll: Boolean) {
        tileWrappers.forEachIndexed { index, wrapper ->
            val active = !focusInCircles && index == focusedTileIndex
            tileGlows[index].active = active
            val scale = if (active) 1.035f else 1.0f
            animateScaleSpring(wrapper, scale)
            if (active && animateScroll) {
                tileScrollView.post {
                    val left = (wrapper.left - dp(36)).coerceAtLeast(0)
                    val right = wrapper.right + dp(36)
                    if (wrapper.left - dp(16) < tileScrollView.scrollX) {
                        tileScrollView.smoothScrollTo(left, 0)
                    } else if (right > tileScrollView.scrollX + tileScrollView.width && tileScrollView.width > 0) {
                        tileScrollView.smoothScrollTo(right - tileScrollView.width, 0)
                    }
                }
            }
        }
        circleWrappers.forEachIndexed { index, wrapper ->
            val active = focusInCircles && index == focusedCircleIndex
            circleGlows[index].active = active
            val scale = if (active) 1.08f else 1.0f
            animateScaleSpring(wrapper, scale)
        }
        updateActiveHeader()
    }

    private fun updateActiveHeader() {
        if (focusInCircles || state.games.isEmpty()) {
            val spec = circleSpecs[focusedCircleIndex]
            activeTitleText.text = spec.label
            activeSubtitleText.text = when (spec.icon) {
                CircleIcon.SETTINGS -> "Required files, tests runner, logs export & viewport options"
                CircleIcon.SESSION -> state.sessionSummary
                CircleIcon.DRIVER -> state.turnipSummary
                CircleIcon.TESTS -> state.testSummaryText.ifBlank { "Gameplay Readiness Check (All-in-One) — four stages; elapsed time reported" }
                CircleIcon.THEME -> if (theme == SwitchTheme.DARK) "Dark (#2D2D2D)" else "Light (#EBEBEB)"
                CircleIcon.INFO -> state.appVersion
            }
            footerHintText.text = "Select"
        } else {
            val game = state.games[focusedTileIndex.coerceIn(0, state.games.lastIndex)]
            activeTitleText.text = cleanDisplayTitle(game.displayName)
            val mb = if (game.sizeBytes > 0L) "%.1f MiB · ".format(game.sizeBytes / (1024.0 * 1024.0)) else ""
            val extras = buildString {
                if (game.updateCount > 0) {
                    append(if (game.latestUpdateLabel.isNotBlank()) "UPD ${game.latestUpdateLabel} · " else "${game.updateCount} UPD · ")
                }
                if (game.dlcCount > 0) {
                    append("${game.dlcCount} DLC · ")
                }
            }
            activeSubtitleText.text = when {
                game.format.equals("XCI", true) -> "${mb}${extras}XCI · authenticated launch path integrated · validation pending"
                !state.prodKeysSelected -> "${mb}${extras}NSP · Missing prod.keys (configure in Settings)"
                !state.nativeLoaded -> "${mb}${extras}Native runtime unavailable"
                else -> "${mb}${extras}${game.format} · Press A or tap again to launch"
            }
            footerHintText.text = "Launch"
        }
    }

    fun handleKeyEvent(event: KeyEvent): Boolean {
        if (overlayMode != OverlayMode.NONE || event.action != KeyEvent.ACTION_DOWN) return false
        return when (event.keyCode) {
            KeyEvent.KEYCODE_DPAD_LEFT -> {
                if (focusInCircles) focusedCircleIndex = (focusedCircleIndex - 1 + circleSpecs.size) % circleSpecs.size
                else if (state.games.isNotEmpty()) focusedTileIndex = (focusedTileIndex - 1).coerceAtLeast(0)
                updateFocusVisuals(true)
                true
            }
            KeyEvent.KEYCODE_DPAD_RIGHT -> {
                if (focusInCircles) focusedCircleIndex = (focusedCircleIndex + 1) % circleSpecs.size
                else if (state.games.isNotEmpty()) focusedTileIndex = (focusedTileIndex + 1).coerceAtMost(state.games.lastIndex)
                updateFocusVisuals(true)
                true
            }
            KeyEvent.KEYCODE_DPAD_DOWN -> {
                if (!focusInCircles) {
                    focusInCircles = true
                    updateFocusVisuals(false)
                }
                true
            }
            KeyEvent.KEYCODE_DPAD_UP -> {
                if (focusInCircles && state.games.isNotEmpty()) {
                    focusInCircles = false
                    updateFocusVisuals(true)
                }
                true
            }
            KeyEvent.KEYCODE_BUTTON_A, KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_DPAD_CENTER -> {
                if (focusInCircles || state.games.isEmpty()) circleSpecs[focusedCircleIndex].onActivate()
                else actions.onLaunchGame(state.games[focusedTileIndex.coerceIn(0, state.games.lastIndex)])
                true
            }
            KeyEvent.KEYCODE_BUTTON_START, KeyEvent.KEYCODE_PLUS -> {
                toggleTheme()
                true
            }
            else -> false
        }
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        applySystemBarAppearance()
        requestApplyInsets()
        if (!statusReceiverRegistered) {
            val filter = IntentFilter().apply {
                addAction(Intent.ACTION_BATTERY_CHANGED)
                addAction(Intent.ACTION_TIME_TICK)
                addAction(Intent.ACTION_TIME_CHANGED)
                addAction(Intent.ACTION_TIMEZONE_CHANGED)
            }
            runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    activity.registerReceiver(systemStatusReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
                } else {
                    @Suppress("DEPRECATION")
                    activity.registerReceiver(systemStatusReceiver, filter)
                }
                statusReceiverRegistered = true
            }
        }
        if (!focusPulseAnimator.isStarted) focusPulseAnimator.start()
        updateClockAndBattery()
        uiHandler.removeCallbacks(clockRunnable)
        uiHandler.postDelayed(clockRunnable, 10_000L)
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        if (hasWindowFocus) {
            applySystemBarAppearance()
            updateClockAndBattery()
        }
    }

    fun startAnimations() {
        if (!isAttachedToWindow) return
        applySystemBarAppearance()
        if (!focusPulseAnimator.isStarted) {
            focusPulseAnimator.start()
        }
        updateClockAndBattery()
        uiHandler.removeCallbacks(clockRunnable)
        uiHandler.postDelayed(clockRunnable, 10_000L)
    }

    fun stopAnimations() {
        uiHandler.removeCallbacks(clockRunnable)
        focusPulseAnimator.cancel()
    }

    override fun onDetachedFromWindow() {
        stopAnimations()
        if (statusReceiverRegistered) {
            runCatching { activity.unregisterReceiver(systemStatusReceiver) }
            statusReceiverRegistered = false
        }
        super.onDetachedFromWindow()
    }

    private fun updateClockAndBattery() {
        clockText.text = DateFormat.getTimeFormat(activity).format(Date())
        val batteryIntent = runCatching {
            activity.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        }.getOrNull()
        val level = batteryIntent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = batteryIntent?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
        val status = batteryIntent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val charging = status == BatteryManager.BATTERY_STATUS_CHARGING || status == BatteryManager.BATTERY_STATUS_FULL
        if (level >= 0 && scale > 0) {
            val pct = (level * 100 / scale).coerceIn(0, 100)
            batteryText.text = "$pct%"
            batteryIconView.fillFraction = pct / 100f
            batteryIconView.secondaryFlag = charging
        } else {
            batteryText.text = "--%"
            batteryIconView.fillFraction = 0.5f
            batteryIconView.secondaryFlag = false
        }
        val wifiConnected = runCatching {
            val cm = activity.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            val caps = cm?.activeNetwork?.let { cm.getNetworkCapabilities(it) }
            caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true ||
                caps?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true
        }.getOrElse {
            runCatching {
                Settings.Global.getInt(activity.contentResolver, Settings.Global.WIFI_ON, 0) != 0
            }.getOrDefault(false)
        }
        wifiIconView.secondaryFlag = wifiConnected
        wifiIconView.contentDescription = if (wifiConnected) "Wi-Fi connected" else "Wi-Fi disconnected"
        wifiIconView.invalidate()
    }

    private fun dialogStyle(): Int = if (theme == SwitchTheme.LIGHT) {
        android.R.style.Theme_Material_Light_Dialog_Alert
    } else {
        android.R.style.Theme_Material_Dialog_Alert
    }

    private fun showTurnipDialog() {
        AlertDialog.Builder(activity, dialogStyle())
            .setTitle("Vulkan Driver")
            .setMessage(state.turnipSummary + if (state.customTurnipName.isNotBlank()) "\n\nActive: ${state.customTurnipName}" else "")
            .setPositiveButton("Select .zip / .so") { _, _ -> actions.onSelectTurnipDriver() }
            .setNeutralButton("Use System Vulkan") { _, _ -> actions.onUseSystemVulkan() }
            .setNegativeButton("Close", null)
            .show()
    }

    private fun showSessionDialog() {
        val builder = AlertDialog.Builder(activity, dialogStyle())
            .setTitle("Game Session")
            .setMessage(state.sessionSummary)
            .setNegativeButton("Close", null)
        if (state.sessionActive) {
            builder.setPositiveButton("Stop & Release") { _, _ -> actions.onStopTitleSession() }
        } else if (state.games.isNotEmpty()) {
            builder.setPositiveButton("Launch Selected Game") { _, _ ->
                actions.onLaunchGame(state.games[focusedTileIndex.coerceIn(0, state.games.lastIndex)])
            }
            builder.setNeutralButton("Start CPU Session") { _, _ -> actions.onStartCpuSession() }
        } else {
            builder.setPositiveButton("Open Settings") { _, _ -> showOverlay(OverlayMode.SETTINGS) }
        }
        builder.show()
    }

    private fun showSystemInfoDialog() {
        AlertDialog.Builder(activity, dialogStyle())
            .setTitle("System Info")
            .setMessage(
                "${state.appVersion}\n\n${state.deviceSummary}\n\nViewport: 16:9 Aspect Fit\n" +
                    "Honest runtime scope: pure-Rust A64 CPU subset (21 SVCs), NSP/PFS0 single-NSO main loader, " +
                    "synthesized system version 17.0.0 (no external firmware/pl:u shared fonts or XCI launch yet)."
            )
            .setPositiveButton("Close", null)
            .show()
    }

    private fun drawCircleIcon(canvas: Canvas, w: Float, h: Float, d: Float, p: Paint, icon: CircleIcon) {
        val cx = w / 2f
        val cy = h / 2f
        p.strokeWidth = 1.9f * d
        p.style = Paint.Style.STROKE
        when (icon) {
            CircleIcon.SETTINGS -> {
                canvas.drawCircle(cx, cy, w * 0.22f, p)
                for (i in 0 until 8) {
                    val angle = Math.toRadians(i * 45.0)
                    val x1 = cx + (Math.cos(angle) * w * 0.28f).toFloat()
                    val y1 = cy + (Math.sin(angle) * h * 0.28f).toFloat()
                    val x2 = cx + (Math.cos(angle) * w * 0.40f).toFloat()
                    val y2 = cy + (Math.sin(angle) * h * 0.40f).toFloat()
                    canvas.drawLine(x1, y1, x2, y2, p)
                }
            }
            CircleIcon.SESSION -> {
                val path = Path().apply {
                    moveTo(w * 0.34f, h * 0.24f)
                    lineTo(w * 0.78f, cy)
                    lineTo(w * 0.34f, h * 0.76f)
                    close()
                }
                p.style = Paint.Style.FILL
                canvas.drawPath(path, p)
            }
            CircleIcon.DRIVER -> {
                canvas.drawRoundRect(RectF(w * 0.24f, h * 0.24f, w * 0.76f, h * 0.76f), 2f * d, 2f * d, p)
                canvas.drawLine(w * 0.36f, h * 0.14f, w * 0.36f, h * 0.24f, p)
                canvas.drawLine(w * 0.64f, h * 0.14f, w * 0.64f, h * 0.24f, p)
                canvas.drawLine(w * 0.36f, h * 0.76f, w * 0.36f, h * 0.86f, p)
                canvas.drawLine(w * 0.64f, h * 0.76f, w * 0.64f, h * 0.86f, p)
            }
            CircleIcon.TESTS -> {
                val path = Path().apply {
                    moveTo(w * 0.18f, cy)
                    lineTo(w * 0.36f, cy)
                    lineTo(w * 0.46f, h * 0.26f)
                    lineTo(w * 0.58f, h * 0.74f)
                    lineTo(w * 0.68f, cy)
                    lineTo(w * 0.82f, cy)
                }
                canvas.drawPath(path, p)
            }
            CircleIcon.THEME -> {
                canvas.drawCircle(cx, cy, w * 0.28f, p)
                p.style = Paint.Style.FILL
                canvas.drawArc(RectF(cx - w * 0.28f, cy - h * 0.28f, cx + w * 0.28f, cy + h * 0.28f), 90f, 180f, true, p)
            }
            CircleIcon.INFO -> {
                canvas.drawCircle(cx, cy, w * 0.36f, p)
                canvas.drawLine(cx, h * 0.46f, cx, h * 0.70f, p)
                p.style = Paint.Style.FILL
                canvas.drawCircle(cx, h * 0.31f, 1.5f * d, p)
            }
        }
    }
}
