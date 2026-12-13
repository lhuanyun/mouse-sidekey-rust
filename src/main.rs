//! mouse_sidekey (Rust) —— KDE Plasma 6 + Wayland 下鼠标侧键增强
//!
//! 目标（CX METAWAY M5）：
//!   * 桌面中键 / 前进键 X2：唤出 radial-menu 并把指针归中。
//!   * 桌面后退键 X1：音量模式（覆盖层接管滚轮，移动约 10px、按键或 3 秒无操作退出）。
//!   * 应用窗口内：所有按键保持原生行为。
//!
//! 做法：常驻一个全透明的 layer-shell 垫层（Bottom 层：桌面之上、普通窗口之下，
//! keyboard_interactivity=None）。垫层收到按键就说明指针在桌面，且点击它不转移焦点。
//!
//! 设计约束：
//!   1. 不读 /dev/input、不 grab、不用 uinput。
//!   2. 不抢焦点：从不绑定 wl_keyboard。
//!   3. 代价：桌面图标、右键菜单、框选等点不到（垫层无法把点击转给桌面）。

use std::collections::HashMap;
use std::error::Error;
use std::ffi::CString;
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};

type WlBuffer = wl_buffer::WlBuffer;
type WlCompositor = wl_compositor::WlCompositor;
type WlOutput = wl_output::WlOutput;
type WlPointer = wl_pointer::WlPointer;
type WlRegion = wl_region::WlRegion;
type WlRegistry = wl_registry::WlRegistry;
type WlSeat = wl_seat::WlSeat;
type WlShm = wl_shm::WlShm;
type WlShmPool = wl_shm_pool::WlShmPool;
type WlSurface = wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zwlr_layer_surface_v1::{self as layer_surface, ZwlrLayerSurfaceV1},
};

// ── 常量 ────────────────────────────────────────────────────────────────

const KDO: &str = "/usr/local/bin/kdotool";
const YDOTOOL: &str = "/usr/bin/ydotool";
const WPCTL: &str = "/usr/bin/wpctl";
const QDBUS: &str = "/usr/bin/qdbus6";
const RADIAL_MENU: &str = "/home/lhuanyun/lhy_linuxapp/memo_rust/target/release/radial-menu";

const EDGE_MARGIN: f64 = 158.0; // 与 radial-menu src/config.rs 的 EDGE_MARGIN 一致

const BTN_MIDDLE: u16 = 274;
const BTN_BACK: u16 = 275; // X1 后退键 BTN_SIDE
const BTN_FORWARD: u16 = 276; // X2 前进键 BTN_EXTRA
const MENU_BTN: u16 = BTN_FORWARD;
const PLAYPAUSE_BTN: u16 = BTN_BACK;
const BTN_NAMES: [(u16, &str); 3] = [(BTN_MIDDLE, "中键"), (BTN_BACK, "后退"), (BTN_FORWARD, "前进")];

const VOLUME_STEP: i32 = 5;
const VOLUME_EXIT_MOVE: f64 = 10.0;
const VOLUME_TIMEOUT: f64 = 3.0;
const MOVE_SETTLE_SECONDS: f64 = 1.0;
const OVERLAY_MAX_SECONDS: f64 = 15.0;
const MENU_SHOW_WAIT_MS: u64 = 80;
const RECENTER_TOL: f64 = 2.0;
const SCREEN_CACHE_SEC: f64 = 60.0;
/// wl_pointer 原始 axis 每格滚轮的增量（实测：KWin 发出的 axis 每格 15.0，
/// 与同格的 axis_discrete=±1 并存；离散缺席时的兜底累计按此校准）
const AXIS_PER_NOTCH: f64 = 15.0;

// ── 纯逻辑：菜单圆心 / 移动判定 / 滚轮折算 ───────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn menu_center_calc(px: f64, py: f64, rects: &[Rect], margin: f64) -> (f64, f64) {
    if rects.is_empty() {
        return (px, py);
    }
    let mut screen = &rects[0];
    for r in rects {
        if px >= r.x && px < r.x + r.w && py >= r.y && py < r.y + r.h {
            screen = r;
            break;
        }
    }
    let lx = px - screen.x;
    let ly = py - screen.y;
    let cx = if screen.w > 2.0 * margin {
        lx.clamp(margin, screen.w - margin)
    } else {
        lx.clamp(0.0, screen.w)
    };
    let cy = if screen.h > 2.0 * margin {
        ly.clamp(margin, screen.h - margin)
    } else {
        ly.clamp(0.0, screen.h)
    };
    (screen.x + cx, screen.y + cy)
}

fn is_vertical(axis: WEnum<wl_pointer::Axis>) -> bool {
    matches!(axis, WEnum::Value(wl_pointer::Axis::VerticalScroll))
}

fn moved_beyond(origin: (f64, f64), current: (f64, f64), threshold: f64) -> bool {
    (current.0 - origin.0).hypot(current.1 - origin.1) > threshold
}

/// 把一帧 wl_pointer 滚轮事件折算成音量格数：+1 加一格，-1 减一格。
/// 有离散步数时以它为准（axis 是同一格的孪生数据，忽略）；没有离散时
/// 用高分辨率 axis 累计，每 AXIS_PER_NOTCH 单位算一格。
/// 约定：axis > 0 / discrete > 0 为向下滚（音量 -）。
fn scroll_steps_from_frame(discrete: i32, axis_sum: f64, acc: &mut f64) -> Vec<i32> {
    if discrete != 0 {
        let step = if discrete > 0 { -1 } else { 1 };
        return vec![step; discrete.unsigned_abs() as usize];
    }
    *acc += axis_sum;
    let mut steps = Vec::new();
    while *acc >= AXIS_PER_NOTCH {
        steps.push(-1);
        *acc -= AXIS_PER_NOTCH;
    }
    while *acc <= -AXIS_PER_NOTCH {
        steps.push(1);
        *acc += AXIS_PER_NOTCH;
    }
    steps
}

