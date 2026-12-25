package org.peanuts.atmosphere.ui

import android.animation.ArgbEvaluator
import android.animation.ValueAnimator
import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.TextUtils
import android.text.format.DateFormat
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsetsController
import android.view.animation.AccelerateDecelerateInterpolator
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.util.Date

/**
 * Presentation-only snapshot mirrored from existing MainActivity state and
 * status TextViews without modifying any backend runtime logic.
 */
data class SwitchHomeState(
    val packageSelected: Boolean,
    val prodKeysSelected: Boolean,
    val titleKeysSelected: Boolean,
    val customTurnipName: String,
    val nativeLoaded: Boolean,
    val sessionActive: Boolean,
    val packageSummary: String,
    val prodKeysSummary: String,
    val titleKeysSummary: String,
    val turnipSummary: String,
    val sessionSummary: String,
    val consoleSummary: String,
    val deviceSummary: String,
    val appVersion: String,
)

data class SwitchHomeActions(
    val onLaunchTitleInRustShell: () -> Unit,
    val onSelectPackage: () -> Unit,
    val onOpenRustShellBringUp: () -> Unit,
    val onSelectTurnipDriver: () -> Unit,
    val onUseSystemVulkan: () -> Unit,
    val onSelectProdKeys: () -> Unit,
    val onSelectTitleKeys: () -> Unit,
    val onStartCpuSession: () -> Unit,
    val onStopTitleSession: () -> Unit,
)

private enum class SwitchTheme(val prefLight: Boolean) {
    DARK(false),
    LIGHT(true),
}

private data class SwitchPalette(
    val background: Int,
    val tileSurface: Int,
    val emptySlotFill: Int,
    val emptySlotBorder: Int,
    val circleFill: Int,
    val circleBorder: Int,
    val circlePressed: Int,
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
) {
    companion object {
        fun forTheme(theme: SwitchTheme): SwitchPalette = when (theme) {
            SwitchTheme.DARK -> SwitchPalette(
                background = 0xFF2D2D2D.toInt(),
                tileSurface = 0xFF383838.toInt(),
                emptySlotFill = 0xFF333333.toInt(),
                emptySlotBorder = 0xFF474747.toInt(),
                circleFill = 0xFF3B3B3B.toInt(),
                circleBorder = 0xFF4C4C4C.toInt(),
                circlePressed = 0xFF4A4A4A.toInt(),
                divider = 0xFF525252.toInt(),
                textPrimary = 0xFFFFFFFF.toInt(),
                textSecondary = 0xFFA6A6A6.toInt(),
                iconTint = 0xFFF2F2F2.toInt(),
                focusLow = 0xFF009EB8.toInt(),
                focusHigh = 0xFF5CFBFF.toInt(),
                titleCyan = 0xFF47EBF5.toInt(),
                badgeReady = 0xFF28D17C.toInt(),
                badgeWarn = 0xFFF2B632.toInt(),
                badgeError = 0xFFEC5353.toInt(),
                keycapFill = 0xFFFFFFFF.toInt(),
                keycapText = 0xFF2D2D2D.toInt(),
            )
            SwitchTheme.LIGHT -> SwitchPalette(
                background = 0xFFEBEBEB.toInt(),
                tileSurface = 0xFFFFFFFF.toInt(),
                emptySlotFill = 0xFFE0E0E0.toInt(),
                emptySlotBorder = 0xFFCBCBCB.toInt(),
                circleFill = 0xFFFFFFFF.toInt(),
                circleBorder = 0xFFD0D0D0.toInt(),
                circlePressed = 0xFFF0F0F0.toInt(),
                divider = 0xFFC2C2C2.toInt(),
                textPrimary = 0xFF2D2D2D.toInt(),
                textSecondary = 0xFF666666.toInt(),
                iconTint = 0xFF2D2D2D.toInt(),
                focusLow = 0xFF0096BE.toInt(),
                focusHigh = 0xFF3BE8F7.toInt(),
                titleCyan = 0xFF0095B8.toInt(),
                badgeReady = 0xFF1AA861.toInt(),
                badgeWarn = 0xFFD49217.toInt(),
                badgeError = 0xFFD13F3F.toInt(),
                keycapFill = 0xFF2D2D2D.toInt(),
                keycapText = 0xFFFFFFFF.toInt(),
            )
        }
    }
}

private enum class TileIcon {
    LAUNCH,
    CARTRIDGE,
    RUST_SHELL,
    TURNIP,
    PROD_KEYS,
    TITLE_KEYS,
    EMPTY_SLOT,
}

private enum class CircleIcon {
    CONSOLE,
    SESSION,
    DRIVER,
    DIAGNOSTICS,
    THEME,
    INFO,
}

private class TileSpec(
    val title: String,
    val shortLabel: String,
    val icon: TileIcon,
    val accentBg: Int,
    val isEmpty: Boolean = false,
)

private class CircleSpec(
    val label: String,
    val icon: CircleIcon,
    val onClick: () -> Unit,
)

private enum class OverlayMode {
    NONE,
    CONSOLE,
    DIAGNOSTICS,
}

/**
 * Pure Canvas drawable that renders the Nintendo Switch 1 flat focus cutout
 * and multi-layered glowing animated cyan border without RenderEffect or
 * software-layer blur penalties.
 */
