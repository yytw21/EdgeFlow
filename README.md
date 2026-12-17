# EdgeFlow — 跨设备键鼠、音频、摄像头与文件互联

EdgeFlow 把一台 Windows 电脑和左右两台安卓手机（无需 Root）连成一个工作区：

- 鼠标移到屏幕边缘就能操作手机，类似 Universal Control
- 双向低延迟音频
- 手机当电脑的无线摄像头
- 剪贴板和通知互通
- 把文件拖到屏幕边缘，原片直接写进手机相册

所有通信都经过 **EdgeLink/3** 端到端认证加密。新设备必须在**两端同时确认**后才能连接。

## 安全模型（EdgeLink/3）

| 项目 | 做法 |
| :--- | :--- |
| 身份 | 每台设备有一把 X25519 静态密钥，由系统 CSPRNG 生成。PC 用 Windows DPAPI 保护，手机用 Android Keystore 保护。设备 ID 由公钥派生，伪造不了 |
| 首次连接 | 两端同时弹窗，显示对方的名称、设备 ID、密钥指纹和 IP，以及**本机**的 6 位一次性验证码。双方各自输入**对方屏幕**上的验证码并点击「确认设备」，验证通过后才建立连接。最多试 5 次，3 分钟超时 |
| 防中间人 | PC 先提交临时公钥的承诺值（commit），看到手机的公钥后再揭示（reveal），所以中间人无法反复尝试凑出相同的验证码。验证码由完整握手记录的哈希派生 |
| 再次连接 | 已配对的设备用静态密钥做双向密钥确认，静默重连。PC 设置里打开「每次连接都要求双端输入验证码」后，每次连接都会弹窗 |
| 传输 | 每个会话用全新的 HKDF 密钥。TCP 帧使用 AES-256-GCM 和严格递增的计数器；UDP 数据报使用 AES-256-GCM 和 64 位滑动防重放窗口。**没有任何明文回退** |
| 攻击面 | 不再有任何免认证的输入注入端口。L2 守护进程只监听 127.0.0.1，经 `adb forward` 访问。本地 Web 面板要求随机令牌、POST 请求和 Host 头校验。应用禁止备份 |

协议细节见 [protocol/PROTOCOL.md](protocol/PROTOCOL.md)。

## 特色功能

- **双向声波配对**：配对弹窗打开时，两端同时用近超声波 12-FSK 播放各自的验证码，并用麦克风收听对方的码，听到后自动填入。用户只需核对设备信息并点「确认设备」。
  - 电脑 → 手机使用 17.5–18.9 kHz，手机 → 电脑使用 15.9–17.3 kHz，两个频段之间留 250 Hz 保护带。即使自己的扬声器声音比对方大 26 dB，也能正确解出对方的码。
  - 电脑端麦克风优先以 RAW 模式采集，绕开系统的语音增强处理；麦克风不可用时提示手动输入。
  - 验证码和握手记录绑定。远程中间人既听不到这段声音，两条连接上的验证码也对不上，因此「听到」本身就说明手机就在电脑旁边。
  - 解调器使用 Goertzel 算法和差分音调映射，配合校验位和两帧确认，能抵抗回声、底噪和人声频段干扰。
  - Rust 和 Kotlin 两套实现用同一个 WAV 样本互相验证：Kotlin 解码 Rust 生成的信号，Kotlin 编码器的输出与 Rust 逐样本比对。
  - 实现见 `crates/edgeflow-protocol/src/acoustic.rs`。
- **端到端输入延迟测量**：NTP 式四时间戳时钟同步，只取最小 RTT 的样本，误差界为 ±RTT/2。
  - 每个反向 HID 事件都带手机端发送时间戳，电脑在注入完成后计算「手机发出 → 电脑注入」的延迟。
  - 实时显示 P50/P90/P99，并可导出 CSV。
  - 测量方法和对比方案见 [docs/BENCHMARK.md](docs/BENCHMARK.md)。

## 代码结构

```
crates/
  edgeflow-protocol   线协议常量、EdgeLink/3 密码学 (secure.rs)、信任库 (trust.rs)、FEC、ADPCM
  edgeflow-net        握手与会话 (link_session.rs)、发现、VPN 绕行 (IP_UNICAST_IF)、拖拽预传
  edgeflow-hid-pc     低级键鼠钩子、边缘拓扑、反向 HID 注入、OLE 拖放
  edgeflow-media-pc   WASAPI 混音/回环、H.264 硬解、虚拟摄像头共享内存
  edgeflow-desktop    Win32 主界面、配对弹窗 (pair_dialog.rs)、会话管理 (edgelink_pc.rs)、本地 Web 面板
android-app/          手机端：连接服务、配对弹窗 (PairingActivity)、触控板/全键盘/空中飞鼠、摄像头、音频
android-agent/        可选的 L2 shell 守护进程 (app_process)，提供原生光标与注入
native/edgeflow-vcam-dshow/  DirectShow 虚拟摄像头
```

光标等级：

- **L0**：仅接收
- **L1**：无障碍服务光标与输入法，经加密会话传输
- **L2**：ADB shell 守护进程，原生 uhid 光标

无法使用 L2 时，自动回退到 L1。

## 构建与测试

```powershell
cargo test                          # Rust：密码学、握手、中间人/冒充/篡改/重放用例
cargo build --release -p edgeflow-desktop
cd android-app; gradle assembleDebug testDebugUnitTest
```

Kotlin 和 Rust 共用同一组密码学测试向量（`EdgeLinkCryptoTest` / `cross_language_vectors`），两边测试都通过即表示两端实现逐字节一致。

> 注意：Android Gradle 的单元测试在 Windows 上遇到非 ASCII 项目路径时，会因类加载问题找不到测试类。请把工程放在纯英文路径下运行测试。

## 快速启动

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\start-edgeflow.ps1 -Install
```

- 手机打开 EdgeFlow 应用，PC 会通过局域网发现或 ADB 找到它
- 首次连接时两端弹窗，互相输入对方的 6 位验证码并确认
- 紧急切回 PC：快速连按两下 `Esc`，或按 `Ctrl+Alt+Esc`
