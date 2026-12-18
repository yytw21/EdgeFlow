use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

pub struct CameraFrameHub {
    pub frame: Mutex<(u64, Vec<u8>)>,
    pub cvar: Condvar,
    pub active: AtomicU64, // epoch ms of last frame (0 = stopped)
}

impl CameraFrameHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            frame: Mutex::new((0, Vec::new())),
            cvar: Condvar::new(),
            active: AtomicU64::new(0),
        })
    }

    pub fn push_jpeg(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            self.active.store(0, Ordering::Release);
            let mut g = self.frame.lock().unwrap_or_else(|e| e.into_inner());
            g.0 = g.0.wrapping_add(1);
            g.1.clear();
            self.cvar.notify_all();
            return;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        self.active.store(now_ms, Ordering::Release);
        let mut g = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = g.0.wrapping_add(1);
        g.1.resize(bytes.len(), 0);
        g.1.copy_from_slice(bytes);
        self.cvar.notify_all();
    }

    pub fn is_streaming(&self) -> bool {
        let last = self.active.load(Ordering::Acquire);
        if last == 0 { return false; }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        now.saturating_sub(last) < 2200
    }
}

pub type StateJsonFn = Arc<dyn Fn() -> String + Send + Sync>;
pub type ActionFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

static CAM_HUB: OnceLock<Arc<CameraFrameHub>> = OnceLock::new();

pub fn cam_hub() -> Arc<CameraFrameHub> {
    CAM_HUB.get_or_init(CameraFrameHub::new).clone()
}

/// Per-launch random token. The local panel only works for pages served by this process, so a
/// malicious website cannot drive it (CSRF) or read it via DNS rebinding.
fn session_token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        edgeflow_protocol::edgelink::bytes_to_hex(&edgeflow_protocol::secure::random_bytes::<16>())
    })
}

fn header<'a>(req: &'a str, name: &str) -> Option<&'a str> {
    req.lines().skip(1).take_while(|l| !l.is_empty()).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn respond(s: &mut std::net::TcpStream, status: &str, ctype: &str, body: &[u8]) {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(hdr.as_bytes());
    let _ = s.write_all(body);
}

pub fn spawn_web_ui_server(get_state: StateJsonFn, on_action: ActionFn) {
    let hub = cam_hub();
    thread::spawn(move || {
        let Ok(listener) = TcpListener::bind("127.0.0.1:27280") else { return; };
        for stream in listener.incoming().flatten() {
            let gs = get_state.clone();
            let act = on_action.clone();
            let h = hub.clone();
            thread::spawn(move || handle_http(stream, gs, act, h));
        }
    });
}