private class SwitchGlowFocusDrawable(
    private val density: Float,
    private val isCircle: Boolean,
    private val cornerRadiusDp: Float,
) : Drawable() {
    var active: Boolean = false
        set(value) {
            if (field != value) {
                field = value
                invalidateSelf()
            }
        }
    var pulseFraction: Float = 0f
        set(value) {
            field = value
            if (active) invalidateSelf()
        }
    var lowColor: Int = 0xFF009EB8.toInt()
    var highColor: Int = 0xFF5CFBFF.toInt()
    var gapColor: Int = 0xFF2D2D2D.toInt()

    private val evaluator = ArgbEvaluator()
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private val rect = RectF()

    private fun dp(v: Float) = v * density

    override fun draw(canvas: Canvas) {
        if (!active) return
        val coreColor = evaluator.evaluate(pulseFraction, lowColor, highColor) as Int
        val r = Color.red(coreColor)
        val g = Color.green(coreColor)
        val b = Color.blue(coreColor)
        val glowStrength = 0.7f + 0.3f * pulseFraction

        val boundsF = RectF(bounds)
        val layers = listOf(
            Triple(dp(8.5f), dp(2.2f), (34 * glowStrength).toInt()),
            Triple(dp(6.0f), dp(3.0f), (68 * glowStrength).toInt()),
            Triple(dp(4.2f), dp(3.6f), (125 * glowStrength).toInt()),
            Triple(dp(3.2f), dp(4.5f), 255),
        )

        // Draw crisp background-colored cutout slightly inside the cyan ring.
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = dp(2.4f)
        paint.color = gapColor
        drawShape(canvas, boundsF, dp(6.0f))

        for ((strokeWidth, inset, alpha) in layers) {
            paint.strokeWidth = strokeWidth
            paint.color = Color.argb(alpha.coerceIn(0, 255), r, g, b)
            drawShape(canvas, boundsF, inset)
        }
    }

    private fun drawShape(canvas: Canvas, boundsF: RectF, inset: Float) {
        rect.set(
            boundsF.left + inset,
            boundsF.top + inset,
            boundsF.right - inset,
            boundsF.bottom - inset,
        )
        if (isCircle) {
            val radius = (minOf(rect.width(), rect.height()) / 2f).coerceAtLeast(0f)
            canvas.drawCircle(rect.centerX(), rect.centerY(), radius, paint)
        } else {
            val corner = dp(cornerRadiusDp)
            canvas.drawRoundRect(rect, corner, corner, paint)
        }
    }

    override fun setAlpha(alpha: Int) {
        paint.alpha = alpha
    }

    override fun setColorFilter(colorFilter: ColorFilter?) {
        paint.colorFilter = colorFilter
    }

    @Deprecated("Deprecated in Java")
    override fun getOpacity(): Int = PixelFormat.TRANSLUCENT
}

private class SwitchIconView(
    context: Context,
    private val density: Float,
    private val drawIcon: (Canvas, Float, Float, Float, Paint) -> Unit,
) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }
    var tintColor: Int = Color.WHITE
        set(value) {
            if (field != value) {
                field = value
                invalidate()
            }
        }
    var accentColor: Int = 0xFFE60012.toInt()
        set(value) {
            if (field != value) {
                field = value
                invalidate()
            }
        }
    var fillFraction: Float = 1f
        set(value) {
            field = value.coerceIn(0f, 1f)
            invalidate()
        }
    var secondaryFlag: Boolean = false
        set(value) {
            if (field != value) {
                field = value
                invalidate()
            }
        }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        paint.color = tintColor
        paint.alpha = 255
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = 2.0f * density
        drawIcon(canvas, width.toFloat(), height.toFloat(), density, paint)
    }
}

/**
 * Nintendo Switch 1-inspired flat minimalist home menu built strictly with
 * standard Android SDK views so the project adds zero extra Gradle dependencies.
 */
