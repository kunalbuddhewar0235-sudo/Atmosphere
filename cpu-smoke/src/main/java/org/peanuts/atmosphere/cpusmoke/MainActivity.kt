package org.peanuts.atmosphere.cpusmoke

import android.app.Activity
import android.os.Bundle
import android.graphics.Typeface
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

class MainActivity : Activity() {
    private lateinit var resultView: TextView
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val density = resources.displayMetrics.density
        fun dp(value: Int) = (value * density).toInt()
        fun label(value: String, size: Float, bold: Boolean = false) =
            TextView(this).apply {
                text = value
                textSize = size
                setTextColor(0xFFECEFF4.toInt())
                if (bold) setTypeface(typeface, Typeface.BOLD)
                setPadding(dp(8), dp(8), dp(8), dp(8))
            }
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(24), dp(18), dp(24), dp(18))
            setBackgroundColor(0xFF101318.toInt())
        }
        root.addView(label("PEANUTS ATMOSPHERE · PHASE 0.57F", 22f, true))
        root.addView(label("On-device AArch64 guest execution diagnostic", 15f))
        root.addView(label("This isolated test app runs the pinned Dynarmic JIT on this Android ARM64 device. It does not launch Switch firmware or connect to the Vulkan renderer.", 13f))
        resultView = label("Running device tests…", 14f)
        root.addView(resultView)
        root.addView(Button(this).apply {
            text = "RUN TESTS AGAIN"
            setOnClickListener { runTests() }
        })
        root.addView(label("Coverage: guest arithmetic/store/SVC, register save/restore, executable-code cache invalidation, execute permission fault, and unmapped load/store faults.", 13f))
        setContentView(ScrollView(this).apply { addView(root) })
        runTests()
    }
    private fun runTests() {
        resultView.text = "Running Dynarmic on " + android.os.Build.HARDWARE + "…"
        Thread {
            val report = try {
                NativeCpuSmoke.runAll()
            } catch (error: Throwable) {
                "DEVICE TEST HARNESS ERROR: " + error.javaClass.simpleName + ": " + error.message
            }
            runOnUiThread { resultView.text = report }
        }.start()
    }
}
private object NativeCpuSmoke {
    init { System.loadLibrary("peanuts_cpu_smoke") }
    external fun runAll(): String
}