fn handle_http(mut s: std::net::TcpStream, get_state: StateJsonFn, on_action: ActionFn, hub: Arc<CameraFrameHub>) {
    let _ = s.set_nodelay(true);
    let mut req_buf = [0u8; 2048];
    let Ok(n) = s.read(&mut req_buf) else { return; };
    if n == 0 { return; }
    let req = String::from_utf8_lossy(&req_buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    // DNS-rebinding defence: only our own origin is served.
    let host_ok = matches!(header(&req, "Host"), Some("127.0.0.1:27280") | Some("localhost:27280"));
    if !host_ok {
        respond(&mut s, "421 Misdirected Request", "text/plain", b"");
        return;
    }
    let token = session_token();
    let token_ok = header(&req, "X-EdgeFlow-Token") == Some(token)
        || query.split('&').any(|kv| kv == format!("t={token}"));

    if method == "GET" && (path == "/" || path.starts_with("/index")) {
        let html = UI_HTML.replace("__EF_TOKEN__", token);
        respond(&mut s, "200 OK", "text/html; charset=utf-8", html.as_bytes());
        return;
    }
    if !token_ok {
        respond(&mut s, "403 Forbidden", "text/plain", b"");
        return;
    }
    if method == "GET" && path == "/api/state" {
        respond(&mut s, "200 OK", "application/json; charset=utf-8", get_state().as_bytes());
    } else if let Some(cmd) = path.strip_prefix("/api/action/").filter(|_| method == "POST") {
        let res = on_action(cmd);
        respond(&mut s, "200 OK", "application/json; charset=utf-8", res.as_bytes());
    } else if method == "GET" && path == "/cam.mjpg" {
        let hdr = "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=edgeflowframe\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
        if s.write_all(hdr.as_bytes()).is_err() { return; }
        let mut last_seq = 0u64;
        loop {
            let jpg = {
                let mut g = hub.frame.lock().unwrap_or_else(|e| e.into_inner());
                while g.0 == last_seq {
                    g = hub.cvar.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                last_seq = g.0;
                g.1.clone()
            };
            if jpg.is_empty() { continue; }
            let part = format!("--edgeflowframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", jpg.len());
            if s.write_all(part.as_bytes()).is_err() || s.write_all(&jpg).is_err() || s.write_all(b"\r\n").is_err() {
                break;
            }
        }
    } else {
        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    }
}

const UI_HTML: &str = r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>EdgeFlow 2.0</title>
<style>
  :root {
    --bg: #f4f6fa;
    --sidebar: #ffffff;
    --card: #ffffff;
    --card-hover: #f8fafd;
    --border: #e2e7ee;
    --border-hover: #bfcbdc;
    --blue: #2563eb;
    --blue-soft: #eff6ff;
    --blue-soft-border: #bfdbfe;
    --cyan: #0284c7;
    --green: #16a34a;
    --text: #0f172a;
    --text-2: #475569;
    --muted: #64748b;
    --shadow: 0 1px 2px rgba(15,23,42,.06), 0 4px 12px rgba(15,23,42,.05);
  }
  * { box-sizing: border-box; margin: 0; padding: 0; user-select: none; }
  body {
    font-family: "Microsoft YaHei UI", "Segoe UI", system-ui, sans-serif;
    background: var(--bg); color: var(--text);
    display: flex; height: 100vh; overflow: hidden;
  }
  .sidebar {
    width: 196px; background: var(--sidebar); border-right: 1px solid var(--border);
    padding: 22px 14px; display: flex; flex-direction: column; gap: 6px;
  }
  .brand {
    display: flex; align-items: center; gap: 10px; padding: 4px 10px 22px;
    font-size: 19px; font-weight: 700; letter-spacing: -0.3px;
  }
  .brand-dot {
    width: 22px; height: 22px; border-radius: 7px;
    background: linear-gradient(180deg, #3b82f6, #2563eb) ;
    box-shadow: inset 0 0 0 6px transparent, 0 2px 6px rgba(37,99,235,.35);
    position: relative;
  }
  .brand-dot::after { content: ""; position: absolute; inset: 7px; border-radius: 50%; background: #fff; }
  .ver { font-size: 11px; color: var(--blue); background: var(--blue-soft); padding: 2px 7px; border-radius: 99px; font-weight: 600; }
  .nav-item {
    display: flex; align-items: center; gap: 10px; padding: 11px 14px; border-radius: 12px;
    color: var(--muted); font-size: 14px; font-weight: 500; cursor: pointer; transition: all 0.18s ease;
  }
  .nav-item:hover { background: #f3f5f9; color: var(--text); }
  .nav-item.active { background: var(--blue-soft); color: #1d4ed8; font-weight: 600; box-shadow: inset 3px 0 0 var(--blue); }
  .main { flex: 1; padding: 26px 28px 18px; display: flex; flex-direction: column; overflow: hidden; }
  .page { display: none; flex: 1; flex-direction: column; gap: 18px; overflow-y: auto; }
  .page.active { display: flex; }
  h2 { font-size: 20px; font-weight: 700; }
  .sub { font-size: 12.5px; color: var(--muted); margin-top: 4px; }
  .topo { display: grid; grid-template-columns: 1fr 1.35fr 1fr; gap: 16px; margin-top: 4px; }
  .dev-card {
    background: var(--card); border: 1px solid var(--border); border-radius: 18px; box-shadow: var(--shadow);
    padding: 22px 14px; text-align: center; transition: all 0.22s ease; position: relative;
  }
  .dev-card.focused {
    background: var(--blue-soft);
    border-color: var(--blue); box-shadow: 0 4px 16px rgba(37,99,235,0.16);
  }
  .status-dot { position: absolute; top: 14px; left: 16px; width: 8px; height: 8px; border-radius: 50%; background: #94a3b8; }
  .status-dot.online { background: var(--green); box-shadow: 0 0 0 3px rgba(22,163,74,.18); }
  .pri-badge { position: absolute; top: 10px; right: 10px; font-size: 10.5px; font-weight: 700; padding: 3px 8px; border-radius: 999px; background: var(--blue-soft); color: #1d4ed8; border: 1px solid var(--blue-soft-border); display: none; }
  .dev-card.is-primary .pri-badge { display: inline-block; }
  .dev-card.clickable { cursor: pointer; }
  .dev-card.clickable:hover { border-color: var(--border-hover); background: var(--card-hover); }
  .seg { display: inline-flex; background: #eef1f6; border: 1px solid var(--border); border-radius: 12px; padding: 3px; gap: 3px; }
  .seg-btn { border: none; background: transparent; color: var(--muted); font-size: 12.5px; font-weight: 600; padding: 6px 12px; border-radius: 9px; cursor: pointer; transition: .15s; }
  .seg-btn.active { background: var(--blue); color: #fff; }
  .dev-icon { margin: 8px auto 14px; color: var(--blue); }
  .dev-title { font-size: 15px; font-weight: 600; }
  .dev-meta { font-size: 12px; color: var(--muted); margin-top: 5px; }
  .dev-meta.ok { color: #15803d; }
  .row { display: flex; gap: 12px; align-items: center; flex-wrap: wrap; }
  .pill-card {
    flex: 1; min-width: 190px; background: var(--card); border: 1px solid var(--border);
    border-radius: 14px; padding: 14px 16px; display: flex; align-items: center; justify-content: space-between; box-shadow: var(--shadow);
    cursor: pointer; transition: all 0.16s ease;
  }
  .pill-card:hover { background: var(--card-hover); border-color: var(--border-hover); }
  .switch { width: 40px; height: 22px; border-radius: 99px; position: relative; transition: 0.2s; flex-shrink: 0; background: #e2e8f0; box-shadow: inset 0 0 0 1px #cbd5e1; }
  .switch.on { background: var(--blue); }
  .switch::after {
    content: ""; position: absolute; top: 3px; left: 3px; width: 16px; height: 16px;
    border-radius: 50%; background: #fff; transition: 0.2s;
  }
  .switch.on::after { left: 21px; }
  .btn {
    padding: 11px 18px; border-radius: 12px; border: 1px solid var(--border);
    background: var(--card); color: var(--text); font-size: 13.5px; font-weight: 600;
    cursor: pointer; transition: all 0.15s ease; box-shadow: var(--shadow);
  }
  .btn:hover { background: var(--card-hover); border-color: var(--border-hover); transform: translateY(-1px); }
  .btn.success { background: linear-gradient(180deg, #22c55e, #16a34a); border-color: transparent; color: #fff; }
  .btn.success:hover { filter: brightness(1.06); }
  .btn.primary { background: linear-gradient(180deg, #3b82f6, #2563eb); border-color: transparent; color: #fff; }
  .btn.primary:hover { filter: brightness(1.06); }
  .cam-stage {
    flex: 1; min-height: 230px; background: #0f172a; border: 1px solid var(--border);
    border-radius: 16px; display: flex; align-items: center; justify-content: center;
    overflow: hidden; position: relative;
  }
  .cam-stage img { max-width: 100%; max-height: 100%; object-fit: contain; transition: transform 0.2s ease; display: none; }
  .cam-stage.live img { display: block; }
  .cam-stage.live .cam-empty { display: none; }
  .cam-empty { color: var(--muted); font-size: 13.5px; text-align: center; line-height: 1.8; }
  .notif-box {
    flex: 1; background: var(--card); border: 1px solid var(--border); border-radius: 16px; box-shadow: var(--shadow);
    padding: 16px; overflow-y: auto; display: flex; flex-direction: column; gap: 10px;
  }
  .notif-item { background: #f8fafc; border: 1px solid var(--border); border-radius: 10px; padding: 10px 14px; font-size: 13px; }
  .footer {
    margin-top: 12px; padding-top: 10px; border-top: 1px solid var(--border);
    font-size: 12px; color: var(--muted); display: flex; justify-content: space-between;
  }
</style>
</head>
<body>
  <div class="sidebar">
    <div class="brand"><span class="brand-dot"></span>EdgeFlow <span class="ver">2.0</span></div>
    <div class="nav-item active" onclick="showTab(0, this)">设备与键鼠</div>
    <div class="nav-item" onclick="showTab(1, this)">相机与音频</div>
    <div class="nav-item" onclick="showTab(2, this)">通知与剪贴板</div>
    <div class="nav-item" onclick="showTab(3, this)">快捷键与设置</div>
  </div>

  <div class="main">
    <!-- Tab 0 -->
    <div class="page active" id="p0">
      <div>
        <h2>多屏设备拓扑与双向键鼠</h2>
        <div class="sub">鼠标抵住 PC 左/右边缘轻推即可无缝穿越 · 手机全键盘支持角落斜划切横版触控鼠</div>
      </div>
      <div class="topo">
        <div class="dev-card clickable is-primary" id="cardL" onclick="act('primary_left')" title="点击设为优先设备">
          <span class="status-dot" id="dotL"></span>
          <span class="pri-badge">★ 优先设备</span>
          <div class="dev-icon"><svg width="34" height="52" viewBox="0 0 34 52" fill="none"><rect x="2" y="2" width="30" height="48" rx="6" stroke="currentColor" stroke-width="2.5"/><line x1="12" y1="44" x2="22" y2="44" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg></div>
          <div class="dev-title" id="nameL">左侧设备 (OPPO)</div>
          <div class="dev-meta" id="metaL">等待连接</div>
        </div>
        <div class="dev-card focused" id="cardPC">
          <div class="dev-icon"><svg width="64" height="52" viewBox="0 0 64 52" fill="none"><rect x="3" y="4" width="58" height="36" rx="5" stroke="#3b82f6" stroke-width="2.5"/><path d="M22 48H42M32 40V48" stroke="#3b82f6" stroke-width="2.5" stroke-linecap="round"/></svg></div>
          <div class="dev-title">本机 Windows</div>
          <div class="dev-meta" id="metaPC">检测分辨率中...</div>
        </div>
        <div class="dev-card clickable" id="cardR" onclick="act('primary_right')" title="点击设为优先设备">
          <span class="status-dot" id="dotR"></span>
          <span class="pri-badge">★ 优先设备</span>
          <div class="dev-icon"><svg width="34" height="52" viewBox="0 0 34 52" fill="none"><rect x="2" y="2" width="30" height="48" rx="6" stroke="currentColor" stroke-width="2.5"/><line x1="12" y1="44" x2="22" y2="44" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg></div>
          <div class="dev-title" id="nameR">右侧设备 (小米)</div>
          <div class="dev-meta" id="metaR">等待连接</div>
        </div>
      </div>
      <div class="row">
        <div class="pill-card" onclick="act('toggle_edge')">
          <span>边缘键鼠穿屏</span><div class="switch on" id="swEdge"></div>
        </div>
        <button class="btn primary" onclick="act('sync')">刷新连接设备</button>
        <button class="btn success" onclick="act('scan_pair')">扫码连接手机</button>
        <button class="btn" onclick="act('swap')">左右设备互换</button>
      </div>
    </div>

    <!-- Tab 1 -->
    <div class="page" id="p1">
      <div>
        <h2>无线高清相机与双向音频</h2>
        <div class="sub">手机打开「无线摄像头」后画面自动呈现 · 支持远程前/后摄切换、旋转与变焦</div>
      </div>
      <div class="cam-stage" id="camStage">
        <img id="camImg" src="/cam.mjpg?t=__EF_TOKEN__" alt="camera" />
        <div class="cam-empty">等待手机摄像头画面推流<br/>在手机「音视频」页点击开启全屏相机取景</div>
      </div>
      <div class="row">
        <button class="btn" onclick="act('front_back')">前/后摄切换</button>
        <button class="btn" onclick="act('rotate')">旋转 90°</button>
        <button class="btn" onclick="act('zoom_out')">倍率 -</button>
        <button class="btn" onclick="act('zoom_in')">倍率 +</button>
        <button class="btn" onclick="act('torch')">补光灯</button>
        <button class="btn primary" onclick="act('vcam')">注册虚拟相机</button>
      </div>
      <div class="row">
        <div class="pill-card" onclick="act('toggle_ph2pc')">
          <span>手机声音 → 电脑/耳机</span><div class="switch on" id="swPh2Pc"></div>
        </div>
        <div class="pill-card" onclick="act('toggle_pc2ph')">
          <span>电脑声音 → 手机/耳机</span><div class="switch" id="swPc2Ph"></div>
        </div>
      </div>
      <div class="row" style="justify-content: space-between; align-items: center;">
        <span style="font-size:13px; color:var(--muted);">优先接收设备（默认左侧）</span>
        <div class="seg">
          <button class="seg-btn active" id="priLeftBtn" onclick="act('primary_left')">左侧设备</button>
          <button class="seg-btn" id="priRightBtn" onclick="act('primary_right')">右侧设备</button>
        </div>
      </div>
    </div>

    <!-- Tab 2 -->
    <div class="page" id="p2">
      <div>
        <h2>双端消息通知互通与剪贴板同步</h2>
        <div class="sub">实时接收手机消息通知；剪贴板自动同步开启时，任一端复制，另一端直接粘贴</div>
      </div>
      <div class="row">
        <div class="pill-card" onclick="act('toggle_clip_sync')">
          <span>剪贴板自动同步</span>
          <div class="switch" id="swClipSync"></div>
        </div>
        <button class="btn primary" onclick="act('send_notif')">发送测试通知到手机</button>
        <button class="btn" onclick="act('sync_clip')">立即同步一次</button>
      </div>
      <div class="notif-box" id="notifBox">
        <div class="notif-item" style="color:var(--muted)">暂无手机通知 · 在手机「互联」页发送测试通知即可实时显示在此</div>
      </div>
    </div>

    <!-- Tab 3 -->
    <div class="page" id="p3">
      <div>
        <h2>安全快捷键与连接说明</h2>
        <div class="sub">防锁死保护与硬件低延迟通道</div>
      </div>
      <div class="notif-box" style="line-height:1.9; color:var(--text-2); font-size:13.5px;">
        <div>• <b>紧急切回电脑</b>：快速连按两下 <b>Esc</b> / <b>Ctrl+Alt+Esc</b> / <b>Ctrl+Shift+Esc</b></div>
        <div>• <b>断线自动解锁</b>：手机断开或超时 250ms 自动释放 Windows 键鼠，绝不锁死</div>
        <div>• <b>手机全键盘手势</b>：左下角划向中心 → 横版触控鼠；右下角划向中心 → 缺失键位/符号；长按 3 秒 → 拖拽交换键位</div>
        <div>• <b>物理网卡直通</b>：启用 <code>IP_UNICAST_IF</code> 绕过全局 VPN</div>
        <div>• <b>扫码配对</b>：新手机用 EdgeFlow 扫描电脑上的二维码，电脑核对设备信息并点「确认设备」后才建立连接；也可点「刷新连接设备」改用双端 6 位验证码</div>
        <div>• <b>端到端加密</b>：X25519 + HKDF 密钥协商，TCP/UDP 全部 AES-256-GCM 认证加密，防重放</div>
      </div>
      <div>
        <h2>端到端输入延迟</h2>
        <div class="sub">手机发出输入事件 → 电脑完成注入，经 NTP 式四时间戳时钟同步换算；滑动窗口最近 4096 个样本</div>
      </div>
      <div class="notif-box" id="latBox" style="line-height:1.9; color:var(--text-2); font-size:13.5px;"></div>
      <div class="row">
        <button class="btn primary" onclick="act('export_latency')">导出 CSV</button>
        <button class="btn" onclick="act('reset_latency')">清空重测</button>
      </div>
      <div>
        <h2>设备信任管理</h2>
        <div class="sub" id="fpLine">本机密钥指纹：-</div>
      </div>
      <div class="pill-card" onclick="act('toggle_always_verify')">
        <span>每次连接都要求双端输入验证码（更安全，但重连时需要再次输入）</span>
        <div class="switch" id="swAlwaysVerify"></div>
      </div>
      <div class="pill-card" onclick="act('toggle_acoustic_pairing')">
        <span>声波配对：配对时扬声器播放近超声验证码，手机自动填入（仍需双方点击确认）</span>
        <div class="switch" id="swAcoustic"></div>
      </div>
      <div class="row">
        <button class="btn" onclick="if (confirm('移除左侧设备的信任？下次连接需要重新双端验证。')) act('forget_left')">移除左侧设备信任</button>
        <button class="btn" onclick="if (confirm('移除右侧设备的信任？下次连接需要重新双端验证。')) act('forget_right')">移除右侧设备信任</button>
      </div>
    </div>

    <div id="qrModal" style="display:none;position:fixed;inset:0;background:rgba(15,23,42,.45);z-index:50;align-items:center;justify-content:center">
      <div style="background:var(--card);border:1px solid var(--border);box-shadow:0 20px 50px rgba(15,23,42,.25);border-radius:16px;padding:22px 26px;width:340px;text-align:center">
        <div id="qrTitle" style="font-weight:600;font-size:16px;margin-bottom:14px"></div>
        <div id="qrSvg" style="width:240px;height:240px;margin:0 auto;background:#fff;border:1px solid var(--border);border-radius:10px;padding:6px"></div>
        <div id="qrHint" style="color:var(--muted);font-size:12.5px;line-height:1.6;margin:14px 0"></div>
        <button class="btn" onclick="act('scan_cancel')">关闭</button>
      </div>
    </div>

    <div class="footer">
      <span id="toast">正在初始化...</span>
      <span>紧急切回 PC：连按两下 Esc</span>
    </div>
  </div>

<script>
const EF_TOKEN = '__EF_TOKEN__';
let currentTab = 0;
let wasCamLive = false;
function showTab(i, el) {
  currentTab = i;
  document.querySelectorAll('.page').forEach((p, idx) => p.classList.toggle('active', idx === i));
  document.querySelectorAll('.nav-item').forEach((n, idx) => n.classList.toggle('active', idx === i));
}
async function act(cmd) {
  await fetch('/api/action/' + cmd, { method: 'POST', headers: { 'X-EdgeFlow-Token': EF_TOKEN } });
  poll();
}
function meta(rtt, l) {
  return l.n >= 20
    ? `在线 · RTT ${rtt.toFixed(1)}ms · 输入 P50 ${l.p50.toFixed(1)} / P99 ${l.p99.toFixed(1)}ms`
    : `在线 · RTT ${rtt.toFixed(1)}ms`;
}
async function poll() {
  try {
    const r = await fetch('/api/state', { headers: { 'X-EdgeFlow-Token': EF_TOKEN } });
    const s = await r.json();
    document.getElementById('nameL').textContent = s.left_ok ? s.left_name : '左侧设备 (OPPO)';
    document.getElementById('metaL').textContent = s.left_ok ? meta(s.left_rtt, s.lat[0]) : '等待连接';
    document.getElementById('metaL').className = 'dev-meta' + (s.left_ok ? ' ok' : '');
    document.getElementById('dotL').className = 'status-dot' + (s.left_ok ? ' online' : '');

    document.getElementById('nameR').textContent = s.right_ok ? s.right_name : '右侧设备 (小米)';
    document.getElementById('metaR').textContent = s.right_ok ? meta(s.right_rtt, s.lat[1]) : '等待连接';
    document.getElementById('latBox').replaceChildren(...['左侧', '右侧'].map((name, i) => {
      const l = s.lat[i];
      const d = document.createElement('div');
      d.textContent = l.n === 0
        ? `${name}：暂无样本（在手机触控板上滑动即可采样）`
        : `${name}：样本 ${l.n} · P50 ${l.p50.toFixed(2)} ms · P90 ${l.p90.toFixed(2)} ms · P99 ${l.p99.toFixed(2)} ms · 最大 ${l.max.toFixed(2)} ms` +
          (l.err === null ? '' : ` · 时钟同步误差 ≤ ±${l.err.toFixed(2)} ms`);
      return d;
    }));
    document.getElementById('metaR').className = 'dev-meta' + (s.right_ok ? ' ok' : '');
    document.getElementById('dotR').className = 'status-dot' + (s.right_ok ? ' online' : '');

    document.getElementById('metaPC').textContent = `${s.pc_w} × ${s.pc_h} · 原片直投就绪`;
    document.getElementById('cardL').classList.toggle('focused', s.active === 'left');
    document.getElementById('cardPC').classList.toggle('focused', s.active === 'pc');
    document.getElementById('cardR').classList.toggle('focused', s.active === 'right');
    document.getElementById('cardL').classList.toggle('is-primary', s.primary !== 'right');
    document.getElementById('cardR').classList.toggle('is-primary', s.primary === 'right');
    document.getElementById('priLeftBtn').classList.toggle('active', s.primary !== 'right');
    document.getElementById('priRightBtn').classList.toggle('active', s.primary === 'right');
    document.getElementById('priLeftBtn').textContent = '左侧 · ' + (s.left_ok ? s.left_name : '未连');
    document.getElementById('priRightBtn').textContent = '右侧 · ' + (s.right_ok ? s.right_name : '未连');

    document.getElementById('swEdge').classList.toggle('on', s.edge_on);
    document.getElementById('swPh2Pc').classList.toggle('on', s.ph2pc);
    document.getElementById('swPc2Ph').classList.toggle('on', s.pc2ph);
    document.getElementById('toast').textContent = s.toast;
    const qm = document.getElementById('qrModal');
    if (s.qr) {
      if (qm.dataset.svg !== s.qr.svg) {
        document.getElementById('qrSvg').innerHTML = s.qr.svg;
        qm.dataset.svg = s.qr.svg;
      }
      document.getElementById('qrTitle').textContent = s.qr.title;
      document.getElementById('qrHint').textContent = s.qr.hint;
      qm.style.display = 'flex';
    } else {
      qm.style.display = 'none';
      qm.dataset.svg = '';
    }
    document.getElementById('swAlwaysVerify').classList.toggle('on', !!s.always_verify);
    document.getElementById('swClipSync').classList.toggle('on', !!s.clip_sync);
    document.getElementById('swAcoustic').classList.toggle('on', !!s.acoustic_pairing);
    document.getElementById('fpLine').textContent = '本机密钥指纹：' + (s.fingerprint || '-');

    const stage = document.getElementById('camStage');
    const img = document.getElementById('camImg');
    stage.classList.toggle('live', s.cam_live);
    img.style.transform = `rotate(${(s.cam_rot || 0) * 90}deg)`;
    if (s.cam_live && !wasCamLive && currentTab !== 1) {
      showTab(1, document.querySelectorAll('.nav-item')[1]);
    }
    wasCamLive = s.cam_live;

    if (s.notifs && s.notifs.length > 0) {
      const box = document.getElementById('notifBox');
      box.replaceChildren(...s.notifs.map(n => {
        const d = document.createElement('div');
        d.className = 'notif-item';
        d.textContent = n; // phone-supplied text: never parse as HTML
        return d;
      }));
    }
  } catch (e) {}
}
setInterval(poll, 400);
poll();
</script>
</body>
</html>
"##;
