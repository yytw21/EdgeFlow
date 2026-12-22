package com.edgeflow.app.ui

import android.content.Context
import android.graphics.Color
import android.graphics.Rect
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import com.edgeflow.app.transport.EdgeFlowClient

/**
 * Auto-aligned 5-row universal PC keyboard:
 * - Consistent grid layout on every open/close (zero stale coordinate drift)
 * - Row 1 dual-label keys: larger white digit at bottom-left, smaller cyan symbol at top-right
 * - Centered larger A-Z letter keys; compact peripheral keys
 * - Live Caps Lock LED + dynamic A-Z / a-z labels + 中/EN IME indicator
 * - Fast auto-repeat when holding ← / → / ↑ / ↓ / ⌫ / Del
 * - Long-press >= 3s enters Home-Screen Edit Mode: drag any key onto another key to swap & auto-align!
 */
class FullKeyboardView(
    context: Context,
    private val client: EdgeFlowClient,
    private val onHaptic: () -> Unit,
    private val onSwipeToLandscapeTouchpad: () -> Unit = {},
    private val onSwitchToHalfScreen: () -> Unit = {}
) : FrameLayout(context) {

    private data class KeySpec(
        val id: String,
        val label: String,
        val secondary: String? = null,
        val vk: Int,
        var weight: Float = 1.0f,
        val isLetter: Boolean = false,
        val isModifier: Boolean = false,
        val isCaps: Boolean = false,
        val isLang: Boolean = false,
        val isRepeatable: Boolean = false,
        val isAccent: Boolean = false
    )

    private val prefs = context.getSharedPreferences("edgeflow_kbd_grid_v2", Context.MODE_PRIVATE)
    private val activeModifiers = mutableMapOf<Int, View>()
    private val letterViews = mutableListOf<Pair<TextView, String>>()
    private val renderedKeys = mutableListOf<Triple<View, Int, Int>>() // (view, rowIdx, colIdx)

    private var capsLockOn = false
    private var chineseMode = false
    private var editMode = false
    private var selectedKeyId: String? = null
    private var capsBtn: TextView? = null
    private var langBtn: TextView? = null

    private val gridContainer: LinearLayout
    private val editBar: LinearLayout
    private val symbolScrim: FrameLayout
    private val leftCornerHint: TextView
    private val rightCornerHint: TextView

    private var swipeCorner = 0 // 0=none, 1=bottom-left, 2=bottom-right
    private var swipeStartX = 0f
    private var swipeStartY = 0f
    private val hideHintsRunnable = Runnable {
        leftCornerHint.visibility = View.GONE
        rightCornerHint.visibility = View.GONE
    }

    private val rowWeights = listOf(0.86f, 1.14f, 1.14f, 1.12f, 0.84f)
    private var gridRows: MutableList<MutableList<KeySpec>> = defaultRows()

    private fun defaultRows(): MutableList<MutableList<KeySpec>> = mutableListOf(
        mutableListOf(
            KeySpec("esc", "Esc", null, 0x1B, 0.88f),
            KeySpec("k1", "1", "!", 0x31, 0.96f), KeySpec("k2", "2", "@", 0x32, 0.96f),
            KeySpec("k3", "3", "#", 0x33, 0.96f), KeySpec("k4", "4", "$", 0x34, 0.96f),
            KeySpec("k5", "5", "%", 0x35, 0.96f), KeySpec("k6", "6", "^", 0x36, 0.96f),
            KeySpec("k7", "7", "&", 0x37, 0.96f), KeySpec("k8", "8", "*", 0x38, 0.96f),
            KeySpec("k9", "9", "(", 0x39, 0.96f), KeySpec("k0", "0", ")", 0x30, 0.96f),
            KeySpec("kmin", "-", "_", 0xBD, 0.88f), KeySpec("keq", "=", "+", 0xBB, 0.88f),
            KeySpec("bksp", "⌫", null, 0x08, 1.15f, isRepeatable = true, isAccent = true)
        ),
        mutableListOf(
            KeySpec("tab", "Tab", null, 0x09, 0.92f),
            KeySpec("q", "Q", null, 0x51, 1.38f, isLetter = true), KeySpec("w", "W", null, 0x57, 1.38f, isLetter = true),
            KeySpec("e", "E", null, 0x45, 1.38f, isLetter = true), KeySpec("r", "R", null, 0x52, 1.38f, isLetter = true),
            KeySpec("t", "T", null, 0x54, 1.38f, isLetter = true), KeySpec("y", "Y", null, 0x59, 1.38f, isLetter = true),
            KeySpec("u", "U", null, 0x55, 1.38f, isLetter = true), KeySpec("i", "I", null, 0x49, 1.38f, isLetter = true),
            KeySpec("o", "O", null, 0x4F, 1.38f, isLetter = true), KeySpec("p", "P", null, 0x50, 1.38f, isLetter = true),
            KeySpec("lb", "[", null, 0xDB, 0.78f), KeySpec("rb", "]", null, 0xDD, 0.78f)
        ),
        mutableListOf(
            KeySpec("caps", "Caps", null, 0x14, 1.15f, isCaps = true),
            KeySpec("a", "A", null, 0x41, 1.40f, isLetter = true), KeySpec("s", "S", null, 0x53, 1.40f, isLetter = true),
            KeySpec("d", "D", null, 0x44, 1.40f, isLetter = true), KeySpec("f", "F", null, 0x46, 1.40f, isLetter = true),
            KeySpec("g", "G", null, 0x47, 1.40f, isLetter = true), KeySpec("h", "H", null, 0x48, 1.40f, isLetter = true),
            KeySpec("j", "J", null, 0x4A, 1.40f, isLetter = true), KeySpec("k", "K", null, 0x4B, 1.40f, isLetter = true),
            KeySpec("l", "L", null, 0x4C, 1.40f, isLetter = true),
            KeySpec("semi", ";", null, 0xBA, 0.80f),
            KeySpec("enter", "Enter", null, 0x0D, 1.25f, isAccent = true)
        ),
        mutableListOf(
            KeySpec("shift", "Shift", null, 0xA0, 1.30f, isModifier = true),
            KeySpec("z", "Z", null, 0x5A, 1.40f, isLetter = true), KeySpec("x", "X", null, 0x58, 1.40f, isLetter = true),
            KeySpec("c", "C", null, 0x43, 1.40f, isLetter = true), KeySpec("v", "V", null, 0x56, 1.40f, isLetter = true),
            KeySpec("b", "B", null, 0x42, 1.40f, isLetter = true), KeySpec("n", "N", null, 0x4E, 1.40f, isLetter = true),
            KeySpec("m", "M", null, 0x4D, 1.40f, isLetter = true),
            KeySpec("comma", ",", null, 0xBC, 0.85f), KeySpec("dot", ".", null, 0xBE, 0.85f), KeySpec("slash", "/", null, 0xBF, 0.85f),
            KeySpec("up", "↑", null, 0x26, 0.85f, isRepeatable = true), KeySpec("del", "Del", null, 0x2E, 0.85f, isRepeatable = true)
        ),
        mutableListOf(
            KeySpec("ctrl", "Ctrl", null, 0xA2, 0.95f, isModifier = true),
            KeySpec("win", "Win", null, 0x5B, 0.82f, isModifier = true),
            KeySpec("alt", "Alt", null, 0xA4, 0.82f, isModifier = true),
            KeySpec("lang", "中 / en", null, 0xA0, 1.25f, isLang = true),
            KeySpec("space", "Space", null, 0x20, 4.8f),
            KeySpec("left", "←", null, 0x25, 0.84f, isRepeatable = true),
            KeySpec("down", "↓", null, 0x28, 0.84f, isRepeatable = true),
            KeySpec("right", "→", null, 0x27, 0.84f, isRepeatable = true)
        )
    )

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    private fun keyBg(fillHex: String, strokeHex: String, strokeDp: Int = 1): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = dp(8).toFloat()
        setColor(Color.parseColor(fillHex))
        setStroke(dp(strokeDp), Color.parseColor(strokeHex))
    }

    private fun defaultColors(spec: KeySpec): Pair<String, String> = when {
        spec.isLetter -> "#1C2333" to "#2D3852"
        spec.isAccent -> "#1E3A6E" to "#2F58A8"
        else -> "#141822" to "#232A3B"
    }

    init {
        setBackgroundColor(Color.parseColor("#0B0D12"))
        loadSavedGrid()

        gridContainer = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(4), dp(34), dp(4), dp(4))
            layoutParams = LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
        }
        addView(gridContainer)

        val modeSwitchBtn = TextView(context).apply {
            text = "⇄ 半屏输入"
            textSize = 11.5f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.parseColor("#E0F2FE"))
            background = keyBg("#1E3A6E", "#38BDF8", 1)
            setPadding(dp(12), dp(4), dp(12), dp(4))
            layoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.END).apply {
                topMargin = dp(4)
                marginEnd = dp(8)
            }
            setOnClickListener {
                onHaptic()
                onSwitchToHalfScreen()
            }
        }
        addView(modeSwitchBtn)

        editBar = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = keyBg("#E6141B29", "#3B82F6", 2)
            setPadding(dp(12), dp(6), dp(12), dp(6))
            visibility = View.GONE
            layoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply {
                topMargin = dp(8)
            }
        }
        editBar.addView(TextView(context).apply {
            text = "编辑模式：按住按键滑动即可交换位置  "
            textSize = 12f; setTextColor(Color.parseColor("#CBD5E1"))
        })
        fun editPill(lbl: String, fill: String, onClick: () -> Unit) = TextView(context).apply {
            text = lbl; textSize = 12f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.WHITE)
            background = keyBg(fill, "#60A5FA")
            setPadding(dp(10), dp(5), dp(10), dp(5))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { marginStart = dp(6) }
            setOnClickListener { onClick(); onHaptic() }
        }
        editBar.addView(editPill("变宽", "#1E3A6E") { adjustSelectedWeight(0.22f) })
        editBar.addView(editPill("变窄", "#1E3A6E") { adjustSelectedWeight(-0.22f) })
        editBar.addView(editPill("重置", "#334155") {
            prefs.edit().clear().apply()
            gridRows = defaultRows()
            rebuildGrid()
        })
        editBar.addView(editPill("完成", "#2563EB") { exitEditMode() })
        addView(editBar)

        // Missing Keys & Common Symbols Drawer Overlay (Bottom-Right -> Center swipe)
        symbolScrim = buildSymbolDrawer()
        addView(symbolScrim)

        // 3-second entry hints at bottom-left and bottom-right corners
        leftCornerHint = TextView(context).apply {
            text = "↗ 左下角划向中心：横版触控鼠"
            textSize = 11.5f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.parseColor("#E0F2FE"))
            background = keyBg("#E61E3A6E", "#38BDF8", 1)
            setPadding(dp(12), dp(7), dp(12), dp(7))
            visibility = View.GONE
            layoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.START).apply {
                marginStart = dp(10); bottomMargin = dp(10)
            }
        }
        rightCornerHint = TextView(context).apply {
            text = "↖ 右下角划向中心：缺失键位 / 符号"
            textSize = 11.5f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.parseColor("#E0F2FE"))
            background = keyBg("#E61E3A6E", "#38BDF8", 1)
            setPadding(dp(12), dp(7), dp(12), dp(7))
            visibility = View.GONE
            layoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.END).apply {
                marginEnd = dp(10); bottomMargin = dp(10)
            }
        }
        addView(leftCornerHint)
        addView(rightCornerHint)

        rebuildGrid()
    }

    fun showCornerHints() {
        removeCallbacks(hideHintsRunnable)
        leftCornerHint.visibility = View.VISIBLE
        rightCornerHint.visibility = View.VISIBLE
        leftCornerHint.bringToFront()
        rightCornerHint.bringToFront()
        postDelayed(hideHintsRunnable, 3200L)
    }

    fun isSymbolDrawerOpen(): Boolean = symbolScrim.visibility == View.VISIBLE

    fun closeSymbolDrawer() {
        symbolScrim.visibility = View.GONE
    }

    private fun openSymbolDrawer() {
        releaseStickyModifiers()
        symbolScrim.visibility = View.VISIBLE
        symbolScrim.bringToFront()
    }

    override fun onInterceptTouchEvent(ev: MotionEvent): Boolean {
        if (editMode || symbolScrim.visibility == View.VISIBLE) return false
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                swipeStartX = ev.x
                swipeStartY = ev.y
                swipeCorner = when {
                    width > 0 && height > 0 && ev.x <= width * 0.22f && ev.y >= height * 0.65f -> 1
                    width > 0 && height > 0 && ev.x >= width * 0.78f && ev.y >= height * 0.65f -> 2
                    else -> 0
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (swipeCorner != 0) {
                    val dx = ev.x - swipeStartX
                    val dy = ev.y - swipeStartY
                    if (swipeCorner == 1 && dx > dp(46) && dy < -dp(26)) {
                        swipeCorner = 0
                        releaseStickyModifiers()
                        onHaptic()
                        onSwipeToLandscapeTouchpad()
                        return true
                    }
                    if (swipeCorner == 2 && dx < -dp(46) && dy < -dp(26)) {
                        swipeCorner = 0
                        onHaptic()
                        openSymbolDrawer()
                        return true
                    }
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> swipeCorner = 0
        }
        return false
    }

    private fun buildSymbolDrawer(): FrameLayout {
        val scrim = FrameLayout(context).apply {
            setBackgroundColor(Color.parseColor("#B305080F"))
            visibility = View.GONE
            layoutParams = LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
            setOnClickListener { visibility = View.GONE }
        }
        val panel = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            background = keyBg("#F2121826", "#38BDF8", 2)
            setPadding(dp(12), dp(10), dp(12), dp(10))
            layoutParams = LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT, Gravity.CENTER).apply {
                marginStart = dp(24); marginEnd = dp(24)
            }
            setOnClickListener { /* consume inside click */ }
        }

        val header = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                bottomMargin = dp(8)
            }
        }
        header.addView(TextView(context).apply {
            text = "缺失键位与常用符号"
            textSize = 14f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.parseColor("#F8FAFC"))
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        })
        header.addView(TextView(context).apply {
            text = "关闭 ✕"
            textSize = 12f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.WHITE)
            background = keyBg("#1E3A6E", "#60A5FA")
            setPadding(dp(12), dp(5), dp(12), dp(5))
            setOnClickListener { scrim.visibility = View.GONE; onHaptic() }
        })
        panel.addView(header)

        fun addKeyRow(items: List<Pair<String, () -> Unit>>, fill: String = "#1B2335", stroke: String = "#2E3B56") {
            val row = LinearLayout(context).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(36)).apply {
                    bottomMargin = dp(5)
                }
            }
            items.forEach { (lbl, action) ->
                row.addView(TextView(context).apply {
                    text = lbl; gravity = Gravity.CENTER; textSize = 12f; typeface = Typeface.DEFAULT_BOLD
                    setTextColor(Color.parseColor("#F1F5F9"))
                    background = keyBg(fill, stroke)
                    layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f).apply {
                        marginStart = dp(2); marginEnd = dp(2)
                    }
                    setOnClickListener { action(); onHaptic() }
                })
            }
            panel.addView(row)
        }

        fun sendCombo(modVk: Int, keyVk: Int) {
            client.sendKey(modVk, true)
            client.sendKeyTap(keyVk)
            client.sendKey(modVk, false)
        }

        // Row 1: F1 - F12
        addKeyRow((1..12).map { i -> "F$i" to { client.sendKeyTap(0x6F + i) } })

        // Row 2: Missing punctuation & navigation keys
        addKeyRow(listOf(
            "`" to { client.sendTextChar('`') },
            "~" to { client.sendTextChar('~') },
            "\\" to { client.sendTextChar('\\') },
            "|" to { client.sendTextChar('|') },
            "'" to { client.sendTextChar('\'') },
            "\"" to { client.sendTextChar('"') },
            "Home" to { client.sendKeyTap(0x24) },
            "End" to { client.sendKeyTap(0x23) },
            "PgUp" to { client.sendKeyTap(0x21) },
            "PgDn" to { client.sendKeyTap(0x22) },
            "Ins" to { client.sendKeyTap(0x2D) },
            "PrtSc" to { client.sendKeyTap(0x2C) }
        ))

        // Row 3: Common symbols
        addKeyRow(listOf(
            "!" to { client.sendTextChar('!') },
            "@" to { client.sendTextChar('@') },
            "#" to { client.sendTextChar('#') },
            "$" to { client.sendTextChar('$') },
            "%" to { client.sendTextChar('%') },
            "^" to { client.sendTextChar('^') },
            "&" to { client.sendTextChar('&') },
            "*" to { client.sendTextChar('*') },
            "(" to { client.sendTextChar('(') },
            ")" to { client.sendTextChar(')') },
            "_" to { client.sendTextChar('_') },
            "+" to { client.sendTextChar('+') },
            "{" to { client.sendTextChar('{') },
            "}" to { client.sendTextChar('}') },
            ":" to { client.sendTextChar(':') },
            "<" to { client.sendTextChar('<') },
            ">" to { client.sendTextChar('>') },
            "?" to { client.sendTextChar('?') }
        ), fill = "#172033", stroke = "#2A3A59")

        // Row 4: Frequent PC shortcuts
        addKeyRow(listOf(
            "Ctrl+C" to { sendCombo(0xA2, 0x43) },
            "Ctrl+V" to { sendCombo(0xA2, 0x56) },
            "Ctrl+X" to { sendCombo(0xA2, 0x58) },
            "Ctrl+Z" to { sendCombo(0xA2, 0x5A) },
            "Ctrl+A" to { sendCombo(0xA2, 0x41) },
            "Ctrl+S" to { sendCombo(0xA2, 0x53) },
            "Alt+Tab" to { sendCombo(0xA4, 0x09) },
            "Win+D" to { sendCombo(0x5B, 0x44) }
        ), fill = "#1E3A6E", stroke = "#3B82F6")

        scrim.addView(panel)
        return scrim
    }

    private fun loadSavedGrid() {
        val savedOrder = prefs.getString("order", null) ?: return
        val lookup = defaultRows().flatten().associateBy { it.id }
        val parsed = mutableListOf<MutableList<KeySpec>>()
        for (rowStr in savedOrder.split(";")) {
            val row = mutableListOf<KeySpec>()
            for (token in rowStr.split(",")) {
                val parts = token.split(":")
                val base = lookup[parts[0]] ?: continue
                val w = parts.getOrNull(1)?.toFloatOrNull() ?: base.weight
                row.add(base.copy(weight = w))
            }
            if (row.isNotEmpty()) parsed.add(row)
        }
        if (parsed.size == 5) gridRows = parsed
    }

    private fun saveGrid() {
        val encoded = gridRows.joinToString(";") { row ->
            row.joinToString(",") { "${it.id}:${it.weight}" }
        }
        prefs.edit().putString("order", encoded).apply()
    }

    private fun rebuildGrid() {
        gridContainer.removeAllViews()
        letterViews.clear()
        renderedKeys.clear()
        capsBtn = null
        langBtn = null

        gridRows.forEachIndexed { rIdx, rowSpecs ->
            val rowLayout = LinearLayout(context).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, rowWeights.getOrElse(rIdx) { 1f }).apply {
                    topMargin = dp(2); bottomMargin = dp(2)
                }
            }
            rowSpecs.forEachIndexed { cIdx, spec ->
                val (fill, stroke) = defaultColors(spec)
                val bgDrawable = when {
                    editMode && spec.id == selectedKeyId -> keyBg("#1D4ED8", "#93C5FD", 2)
                    editMode -> keyBg(fill, "#38BDF8")
                    else -> keyBg(fill, stroke)
                }
                val keyView: View = if (spec.secondary != null) {
                    FrameLayout(context).apply {
                        background = bgDrawable
                        addView(TextView(context).apply {
                            text = spec.secondary
                            textSize = 9.5f; typeface = Typeface.DEFAULT_BOLD
                            setTextColor(Color.parseColor("#38BDF8"))
                            layoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.END).apply {
                                topMargin = dp(2); marginEnd = dp(4)
                            }
                        })
                        addView(TextView(context).apply {
                            text = spec.label
                            textSize = 15.5f; typeface = Typeface.DEFAULT_BOLD
                            setTextColor(Color.parseColor("#F8FAFC"))
                            layoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.START).apply {
                                bottomMargin = dp(2); marginStart = dp(5)
                            }
                        })
                    }
                } else {
                    TextView(context).apply {
                        text = if (spec.isLetter) spec.label.lowercase() else spec.label
                        gravity = Gravity.CENTER
                        textSize = if (spec.isLetter) 17f else 11f
                        typeface = Typeface.DEFAULT_BOLD
                        setTextColor(Color.parseColor(if (spec.isLetter) "#F8FAFC" else "#94A3B8"))
                        background = bgDrawable
                    }.also { tv ->
                        if (spec.isLetter) letterViews.add(tv to spec.label)
                        if (spec.isCaps) capsBtn = tv
                        if (spec.isLang) langBtn = tv
                    }
                }

                keyView.layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, spec.weight).apply {
                    marginStart = dp(2); marginEnd = dp(2)
                }
                bindKeyTouch(keyView, spec, rIdx, cIdx)
                rowLayout.addView(keyView)
                renderedKeys.add(Triple(keyView, rIdx, cIdx))
            }
            gridContainer.addView(rowLayout)
        }
        refreshLetterCase()
        refreshLangIndicator()
        editBar.bringToFront()
    }

    private fun refreshLetterCase() {
        val upper = capsLockOn || activeModifiers.containsKey(0xA0)
        letterViews.forEach { (tv, base) -> tv.text = if (upper) base.uppercase() else base.lowercase() }
        capsBtn?.let { btn ->
            btn.text = if (capsLockOn) "● CAPS" else "Caps"
            if (!editMode) {
                btn.background = keyBg(if (capsLockOn) "#14532D" else "#141822", if (capsLockOn) "#22C55E" else "#232A3B")
            }
            btn.setTextColor(Color.parseColor(if (capsLockOn) "#86EFAC" else "#94A3B8"))
        }
    }

    private fun refreshLangIndicator() {
        langBtn?.let { btn ->
            btn.text = if (chineseMode) "中 / en" else "EN / 中"
            if (!editMode) {
                btn.background = keyBg(if (chineseMode) "#1D4ED8" else "#141822", if (chineseMode) "#60A5FA" else "#232A3B")
            }
            btn.setTextColor(Color.parseColor(if (chineseMode) "#FFFFFF" else "#CBD5E1"))
        }
    }

    fun syncHostKeyState(capsOn: Boolean, chineseOn: Boolean, imeKnown: Boolean) {
        var changed = false
        if (capsLockOn != capsOn) {
            capsLockOn = capsOn
            changed = true
        }
        if (imeKnown && chineseMode != chineseOn) {
            chineseMode = chineseOn
            changed = true
        }
        if (changed) {
            refreshLetterCase()
            refreshLangIndicator()
        }
    }

    private fun enterEditMode(keyId: String) {
        editMode = true
        selectedKeyId = keyId
        editBar.visibility = View.VISIBLE
        rebuildGrid()
        onHaptic()
    }

    private fun exitEditMode() {
        editMode = false
        selectedKeyId = null
        editBar.visibility = View.GONE
        saveGrid()
        rebuildGrid()
    }

    private fun adjustSelectedWeight(delta: Float) {
        val id = selectedKeyId ?: return
        for (row in gridRows) {
            val k = row.find { it.id == id }
            if (k != null) {
                k.weight = (k.weight + delta).coerceIn(0.60f, 6.0f)
                rebuildGrid()
                return
            }
        }
    }

    private fun findKeyCellAt(rawX: Float, rawY: Float): Pair<Int, Int>? {
        val rect = Rect()
        for ((v, r, c) in renderedKeys) {
            if (v.getGlobalVisibleRect(rect) && rect.contains(rawX.toInt(), rawY.toInt())) {
                return r to c
            }
        }
        return null
    }

    private fun swapKeys(r1: Int, c1: Int, r2: Int, c2: Int) {
        if (r1 == r2 && c1 == c2) return
        val tmp = gridRows[r1][c1]
        gridRows[r1][c1] = gridRows[r2][c2]
        gridRows[r2][c2] = tmp
        onHaptic()
        rebuildGrid()
    }

    private fun bindKeyTouch(v: View, spec: KeySpec, rowIdx: Int, colIdx: Int) {
        var curR = rowIdx
        var curC = colIdx

        val longPressEdit = Runnable {
            if (!editMode) {
                client.sendKey(spec.vk, false)
                enterEditMode(spec.id)
            }
        }

        val repeatRunnable = object : Runnable {
            override fun run() {
                if (!editMode) {
                    client.sendKeyTap(spec.vk)
                    v.postDelayed(this, 42L)
                }
            }
        }

        v.setOnTouchListener { _, ev ->
            if (editMode) {
                when (ev.action) {
                    MotionEvent.ACTION_DOWN -> {
                        selectedKeyId = spec.id
                        curR = rowIdx; curC = colIdx
                        rebuildGrid()
                    }
                    MotionEvent.ACTION_MOVE -> {
                        val hit = findKeyCellAt(ev.rawX, ev.rawY)
                        if (hit != null && (hit.first != curR || hit.second != curC)) {
                            // Find current position of selectedKeyId (since rebuildGrid may have moved it)
                            val from = findSpecPos(spec.id)
                            if (from != null && (from.first != hit.first || from.second != hit.second)) {
                                swapKeys(from.first, from.second, hit.first, hit.second)
                                curR = hit.first; curC = hit.second
                            }
                        }
                    }
                }
                return@setOnTouchListener true
            }

            val (fill, stroke) = defaultColors(spec)
            when {
                spec.isCaps -> {
                    if (ev.action == MotionEvent.ACTION_DOWN) {
                        v.postDelayed(longPressEdit, 3000L)
                        capsLockOn = !capsLockOn
                        client.sendKeyTap(spec.vk)
                        refreshLetterCase()
                        onHaptic()
                    } else if (ev.action == MotionEvent.ACTION_UP || ev.action == MotionEvent.ACTION_CANCEL) {
                        v.removeCallbacks(longPressEdit)
                    }
                    true
                }
                spec.isLang -> {
                    if (ev.action == MotionEvent.ACTION_DOWN) {
                        v.postDelayed(longPressEdit, 3000L)
                        chineseMode = !chineseMode
                        client.sendKeyTap(0xA0)
                        refreshLangIndicator()
                        onHaptic()
                    } else if (ev.action == MotionEvent.ACTION_UP || ev.action == MotionEvent.ACTION_CANCEL) {
                        v.removeCallbacks(longPressEdit)
                    }
                    true
                }
                spec.isModifier -> {
                    if (ev.action == MotionEvent.ACTION_DOWN) {
                        v.postDelayed(longPressEdit, 3000L)
                        if (activeModifiers.containsKey(spec.vk)) {
                            client.sendKey(spec.vk, false)
                            activeModifiers.remove(spec.vk)
                            v.background = keyBg(fill, stroke)
                        } else {
                            client.sendKey(spec.vk, true)
                            activeModifiers[spec.vk] = v
                            v.background = keyBg("#2563EB", "#60A5FA")
                        }
                        refreshLetterCase()
                        onHaptic()
                    } else if (ev.action == MotionEvent.ACTION_UP || ev.action == MotionEvent.ACTION_CANCEL) {
                        v.removeCallbacks(longPressEdit)
                    }
                    true
                }
                else -> {
                    when (ev.action) {
                        MotionEvent.ACTION_DOWN -> {
                            v.background = keyBg("#2563EB", "#60A5FA")
                            if (spec.isRepeatable) {
                                client.sendKeyTap(spec.vk)
                                v.postDelayed(repeatRunnable, 200L)
                            } else {
                                client.sendKey(spec.vk, true)
                                v.postDelayed(longPressEdit, 3000L)
                            }
                            onHaptic()
                        }
                        MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                            v.removeCallbacks(longPressEdit)
                            v.removeCallbacks(repeatRunnable)
                            v.background = keyBg(fill, stroke)
                            if (!spec.isRepeatable) {
                                client.sendKey(spec.vk, false)
                                releaseStickyModifiers()
                            }
                        }
                    }
                    true
                }
            }
        }
    }

    private fun findSpecPos(id: String): Pair<Int, Int>? {
        gridRows.forEachIndexed { r, row ->
            row.forEachIndexed { c, k -> if (k.id == id) return r to c }
        }
        return null
    }

    private fun releaseStickyModifiers() {
        if (activeModifiers.isEmpty()) return
        val copy = activeModifiers.toMap()
        activeModifiers.clear()
        copy.forEach { (vk, tv) ->
            client.sendKey(vk, false)
            tv.background = keyBg("#141822", "#232A3B")
        }
        refreshLetterCase()
    }
}
