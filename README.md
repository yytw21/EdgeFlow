# EdgeFlow — Universal Control & Low-Latency Audio Bridge

EdgeFlow 实现 Windows PC 与左右两台安卓手机（无需 Root）之间的类苹果 Universal Control 键鼠边缘穿屏与低延迟音频回传混音。

## 架构概览

1. **PC 端 (`pc-host/`, Rust + Win32 FFI + WASAPI)**
   - **低级钩子 (`hooks.rs`)**：`THREAD_PRIORITY_TIME_CRITICAL` 线程运行 `WH_MOUSE_LL` 与 `WH_KEYBOARD_LL`，通过 `LLMHF_INJECTED` 过滤合成锚点回正，在远端激活时精准拦截本地输入并提取原始位移增量。
   - **多屏边缘拓扑状态机 (`topology.rs`)**：支持 Windows 多显示器虚拟桌面 (`SM_*VIRTUALSCREEN`)，实现 `LeftPhone (OPPO) <-> PC <-> RightPhone (Xiaomi)` 比例坐标映射、边缘阻尼、切换冷却与 `Ctrl+Alt+Home` / `Pause` 紧急切回。
   - **低延迟音频混音 (`audio_rx.rs`)**：基于 Windows WASAPI 共享模式（`IAudioClient` + `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`），实时将两台手机的 48kHz/16-bit 立体声 PCM 流混音输出到 PC 默认音频设备。

2. **Android 端 (`android-agent/`, `app_process64` 驻留服务)**
   - **原生事件注入 (`InputInjector.java`)**：以 `shell` (uid 2000) 身份通过 `app_process64` 运行，自动适配 Android 14+ (`InputManagerGlobal`) 与 Android 13- (`InputManager`) 反射调用 `injectInputEvent(..., INJECT_INPUT_EVENT_MODE_ASYNC)`，注入原生 `SOURCE_MOUSE` (`TOOL_TYPE_MOUSE`) 与 `SOURCE_KEYBOARD` 事件。
   - **音频采集 (`AudioStreamer.java`)**：通过 `AudioRecord` (`REMOTE_SUBMIX` 优先，自动回退) 以 10ms 帧长通过 `TCP_NODELAY` 回传 PC。

## 快速启动

```powershell
# 一键部署 APK 至两台手机、建立 ADB 端口转发并启动 PC 端 EdgeFlow
powershell -ExecutionPolicy Bypass -File .\scripts\start-edgeflow.ps1

# 仅运行真机延迟与注入验证（不接管键鼠）
powershell -ExecutionPolicy Bypass -File .\scripts\start-edgeflow.ps1 --test-latency
```

- 将鼠标移至 PC 屏幕最左边缘 -> 穿屏进入 **OPPO (192.168.137.21)**
- 将鼠标移至 PC 屏幕最右边缘 -> 穿屏进入 **Xiaomi (192.168.137.247)**
- 紧急返回 PC：`Ctrl + Alt + Home` 或 `Pause`