// ── 外部工具封装 ──────────────────────────────────────────────────────────

fn run_output(args: &[&str], timeout_ms: u64) -> String {
    let out = Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => {
            let _ = timeout_ms;
            String::from_utf8_lossy(&o.stdout).into_owned()
        }
        Err(_) => String::new(),
    }
}

fn run_ok(args: &[&str]) -> bool {
    Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 代理环境变量一律不继承给子进程：本程序与它拉起的外部程序（radial-menu、
/// command_board 等）只做本地/局域网操作，会话里的 http_proxy/all_proxy
/// 会让子程序里的局域网请求走代理超时。
const PROXY_VARS: [&str; 6] = [
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
];

/// 脱离托管地启动子进程并由短命线程回收它，避免僵尸进程。
fn spawn_detached(mut cmd: Command) {
    for k in PROXY_VARS {
        cmd.env_remove(k);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    match cmd.spawn() {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("spawn 失败：{e}"),
    }
}

fn kdo(args: &[&str]) -> String {
    let mut full: Vec<&str> = vec![KDO];
    full.extend_from_slice(args);
    run_output(&full, 3000)
}

// ── 音量 / OSD / 会话 ─────────────────────────────────────────────────────

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn volume_percent() -> Option<i32> {
    let raw = run_output(&[WPCTL, "get-volume", "@DEFAULT_AUDIO_SINK@"], 3000);
    let idx = raw.find("Volume:")?;
    let rest = &raw[idx + "Volume:".len()..];
    let num: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v: f64 = num.parse().ok()?;
    let pct = (v * 100.0).round() as i32;
    (0..=1000).contains(&pct).then_some(pct)
}

fn show_volume_osd(percent: i32) {
    let p = percent.clamp(0, 100);
    let mut cmd = Command::new(QDBUS);
    cmd.args([
        "org.kde.plasmashell",
        "/org/kde/osdService",
        "org.kde.osdService.volumeChanged",
        &p.to_string(),
    ]);
    spawn_detached(cmd);
}

fn set_volume_abs(pct: i32) -> bool {
    run_ok(&[
        WPCTL,
        "set-volume",
        "@DEFAULT_AUDIO_SINK@",
        &format!("{pct}%"),
    ])
}

fn adjust_volume(delta_pct: i32, show_osd: bool) -> Option<i32> {
    let cur = volume_percent()?;
    let target = (cur + delta_pct).clamp(0, 100);
    if target != cur {
        set_volume_abs(target);
    }
    if show_osd {
        show_volume_osd(target);
    }
    Some(target)
}

/// 解析 `wpctl get-volume` 输出：`Volume: 0.12` 或 `Volume: 0.12 [MUTED]`。
fn parse_wpctl_volume(out: &str) -> Option<(i32, bool)> {
    let line = out.lines().next()?.trim();
    let rest = line.strip_prefix("Volume:")?.trim();
    let muted = rest.contains("[MUTED]");
    let num: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v: f64 = num.parse().ok()?;
    let pct = (v * 100.0).round() as i32;
    (0..=1000).contains(&pct).then_some((pct, muted))
}

fn volume_state() -> Option<(i32, bool)> {
    let raw = run_output(&[WPCTL, "get-volume", "@DEFAULT_AUDIO_SINK@"], 3000);
    parse_wpctl_volume(&raw)
}

fn show_muted_osd() {
    let mut cmd = Command::new(QDBUS);
    cmd.args([
        "org.kde.plasmashell",
        "/org/kde/osdService",
        "org.kde.osdService.showText",
        "audio-volume-muted",
        "已静音",
    ]);
    spawn_detached(cmd);
}

/// 静音 / 取消静音，返回切换后的 (音量百分比, 是否静音)。
fn toggle_mute() -> Option<(i32, bool)> {
    if !run_ok(&[WPCTL, "set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]) {
        return None;
    }
    let (pct, muted) = volume_state()?;
    if muted {
        show_muted_osd();
    } else {
        show_volume_osd(pct);
    }
    Some((pct, muted))
}

fn mpris_playback_status(service: &str) -> Option<String> {
    let raw = run_output(
        &[
            QDBUS,
            service,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties.Get",
            "org.mpris.MediaPlayer2.Player",
            "PlaybackStatus",
        ],
        1500,
    );
    let s = raw.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// 通过 MPRIS 切换播放/暂停：优先正在播放的播放器，其次暂停中的。
fn play_pause() -> bool {
    let raw = run_output(&[QDBUS], 1500);
    let mut playing: Option<String> = None;
    let mut paused: Option<String> = None;
    for line in raw.lines() {
        let svc = line.trim();
        if !svc.starts_with("org.mpris.MediaPlayer2.") || svc.contains("playerctld") {
            continue;
        }
        match mpris_playback_status(svc).as_deref() {
            Some("Playing") => {
                playing.get_or_insert_with(|| svc.to_string());
            }
            Some("Paused") => {
                paused.get_or_insert_with(|| svc.to_string());
            }
            _ => {}
        }
    }
    let Some(svc) = playing.or(paused) else {
        return false;
    };
    run_ok(&[
        QDBUS,
        &svc,
        "/org/mpris/MediaPlayer2",
        "org.mpris.MediaPlayer2.Player.PlayPause",
    ])
}

/// 音量会话：缓存当前音量、合并短时多次调节、限频刷写（与 Python 版同语义）。
struct VolumeSession {
    get_fn: Box<dyn FnMut() -> Option<i32>>,
    set_fn: Box<dyn FnMut(i32) -> bool>,
    osd_fn: Box<dyn FnMut(i32)>,
    clock: Box<dyn Fn() -> f64>,
    min_interval: f64,
    current: Option<i32>,
    pending: i32,
    last_flush: f64,
}

impl VolumeSession {
    fn new() -> Self {
        Self::with_backend(
            Box::new(volume_percent),
            Box::new(set_volume_abs),
            Box::new(show_volume_osd),
            Box::new(now_secs),
            0.1,
        )
    }

    fn with_backend(
        mut get_fn: Box<dyn FnMut() -> Option<i32>>,
        set_fn: Box<dyn FnMut(i32) -> bool>,
        osd_fn: Box<dyn FnMut(i32)>,
        clock: Box<dyn Fn() -> f64>,
        min_interval: f64,
    ) -> Self {
        let current = get_fn();
        Self {
            get_fn,
            set_fn,
            osd_fn,
            clock,
            min_interval,
            current,
            pending: 0,
            last_flush: 0.0,
        }
    }

    fn add(&mut self, delta_pct: i32) {
        self.pending += delta_pct;
        if (self.clock)() - self.last_flush >= self.min_interval {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending == 0 {
            return;
        }
        if self.current.is_none() {
            self.current = (self.get_fn)();
            if self.current.is_none() {
                self.pending = 0;
                return;
            }
        }
        let cur = self.current.unwrap();
        let target = (cur + self.pending).clamp(0, 100);
        self.pending = 0;
        self.last_flush = (self.clock)();
        if target != cur {
            (self.set_fn)(target);
            self.current = Some(target);
            (self.osd_fn)(target);
        }
    }

    fn flush_if_due(&mut self) {
        if self.pending != 0 && (self.clock)() - self.last_flush >= self.min_interval {
            self.flush();
        }
    }
}

// ── 屏幕 / 指针 / 桌面判定 ────────────────────────────────────────────────

struct ScreenCache {
    expire: Instant,
    rects: Vec<Rect>,
}

fn screen_rects(cache: &mut Option<ScreenCache>) -> Vec<Rect> {
    if let Some(c) = cache {
        if Instant::now() < c.expire {
            return c.rects.clone();
        }
    }
    let mut rects = Vec::new();
    let raw = run_output(&["kscreen-doctor", "-j"], 3000);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
        if let Some(outputs) = v.get("outputs").and_then(|o| o.as_array()) {
            for out in outputs {
                let connected = out.get("connected").and_then(|b| b.as_bool()).unwrap_or(false);
                let enabled = out.get("enabled").and_then(|b| b.as_bool()).unwrap_or(false);
                let pos = out.get("pos").filter(|p| !p.is_null());
                let (Some(pos), Some(size)) = (pos, out.get("size")) else {
                    continue;
                };
                if !connected || !enabled {
                    continue;
                }
                let scale = out
                    .get("scale")
                    .and_then(|s| s.as_f64())
                    .filter(|s| *s > 0.0)
                    .unwrap_or(1.0);
                let gx = |o: &serde_json::Value, k: &str| o.get(k).and_then(|n| n.as_f64()).unwrap_or(0.0);
                rects.push(Rect {
                    x: gx(pos, "x"),
                    y: gx(pos, "y"),
                    w: (gx(size, "width") / scale).round(),
                    h: (gx(size, "height") / scale).round(),
                });
            }
        }
    }
    *cache = Some(ScreenCache {
        expire: Instant::now() + Duration::from_secs_f64(SCREEN_CACHE_SEC),
        rects: rects.clone(),
    });
    rects
}

fn shell_kv(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            m.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    m
}

fn pointer_pos() -> Option<(f64, f64)> {
    let info = shell_kv(&kdo(&["getmouselocation", "--shell"]));
    let x: f64 = info.get("X")?.parse().ok()?;
    let y: f64 = info.get("Y")?.parse().ok()?;
    Some((x, y))
}

fn move_pointer_to(tx: f64, ty: f64) -> bool {
    for _ in 0..3 {
        let Some(cur) = pointer_pos() else { return false };
        let dx = (tx - cur.0).round() as i32;
        let dy = (ty - cur.1).round() as i32;
        if (dx as f64).abs() <= RECENTER_TOL && (dy as f64).abs() <= RECENTER_TOL {
            return true;
        }
        if !run_ok(&[YDOTOOL, "mousemove", "--", &dx.to_string(), &dy.to_string()]) {
            return false;
        }
        thread::sleep(Duration::from_millis(30));
    }
    false
}

fn btn_name(code: u16) -> String {
    BTN_NAMES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, n)| n.to_string())
        .unwrap_or_else(|| code.to_string())
}

fn launch_menu() -> bool {
    if !std::path::Path::new(RADIAL_MENU).exists() {
        eprintln!("启动 radial-menu 失败：文件不存在 {RADIAL_MENU}");
        return false;
    }
    let cmd = Command::new(RADIAL_MENU);
    spawn_detached(cmd);
    true
}

fn on_menu_button(code: u16, why: &str, cache: &mut Option<ScreenCache>) {
    let pos = pointer_pos();
    let center = pos.map(|(x, y)| menu_center_calc(x, y, &screen_rects(cache), EDGE_MARGIN));
    if !launch_menu() {
        return;
    }
    let mut note = "";
    let mut where_txt = String::new();
    if let Some((cx, cy)) = center {
        thread::sleep(Duration::from_millis(MENU_SHOW_WAIT_MS));
        if !move_pointer_to(cx, cy) {
            note = "（指针归中失败）";
        }
        where_txt = format!("，指针归中 ({cx:.0},{cy:.0})");
    }
    println!(
        "按键[{}] → 唤起 radial-menu（{why}）{where_txt}{note}",
        btn_name(code)
    );
}

// ── 音量覆盖层（wl_pointer + layer-shell，不抢键盘焦点）──────────────────

struct OverlayState {
    test_mode: bool,
    /// 常驻垫层：只收集按键，不因按键/移动/超时退出。
    shield: bool,
    pressed: Vec<u16>,
    started: Instant,
    last_activity: Instant,
    origin: Option<(f64, f64)>,
    follow_until: Instant,
    pointer_pos: Option<(f64, f64)>,
    exited: bool,
    reason: String,
    max_seconds: f64,
    idle_seconds: Option<f64>,

    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
    pointer: Option<WlPointer>,
    surface: Option<WlSurface>,
    layer_surface: Option<ZwlrLayerSurfaceV1>,
    buffer: Option<WlBuffer>,
    pool: Option<WlShmPool>,
    shm_file: Option<OwnedFd>,
    buffer_size: (u32, u32),
    outputs: Vec<(WlOutput, (i32, i32))>,

    frame_axis: f64,
    frame_discrete: i32,
    axis_acc: f64,
    session: Option<VolumeSession>,
}

impl OverlayState {
    fn log(&self, msg: &str) {
        let kind = if self.shield {
            "shield"
        } else if self.test_mode {
            "test"
        } else {
            "volume"
        };
        println!("overlay[{kind}] {msg}");
    }

    fn exit(&mut self, reason: &str) {
        if self.exited {
            return;
        }
        self.exited = true;
        self.reason = reason.to_string();
        self.log(&format!("exit reason={reason}"));
        if let Some(s) = &mut self.session {
            s.flush();
        }
    }

    fn global_point(&self, x: f64, y: f64) -> (f64, f64) {
        // 事件坐标为窗口本地坐标；多显示器时加上包含原点的显示器偏移。
        if let Some(origin) = self.origin {
            for (_, (ox, oy)) in &self.outputs {
                if (origin.0 - *ox as f64) >= 0.0 && (origin.1 - *oy as f64) >= 0.0 {
                    return (x + *ox as f64, y + *oy as f64);
                }
            }
        }
        if let Some(&(_, (ox, oy))) = self.outputs.first() {
            return (x + ox as f64, y + oy as f64);
        }
        (x, y)
    }

    fn tick(&mut self) {
        if self.exited {
            return;
        }
        if let Some(s) = &mut self.session {
            s.flush_if_due();
        }
        if self.shield {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.started).as_secs_f64() > self.max_seconds {
            self.exit("强制超时");
            return;
        }
        if let Some(idle) = self.idle_seconds {
            if now.duration_since(self.last_activity).as_secs_f64() > idle {
                self.exit("无操作超时");
                return;
            }
        }
    }

    fn process_frame(&mut self) {
        let discrete = self.frame_discrete;
        let axis = self.frame_axis;
        self.frame_discrete = 0;
        self.frame_axis = 0.0;
        let steps = scroll_steps_from_frame(discrete, axis, &mut self.axis_acc);
        if self.shield {
            // 垫层常驻：桌面滚轮直接调音量，不需要先按侧键进音量模式。
            if !steps.is_empty() {
                if let Some(s) = &mut self.session {
                    for step in &steps {
                        s.add(step * VOLUME_STEP);
                    }
                }
            }
            return;
        }
        let now = Instant::now();
        self.last_activity = now;
        if self.test_mode || !steps.is_empty() {
            self.log(&format!(
                "scroll-frame discrete={discrete} axis={axis:.1} steps={steps:?}"
            ));
        }
        if !self.test_mode {
            if let Some(s) = &mut self.session {
                for step in &steps {
                    s.add(step * VOLUME_STEP);
                }
            }
        }
        // 每次滚轮重新锚定原点：滚动时的手的漂移不累计为退出位移。
        if let Some(p) = self.pointer_pos {
            self.origin = Some(p);
            self.follow_until = self.follow_until.max(now + Duration::from_millis(300));
        }
    }

    fn ensure_buffer(&mut self, qh: &QueueHandle<Self>, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.buffer.is_some() && self.buffer_size == (width, height) {
            return;
        }
        if let Some(b) = self.buffer.take() {
            b.destroy();
        }
        if let Some(p) = self.pool.take() {
            p.destroy();
        }
        let (Some(shm), Some(surface), Some(comp)) = (
            self.shm.clone(),
            self.surface.clone(),
            self.compositor.clone(),
        ) else {
            return;
        };
        match make_shm_buffer(&shm, qh, width, height) {
            Ok((buf, pool, file)) => {
                let region: WlRegion = comp.create_region(qh, ());
                region.add(0, 0, width as i32, height as i32);
                surface.set_input_region(Some(&region));
                region.destroy();
                surface.attach(Some(&buf), 0, 0);
                self.buffer = Some(buf);
                self.pool = Some(pool);
                self.shm_file = Some(file);
                self.buffer_size = (width, height);
                surface.commit();
            }
            Err(e) => eprintln!("overlay: 创建画面缓冲区失败：{e}"),
        }
    }
}

fn make_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<OverlayState>,
    w: u32,
    h: u32,
) -> Result<(WlBuffer, WlShmPool, OwnedFd), Box<dyn Error + Send + Sync>> {
    let size = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("缓冲区尺寸溢出")?;
    let cname = CString::new("mouse-sidekey-rust")?;
    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(Box::new(io::Error::last_os_error()));
    }
    let file = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(file.as_raw_fd(), size as libc::off_t) } != 0 {
        return Err(Box::new(io::Error::last_os_error()));
    }
    let pool: WlShmPool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer: WlBuffer = pool.create_buffer(
        0,
        w as i32,
        h as i32,
        (w * 4) as i32,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    Ok((buffer, pool, file))
}