class SwitchHomeView(
    private val activity: Activity,
    private val consoleRoot: View,
    private val diagnosticsRoot: View,
    private val actions: SwitchHomeActions,
    initialState: SwitchHomeState,
) : FrameLayout(activity) {
    private val density = resources.displayMetrics.density
    private fun dp(v: Int): Int = (v * density).toInt()
    private fun dpf(v: Float): Float = v * density

    private val prefs = activity.getSharedPreferences(UI_PREFS_NAME, Context.MODE_PRIVATE)
    private var theme: SwitchTheme = if (prefs.getBoolean(THEME_LIGHT_KEY, false)) {
        SwitchTheme.LIGHT
    } else {
        SwitchTheme.DARK
    }
    private var palette: SwitchPalette = SwitchPalette.forTheme(theme)
    private var state: SwitchHomeState = initialState

    private var focusInCircles: Boolean = false
    private var focusedTileIndex: Int = 0
    private var focusedCircleIndex: Int = 0
    private var overlayMode: OverlayMode = OverlayMode.NONE

    private val mainHandler = Handler(Looper.getMainLooper())
    private val statusTick = object : Runnable {
        override fun run() {
            updateClockAndBattery()
            mainHandler.postDelayed(this, 15_000L)
        }
    }

    private val glowAnimator = ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 1150L
        repeatMode = ValueAnimator.REVERSE
        repeatCount = ValueAnimator.INFINITE
        interpolator = AccelerateDecelerateInterpolator()
        addUpdateListener { animator ->
            val f = animator.animatedValue as Float
            tileGlows.getOrNull(focusedTileIndex)?.let {
                if (!focusInCircles) it.pulseFraction = f
            }
            circleGlows.getOrNull(focusedCircleIndex)?.let {
                if (focusInCircles) it.pulseFraction = f
            }
        }
    }

    private val tileSpecs = listOf(
        TileSpec("Launch NSP in Rust Shell", "PLAY", TileIcon.LAUNCH, 0xFFE60012.toInt()),
        TileSpec("NSP / XCI Package", "GAME", TileIcon.CARTRIDGE, 0xFF1F6FA8.toInt()),
        TileSpec("Rust Shell Bring-Up", "SHELL", TileIcon.RUST_SHELL, 0xFF237A6B.toInt()),
        TileSpec("Turnip Vulkan Driver", "GPU", TileIcon.TURNIP, 0xFF5D4C9E.toInt()),
        TileSpec("prod.keys (Header Key)", "KEYS", TileIcon.PROD_KEYS, 0xFFB8791A.toInt()),
        TileSpec("title.keys (Optional)", "TITLE", TileIcon.TITLE_KEYS, 0xFF5A6572.toInt()),
        TileSpec("Add Package", "", TileIcon.EMPTY_SLOT, 0, isEmpty = true),
        TileSpec("Add Package", "", TileIcon.EMPTY_SLOT, 0, isEmpty = true),
    )

    private val circleSpecs = listOf(
        CircleSpec("Test Console", CircleIcon.CONSOLE) { showOverlay(OverlayMode.CONSOLE) },
        CircleSpec("Title Session", CircleIcon.SESSION) { showSessionDialog() },
        CircleSpec("Vulkan Driver", CircleIcon.DRIVER) { showTurnipDialog() },
        CircleSpec("Diagnostics", CircleIcon.DIAGNOSTICS) { showOverlay(OverlayMode.DIAGNOSTICS) },
        CircleSpec("Light / Dark Theme", CircleIcon.THEME) { toggleTheme() },
        CircleSpec("System Info", CircleIcon.INFO) { showSystemInfoDialog() },
    )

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
        overScrollMode = View.OVER_SCROLL_ALWAYS
    }
    private val tileRow = LinearLayout(activity).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        clipChildren = false
        clipToPadding = false
    }

    private val tileWrappers = mutableListOf<FrameLayout>()
    private val tileCards = mutableListOf<FrameLayout>()
    private val tileGlows = mutableListOf<SwitchGlowFocusDrawable>()
    private val tileBadges = mutableListOf<View>()
    private val tileLabels = mutableListOf<TextView>()
    private val tileIconViews = mutableListOf<SwitchIconView>()

    private val circleRow = LinearLayout(activity).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER
        clipChildren = false
        clipToPadding = false
    }
    private val circleWrappers = mutableListOf<FrameLayout>()
    private val circleButtons = mutableListOf<FrameLayout>()
    private val circleGlows = mutableListOf<SwitchGlowFocusDrawable>()
    private val circleIconViews = mutableListOf<SwitchIconView>()

    private val dividerLine = View(activity)
    private val footerLeftText = TextView(activity)
    private val footerHintText = TextView(activity)
    private val footerKeyBadge = TextView(activity)
    private val footerNavBadge = TextView(activity)
    private val footerNavText = TextView(activity)
    private lateinit var handheldIconView: SwitchIconView

    // Persistent backend overlay keeps MainActivity's legacy Views & surfaceContainer intact.
    private val overlayContainer = FrameLayout(activity).apply { visibility = View.GONE }
    private val overlayHeader = LinearLayout(activity)
    private val overlayTitle = TextView(activity)
    private val overlayDivider = View(activity)
    private val overlayCloseBtn = FrameLayout(activity)
    private lateinit var overlayCloseIcon: SwitchIconView
    private val consoleScroll = ScrollView(activity)
    private val diagnosticsScroll = ScrollView(activity)

    private var lastTileSidePx: Int = 0

    init {
        clipChildren = false
        clipToPadding = false
        buildHomeLayout()
        buildOverlayLayout()
        applyTheme()
        updateTilesAndStatus()
        updateFocusVisuals(animateScroll = false)
        updateClockAndBattery()
    }

    private fun buildHomeLayout() {
        // 1. Minimal top status bar
        val topBar = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(28), dp(12), dp(28), dp(4))
        }
        val avatarView = SwitchIconView(activity, density) { canvas, w, h, d, p ->
            val r = minOf(w, h) / 2f - d
            p.style = Paint.Style.FILL
            p.color = 0xFFE60012.toInt()
            canvas.drawCircle(w / 2f, h / 2f, r, p)
            p.color = Color.WHITE
            val pillW = r * 0.56f
            val pillH = r * 0.96f
            val rect = RectF(w / 2f - pillW / 2f, h / 2f - pillH / 2f, w / 2f + pillW / 2f, h / 2f + pillH / 2f)
            canvas.drawRoundRect(rect, pillW / 2f, pillW / 2f, p)
            p.color = 0xFFE60012.toInt()
            canvas.drawCircle(w / 2f, h / 2f - pillH * 0.19f, pillW * 0.24f, p)
        }
        topBar.addView(avatarView, LinearLayout.LayoutParams(dp(28), dp(28)))

        val statusChip = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(12), 0, 0, 0)
        }
        statusChip.addView(topStatusDot, LinearLayout.LayoutParams(dp(7), dp(7)).apply {
            rightMargin = dp(7)
        })
        topStatusText.apply {
            textSize = 12f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            letterSpacing = 0.04f
        }
        statusChip.addView(topStatusText)
        topBar.addView(statusChip, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))

        val rightStatus = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        clockText.apply {
            textSize = 15f
            fontFeatureSettings = "tnum"
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            setPadding(0, 0, dp(14), 0)
        }
        rightStatus.addView(clockText)

        wifiIconView = SwitchIconView(activity, density) { canvas, w, h, d, p ->
            val cx = w / 2f
            val cy = h * 0.72f
            p.style = Paint.Style.STROKE
            p.strokeWidth = 1.9f * d
            val alpha = if (p.alpha == 0) 0 else if (wifiIconView.secondaryFlag) 255 else 95
            p.alpha = alpha
            val r1 = w * 0.22f
            val r2 = w * 0.42f
            canvas.drawArc(RectF(cx - r2, cy - r2, cx + r2, cy + r2), -135f, 90f, false, p)
            canvas.drawArc(RectF(cx - r1, cy - r1, cx + r1, cy + r1), -135f, 90f, false, p)
            p.style = Paint.Style.FILL
            canvas.drawCircle(cx, cy + d * 0.6f, 1.5f * d, p)
        }
        rightStatus.addView(wifiIconView, LinearLayout.LayoutParams(dp(20), dp(16)).apply {
            rightMargin = dp(12)
        })

        batteryText.apply {
            textSize = 12f
            fontFeatureSettings = "tnum"
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            setPadding(0, 0, dp(5), 0)
        }
        rightStatus.addView(batteryText)

        batteryIconView = SwitchIconView(activity, density) { canvas, w, h, d, p ->
            val bodyRight = w - d * 3.0f
            val body = RectF(d * 1.0f, d * 1.6f, bodyRight, h - d * 1.6f)
            p.style = Paint.Style.STROKE
            p.strokeWidth = 1.5f * d
            canvas.drawRoundRect(body, d * 2f, d * 2f, p)
            p.style = Paint.Style.FILL
            val cap = RectF(bodyRight + d * 0.7f, h * 0.34f, w - d * 0.4f, h * 0.66f)
            canvas.drawRoundRect(cap, d, d, p)
            val pad = d * 2.4f
            val fillMax = (body.width() - pad * 2f).coerceAtLeast(0f)
            val fillRight = body.left + pad + fillMax * batteryIconView.fillFraction
            if (batteryIconView.fillFraction <= 0.2f && !batteryIconView.secondaryFlag) {
                p.color = palette.badgeError
            } else if (batteryIconView.secondaryFlag) {
                p.color = palette.badgeReady
            }
            canvas.drawRoundRect(
                RectF(body.left + pad, body.top + pad, fillRight, body.bottom - pad),
                d * 0.8f,
                d * 0.8f,
                p,
            )
        }
        rightStatus.addView(batteryIconView, LinearLayout.LayoutParams(dp(25), dp(14)).apply {
            rightMargin = dp(14)
        })

        themePill.apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            setPadding(dp(10), dp(4), dp(10), dp(4))
            isClickable = true
            isFocusable = false
            setOnClickListener { toggleTheme() }
        }
        themePillText.apply {
            textSize = 11f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            letterSpacing = 0.05f
        }
        themePill.addView(themePillText)
        rightStatus.addView(themePill)

        topBar.addView(rightStatus)
        homeContainer.addView(
            topBar,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(48)),
        )

        // 2. Active tile title + 1-line live status subtitle floating above the row
        val titleRow = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.BOTTOM
            setPadding(dp(38), dp(2), dp(38), dp(2))
        }
        activeTitleText.apply {
            textSize = 18f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        activeSubtitleText.apply {
            textSize = 12f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.END
            setPadding(dp(16), 0, 0, dp(2))
        }
        titleRow.addView(activeTitleText, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        titleRow.addView(activeSubtitleText, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        homeContainer.addView(
            titleRow,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(32)),
        )

        // 3. Horizontal scrollable row of large square tiles
        tileRow.setPadding(dp(32), dp(8), dp(32), dp(8))
        tileSpecs.forEachIndexed { index, spec ->
            val glow = SwitchGlowFocusDrawable(density, isCircle = false, cornerRadiusDp = 6f)
            val wrapper = FrameLayout(activity).apply {
                background = glow
                clipChildren = false
                clipToPadding = false
                isClickable = true
                isFocusable = false
                setPadding(dp(8), dp(8), dp(8), dp(8))
                setOnClickListener { onTileTapped(index) }
            }
            val card = FrameLayout(activity).apply {
                clipChildren = true
                clipToOutline = true
            }

            val iconView = SwitchIconView(activity, density) { canvas, w, h, d, p ->
                drawTileIcon(canvas, w, h, d, p, spec.icon)
            }
            val iconSize = if (spec.isEmpty) dp(34) else dp(56)
            card.addView(
                iconView,
                LayoutParams(iconSize, iconSize, Gravity.CENTER).apply {
                    if (!spec.isEmpty) bottomMargin = dp(10)
                },
            )

            val shortLabel = TextView(activity).apply {
                text = spec.shortLabel
                textSize = 11f
                typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
                letterSpacing = 0.09f
                gravity = Gravity.CENTER
                visibility = if (spec.isEmpty) View.GONE else View.VISIBLE
            }
            card.addView(
                shortLabel,
                LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply {
                    bottomMargin = dp(14)
                },
            )

            val badge = View(activity).apply { visibility = View.GONE }
            card.addView(
                badge,
                LayoutParams(dp(11), dp(11), Gravity.TOP or Gravity.END).apply {
                    topMargin = dp(10)
                    rightMargin = dp(10)
                },
            )

            wrapper.addView(card, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            tileRow.addView(
                wrapper,
                LinearLayout.LayoutParams(dp(172), dp(172)).apply {
                    if (index > 0) leftMargin = dp(6)
                },
            )

            tileWrappers.add(wrapper)
            tileCards.add(card)
            tileGlows.add(glow)
            tileBadges.add(badge)
            tileLabels.add(shortLabel)
            tileIconViews.add(iconView)
        }
        tileScrollView.addView(tileRow, LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT))
        homeContainer.addView(
            tileScrollView,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f),
        )

        // 4. Bottom row of circular icon buttons
        circleRow.setPadding(dp(24), dp(2), dp(24), dp(8))
        circleSpecs.forEachIndexed { index, spec ->
            val glow = SwitchGlowFocusDrawable(density, isCircle = true, cornerRadiusDp = 0f)
            val wrapper = FrameLayout(activity).apply {
                background = glow
                contentDescription = spec.label
                clipChildren = false
                clipToPadding = false
                isClickable = true
                isFocusable = false
                setPadding(dp(7), dp(7), dp(7), dp(7))
                setOnClickListener {
                    focusInCircles = true
                    focusedCircleIndex = index
                    updateFocusVisuals(animateScroll = false)
                    spec.onClick()
                }
            }
            val button = FrameLayout(activity)
            val iconView = SwitchIconView(activity, density) { canvas, w, h, d, p ->
                drawCircleIcon(canvas, w, h, d, p, spec.icon)
            }
            button.addView(iconView, LayoutParams(dp(22), dp(22), Gravity.CENTER))
            wrapper.addView(button, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            circleRow.addView(
                wrapper,
                LinearLayout.LayoutParams(dp(58), dp(58)).apply {
                    if (index > 0) leftMargin = dp(8)
                },
            )

            circleWrappers.add(wrapper)
            circleButtons.add(button)
            circleGlows.add(glow)
            circleIconViews.add(iconView)
        }
        homeContainer.addView(
            circleRow,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(68)),
        )

        // 5. Thin horizontal divider line directly below the circular icon buttons
        homeContainer.addView(
            dividerLine,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(1).coerceAtLeast(1)).apply {
                leftMargin = dp(24)
                rightMargin = dp(24)
            },
        )

        // 6. Minimal Switch 1 footer bar
        val footer = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(28), 0, dp(28), 0)
        }
        handheldIconView = SwitchIconView(activity, density) { canvas, w, h, d, p ->
            p.style = Paint.Style.STROKE
            p.strokeWidth = 1.6f * d
            val body = RectF(d * 1.5f, h * 0.25f, w - d * 1.5f, h * 0.75f)
            canvas.drawRoundRect(body, d * 3f, d * 3f, p)
            canvas.drawLine(body.left + d * 4.5f, body.top, body.left + d * 4.5f, body.bottom, p)
            canvas.drawLine(body.right - d * 4.5f, body.top, body.right - d * 4.5f, body.bottom, p)
        }
        footer.addView(handheldIconView, LinearLayout.LayoutParams(dp(24), dp(20)).apply {
            rightMargin = dp(8)
        })
        footerLeftText.apply {
            textSize = 11f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            letterSpacing = 0.03f
        }
        footer.addView(footerLeftText, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))

        footerNavBadge.apply {
            text = "+"
            textSize = 11f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            gravity = Gravity.CENTER
        }
        footer.addView(footerNavBadge, LinearLayout.LayoutParams(dp(18), dp(18)).apply {
            rightMargin = dp(5)
        })
        footerNavText.apply {
            text = "Theme"
            textSize = 12f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            setPadding(0, 0, dp(16), 0)
            isClickable = true
            setOnClickListener { toggleTheme() }
        }
        footer.addView(footerNavText)

        footerKeyBadge.apply {
            text = "A"
            textSize = 11f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            gravity = Gravity.CENTER
        }
        footer.addView(footerKeyBadge, LinearLayout.LayoutParams(dp(18), dp(18)).apply {
            rightMargin = dp(6)
        })
        footerHintText.apply {
            text = "Open"
            textSize = 12f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
        }
        footer.addView(footerHintText)
        homeContainer.addView(
            footer,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(34)),
        )

        addView(homeContainer, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
    }

    private fun buildOverlayLayout() {
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
        }
        overlayHeader.apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(28), dp(10), dp(24), dp(10))
        }
        overlayTitle.apply {
            textSize = 18f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
        }
        overlayHeader.addView(overlayTitle, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))

        overlayCloseBtn.apply {
            isClickable = true
            isFocusable = false
            contentDescription = "Back to Home Menu"
            setOnClickListener { hideOverlay() }
        }
        overlayCloseIcon = SwitchIconView(activity, density) { canvas, w, h, d, p ->
            p.style = Paint.Style.STROKE
            p.strokeWidth = 2.0f * d
            val inset = w * 0.28f
            canvas.drawLine(inset, inset, w - inset, h - inset, p)
            canvas.drawLine(w - inset, inset, inset, h - inset, p)
        }
        overlayCloseBtn.addView(overlayCloseIcon, LayoutParams(dp(22), dp(22), Gravity.CENTER))
        overlayHeader.addView(overlayCloseBtn, LinearLayout.LayoutParams(dp(40), dp(40)))
        column.addView(overlayHeader, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(56)))
        column.addView(overlayDivider, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(1).coerceAtLeast(1)))

        val contentHost = FrameLayout(activity)
        // Legacy backend views keep light text on a dark card surface so they stay readable
        // regardless of whether the Switch home menu is in Dark or Light mode.
        consoleScroll.setBackgroundColor(0xFF14181F.toInt())
        diagnosticsScroll.setBackgroundColor(0xFF14181F.toInt())
        (consoleRoot.parent as? ViewGroup)?.removeView(consoleRoot)
        (diagnosticsRoot.parent as? ViewGroup)?.removeView(diagnosticsRoot)
        consoleScroll.addView(consoleRoot)
        diagnosticsScroll.addView(diagnosticsRoot)
        contentHost.addView(consoleScroll, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        contentHost.addView(diagnosticsScroll, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        column.addView(contentHost, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        overlayContainer.addView(column, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        addView(overlayContainer, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        // Size the square tiles generously for the landscape viewport without clipping the glow.
        val availH = tileScrollView.height - dp(20)
        if (availH > 0) {
            val side = availH.coerceIn(dp(128), dp(212))
            if (side != lastTileSidePx) {
                lastTileSidePx = side
                tileRow.post {
                    tileWrappers.forEachIndexed { index, wrapper ->
                        val lp = wrapper.layoutParams as LinearLayout.LayoutParams
                        lp.width = side
                        lp.height = side
                        if (index > 0) lp.leftMargin = dp(6)
                        wrapper.layoutParams = lp
                    }
                }
            }
        }
    }

    fun updateState(newState: SwitchHomeState) {
        state = newState
        updateTilesAndStatus()
        updateActiveHeader()
    }

    fun startAnimations() {
        mainHandler.removeCallbacks(statusTick)
        mainHandler.post(statusTick)
        if (!glowAnimator.isRunning) {
            glowAnimator.start()
        }
    }

    fun stopAnimations() {
        mainHandler.removeCallbacks(statusTick)
        glowAnimator.cancel()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        applySystemBarAppearance()
        startAnimations()
    }

    override fun onDetachedFromWindow() {
        stopAnimations()
        super.onDetachedFromWindow()
    }

    fun handleKeyEvent(event: KeyEvent): Boolean {
        if (overlayMode != OverlayMode.NONE) {
            if (event.keyCode == KeyEvent.KEYCODE_BACK) {
                if (event.action == KeyEvent.ACTION_UP) {
                    hideOverlay()
                }
                return true
            }
            return false
        }
        if (event.action != KeyEvent.ACTION_DOWN) return false
        return when (event.keyCode) {
            KeyEvent.KEYCODE_DPAD_RIGHT -> {
                if (!focusInCircles && focusedTileIndex < tileSpecs.lastIndex) {
                    focusedTileIndex++
                    updateFocusVisuals(animateScroll = true)
                } else if (focusInCircles && focusedCircleIndex < circleSpecs.lastIndex) {
                    focusedCircleIndex++
                    updateFocusVisuals(animateScroll = false)
                }
                true
            }
            KeyEvent.KEYCODE_DPAD_LEFT -> {
                if (!focusInCircles && focusedTileIndex > 0) {
                    focusedTileIndex--
                    updateFocusVisuals(animateScroll = true)
                } else if (focusInCircles && focusedCircleIndex > 0) {
                    focusedCircleIndex--
                    updateFocusVisuals(animateScroll = false)
                }
                true
            }
            KeyEvent.KEYCODE_DPAD_DOWN -> {
                if (!focusInCircles) {
                    focusInCircles = true
                    updateFocusVisuals(animateScroll = false)
                }
                true
            }
            KeyEvent.KEYCODE_DPAD_UP -> {
                if (focusInCircles) {
                    focusInCircles = false
                    updateFocusVisuals(animateScroll = true)
                }
                true
            }
            KeyEvent.KEYCODE_BUTTON_A, KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER -> {
                if (focusInCircles) {
                    circleSpecs[focusedCircleIndex].onClick()
                } else {
                    activateTile(focusedTileIndex)
                }
                true
            }
            KeyEvent.KEYCODE_BUTTON_X, KeyEvent.KEYCODE_BUTTON_Y -> {
                toggleTheme()
                true
            }
            else -> false
        }
    }

    private fun onTileTapped(index: Int) {
        if (!focusInCircles && focusedTileIndex == index) {
            activateTile(index)
        } else {
            focusInCircles = false
            focusedTileIndex = index
            updateFocusVisuals(animateScroll = true)
        }
    }

    private fun activateTile(index: Int) {
        when (tileSpecs[index].icon) {
            TileIcon.LAUNCH -> actions.onLaunchTitleInRustShell()
            TileIcon.CARTRIDGE, TileIcon.EMPTY_SLOT -> actions.onSelectPackage()
            TileIcon.RUST_SHELL -> actions.onOpenRustShellBringUp()
            TileIcon.TURNIP -> showTurnipDialog()
            TileIcon.PROD_KEYS -> actions.onSelectProdKeys()
            TileIcon.TITLE_KEYS -> actions.onSelectTitleKeys()
        }
    }

    private fun showOverlay(mode: OverlayMode) {
        overlayMode = mode
        consoleScroll.visibility = if (mode == OverlayMode.CONSOLE) View.VISIBLE else View.GONE
        diagnosticsScroll.visibility = if (mode == OverlayMode.DIAGNOSTICS) View.VISIBLE else View.GONE
        overlayTitle.text = if (mode == OverlayMode.CONSOLE) "Test Console" else "Full Device Diagnostics"
        overlayContainer.visibility = View.VISIBLE
        homeContainer.visibility = View.INVISIBLE
    }

    private fun hideOverlay() {
        overlayMode = OverlayMode.NONE
        overlayContainer.visibility = View.GONE
        homeContainer.visibility = View.VISIBLE
        updateFocusVisuals(animateScroll = false)
    }

    private fun toggleTheme() {
        theme = if (theme == SwitchTheme.DARK) SwitchTheme.LIGHT else SwitchTheme.DARK
        palette = SwitchPalette.forTheme(theme)
        prefs.edit().putBoolean(THEME_LIGHT_KEY, theme.prefLight).apply()
        applyTheme()
        updateTilesAndStatus()
        updateFocusVisuals(animateScroll = false)
        updateClockAndBattery()
    }

    private fun applyTheme() {
        setBackgroundColor(palette.background)
        homeContainer.setBackgroundColor(palette.background)
        topStatusText.setTextColor(palette.textSecondary)
        clockText.setTextColor(palette.textPrimary)
        batteryText.setTextColor(palette.textPrimary)
        wifiIconView.tintColor = palette.iconTint
        batteryIconView.tintColor = palette.iconTint
        handheldIconView.tintColor = palette.textSecondary

        themePill.background = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dpf(12f)
            setColor(palette.circleFill)
            setStroke(dp(1).coerceAtLeast(1), palette.circleBorder)
        }
        themePillText.text = if (theme == SwitchTheme.DARK) "DARK" else "LIGHT"
        themePillText.setTextColor(palette.textSecondary)

        activeTitleText.setTextColor(palette.titleCyan)
        activeSubtitleText.setTextColor(palette.textSecondary)
        dividerLine.setBackgroundColor(palette.divider)

        footerLeftText.setTextColor(palette.textSecondary)
        footerHintText.setTextColor(palette.textPrimary)
        footerNavText.setTextColor(palette.textPrimary)
        val badgeBg = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(palette.keycapFill)
        }
        footerKeyBadge.background = badgeBg
        footerKeyBadge.setTextColor(palette.keycapText)
        footerNavBadge.background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(palette.keycapFill)
        }
        footerNavBadge.setTextColor(palette.keycapText)

        tileSpecs.forEachIndexed { index, spec ->
            tileCards[index].background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = dpf(4f)
                if (spec.isEmpty) {
                    setColor(palette.emptySlotFill)
                    setStroke(dp(1).coerceAtLeast(1), palette.emptySlotBorder)
                } else {
                    setColor(spec.accentBg)
                }
            }
            tileIconViews[index].tintColor = if (spec.isEmpty) palette.emptySlotBorder else 0xFFFFFFFF.toInt()
            tileLabels[index].setTextColor(0xE6FFFFFF.toInt())
            tileGlows[index].apply {
                lowColor = palette.focusLow
                highColor = palette.focusHigh
                gapColor = palette.background
            }
        }

        circleSpecs.forEachIndexed { index, _ ->
            circleButtons[index].background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(palette.circleFill)
                setStroke(dp(1).coerceAtLeast(1), palette.circleBorder)
            }
            circleIconViews[index].tintColor = palette.iconTint
            circleGlows[index].apply {
                lowColor = palette.focusLow
                highColor = palette.focusHigh
                gapColor = palette.background
            }
        }

        overlayContainer.setBackgroundColor(palette.background)
        overlayHeader.setBackgroundColor(palette.background)
        overlayTitle.setTextColor(palette.titleCyan)
        overlayDivider.setBackgroundColor(palette.divider)
        overlayCloseBtn.background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(palette.circleFill)
            setStroke(dp(1).coerceAtLeast(1), palette.circleBorder)
        }
        overlayCloseIcon.tintColor = palette.iconTint

        applySystemBarAppearance()
    }

    @Suppress("DEPRECATION")
    private fun applySystemBarAppearance() {
        // Accessing window.insetsController before setContentView() crashes with
        // NullPointerException on Android 11–17 (DecorView is not attached yet).
        // onAttachedToWindow() invokes this immediately once attached.
        if (!isAttachedToWindow || activity.isFinishing || activity.isDestroyed) return
        val window = activity.window ?: return
        runCatching {
            window.statusBarColor = palette.background
            window.navigationBarColor = palette.background
            val lightBars = theme == SwitchTheme.LIGHT
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                window.insetsController?.setSystemBarsAppearance(
                    if (lightBars) {
                        WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                            WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
                    } else {
                        0
                    },
                    WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                        WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
                )
            } else {
                var flags = window.decorView.systemUiVisibility
                flags = if (lightBars) {
                    flags or View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
                } else {
                    flags and View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR.inv() and View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR.inv()
                }
                window.decorView.systemUiVisibility = flags
            }
        }
    }

    private fun updateTilesAndStatus() {
        val dotColor = when {
            !state.nativeLoaded -> palette.badgeError
            state.sessionActive -> palette.titleCyan
            state.packageSelected && state.prodKeysSelected -> palette.badgeReady
            else -> palette.badgeWarn
        }
        topStatusDot.background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(dotColor)
        }
        topStatusText.text = when {
            !state.nativeLoaded -> "RUNTIME BLOCKED"
            state.sessionActive -> "SESSION ACTIVE"
            state.customTurnipName.isNotBlank() -> "TURNIP READY"
            state.packageSelected && state.prodKeysSelected -> "READY TO LAUNCH"
            else -> "PEANUTS ATMOSPHERE"
        }
        footerLeftText.text = if (state.customTurnipName.isNotBlank()) {
            "Turnip · ${state.customTurnipName}"
        } else {
            "System Vulkan"
        }

        tileSpecs.forEachIndexed { index, spec ->
            val badgeColor: Int? = when (spec.icon) {
                TileIcon.LAUNCH -> when {
                    state.sessionActive -> palette.titleCyan
                    state.packageSelected && state.prodKeysSelected -> palette.badgeReady
                    else -> null
                }
                TileIcon.CARTRIDGE -> if (state.packageSelected) palette.badgeReady else null
                TileIcon.RUST_SHELL -> if (state.nativeLoaded) palette.badgeReady else palette.badgeError
                TileIcon.TURNIP -> if (state.customTurnipName.isNotBlank()) palette.titleCyan else null
                TileIcon.PROD_KEYS -> if (state.prodKeysSelected) palette.badgeReady else null
                TileIcon.TITLE_KEYS -> if (state.titleKeysSelected) palette.badgeReady else null
                TileIcon.EMPTY_SLOT -> null
            }
            val badge = tileBadges[index]
            if (badgeColor != null) {
                badge.visibility = View.VISIBLE
                badge.background = GradientDrawable().apply {
                    shape = GradientDrawable.OVAL
                    setColor(badgeColor)
                    setStroke(dp(1), 0x80000000.toInt())
                }
            } else {
                badge.visibility = View.GONE
            }
        }
    }

    private fun updateFocusVisuals(animateScroll: Boolean) {
        tileWrappers.forEachIndexed { index, wrapper ->
            val active = !focusInCircles && index == focusedTileIndex
            tileGlows[index].active = active
            val targetScale = if (active) 1.035f else 1.0f
            wrapper.animate().scaleX(targetScale).scaleY(targetScale).setDuration(120L).start()
            if (active && animateScroll) {
                tileScrollView.post {
                    val scrollLeft = (wrapper.left - dp(44)).coerceAtLeast(0)
                    val scrollRight = wrapper.right + dp(44)
                    val viewLeft = tileScrollView.scrollX
                    val viewRight = viewLeft + tileScrollView.width
                    if (wrapper.left - dp(24) < viewLeft) {
                        tileScrollView.smoothScrollTo(scrollLeft, 0)
                    } else if (scrollRight > viewRight && tileScrollView.width > 0) {
                        tileScrollView.smoothScrollTo(scrollRight - tileScrollView.width, 0)
                    }
                }
            }
        }

        circleWrappers.forEachIndexed { index, wrapper ->
            val active = focusInCircles && index == focusedCircleIndex
            circleGlows[index].active = active
            val targetScale = if (active) 1.07f else 1.0f
            wrapper.animate().scaleX(targetScale).scaleY(targetScale).setDuration(120L).start()
        }

        updateActiveHeader()
    }

    private fun updateActiveHeader() {
        if (focusInCircles) {
            val spec = circleSpecs[focusedCircleIndex]
            activeTitleText.text = spec.label
            activeSubtitleText.text = when (spec.icon) {
                CircleIcon.CONSOLE -> state.consoleSummary
                CircleIcon.SESSION -> state.sessionSummary
                CircleIcon.DRIVER -> state.turnipSummary
                CircleIcon.DIAGNOSTICS -> "Automated suite & device checks"
                CircleIcon.THEME -> if (theme == SwitchTheme.DARK) "Dark (#2D2D2D)" else "Light (#EBEBEB)"
                CircleIcon.INFO -> state.appVersion
            }
            footerHintText.text = "Select"
        } else {
            val spec = tileSpecs[focusedTileIndex]
            activeTitleText.text = spec.title
            activeSubtitleText.text = when (spec.icon) {
                TileIcon.LAUNCH -> if (state.packageSelected && state.prodKeysSelected) {
                    state.sessionSummary
                } else {
                    "Select NSP package & prod.keys first"
                }
                TileIcon.CARTRIDGE, TileIcon.EMPTY_SLOT -> state.packageSummary
                TileIcon.RUST_SHELL -> if (state.nativeLoaded) {
                    "Vulkan + AAudio NativeActivity bring-up"
                } else {
                    "Native runtime unavailable"
                }
                TileIcon.TURNIP -> state.turnipSummary
                TileIcon.PROD_KEYS -> state.prodKeysSummary
                TileIcon.TITLE_KEYS -> state.titleKeysSummary
            }
            footerHintText.text = "Tap again to open"
        }
    }

    private fun updateClockAndBattery() {
        clockText.text = DateFormat.getTimeFormat(activity).format(Date())
        val batteryIntent = runCatching {
            activity.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        }.getOrNull()
        val level = batteryIntent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = batteryIntent?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
        val status = batteryIntent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val charging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
            status == BatteryManager.BATTERY_STATUS_FULL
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
        val wifiOn = runCatching {
            Settings.Global.getInt(activity.contentResolver, Settings.Global.WIFI_ON, 0) != 0
        }.getOrDefault(false)
        wifiIconView.secondaryFlag = wifiOn
        wifiIconView.invalidate()
    }

    private fun dialogStyle(): Int = if (theme == SwitchTheme.LIGHT) {
        android.R.style.Theme_Material_Light_Dialog_Alert
    } else {
        android.R.style.Theme_Material_Dialog_Alert
    }

    private fun showTurnipDialog() {
        val message = buildString {
            append(state.turnipSummary)
            if (state.customTurnipName.isNotBlank()) {
                append("\n\nActive library: ")
                append(state.customTurnipName)
            }
        }
        AlertDialog.Builder(activity, dialogStyle())
            .setTitle("Turnip Vulkan Driver")
            .setMessage(message)
            .setPositiveButton("Select .zip / .so") { _, _ -> actions.onSelectTurnipDriver() }
            .setNeutralButton("Use System Vulkan") { _, _ -> actions.onUseSystemVulkan() }
            .setNegativeButton("Close", null)
            .show()
    }

    private fun showSessionDialog() {
        val builder = AlertDialog.Builder(activity, dialogStyle())
            .setTitle("Title Session")
            .setMessage(state.sessionSummary)
            .setNegativeButton("Close", null)
        if (state.sessionActive) {
            builder.setPositiveButton("Stop & Release") { _, _ -> actions.onStopTitleSession() }
        } else {
            builder.setPositiveButton("Launch Rust Shell") { _, _ -> actions.onLaunchTitleInRustShell() }
            builder.setNeutralButton("Start CPU Session") { _, _ -> actions.onStartCpuSession() }
        }
        builder.show()
    }

    private fun showSystemInfoDialog() {
        AlertDialog.Builder(activity, dialogStyle())
            .setTitle("System Info")
            .setMessage("${state.appVersion}\n\n${state.deviceSummary}")
            .setPositiveButton("Close", null)
            .show()
    }

    private fun drawTileIcon(canvas: Canvas, w: Float, h: Float, d: Float, p: Paint, icon: TileIcon) {
        val cx = w / 2f
        val cy = h / 2f
        p.strokeWidth = 2.6f * d
        when (icon) {
            TileIcon.LAUNCH -> {
                p.style = Paint.Style.FILL
                val path = Path().apply {
                    moveTo(w * 0.32f, h * 0.22f)
                    lineTo(w * 0.78f, cy)
                    lineTo(w * 0.32f, h * 0.78f)
                    close()
                }
                canvas.drawPath(path, p)
            }
            TileIcon.CARTRIDGE -> {
                p.style = Paint.Style.STROKE
                val body = Path().apply {
                    moveTo(w * 0.25f, h * 0.16f)
                    lineTo(w * 0.72f, h * 0.16f)
                    lineTo(w * 0.80f, h * 0.25f)
                    lineTo(w * 0.80f, h * 0.84f)
                    lineTo(w * 0.20f, h * 0.84f)
                    lineTo(w * 0.20f, h * 0.16f)
                    close()
                }
                canvas.drawPath(body, p)
                canvas.drawRect(RectF(w * 0.30f, h * 0.30f, w * 0.70f, h * 0.62f), p)
            }
            TileIcon.RUST_SHELL -> {
                p.style = Paint.Style.STROKE
                val tri = Path().apply {
                    moveTo(cx, h * 0.16f)
                    lineTo(w * 0.84f, h * 0.80f)
                    lineTo(w * 0.16f, h * 0.80f)
                    close()
                }
                canvas.drawPath(tri, p)
                p.style = Paint.Style.FILL
                canvas.drawCircle(cx, h * 0.59f, 5.2f * d, p)
            }
            TileIcon.TURNIP -> {
                p.style = Paint.Style.STROKE
                val chip = RectF(w * 0.24f, h * 0.24f, w * 0.76f, h * 0.76f)
                canvas.drawRoundRect(chip, 5f * d, 5f * d, p)
                canvas.drawRect(RectF(w * 0.38f, h * 0.38f, w * 0.62f, h * 0.62f), p)
                for (t in listOf(0.36f, 0.50f, 0.64f)) {
                    canvas.drawLine(w * t, h * 0.13f, w * t, chip.top, p)
                    canvas.drawLine(w * t, chip.bottom, w * t, h * 0.87f, p)
                    canvas.drawLine(w * 0.13f, h * t, chip.left, h * t, p)
                    canvas.drawLine(chip.right, h * t, w * 0.87f, h * t, p)
                }
            }
            TileIcon.PROD_KEYS -> {
                p.style = Paint.Style.STROKE
                canvas.drawCircle(w * 0.34f, cy, w * 0.18f, p)
                canvas.drawLine(w * 0.52f, cy, w * 0.86f, cy, p)
                canvas.drawLine(w * 0.72f, cy, w * 0.72f, cy + h * 0.16f, p)
                canvas.drawLine(w * 0.84f, cy, w * 0.84f, cy + h * 0.13f, p)
            }
            TileIcon.TITLE_KEYS -> {
                p.style = Paint.Style.STROKE
                val card = RectF(w * 0.14f, h * 0.28f, w * 0.86f, h * 0.72f)
                canvas.drawRoundRect(card, 4f * d, 4f * d, p)
                canvas.drawCircle(w * 0.36f, cy, 4.5f * d, p)
                canvas.drawLine(w * 0.48f, cy, w * 0.74f, cy, p)
            }
            TileIcon.EMPTY_SLOT -> {
                p.style = Paint.Style.STROKE
                p.strokeWidth = 2.0f * d
                canvas.drawLine(cx - w * 0.24f, cy, cx + w * 0.24f, cy, p)
                canvas.drawLine(cx, cy - h * 0.24f, cx, cy + h * 0.24f, p)
            }
        }
    }

    private fun drawCircleIcon(canvas: Canvas, w: Float, h: Float, d: Float, p: Paint, icon: CircleIcon) {
        val cx = w / 2f
        val cy = h / 2f
        p.strokeWidth = 1.8f * d
        p.style = Paint.Style.STROKE
        when (icon) {
            CircleIcon.CONSOLE -> {
                val rect = RectF(w * 0.12f, h * 0.18f, w * 0.88f, h * 0.82f)
                canvas.drawRoundRect(rect, 2.5f * d, 2.5f * d, p)
                canvas.drawLine(w * 0.26f, h * 0.40f, w * 0.42f, h * 0.50f, p)
                canvas.drawLine(w * 0.42f, h * 0.50f, w * 0.26f, h * 0.60f, p)
                canvas.drawLine(w * 0.50f, h * 0.60f, w * 0.72f, h * 0.60f, p)
            }
            CircleIcon.SESSION -> {
                canvas.drawCircle(cx, cy, w * 0.36f, p)
                p.style = Paint.Style.FILL
                val path = Path().apply {
                    moveTo(w * 0.42f, h * 0.32f)
                    lineTo(w * 0.68f, cy)
                    lineTo(w * 0.42f, h * 0.68f)
                    close()
                }
                canvas.drawPath(path, p)
            }
            CircleIcon.DRIVER -> {
                for (y in listOf(0.28f, 0.50f, 0.72f)) {
                    canvas.drawLine(w * 0.14f, h * y, w * 0.86f, h * y, p)
                }
                p.style = Paint.Style.FILL
                canvas.drawCircle(w * 0.34f, h * 0.28f, 2.5f * d, p)
                canvas.drawCircle(w * 0.66f, h * 0.50f, 2.5f * d, p)
                canvas.drawCircle(w * 0.42f, h * 0.72f, 2.5f * d, p)
            }
            CircleIcon.DIAGNOSTICS -> {
                val path = Path().apply {
                    moveTo(w * 0.10f, cy)
                    lineTo(w * 0.30f, cy)
                    lineTo(w * 0.42f, h * 0.22f)
                    lineTo(w * 0.58f, h * 0.78f)
                    lineTo(w * 0.70f, cy)
                    lineTo(w * 0.90f, cy)
                }
                canvas.drawPath(path, p)
            }
            CircleIcon.THEME -> {
                val r = w * 0.34f
                canvas.drawCircle(cx, cy, r, p)
                p.style = Paint.Style.FILL
                canvas.drawArc(RectF(cx - r, cy - r, cx + r, cy + r), 90f, 180f, true, p)
            }
            CircleIcon.INFO -> {
                canvas.drawCircle(cx, cy, w * 0.36f, p)
                p.style = Paint.Style.FILL
                canvas.drawCircle(cx, h * 0.31f, 1.5f * d, p)
                p.style = Paint.Style.STROKE
                canvas.drawLine(cx, h * 0.44f, cx, h * 0.70f, p)
            }
        }
    }

    companion object {
        private const val UI_PREFS_NAME = "peanuts.switch-ui"
        private const val THEME_LIGHT_KEY = "theme_light"
    }
}
