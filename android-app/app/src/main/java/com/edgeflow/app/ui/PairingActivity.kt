package com.edgeflow.app.ui

import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputFilter
import android.text.InputType
import android.view.Gravity
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import android.Manifest
import android.content.pm.PackageManager
import com.edgeflow.app.pairing.AcousticCodeListener
import com.edgeflow.app.pairing.AcousticCodePlayer
import com.edgeflow.app.transport.EdgeFlowConnectionService
import com.edgeflow.app.transport.EdgeFlowConnectionService.PairState

/**
 * Phone half of the two-sided pairing popup. Shows the requesting PC (name, device id, key
 * fingerprint, IP), this phone's one-time code (to be typed on the PC), and asks for the code
 * shown on the PC. The link is established only after both users confirmed.
 */
class PairingActivity : AppCompatActivity() {

    private val ui = Handler(Looper.getMainLooper())
    private var pairing: EdgeFlowConnectionService.PendingPairing? = null
    private lateinit var status: TextView
    private lateinit var input: EditText
    private lateinit var confirmBtn: Button
    private lateinit var rejectBtn: Button
    private var closing = false
    private var listener: AcousticCodeListener? = null
    private val player = AcousticCodePlayer()
    private lateinit var acousticLine: TextView

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    private fun bg(fill: String, radius: Int, stroke: String? = null) = GradientDrawable().apply {
        cornerRadius = dp(radius).toFloat()
        setColor(Color.parseColor(fill))
        if (stroke != null) setStroke(dp(1), Color.parseColor(stroke))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Show above the lock screen and wake the display: the user must see the request now.
        if (Build.VERSION.SDK_INT >= 27) {
            setShowWhenLocked(true)
            setTurnScreenOn(true)
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        // Keep the one-time code out of screenshots and the recents thumbnail.
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)

        val p = EdgeFlowConnectionService.currentPairing()
        if (p == null) {
            finish()
            return
        }
        pairing = p

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#0B0D12"))
            setPadding(dp(24), dp(48), dp(24), dp(24))
        }
        fun text(t: String, size: Float, color: String, bold: Boolean = false, top: Int = 0) =
            TextView(this).apply {
                text = t
                textSize = size
                setTextColor(Color.parseColor(color))
                if (bold) typeface = Typeface.DEFAULT_BOLD
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { topMargin = dp(top) }
            }