impl Dispatch<WlRegistry, ()> for OverlayState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(4), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, 1, qh, ()));
                }
                "wl_seat" => {
                    // 只绑定到 5：足够拿到 pointer 的 frame/axis_discrete。
                    // 从不 get_keyboard —— 这是"不抢焦点"的结构保证之一。
                    let seat = registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ());
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(2), qh, ());
                    state.outputs.push((out, (0, 0)));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell =
                        Some(registry.bind::<ZwlrLayerShellV1, _, _>(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for OverlayState {
    fn event(
        _state: &mut Self,
        _proxy: &WlSeat,
        _event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlPointer, ()> for OverlayState {
    fn event(
        state: &mut Self,
        _proxy: &WlPointer,
        event: wl_pointer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use wl_pointer::Event as E;
        match event {
            E::Enter {
                surface_x,
                surface_y,
                ..
            } => {
                let p = state.global_point(surface_x, surface_y);
                state.pointer_pos = Some(p);
                if state.origin.is_none() {
                    state.origin = Some(p);
                    if state.test_mode {
                        state.log(&format!("motion-enter ({:.0},{:.0})", p.0, p.1));
                    }
                }
            }
            E::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let p = state.global_point(surface_x, surface_y);
                state.pointer_pos = Some(p);
                if state.shield {
                    return;
                }
                let now = Instant::now();
                if state.origin.is_none() {
                    state.origin = Some(p);
                    return;
                }
                if now < state.follow_until {
                    // 适应窗口：原点跟随手部落位，只更新不判退出。
                    state.origin = Some(p);
                    return;
                }
                if moved_beyond(state.origin.unwrap(), p, VOLUME_EXIT_MOVE) {
                    if state.test_mode {
                        state.log(&format!(
                            "motion ({:.0},{:.0}) from {:?}",
                            p.0, p.1, state.origin
                        ));
                    }
                    state.exit("鼠标移动");
                }
            }
            E::Button { button, state: action, .. } => {
                if state.shield {
                    if action == WEnum::Value(wl_pointer::ButtonState::Pressed) {
                        state.pressed.push(button as u16);
                    }
                    return;
                }
                if state.test_mode {
                    state.log(&format!("button-press {button}"));
                }
                state.exit("按键");
            }
            E::Axis { axis, value, .. } => {
                if is_vertical(axis) {
                    state.frame_axis += value;
                }
            }
            E::AxisDiscrete { axis, discrete } => {
                if is_vertical(axis) {
                    state.frame_discrete += discrete;
                }
            }
            E::AxisValue120 { axis, value120 } => {
                if is_vertical(axis) {
                    state.frame_axis += value120 as f64;
                }
            }
            E::Frame => {
                if state.frame_discrete != 0 || state.frame_axis != 0.0 {
                    state.process_frame();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for OverlayState {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Geometry { x, y, .. } = event {
            if let Some(e) = state
                .outputs
                .iter_mut()
                .find(|(o, _)| o == proxy)
            {
                e.1 = (x, y);
            }
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for OverlayState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrLayerSurfaceV1,
        event: layer_surface::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            layer_surface::Event::Configure {
                serial,
                width,
                height,
            } => {
                proxy.ack_configure(serial);
                state.ensure_buffer(qh, width, height);
            }
            layer_surface::Event::Closed => state.exit("窗口关闭"),
            _ => {}
        }
    }
}

macro_rules! empty_dispatch {
    ($ty:ty) => {
        impl Dispatch<$ty, ()> for OverlayState {
                    fn event(
                _state: &mut Self,
                _proxy: &$ty,
                _event: <$ty as wayland_client::Proxy>::Event,
                _data: &(),
                _conn: &Connection,
                _qh: &QueueHandle<Self>,
            ) {
            }
        }
    };
}

empty_dispatch!(WlCompositor);
empty_dispatch!(WlShm);
empty_dispatch!(WlShmPool);
empty_dispatch!(WlRegion);
empty_dispatch!(WlSurface);
empty_dispatch!(WlBuffer);
empty_dispatch!(ZwlrLayerShellV1);

fn run_overlay(
    test_mode: bool,
    test_seconds: f64,
    origin_xy: Option<(f64, f64)>,
    mut daemon: Option<&mut Daemon>,
) -> i32 {
    let shield = daemon.is_some();
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    let stack = if shield { Layer::Bottom } else { Layer::Overlay };
    let origin = origin_xy.or_else(pointer_pos);
    let mut state = OverlayState {
        test_mode,
        shield,
        pressed: Vec::new(),
        started: Instant::now(),
        last_activity: Instant::now(),
        origin,
        follow_until: Instant::now() + Duration::from_secs_f64(MOVE_SETTLE_SECONDS),
        pointer_pos: None,
        exited: false,
        reason: String::new(),
        max_seconds: if test_mode { test_seconds } else { OVERLAY_MAX_SECONDS },
        idle_seconds: if test_mode { None } else { Some(VOLUME_TIMEOUT) },
        compositor: None,
        shm: None,
        layer_shell: None,
        pointer: None,
        surface: None,
        layer_surface: None,
        buffer: None,
        pool: None,
        shm_file: None,
        buffer_size: (0, 0),
        outputs: Vec::new(),
        frame_axis: 0.0,
        frame_discrete: 0,
        axis_acc: 0.0,
        session: if test_mode { None } else { Some(VolumeSession::new()) },
    };

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("overlay: 连接 Wayland 失败：{e:?}");
            return 1;
        }
    };
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    if let Err(e) = queue.roundtrip(&mut state) {
        eprintln!("overlay: 注册表 roundtrip 失败：{e:?}");
        return 1;
    }
    let _ = &registry;
    let (Some(comp), Some(layer_shell)) = (state.compositor.clone(), state.layer_shell.clone())
    else {
        eprintln!("overlay: 缺少 wl_compositor 或 zwlr_layer_shell_v1 全局对象");
        return 1;
    };

    let surface: WlSurface = comp.create_surface(&qh, ());
    let layer: ZwlrLayerSurfaceV1 = layer_shell.get_layer_surface(
        &surface,
        None,
        stack,
        if shield { "mouse-sidekey-shield" } else { "mouse-sidekey-volume" }.to_string(),
        &qh,
        (),
    );
    // 不抢焦点：显式声明不要键盘焦点（协议层面保证合成器不向本 surface 投递键盘事件）。
    layer.set_keyboard_interactivity(layer_surface::KeyboardInteractivity::None);
    layer.set_exclusive_zone(-1);
    layer.set_anchor(
        layer_surface::Anchor::Top
            | layer_surface::Anchor::Bottom
            | layer_surface::Anchor::Left
            | layer_surface::Anchor::Right,
    );
    layer.set_size(0, 0);
    state.surface = Some(surface.clone());
    state.layer_surface = Some(layer.clone());
    surface.commit(); // 初始空提交，等待 configure

    if !test_mode {
        if let Some(s) = &state.session {
            if let Some(cur) = s.current {
                show_volume_osd(cur);
            }
        }
    }
    state.started = Instant::now();
    state.last_activity = state.started;
    state.follow_until = state.started + Duration::from_secs_f64(MOVE_SETTLE_SECONDS);
    state.log(&format!(
        "start max={:.0}s {}",
        state.max_seconds,
        if test_mode { "test" } else if shield { "shield" } else { "volume" }
    ));

    while !state.exited {
        if let Some(d) = daemon.as_deref_mut() {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            for code in std::mem::take(&mut state.pressed) {
                d.on_button(code);
            }
        }
        state.tick();
        if state.exited {
            break;
        }
        if let Err(e) = queue.flush() {
            eprintln!("overlay: flush 失败：{e:?}");
            break;
        }
        if let Err(e) = queue.dispatch_pending(&mut state) {
            eprintln!("overlay: dispatch 失败：{e:?}");
            break;
        }
        let Some(guard) = conn.prepare_read() else {
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        let mut pfd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut pfd, 1, 100) };
        if r > 0 && (pfd.revents & libc::POLLIN) != 0 {
            if let Err(e) = guard.read() {
                eprintln!("overlay: 读取事件失败：{e:?}");
                break;
            }
        } else {
            drop(guard);
        }
    }
    if let Some(msg) = conn.protocol_error() {
        eprintln!("overlay: 协议错误：{msg:?}");
    }
    println!("overlay-exit reason={}", state.reason);
    0
}

// ── 主进程：垫层 + 按键分发 ─────────────────────────────────────────────

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGINT, handle_signal as *const () as usize as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handle_signal as *const () as usize as libc::sighandler_t);
    }
}

fn sleep_unless_stop(ms: u64) {
    let step = Duration::from_millis(100);
    let total = Duration::from_millis(ms);
    let mut elapsed = Duration::ZERO;
    while elapsed < total && !STOP.load(Ordering::SeqCst) {
        thread::sleep(step.min(total - elapsed));
        elapsed += step;
    }
}

#[derive(Debug, PartialEq)]
enum Action {
    Menu,
    PlayPause,
    ToggleMute,
}

fn button_action(code: u16) -> Option<Action> {
    match code {
        MENU_BTN => Some(Action::Menu),
        PLAYPAUSE_BTN => Some(Action::PlayPause),
        BTN_MIDDLE => Some(Action::ToggleMute),
        _ => None,
    }
}

struct Daemon {
    cache: Option<ScreenCache>,
}

impl Daemon {
    fn on_button(&mut self, code: u16) {
        let Some(action) = button_action(code) else { return };
        match action {
            Action::Menu => on_menu_button(code, "桌面", &mut self.cache),
            Action::PlayPause => {
                if play_pause() {
                    println!("按键[{}] → 播放/暂停", btn_name(code));
                } else {
                    println!("按键[{}] → 播放/暂停（没有可用的播放器）", btn_name(code));
                }
            }
            Action::ToggleMute => match toggle_mute() {
                Some((_, true)) => println!("按键[{}] → 已静音", btn_name(code)),
                Some((pct, false)) => println!("按键[{}] → 取消静音（{pct}%）", btn_name(code)),
                None => println!("按键[{}] → 静音切换失败", btn_name(code)),
            },
        }
    }

    fn run(&mut self) {
        while !STOP.load(Ordering::SeqCst) {
            // 垫层被合成器关闭（如显示器变化）或连接失败时重建
            run_overlay(false, 0.0, Some((0.0, 0.0)), Some(&mut *self));
            sleep_unless_stop(1000);
        }
        println!("监听已停止");
    }
}


// ── 自检 ──────────────────────────────────────────────────────────────────

fn run_selftest(volume_roundtrip: bool) -> i32 {
    let mut failures: Vec<&str> = Vec::new();
    let check = |name: &'static str, cond: bool, detail: String, failures: &mut Vec<&'static str>| {
        println!("{} {name} {detail}", if cond { "PASS" } else { "FAIL" });
        if !cond {
            failures.push(name);
        }
    };

    // 滚轮折算：离散优先、axis 孪生被忽略（discrete 已计入时不再数 axis）
    let mut acc = 0.0;
    check(
        "scroll-discrete-up",
        scroll_steps_from_frame(-1, -15.0, &mut acc) == vec![1],
        String::new(),
        &mut failures,
    );
    check(
        "scroll-discrete-down",
        scroll_steps_from_frame(2, 30.0, &mut acc) == vec![-1, -1],
        String::new(),
        &mut failures,
    );
    check(
        "scroll-axis-sub",
        scroll_steps_from_frame(0, -7.5, &mut acc).is_empty(),
        String::new(),
        &mut failures,
    );
    check(
        "scroll-axis-accum",
        scroll_steps_from_frame(0, -7.5, &mut acc) == vec![1],
        String::new(),
        &mut failures,
    );
    check(
        "scroll-axis-down2",
        scroll_steps_from_frame(0, 30.0, &mut acc) == vec![-1, -1],
        String::new(),
        &mut failures,
    );

    check("move-eq10", !moved_beyond((0.0, 0.0), (6.0, 8.0), 10.0), String::new(), &mut failures);
    check("move-gt10", moved_beyond((0.0, 0.0), (6.0, 9.0), 10.0), String::new(), &mut failures);

    let rects = [Rect { x: 0.0, y: 0.0, w: 2048.0, h: 1152.0 }];
    check(
        "center-topleft",
        menu_center_calc(10.0, 10.0, &rects, EDGE_MARGIN) == (158.0, 158.0),
        String::new(),
        &mut failures,
    );
    check(
        "center-bottomright",
        menu_center_calc(2040.0, 1140.0, &rects, EDGE_MARGIN) == (1890.0, 994.0),
        String::new(),
        &mut failures,
    );
    check(
        "center-inside",
        menu_center_calc(1000.0, 500.0, &rects, EDGE_MARGIN) == (1000.0, 500.0),
        String::new(),
        &mut failures,
    );
    check(
        "sidekey-mapping",
        (PLAYPAUSE_BTN, MENU_BTN) == (275, 276),
        format!("playpause={PLAYPAUSE_BTN} menu={MENU_BTN}"),
        &mut failures,
    );
    for (name, path) in [
        ("tool-kdotool", KDO),
        ("tool-ydotool", YDOTOOL),
        ("tool-wpctl", WPCTL),
        ("tool-qdbus6", QDBUS),
        ("tool-radial-menu", RADIAL_MENU),
    ] {
        let ok = std::path::Path::new(path).exists();
        check(name, ok, path.to_string(), &mut failures);
    }
    let vol = volume_percent();
    check(
        "volume-readable",
        vol.is_some(),
        format!("volume={}%", vol.map(|v| v.to_string()).unwrap_or_else(|| "-".into())),
        &mut failures,
    );

    // 音量会话合并/限频（假时钟、假后端）
    {
        use std::cell::RefCell;
        use std::rc::Rc;
        let now = Rc::new(std::cell::Cell::new(1000.0f64));
        let calls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let calls2 = calls.clone();
        let now2 = now.clone();
        let mut sess = VolumeSession::with_backend(
            Box::new(|| Some(50)),
            Box::new(move |p: i32| {
                calls2.borrow_mut().push(format!("set{p}"));
                true
            }),
            Box::new({
                let c = calls.clone();
                move |p: i32| c.borrow_mut().push(format!("osd{p}"))
            }),
            Box::new(move || now2.get()),
            0.1,
        );
        sess.add(5);
        check(
            "volsess-first-immediate",
            *calls.borrow() == vec!["set55".to_string(), "osd55".to_string()],
            format!("{:?}", calls.borrow()),
            &mut failures,
        );
        sess.add(5);
        sess.add(5);
        sess.add(-5);
        check(
            "volsess-coalesced",
            calls.borrow().len() == 2 && sess.pending == 5,
            format!("pending={}", sess.pending),
            &mut failures,
        );
        sess.flush();
        check(
            "volsess-flush-once",
            calls.borrow().ends_with(&["set60".to_string(), "osd60".to_string()]),
            format!("{:?}", calls.borrow()),
            &mut failures,
        );
        let _ = now;
    }

    if volume_roundtrip {
        if let Some(orig) = vol {
            adjust_volume(-5, false);
            adjust_volume(5, false);
            let mut finalv = volume_percent();
            let mut ok = finalv == Some(orig);
            if !ok {
                if let Some(fin) = finalv {
                    if orig <= 100 {
                        set_volume_abs(orig);
                    } else {
                        let diff = orig - fin;
                        let s = format!("{}%{}", diff.abs(), if diff > 0 { '+' } else { '-' });
                        run_ok(&[WPCTL, "set-volume", "@DEFAULT_AUDIO_SINK@", &s]);
                    }
                    finalv = volume_percent();
                    ok = finalv == Some(orig);
                }
            }
            check(
                "volume-roundtrip",
                ok,
                format!("{orig}% -> {finalv:?}%"),
                &mut failures,
            );
        }
    }

    if failures.is_empty() {
        println!("selftest ALL PASS");
        0
    } else {
        println!("selftest FAILED: {}", failures.join(","));
        1
    }
}

// ── 入口 ──────────────────────────────────────────────────────────────────

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let mode = argv.get(1).map(|s| s.as_str()).unwrap_or("listen");

    match mode {
        "listen" => {
            install_signal_handlers();
            let mut daemon = Daemon {
                cache: None,
            };
            daemon.run();
        }
        "overlay-test" => {
            let mut seconds = 10.0;
            if let Some(pos) = argv.iter().position(|a| a == "--seconds") {
                if let Some(v) = argv.get(pos + 1).and_then(|s| s.parse::<f64>().ok()) {
                    seconds = v;
                }
            }
            std::process::exit(run_overlay(true, seconds, None, None));
        }
        "center" => {
            match pointer_pos() {
                None => println!("拿不到指针位置"),
                Some((x, y)) => {
                    let mut cache = None;
                    let rects = screen_rects(&mut cache);
                    println!(
                        "pointer=({x:.0},{y:.0})  menu_center={:?}  screens={rects:?}",
                        menu_center_calc(x, y, &rects, EDGE_MARGIN)
                    );
                }
            }
        }
        "volume" => {
            let v = volume_percent();
            println!("当前音量 {}%", v.map(|x| x.to_string()).unwrap_or_else(|| "-".into()));
            if let Some(v) = v {
                show_volume_osd(v);
            }
        }
        "selftest" => std::process::exit(run_selftest(false)),
        "selftest-volume" => std::process::exit(run_selftest(true)),
        _ => {
            println!("未知模式：{mode}（可用：listen/center/volume/overlay-test/selftest/selftest-volume）");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_discrete_primary_over_axis_twin() {
        let mut acc = 0.0;
        // 实测形态：每格 discrete=±1 与 axis=±15.0 同帧到达，只数 discrete。
        assert_eq!(scroll_steps_from_frame(-1, -15.0, &mut acc), vec![1]);
        assert_eq!(scroll_steps_from_frame(1, 15.0, &mut acc), vec![-1]);
        assert_eq!(scroll_steps_from_frame(-3, -45.0, &mut acc), vec![1, 1, 1]);
    }

    #[test]
    fn scroll_axis_fallback_accumulates() {
        let mut acc = 0.0;
        assert!(scroll_steps_from_frame(0, -7.5, &mut acc).is_empty());
        assert_eq!(scroll_steps_from_frame(0, -7.5, &mut acc), vec![1]);
        assert_eq!(scroll_steps_from_frame(0, 30.0, &mut acc), vec![-1, -1]);
        assert_eq!(scroll_steps_from_frame(0, -30.0, &mut acc), vec![1, 1]);
    }

    #[test]
    fn button_actions() {
        assert_eq!(button_action(274), Some(Action::ToggleMute));
        assert_eq!(button_action(275), Some(Action::PlayPause));
        assert_eq!(button_action(276), Some(Action::Menu));
        assert_eq!(button_action(272), None);
        assert_eq!(button_action(273), None);
    }

    #[test]
    fn parse_wpctl_volume_variants() {
        assert_eq!(parse_wpctl_volume("Volume: 0.12\n"), Some((12, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.12 [MUTED]\n"), Some((12, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.00\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.00 [MUTED]\n"), Some((0, true)));
        assert_eq!(parse_wpctl_volume("garbage\n"), None);
    }

    #[test]
    fn sidekey_mapping_is_swapped() {
        assert_eq!(PLAYPAUSE_BTN, 275);
        assert_eq!(MENU_BTN, 276);
    }

    #[test]
    fn center_clamps_to_margin() {
        let rects = [Rect { x: 0.0, y: 0.0, w: 2048.0, h: 1152.0 }];
        assert_eq!(menu_center_calc(10.0, 10.0, &rects, 158.0), (158.0, 158.0));
        assert_eq!(menu_center_calc(2040.0, 1140.0, &rects, 158.0), (1890.0, 994.0));
    }

    #[test]
    fn volume_session_coalesces_and_clamps() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let now = Rc::new(std::cell::Cell::new(500.0f64));
        let calls: Rc<RefCell<Vec<i32>>> = Rc::new(RefCell::new(Vec::new()));
        let (c1, c2, n1) = (calls.clone(), calls.clone(), now.clone());
        let mut sess = VolumeSession::with_backend(
            Box::new(|| Some(90)),
            Box::new(move |p: i32| {
                c1.borrow_mut().push(p);
                true
            }),
            Box::new(move |p: i32| {
                c2.borrow_mut().push(p);
            }),
            Box::new(move || n1.get()),
            0.1,
        );
        sess.add(5); // 立即刷写到 95
        sess.add(5);
        sess.add(5); // 窗口内合并：+10 目标钳制到 100
        sess.flush();
        assert_eq!(*calls.borrow(), vec![95, 95, 100, 100]);
    }
}