        root.addView(text("🔒 新设备请求连接", 22f, "#F5F8FF", bold = true))
        root.addView(text("请核对下列设备信息。只有双方都输入对方屏幕上的验证码并确认后才会建立连接。", 13f, "#94A3B8", top = 8))

        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = bg("#151922", 16, "#22293A")
            setPadding(dp(16), dp(14), dp(16), dp(14))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(18) }
        }
        card.addView(text("电脑名称：${p.pcName}", 15f, "#E2E8F0", bold = true))
        card.addView(text("设备 ID：${p.pcDeviceId}", 13f, "#CBD5E1", top = 6))
        card.addView(text("密钥指纹：${p.pcFingerprint}", 13f, "#CBD5E1", top = 4))
        card.addView(text("来源地址：${p.pcIp}", 13f, "#CBD5E1", top = 4))
        root.addView(card)

        root.addView(text("本机验证码（请在电脑上输入）", 13f, "#94A3B8", top = 22))
        root.addView(text(p.localCode.chunked(3).joinToString(" "), 40f, "#38BDF8", bold = true, top = 4).apply {
            gravity = Gravity.CENTER
            letterSpacing = 0.12f
        })
        // Play our own code in the phone -> PC band; the PC microphone fills it in on its side.
        // Only when the PC asked for it (off by default): it is audible to some people and
        // useless with headphones, so it must never start by surprise.
        if (p.acoustic) {
            val playing = player.start(p.localCode)
            root.addView(
                text(
                    if (playing) "🔊 正在用近超声波向电脑播放此码；电脑未自动填入时请手动输入"
                    else "无法播放声波，请在电脑上手动输入此码",
                    12f, "#64748B", top = 2
                ).apply { gravity = Gravity.CENTER }
            )
        }

        root.addView(text("请输入电脑屏幕上显示的 6 位验证码", 13f, "#94A3B8", top = 18))
        input = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD
            filters = arrayOf(InputFilter.LengthFilter(6))
            textSize = 26f
            gravity = Gravity.CENTER
            setTextColor(Color.WHITE)
            setHintTextColor(Color.parseColor("#475569"))
            hint = "______"
            background = bg("#1E2433", 12, "#334155")
            setPadding(dp(12), dp(10), dp(12), dp(10))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(6) }
        }
        root.addView(input)

        acousticLine = text("", 12f, "#38BDF8", top = 6)
        root.addView(acousticLine)

        status = text("", 13f, "#FBBF24", top = 10)
        root.addView(status)

        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(18) }
        }
        rejectBtn = Button(this).apply {
            text = "拒绝"
            setTextColor(Color.parseColor("#FCA5A5"))
            background = bg("#2A1518", 12, "#7F1D1D")
            layoutParams = LinearLayout.LayoutParams(0, dp(52), 1f).apply { marginEnd = dp(10) }
            setOnClickListener { pairing?.reject() }
        }
        confirmBtn = Button(this).apply {
            text = "确认设备"
            setTextColor(Color.WHITE)
            typeface = Typeface.DEFAULT_BOLD
            background = bg("#16A34A", 12)
            layoutParams = LinearLayout.LayoutParams(0, dp(52), 1.4f)
            setOnClickListener { onConfirm() }
        }
        row.addView(rejectBtn)
        row.addView(confirmBtn)
        root.addView(row)
        setContentView(root)

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                pairing?.reject()
            }
        })
        ui.post(tick)
        if (p.acoustic) startAcoustic()
    }

    /** Near-ultrasonic code from the PC speakers: fills the box; the user still has to confirm. */
    private fun startAcoustic() {
        val l = AcousticCodeListener(this) { code ->
            ui.post {
                val p = pairing ?: return@post
                if (p.state != PairState.WAITING_USER || closing) return@post
                if (input.text.toString() != code) {
                    input.setText(code)
                    input.setSelection(code.length)
                }
                acousticLine.text = "✅ 已通过声波收到电脑验证码。请核对上方设备信息，确认无误后点击「确认设备」"
                stopAcoustic()
            }
        }
        listener = l
        if (!l.hasPermission()) {
            acousticLine.text = "授予麦克风权限后，可自动接收电脑播放的声波验证码"
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 41)
            return
        }
        acousticLine.text = if (l.start()) "🎧 正在聆听电脑扬声器的声波验证码，也可以手动输入" else "麦克风不可用，请手动输入"
    }

    private fun stopAcoustic() {
        listener?.stop()
        listener = null
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == 41 && grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) startAcoustic()
    }

    private fun onConfirm() {
        val p = pairing ?: return
        val typed = input.text.toString()
        if (typed.length != 6) {
            status.text = "请输入完整的 6 位验证码"
            return
        }
        confirmBtn.isEnabled = false
        input.isEnabled = false
        // confirm() writes to the socket: keep it off the main thread.
        Thread {
            val err = p.confirm(typed)
            ui.post {
                if (err != null && p.state == PairState.WAITING_USER) {
                    status.text = err
                    input.text.clear()
                    input.isEnabled = true
                    confirmBtn.isEnabled = true
                }
            }
        }.start()
    }

    private val tick = object : Runnable {
        override fun run() {
            val p = pairing ?: return
            when (p.state) {
                PairState.WAITING_USER -> {
                    if (p.remainingMs() <= 0) p.reject("确认超时")
                    else if (status.text.isNullOrEmpty() || status.text.startsWith("剩余")) {
                        status.text = "剩余 ${p.remainingMs() / 1000} 秒 · 可尝试 ${p.attemptsLeft()} 次"
                    }
                }
                PairState.WAITING_PC -> {
                    status.setTextColor(Color.parseColor("#38BDF8"))
                    status.text = p.message
                }
                PairState.PAIRED -> closeWith(p.message, "#4ADE80")
                PairState.FAILED -> closeWith(p.message, "#F87171")
            }
            if (!closing) ui.postDelayed(this, 300)
        }
    }

    private fun closeWith(msg: String, color: String) {
        if (closing) return
        closing = true
        stopAcoustic()
        player.stop()
        status.setTextColor(Color.parseColor(color))
        status.text = msg
        confirmBtn.isEnabled = false
        rejectBtn.isEnabled = false
        input.isEnabled = false
        ui.postDelayed({ finish() }, 1500)
    }

    override fun onDestroy() {
        stopAcoustic()
        player.stop()
        ui.removeCallbacksAndMessages(null)
        super.onDestroy()
    }
}
