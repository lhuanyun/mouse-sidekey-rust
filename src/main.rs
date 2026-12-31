//! mouse_sidekey (Rust) —— KDE Plasma 6 + Wayland 下鼠标侧键增强
//!
//! 目标（CX METAWAY M5）：
//!   * 仅当指针位于 KDE 桌面时接管；应用窗口内保持原生行为。
//!   * 滚轮两格组合（指针在桌面时，相邻两格间隔 ≤ 0.8s）：
//!       上上 → 音量模式；下下 → radial-menu；
//!       下上 → **Ctrl+W**；上下 → **Ctrl+T**（发给当前焦点窗口，不切焦点）。
//!   * 手动子命令：`volume` 进音量模式、`menu` 唤出 radial-menu（供外部快捷键绑定）。
//!   * 前进键 X2 / BTN_EXTRA(276)：桌面时播放/暂停（MPRIS）。
//!   * 后退键 X1 / BTN_SIDE(275)：桌面时静音/取消静音（wpctl + OSD）。
//!   * 滚轮中键 BTN_MIDDLE(274)：不接管，保持 KDE 桌面默认行为。
//!
//! 设计约束：
//!   1. 不 grab：只被动读 /dev/input，从不调用 EVIOCGRAB；不用 uinput。
//!   2. 不抢焦点：覆盖层是 layer-shell surface 且 keyboard_interactivity=None，
//!      本程序从不绑定 wl_keyboard、从不请求键盘焦点，当前应用的输入焦点不变。
//!   3. 音量模式靠临时 layer-shell 覆盖层接管指针事件，进程退出/被杀时
//!      KWin 自动回收 surface；另有 15 秒硬上限与父进程看门狗。
//!   4. kanata 不参与。

use std::collections::HashMap;
use std::error::Error;
use std::ffi::CString;
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};

mod render;
use render::*;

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

const DEV_BY_ID: &str = "/dev/input/by-id/usb-CX_METAWAY_M5-if01-event-mouse";
const DEV_NAME: &str = "CX METAWAY M5 Mouse";

const BTN_BACK: u16 = 275; // X1 后退键 BTN_SIDE
const BTN_FORWARD: u16 = 276; // X2 前进键 BTN_EXTRA
/// 后退键 → 静音切换
const MUTE_BTN: u16 = BTN_BACK;
/// 前进键 → 播放/暂停
const PLAYPAUSE_BTN: u16 = BTN_FORWARD;
const BTN_NAMES: [(u16, &str); 2] = [(BTN_BACK, "后退"), (BTN_FORWARD, "前进")];
/// 滚轮手势窗口（秒）：相邻两格必须在这个时长内完成才算组合手势。
const GESTURE_WINDOW: f64 = 0.8;
/// 一次滚轮组合触发后，短暂忽略后续滚轮的窗口（毫秒）。
/// 同一串快速滚轮（一次爆发 ≥3 格，或滚轮余量）的剩余格不能立刻再凑成第二组：
/// 否则「下下」唤出 radial-menu 后紧接着又来一次「下下」，radial-menu 单实例会把它
/// 当成第二次 show 切换显示，把刚弹出的菜单立刻收起（一闪而消失）。
const PAIR_SUPPRESS_MS: u64 = 600;
/// radial-menu 可见标记（默认 /run/user/<uid>/radial-menu-rs.sock.visible，
/// 与 radial-menu 的 socket 同目录；RADIAL_SOCKET 可覆盖 socket 名）。
const RADIAL_SOCKET_NAME: &str = "radial-menu-rs.sock";
/// radial-menu 收起后的余量抑制窗口（毫秒）。菜单收起后它还要等 action_delay
/// 才发送 ydotool 热键（如 Snipaste 截图）；这段时间以及同一串快速滚轮的余量
/// 都不能被本程序再次解读成桌面手势，否则会把菜单又拉起来盖在截图上。
const MENU_CLOSE_GRACE_MS: u64 = 800;
/// REL_WHEEL 的事件码（evdev）。
const REL_WHEEL: u16 = 8;

/// Linux input 键码（用于 ydotool key）。
const KEY_LEFTCTRL: u16 = 29;
const KEY_W: u16 = 17;
const KEY_T: u16 = 20;

const VOLUME_STEP: i32 = 5;
const VOLUME_EXIT_MOVE: f64 = 10.0;
const VOLUME_TIMEOUT: f64 = 3.0;
const MOVE_SETTLE_SECONDS: f64 = 1.0;
const OVERLAY_MAX_SECONDS: f64 = 15.0;
const OVERLAY_HARD_SECONDS: f64 = 20.0;
const SCREEN_CACHE_SEC: f64 = 60.0;
/// wl_pointer 原始 axis 每格滚轮的增量（实测：KWin 发出的 axis 每格 15.0，
/// 与同格的 axis_discrete=±1 并存；离散缺席时的兜底累计按此校准）
const AXIS_PER_NOTCH: f64 = 15.0;

// ── radial-menu 可见状态（状态标记文件）─────────────────────────────────

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn menu_marker_path() -> PathBuf {
    let name = std::env::var("RADIAL_SOCKET").unwrap_or_else(|_| RADIAL_SOCKET_NAME.to_string());
    runtime_dir().join(format!("{name}.visible"))
}

/// 解析可见标记文件里的 pid（第一行）。
fn parse_marker_pid(text: &str) -> Option<i32> {
    text.lines()
        .next()?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|p| *p > 0)
}

/// 标记文件存在、pid 存活且进程名确实是 radial-menu 才算菜单可见
/// （避免异常退出留下的陈旧标记永久屏蔽滚轮）。
fn marker_is_active(path: &std::path::Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Some(pid) = parse_marker_pid(&text) else {
        return false;
    };
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(comm) => comm.trim() == "radial-menu",
        Err(_) => false,
    }
}

fn radial_menu_visible() -> bool {
    marker_is_active(&menu_marker_path())
}

// ── 纯逻辑：菜单圆心 / 移动判定 / 滚轮折算 ───────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn is_vertical(axis: WEnum<wl_pointer::Axis>) -> bool {
    matches!(axis, WEnum::Value(wl_pointer::Axis::VerticalScroll))
}

fn moved_beyond(origin: (f64, f64), current: (f64, f64), threshold: f64) -> bool {
    (current.0 - origin.0).hypot(current.1 - origin.1) > threshold
}

/// 两格滚轮组合对应的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WheelAction {
    /// 同向上两格：进音量模式
    Volume,
    /// 同向下两格：唤出 radial-menu
    Menu,
    /// 先下后上：发 Ctrl+W
    CtrlW,
    /// 先上后下：发 Ctrl+T
    CtrlT,
}

/// 组合手势触发后的抑制期是否仍生效（纯逻辑，供单测锁定）。
fn pair_suppress_active(until: Option<Instant>, now: Instant) -> bool {
    matches!(until, Some(t) if now < t)
}

/// 两格滚轮判定：相邻两格间隔在 window 内才成组。
/// 同向 → Volume/Menu；反向 → CtrlW/CtrlT。
fn wheel_pair_action(prev: Option<i32>, cur: i32, elapsed: f64, window: f64) -> Option<WheelAction> {
    let prev = prev?;
    if cur == 0 || prev == 0 || elapsed > window {
        return None;
    }
    Some(if prev == cur {
        if cur < 0 {
            WheelAction::Volume
        } else {
            WheelAction::Menu
        }
    } else if prev < 0 {
        WheelAction::CtrlT
    } else {
        WheelAction::CtrlW
    })
}

/// 用 ydotool 向当前焦点窗口发送 Ctrl+<key>，不改变焦点。
fn send_ctrl_key(key: u16) -> bool {
    run_ok(&[
        YDOTOOL,
        "key",
        &format!("{KEY_LEFTCTRL}:1"),
        &format!("{key}:1"),
        &format!("{key}:0"),
        &format!("{KEY_LEFTCTRL}:0"),
    ])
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

/// 解析 `wpctl get-volume` 输出，返回 (百分比, 是否静音)。
/// 形如 `Volume: 0.12 [MUTED]`。
fn parse_wpctl_volume(raw: &str) -> Option<(i32, bool)> {
    let idx = raw.find("Volume:")?;
    let rest = &raw[idx + "Volume:".len()..];
    let num: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v: f64 = num.parse().ok()?;
    let pct = (v * 100.0).round() as i32;
    (0..=1000).contains(&pct).then_some((pct, rest.contains("[MUTED]")))
}

fn volume_percent() -> Option<i32> {
    let raw = run_output(&[WPCTL, "get-volume", "@DEFAULT_AUDIO_SINK@"], 3000);
    parse_wpctl_volume(&raw).map(|(pct, _)| pct)
}

/// 读取默认输出当前是否静音（`wpctl get-volume` 的 `[MUTED]`）。
fn read_mute_state() -> Option<(i32, bool)> {
    let raw = run_output(&[WPCTL, "get-volume", "@DEFAULT_AUDIO_SINK@"], 3000);
    parse_wpctl_volume(&raw)
}

/// 静音/取消静音：先读当前静音值，再明确设为相反状态（对齐 Windows 版），
/// 返回状态卡片的文案（Mute / Unmute）；失败返回 None。
fn toggle_mute() -> Option<SideCardKind> {
    let before = read_mute_state();
    let kind = match before {
        Some((_, true)) => SideCardKind::Unmute,
        _ => SideCardKind::Mute,
    };
    let ok = match before {
        Some((_, muted)) => {
            let target = if muted { "0" } else { "1" };
            run_ok(&[WPCTL, "set-mute", "@DEFAULT_AUDIO_SINK@", target])
        }
        None => run_ok(&[WPCTL, "set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]),
    };
    if !ok {
        eprintln!("按键[静音] → wpctl set-mute 失败");
        return None;
    }
    println!(
        "按键[静音] → {}（muted_before={:?}，卡片 {}）",
        if kind == SideCardKind::Unmute { "取消静音" } else { "已静音" },
        before.map(|(_, m)| m),
        kind.label()
    );
    Some(kind)
}

// ── MPRIS 播放控制 ────────────────────────────────────────────────────────

fn mpris_players() -> Vec<String> {
    let out = run_output(
        &[
            QDBUS,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.ListNames",
        ],
        3000,
    );
    out.lines()
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| s.starts_with("org.mpris.MediaPlayer2.") && !s.contains("playerctld"))
        .collect()
}

fn mpris_status(service: &str) -> Option<String> {
    let out = run_output(
        &[
            QDBUS,
            service,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties.Get",
            "org.mpris.MediaPlayer2.Player",
            "PlaybackStatus",
        ],
        3000,
    );
    let s = out.trim().trim_matches('"').to_string();
    (!s.is_empty()).then_some(s)
}

/// 播放/暂停：优先正在播放的播放器，其次已暂停的，都没有就取第一个。
/// 先读播放状态再明确设为相反状态（对齐 Windows 版），返回状态卡片文案
/// （Play / Pause / Play-Pause）；失败或没有播放器返回 None。
fn play_pause() -> Option<SideCardKind> {
    let players = mpris_players();
    if players.is_empty() {
        println!("按键[暂停] → 没有可用的 MPRIS 播放器");
        return None;
    }
    let mut target: Option<(String, Option<String>)> = None;
    for p in &players {
        let st = mpris_status(p);
        if st.as_deref() == Some("Playing") {
            target = Some((p.clone(), st));
            break;
        }
    }
    if target.is_none() {
        for p in &players {
            let st = mpris_status(p);
            if st.as_deref() == Some("Paused") {
                target = Some((p.clone(), st));
                break;
            }
        }
    }
    let (service, status) = target
        .or_else(|| players.first().map(|p| (p.clone(), mpris_status(p))))
        .unwrap();
    let (method, kind) = match status.as_deref() {
        Some("Playing") => ("Pause", SideCardKind::Pause),
        Some("Paused") | Some("Stopped") => ("Play", SideCardKind::Play),
        _ => ("PlayPause", SideCardKind::PlayPause),
    };
    let plugin_method = format!("org.mpris.MediaPlayer2.Player.{method}");
    let ok = run_ok(&[
        QDBUS,
        &service,
        "/org/mpris/MediaPlayer2",
        &plugin_method,
    ]);
    if !ok {
        eprintln!("按键[暂停] → 调用 {service}.{method} 失败");
        return None;
    }
    println!(
        "按键[暂停] → {service}.{method}（status_before={status:?}，卡片 {}）",
        kind.label()
    );
    Some(kind)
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
            Box::new(|_| {}),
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

    /// 立刻给卡片显示的百分比：当前值 + 尚未刷写的待定增量（钳制 0–100）。
    fn display_pct(&self) -> Option<i32> {
        self.current.map(|cur| (cur + self.pending).clamp(0, 100))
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

fn cursor_window() -> String {
    shell_kv(&kdo(&["getmouselocation", "--shell"]))
        .get("WINDOW")
        .cloned()
        .unwrap_or_default()
}

fn window_geometry(window_id: &str) -> Option<(f64, f64)> {
    for line in kdo(&["getwindowgeometry", window_id]).lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Geometry:") {
            let mut it = rest.split('x');
            let w: f64 = it.next()?.trim().parse().ok()?;
            let h: f64 = it.next()?.trim().parse().ok()?;
            return Some((w, h));
        }
    }
    None
}

fn is_desktop(cache: &mut Option<ScreenCache>) -> (bool, String, Option<String>) {
    let win = cursor_window();
    if win.is_empty() {
        return (false, "光标下没有窗口".into(), None);
    }
    let cls = kdo(&["getwindowclassname", &win]);
    let cls = cls.trim();
    if cls != "plasmashell" {
        return (
            false,
            format!("光标下是窗口：{}", if cls.is_empty() { "未知" } else { cls }),
            None,
        );
    }
    let Some(geo) = window_geometry(&win) else {
        return (false, "无法读取窗口尺寸".into(), None);
    };
    for r in screen_rects(cache) {
        if (geo.0 - r.w).abs() <= 2.0 && (geo.1 - r.h).abs() <= 2.0 {
            return (true, format!("桌面 {}x{}", geo.0 as i32, geo.1 as i32), Some(win));
        }
    }
    (
        false,
        format!(
            "是 plasmashell 但不是桌面（{}x{}，可能是面板）",
            geo.0 as i32, geo.1 as i32
        ),
        None,
    )
}

/// 决定触发后要把焦点恢复到的窗口：当前不在桌面就保持当前；被切到桌面时
/// 回到此前记住的非桌面活跃窗口；没有可恢复的则不动。
fn choose_restore_target(
    current: &str,
    desktop_id: Option<&str>,
    prev_non_desktop: &Option<String>,
) -> Option<String> {
    if current.is_empty() {
        return None;
    }
    if Some(current) != desktop_id {
        return Some(current.to_string());
    }
    match prev_non_desktop {
        Some(p) if Some(p.as_str()) != desktop_id => Some(p.clone()),
        _ => None,
    }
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

/// 唤起 radial-menu。不移动指针：菜单直接在光标当前位置弹出，
/// 靠边时的贴边由 radial-menu 自己处理。
fn on_menu_button(source: &str, why: &str) {
    if !launch_menu() {
        return;
    }
    println!("{source} → 唤起 radial-menu（{why}）");
}

// ── 覆盖层渲染基础设施：wl_shm 双缓冲 + 脏矩形 ───────────────────────────

struct ShmMap {
    ptr: *mut u8,
    len: usize,
}

impl ShmMap {
    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for ShmMap {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
        }
    }
}

struct ShmSlot {
    buffer: WlBuffer,
    pool: WlShmPool,
    map: ShmMap,
    released: bool,
}

/// 全屏 shm 双缓冲：只重绘并 damage 小块区域，整屏其余像素保持透明。
struct FrameBuffers {
    slots: Vec<ShmSlot>,
    current: usize,
    pixel_size: (u32, u32),
    prev_dirty: Option<(i32, i32, i32, i32)>,
}

fn create_shm_slot<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    w: u32,
    h: u32,
) -> Result<ShmSlot, Box<dyn Error + Send + Sync>>
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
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
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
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
    Ok(ShmSlot {
        buffer,
        pool,
        map: ShmMap {
            ptr: ptr as *mut u8,
            len: size,
        },
        released: true,
    })
}

impl FrameBuffers {
    fn new<D>(
        shm: &WlShm,
        qh: &QueueHandle<D>,
        w: u32,
        h: u32,
    ) -> Result<Self, Box<dyn Error + Send + Sync>>
    where
        D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
        let a = create_shm_slot(shm, qh, w, h)?;
        let b = create_shm_slot(shm, qh, w, h)?;
        Ok(Self {
            slots: vec![a, b],
            current: 0,
            pixel_size: (w, h),
            prev_dirty: None,
        })
    }

    fn acquire_slot(&mut self) -> Option<usize> {
        let n = self.slots.len();
        for i in 0..n {
            let idx = (self.current + i) % n;
            if self.slots[idx].released {
                self.current = (idx + 1) % n;
                self.slots[idx].released = false;
                return Some(idx);
            }
        }
        None
    }

    fn mark_released(&mut self, buffer: &WlBuffer) {
        for s in &mut self.slots {
            if &s.buffer == buffer {
                s.released = true;
            }
        }
    }

    fn destroy(mut self) {
        for s in &mut self.slots {
            s.buffer.destroy();
            s.pool.destroy();
        }
        self.slots.clear();
    }
}

/// 光标所在输出在全局逻辑坐标里的原点（单屏时一般是 0,0）。
fn output_origin_for(outputs: &[(WlOutput, (i32, i32))], pt: (f64, f64)) -> (f64, f64) {
    let mut best: Option<(i32, i32)> = None;
    for (_, (ox, oy)) in outputs {
        if pt.0 >= *ox as f64 && pt.1 >= *oy as f64 {
            match best {
                Some((bx, by)) if (*ox as i64 + *oy as i64) <= (bx as i64 + by as i64) => {}
                _ => best = Some((*ox, *oy)),
            }
        }
    }
    best.or_else(|| outputs.first().map(|(_, o)| *o))
        .map(|(x, y)| (x as f64, y as f64))
        .unwrap_or((0.0, 0.0))
}

/// 光标所在屏幕的全局逻辑矩形 (left, top, right, bottom)。
fn work_rect_for(rects: &[Rect], pt: (f64, f64)) -> (f32, f32, f32, f32) {
    let hit = rects
        .iter()
        .find(|r| pt.0 >= r.x && pt.0 < r.x + r.w && pt.1 >= r.y && pt.1 < r.y + r.h)
        .or_else(|| rects.first());
    match hit {
        Some(r) => (
            r.x as f32,
            r.y as f32,
            (r.x + r.w) as f32,
            (r.y + r.h) as f32,
        ),
        None => (0.0, 0.0, 1920.0, 1080.0),
    }
}

/// 计算卡片在表面缓冲（像素坐标，已除以输出原点）里的左上角位置。
fn card_tile_position(
    pt: (f64, f64),
    output_origin: (f64, f64),
    work_global: (f32, f32, f32, f32),
    scale: f32,
    tile_w: i32,
    tile_h: i32,
) -> (i32, i32) {
    let (ox, oy) = output_origin;
    let pt_px = (
        ((pt.0 - ox) * scale as f64).round() as f32,
        ((pt.1 - oy) * scale as f64).round() as f32,
    );
    let work_px = (
        ((work_global.0 as f64 - ox) * scale as f64) as f32,
        ((work_global.1 as f64 - oy) * scale as f64) as f32,
        ((work_global.2 as f64 - ox) * scale as f64) as f32,
        ((work_global.3 as f64 - oy) * scale as f64) as f32,
    );
    let (x, y) = card_position(pt_px, scale, tile_w as f32, tile_h as f32, work_px);
    (x.round() as i32, y.round() as i32)
}

/// 计算光圈/水波纹在表面缓冲里的左上角位置。
fn halo_tile_position(
    pt: (f64, f64),
    output_origin: (f64, f64),
    scale: f32,
    tile_w: i32,
    tile_h: i32,
) -> (i32, i32) {
    let (ox, oy) = output_origin;
    let cx = (((pt.0 - ox) + 4.0) * scale as f64).round() as i32;
    let cy = (((pt.1 - oy) + 6.0) * scale as f64).round() as i32;
    (cx - tile_w / 2, cy - tile_h / 2)
}

// ── 音量覆盖层（wl_pointer + layer-shell + 光标周围光圈/卡片，不抢键盘焦点）──

struct OverlayState {
    test_mode: bool,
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
    outputs: Vec<(WlOutput, (i32, i32))>,
    scale: f32,

    fb: Option<FrameBuffers>,
    dirty: bool,
    last_frame: Instant,
    pulse_at: Instant,
    card_pct: Option<i32>,
    card_at: Option<Instant>,
    card_cache: Option<(Option<i32>, f32, Canvas)>,
    screen_cache: Option<ScreenCache>,

    frame_axis: f64,
    frame_discrete: i32,
    axis_acc: f64,
    session: Option<VolumeSession>,
}

impl OverlayState {
    fn log(&self, msg: &str) {
        println!(
            "overlay[{}] {msg}",
            if self.test_mode { "test" } else { "volume" }
        );
    }

    fn scale_factor(&self) -> f32 {
        self.scale.round().max(1.0)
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

    fn configure(&mut self, qh: &QueueHandle<Self>, width: u32, height: u32) {
        let si = self.scale_factor();
        let (Some(surface), Some(shm)) = (self.surface.clone(), self.shm.clone()) else {
            return;
        };
        surface.set_buffer_scale(si.round().max(1.0) as i32);
        let pw = ((width as f32) * si).round().max(1.0) as u32;
        let ph = ((height as f32) * si).round().max(1.0) as u32;
        if self.fb.as_ref().map(|f| f.pixel_size) == Some((pw, ph)) {
            return;
        }
        if let Some(old) = self.fb.take() {
            old.destroy();
        }
        match FrameBuffers::new(&shm, qh, pw, ph) {
            Ok(fb) => {
                self.fb = Some(fb);
                self.dirty = true;
            }
            Err(e) => eprintln!("overlay: 创建画面缓冲区失败：{e}"),
        }
    }

    fn tick(&mut self) {
        if self.exited {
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
        if let Some(s) = &mut self.session {
            s.flush_if_due();
        }
        // 视觉动画期间保持重绘；卡片淡出结束/脉冲衰减完再停。
        if !self.test_mode && now.duration_since(self.pulse_at).as_secs_f32() < HALO_PULSE_SECS {
            self.dirty = true;
        }
        if let Some(at) = self.card_at {
            let el = now.duration_since(at).as_secs_f32();
            if card_alpha(el, CARD_HOLD_SECS).is_none() {
                self.card_at = None;
                self.dirty = true;
            } else if el > CARD_HOLD_SECS {
                self.dirty = true;
            }
        }
    }

    /// 把当前光圈 + 音量卡片画进全屏 shm 缓冲（只重绘并 damage 涉及的小区域）。
    fn render_due(&mut self) {
        if !self.dirty {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_frame) < Duration::from_millis(FRAME_MS) {
            return;
        }
        if self.fb.is_none() {
            return;
        }
        let s = self.scale_factor();
        let pt = self.pointer_pos.or(self.origin).or_else(pointer_pos);

        // ── 先准备好要合成的小块（避免与 fb 的借用冲突）──
        let pulse_elapsed = now.duration_since(self.pulse_at).as_secs_f32();
        let pulse = if self.test_mode {
            1.0
        } else {
            halo_pulse(pulse_elapsed)
        };
        let mut halo: Option<(Canvas, i32, i32)> = None;
        let mut card: Option<(Canvas, i32, i32, f32)> = None;

        if let Some(pt) = pt {
            let (ox, oy) = output_origin_for(&self.outputs, pt);
            let halo_canvas = render_halo(pulse, 1.0, s, HaloColor::Volume);
            let (hx, hy) = halo_tile_position(
                pt,
                (ox, oy),
                s,
                halo_canvas.w,
                halo_canvas.h,
            );
            halo = Some((halo_canvas, hx, hy));

            if let Some(at) = self.card_at {
                let el = now.duration_since(at).as_secs_f32();
                if let Some(alpha) = card_alpha(el, CARD_HOLD_SECS) {
                    let need_render = match &self.card_cache {
                        Some((p, sc, _)) => *p != self.card_pct || (*sc - s).abs() > 1e-3,
                        None => true,
                    };
                    if need_render {
                        let c = render_volume_card(self.card_pct, s);
                        self.card_cache = Some((self.card_pct, s, c));
                    }
                    if let Some((_, _, c)) = &self.card_cache {
                        let canvas = c.clone();
                        let rects = screen_rects(&mut self.screen_cache);
                        let work = work_rect_for(&rects, pt);
                        let (cx, cy) = card_tile_position(
                            pt,
                            (ox, oy),
                            work,
                            s,
                            canvas.w,
                            canvas.h,
                        );
                        card = Some((canvas, cx, cy, alpha));
                    }
                }
            }
        }

        let Some(fb) = self.fb.as_mut() else {
            return;
        };
        let Some(slot_idx) = fb.acquire_slot() else {
            return;
        };
        let (pw, ph) = fb.pixel_size;
        let (pw_i, ph_i) = (pw as i32, ph as i32);
        let mut new_dirty = None;
        {
            let dst = fb.slots[slot_idx].map.as_mut_slice();
            if let Some(r) = fb.prev_dirty {
                clear_rect(dst, pw_i, ph_i, r);
                new_dirty = union_rect(new_dirty, r);
            }
            if let Some((canvas, x, y)) = &halo {
                blit_tile(dst, pw_i, ph_i, canvas, *x, *y, 1.0);
                new_dirty = union_rect(new_dirty, (*x, *y, canvas.w, canvas.h));
            }
            if let Some((canvas, x, y, alpha)) = &card {
                blit_tile(dst, pw_i, ph_i, canvas, *x, *y, *alpha);
                new_dirty = union_rect(new_dirty, (*x, *y, canvas.w, canvas.h));
            }
        }
        if let (Some(surface), Some(d)) = (self.surface.clone(), new_dirty) {
            let buf = fb.slots[slot_idx].buffer.clone();
            surface.attach(Some(&buf), 0, 0);
            // 只 damage 发生变化的区域，避免整屏上传。
            surface.damage_buffer(d.0, d.1, d.2, d.3);
            surface.commit();
            fb.prev_dirty = Some(d);
            self.last_frame = now;
            self.dirty = false;
        } else {
            fb.prev_dirty = None;
            self.last_frame = now;
            self.dirty = false;
        }
    }

    fn process_frame(&mut self) {
        let discrete = self.frame_discrete;
        let axis = self.frame_axis;
        self.frame_discrete = 0;
        self.frame_axis = 0.0;
        let steps = scroll_steps_from_frame(discrete, axis, &mut self.axis_acc);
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
                self.card_pct = s.display_pct();
            }
            // 每格滚轮触发一次光圈脉冲并刷新音量卡片。
            self.pulse_at = now;
            self.card_at = Some(now);
            self.dirty = true;
        }
        // 每次滚轮重新锚定原点：滚动时的手的漂移不累计为退出位移。
        if let Some(p) = self.pointer_pos {
            self.origin = Some(p);
            self.follow_until = self.follow_until.max(now + Duration::from_millis(300));
        }
    }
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
                    state.dirty = true;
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
                let now = Instant::now();
                if state.origin.is_none() {
                    state.origin = Some(p);
                    state.dirty = true;
                    return;
                }
                if now < state.follow_until {
                    // 适应窗口：原点跟随手部落位，只更新不判退出。
                    state.origin = Some(p);
                    state.dirty = true;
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
                } else {
                    state.origin = Some(p);
                    state.dirty = true;
                }
            }
            E::Button { button, .. } => {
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
        match event {
            wl_output::Event::Geometry { x, y, .. } => {
                if let Some(e) = state.outputs.iter_mut().find(|(o, _)| o == proxy) {
                    e.1 = (x, y);
                }
            }
            wl_output::Event::Scale { factor } => {
                if factor > 0 {
                    state.scale = state.scale.max(factor as f32);
                }
            }
            _ => {}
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
                state.configure(qh, width, height);
            }
            layer_surface::Event::Closed => state.exit("窗口关闭"),
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ()> for OverlayState {
    fn event(
        state: &mut Self,
        proxy: &WlBuffer,
        event: wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            if let Some(fb) = &mut state.fb {
                fb.mark_released(proxy);
            }
        }
    }
}

macro_rules! empty_dispatch {
    ($state:ty, $ty:ty) => {
        impl Dispatch<$ty, ()> for $state {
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

empty_dispatch!(OverlayState, WlCompositor);
empty_dispatch!(OverlayState, WlShm);
empty_dispatch!(OverlayState, WlShmPool);
empty_dispatch!(OverlayState, WlRegion);
empty_dispatch!(OverlayState, WlSurface);
empty_dispatch!(OverlayState, ZwlrLayerShellV1);

fn run_overlay(test_mode: bool, test_seconds: f64, origin_xy: Option<(f64, f64)>) -> i32 {
    install_signal_handlers();
    let origin = origin_xy.or_else(pointer_pos);
    let session = if test_mode {
        None
    } else {
        Some(VolumeSession::new())
    };
    let init_pct = session.as_ref().and_then(|s| s.display_pct());
    let now = Instant::now();
    let mut state = OverlayState {
        test_mode,
        started: now,
        last_activity: now,
        origin,
        follow_until: now + Duration::from_secs_f64(MOVE_SETTLE_SECONDS),
        pointer_pos: None,
        exited: false,
        reason: String::new(),
        max_seconds: if test_mode {
            test_seconds
        } else {
            OVERLAY_MAX_SECONDS
        },
        idle_seconds: if test_mode { None } else { Some(VOLUME_TIMEOUT) },
        compositor: None,
        shm: None,
        layer_shell: None,
        pointer: None,
        surface: None,
        layer_surface: None,
        outputs: Vec::new(),
        scale: 1.0,
        fb: None,
        dirty: true,
        last_frame: now - Duration::from_secs(1),
        pulse_at: now,
        card_pct: init_pct,
        card_at: if test_mode { None } else { Some(now) },
        card_cache: None,
        screen_cache: None,
        frame_axis: 0.0,
        frame_discrete: 0,
        axis_acc: 0.0,
        session,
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
    // 再 roundtrip 一次，收齐刚绑定的 wl_output 的 geometry / scale 事件。
    let _ = queue.roundtrip(&mut state);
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
        wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer::Overlay,
        "mouse-sidekey-volume".to_string(),
        &qh,
        (),
    );
    // 不抢焦点：显式声明不要键盘焦点（协议层面保证合成器不向本 surface 投递键盘事件）。
    layer.set_keyboard_interactivity(layer_surface::KeyboardInteractivity::None);
    layer.set_layer(wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer::Overlay);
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

    state.started = Instant::now();
    state.last_activity = state.started;
    state.follow_until = state.started + Duration::from_secs_f64(MOVE_SETTLE_SECONDS);
    state.pulse_at = state.started;
    state.card_at = if test_mode { None } else { Some(state.started) };
    state.log(&format!(
        "start max={:.0}s {}",
        state.max_seconds,
        if test_mode { "test" } else { "volume" }
    ));

    while !state.exited && !STOP.load(Ordering::SeqCst) {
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
        state.render_due();
        if let Err(e) = queue.flush() {
            eprintln!("overlay: flush 失败：{e:?}");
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
        let r = unsafe { libc::poll(&mut pfd, 1, 16) };
        if r > 0 && (pfd.revents & libc::POLLIN) != 0 {
            if let Err(e) = guard.read() {
                eprintln!("overlay: 读取事件失败：{e:?}");
                break;
            }
        } else {
            drop(guard);
        }
    }
    if let Some(s) = &mut state.session {
        s.flush();
    }
    if STOP.load(Ordering::SeqCst) && !state.exited {
        state.exit("信号");
    }
    if let Some(fb) = state.fb.take() {
        fb.destroy();
    }
    if let Some(msg) = conn.protocol_error() {
        eprintln!("overlay: 协议错误：{msg:?}");
    }
    println!("overlay-exit reason={}", state.reason);
    0
}

// ── 侧键一次性视觉反馈（水波纹 + 状态卡片，空输入区域点击穿透）───────────

struct FlashState {
    started: Instant,
    pt: (f64, f64),
    parent_work: Option<(f32, f32, f32, f32)>,
    color: HaloColor,
    card: SideCardKind,
    card_canvas: Option<Canvas>,
    scale: f32,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
    surface: Option<WlSurface>,
    layer_surface: Option<ZwlrLayerSurfaceV1>,
    outputs: Vec<(WlOutput, (i32, i32))>,
    fb: Option<FrameBuffers>,
    dirty: bool,
    last_frame: Instant,
    exited: bool,
    screen_cache: Option<ScreenCache>,
}

impl FlashState {
    fn scale_factor(&self) -> f32 {
        self.scale.round().max(1.0)
    }

    fn configure(&mut self, qh: &QueueHandle<Self>, width: u32, height: u32) {
        let si = self.scale_factor();
        let (Some(surface), Some(shm)) = (self.surface.clone(), self.shm.clone()) else {
            return;
        };
        surface.set_buffer_scale(si.round().max(1.0) as i32);
        let pw = ((width as f32) * si).round().max(1.0) as u32;
        let ph = ((height as f32) * si).round().max(1.0) as u32;
        if self.fb.as_ref().map(|f| f.pixel_size) == Some((pw, ph)) {
            return;
        }
        if let Some(old) = self.fb.take() {
            old.destroy();
        }
        match FrameBuffers::new(&shm, qh, pw, ph) {
            Ok(fb) => {
                self.fb = Some(fb);
                self.dirty = true;
            }
            Err(e) => eprintln!("flash: 创建画面缓冲区失败：{e}"),
        }
        self.card_canvas = Some(render_side_card(self.card, si));
    }

    fn tick(&mut self) {
        let elapsed = self.started.elapsed().as_secs_f32();
        if elapsed >= SIDE_CARD_HOLD_SECS + CARD_FADE_SECS {
            self.exited = true;
        } else {
            self.dirty = true;
        }
    }

    fn render_due(&mut self) {
        if !self.dirty || self.fb.is_none() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_frame) < Duration::from_millis(FRAME_MS) {
            return;
        }
        let elapsed = self.started.elapsed().as_secs_f32();
        let s = self.scale_factor();
        let (ox, oy) = output_origin_for(&self.outputs, self.pt);

        let mut tiles: Vec<(Canvas, i32, i32, f32)> = Vec::new();
        if let Some(progress) = ripple_progress(elapsed) {
            let ripple = render_ripple(progress, s, self.color);
            let (x, y) =
                halo_tile_position(self.pt, (ox, oy), s, ripple.w, ripple.h);
            tiles.push((ripple, x, y, 1.0));
        }
        if let (Some(alpha), Some(card)) = (
            card_alpha(elapsed, SIDE_CARD_HOLD_SECS),
            self.card_canvas.clone(),
        ) {
            let work = match self.parent_work {
                Some(w) => w,
                None => {
                    let rects = screen_rects(&mut self.screen_cache);
                    work_rect_for(&rects, self.pt)
                }
            };
            let (x, y) = card_tile_position(self.pt, (ox, oy), work, s, card.w, card.h);
            tiles.push((card, x, y, alpha));
        }

        let Some(fb) = self.fb.as_mut() else {
            return;
        };
        let Some(slot_idx) = fb.acquire_slot() else {
            return;
        };
        let (pw, ph) = fb.pixel_size;
        let (pw_i, ph_i) = (pw as i32, ph as i32);
        let mut new_dirty = None;
        {
            let dst = fb.slots[slot_idx].map.as_mut_slice();
            if let Some(r) = fb.prev_dirty {
                clear_rect(dst, pw_i, ph_i, r);
                new_dirty = union_rect(new_dirty, r);
            }
            for (canvas, x, y, alpha) in &tiles {
                blit_tile(dst, pw_i, ph_i, canvas, *x, *y, *alpha);
                new_dirty = union_rect(new_dirty, (*x, *y, canvas.w, canvas.h));
            }
        }
        if let Some(surface) = self.surface.clone() {
            let buf = fb.slots[slot_idx].buffer.clone();
            surface.attach(Some(&buf), 0, 0);
            if let Some(d) = new_dirty {
                surface.damage_buffer(d.0, d.1, d.2, d.3);
            }
            surface.commit();
            fb.prev_dirty = new_dirty;
        }
        self.last_frame = now;
        self.dirty = false;
    }
}

impl Dispatch<WlRegistry, ()> for FlashState {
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

impl Dispatch<WlOutput, ()> for FlashState {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Geometry { x, y, .. } => {
                if let Some(e) = state.outputs.iter_mut().find(|(o, _)| o == proxy) {
                    e.1 = (x, y);
                }
            }
            wl_output::Event::Scale { factor } => {
                if factor > 0 {
                    state.scale = state.scale.max(factor as f32);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for FlashState {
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
                state.configure(qh, width, height);
            }
            layer_surface::Event::Closed => state.exited = true,
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ()> for FlashState {
    fn event(
        state: &mut Self,
        proxy: &WlBuffer,
        event: wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            if let Some(fb) = &mut state.fb {
                fb.mark_released(proxy);
            }
        }
    }
}

empty_dispatch!(FlashState, WlCompositor);
empty_dispatch!(FlashState, WlShm);
empty_dispatch!(FlashState, WlShmPool);
empty_dispatch!(FlashState, WlRegion);
empty_dispatch!(FlashState, WlSurface);
empty_dispatch!(FlashState, ZwlrLayerShellV1);

fn run_flash(
    color: HaloColor,
    card: SideCardKind,
    pt: (f64, f64),
    work: Option<(f32, f32, f32, f32)>,
) -> i32 {
    let now = Instant::now();
    let mut state = FlashState {
        started: now,
        pt,
        parent_work: work,
        color,
        card,
        card_canvas: None,
        scale: 1.0,
        compositor: None,
        shm: None,
        layer_shell: None,
        surface: None,
        layer_surface: None,
        outputs: Vec::new(),
        fb: None,
        dirty: true,
        last_frame: now - Duration::from_secs(1),
        exited: false,
        screen_cache: None,
    };
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("flash: 连接 Wayland 失败：{e:?}");
            return 1;
        }
    };
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    if let Err(e) = queue.roundtrip(&mut state) {
        eprintln!("flash: 注册表 roundtrip 失败：{e:?}");
        return 1;
    }
    let _ = queue.roundtrip(&mut state);
    let _ = &registry;
    let (Some(comp), Some(layer_shell)) = (state.compositor.clone(), state.layer_shell.clone())
    else {
        eprintln!("flash: 缺少 wl_compositor 或 zwlr_layer_shell_v1 全局对象");
        return 1;
    };
    let surface: WlSurface = comp.create_surface(&qh, ());
    // 空输入区域 = 完全点击穿透，不吞鼠标事件。
    let empty: WlRegion = comp.create_region(&qh, ());
    surface.set_input_region(Some(&empty));
    empty.destroy();
    let layer: ZwlrLayerSurfaceV1 = layer_shell.get_layer_surface(
        &surface,
        None,
        wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer::Overlay,
        "mouse-sidekey-flash".to_string(),
        &qh,
        (),
    );
    layer.set_keyboard_interactivity(layer_surface::KeyboardInteractivity::None);
    layer.set_layer(wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer::Overlay);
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
    surface.commit();
    state.started = Instant::now();

    while !state.exited && !STOP.load(Ordering::SeqCst) {
        if let Err(e) = queue.flush() {
            eprintln!("flash: flush 失败：{e:?}");
            break;
        }
        if let Err(e) = queue.dispatch_pending(&mut state) {
            eprintln!("flash: dispatch 失败：{e:?}");
            break;
        }
        state.tick();
        state.render_due();
        if let Err(e) = queue.flush() {
            eprintln!("flash: flush 失败：{e:?}");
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
        let r = unsafe { libc::poll(&mut pfd, 1, 10) };
        if r > 0 && (pfd.revents & libc::POLLIN) != 0 {
            if let Err(e) = guard.read() {
                eprintln!("flash: 读取事件失败：{e:?}");
                break;
            }
        } else {
            drop(guard);
        }
    }
    if let Some(fb) = state.fb.take() {
        fb.destroy();
    }
    println!("flash-exit");
    0
}

// ── 主进程：被动监听（不 grab）─────────────────────────────────────────────

fn find_device() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MOUSE_SIDEKEY_DEVICE") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let by_id = PathBuf::from(DEV_BY_ID);
    if by_id.exists() {
        return Some(by_id);
    }
    for idx in 0..64 {
        let name_path = format!("/sys/class/input/event{idx}/device/name");
        if let Ok(name) = std::fs::read_to_string(&name_path) {
            if name.trim() == DEV_NAME {
                return Some(PathBuf::from(format!("/dev/input/event{idx}")));
            }
        }
    }
    None
}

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

/// 读取线程送给主线程的输入事件。
#[derive(Debug, Clone, Copy)]
enum Input {
    /// 按键： (事件码, 值)
    Key(u16, i32),
    /// 滚轮： >0 下滚，<0 上滚
    Wheel(i32),
}

/// 读取线程：只把按键与滚轮事件发给主线程（移动在此过滤掉）。
fn spawn_reader(tx: Sender<Input>) {
    thread::spawn(move || {
        while !STOP.load(Ordering::SeqCst) {
            let Some(path) = find_device() else {
                println!("找不到鼠标设备（{DEV_NAME}），1 秒后重试");
                sleep_unless_stop(1000);
                continue;
            };
            let mut dev = match evdev::Device::open(&path) {
                Ok(d) => d,
                Err(e) => {
                    println!("打开 {} 失败：{e}，1 秒后重试", path.display());
                    sleep_unless_stop(1000);
                    continue;
                }
            };
            println!("监听 {}（只读，不 grab）", path.display());
            loop {
                if STOP.load(Ordering::SeqCst) {
                    return;
                }
                match dev.fetch_events() {
                    Ok(events) => {
                        for ev in events {
                            match ev.event_type() {
                                evdev::EventType::KEY => {
                                    if tx.send(Input::Key(ev.code(), ev.value())).is_err() {
                                        return;
                                    }
                                }
                                evdev::EventType::RELATIVE if ev.code() == REL_WHEEL => {
                                    if tx.send(Input::Wheel(ev.value())).is_err() {
                                        return;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(e) => {
                        println!("读取 {} 失败：{e}，1 秒后重试", path.display());
                        break;
                    }
                }
            }
        }
    });
}

struct Daemon {
    overlay: Option<(Child, Instant)>,
    cache: Option<ScreenCache>,
    desktop_window_id: Option<String>,
    prev_active: Option<String>,
    last_poll: Instant,
    /// 上一格的方向与时间（用于组合手势判定）。
    last_dir: Option<(i32, Instant)>,
    /// 组合手势刚触发后的抑制截止时刻（见 `PAIR_SUPPRESS_MS`）。
    wheel_suppress_until: Option<Instant>,
    /// radial-menu 最近一次被观测到可见的时刻（供收起后的余量抑制窗口）。
    menu_last_seen: Option<Instant>,
}

impl Daemon {
    fn overlay_active(&mut self) -> bool {
        if let Some((child, _)) = &mut self.overlay {
            match child.try_wait() {
                Ok(Some(status)) => {
                    println!("音量覆盖层已退出（code={status}）");
                    self.overlay = None;
                    false
                }
                Ok(None) => true,
                Err(_) => {
                    self.overlay = None;
                    false
                }
            }
        } else {
            false
        }
    }

    fn kill_overlay_if_stuck(&mut self) {
        if !self.overlay_active() {
            return;
        }
        let (_, started) = self.overlay.as_ref().unwrap();
        if started.elapsed().as_secs_f64() > OVERLAY_HARD_SECONDS {
            println!("看门狗：覆盖层存活超时，强制终止");
            if let Some((mut child, _)) = self.overlay.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn terminate_overlay(&mut self) {
        if let Some((mut child, _)) = self.overlay.take() {
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            match child.wait_timeout_ms(2000) {
                true => {}
                false => {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }

    /// 周期性记住当前活跃的非桌面窗口（供触发后恢复焦点）。
    /// KWin 默认 ClickToFocus：侧键按在桌面上会把焦点切到桌面窗口，
    /// 因此必须在触发前就记好原焦点，触发后立即还回去。
    fn poll_active(&mut self) {
        self.last_poll = Instant::now();
        let id = kdo(&["getactivewindow"]);
        let id = id.trim().to_string();
        if id.is_empty() {
            return;
        }
        if Some(&id) != self.desktop_window_id.as_ref() {
            self.prev_active = Some(id);
        }
    }

    fn spawn_overlay(&mut self) {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mouse-sidekey-rust"));
        let mut cmd = Command::new(exe);
        cmd.arg("overlay").stdin(Stdio::null());
        if let Some((x, y)) = pointer_pos() {
            cmd.args(["--origin-x", &x.to_string(), "--origin-y", &y.to_string()]);
        }
        match cmd.spawn() {
            Ok(child) => {
                println!("音量模式：覆盖层已启动 pid={}", child.id());
                self.overlay = Some((child, Instant::now()));
            }
            Err(e) => eprintln!("音量模式：启动覆盖层失败：{e}"),
        }
    }

    /// 把焦点还回此前的非桌面窗口（侧键触发后调用）。
    fn restore_focus(&mut self) {
        let current = kdo(&["getactivewindow"]);
        let current = current.trim().to_string();
        if let Some(target) = choose_restore_target(
            &current,
            self.desktop_window_id.as_deref(),
            &self.prev_active,
        ) {
            if target != current && run_ok(&[KDO, "windowactivate", &target]) {
                println!("焦点恢复 → {target}");
            }
        }
    }

    /// 启动一次性侧键视觉反馈子进程（水波纹 + 状态卡片；空输入区域点击穿透、不抢焦点）。
    fn spawn_flash(&mut self, color: HaloColor, card: SideCardKind, pt: (f64, f64)) {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mouse-sidekey-rust"));
        let mut cmd = Command::new(exe);
        let color_arg = match color {
            HaloColor::Mute => "mute",
            _ => "play",
        };
        cmd.arg("flash")
            .args(["--color", color_arg])
            .args(["--card", card.label()])
            .args(["--x", &pt.0.to_string(), "--y", &pt.1.to_string()]);
        // 把光标所在屏幕的全局逻辑工作区传给子进程，省掉它再调一次 kscreen-doctor。
        let rects = screen_rects(&mut self.cache);
        let work = work_rect_for(&rects, pt);
        cmd.args([
            "--work",
            &format!("{},{},{},{}", work.0, work.1, work.2, work.3),
        ]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for k in PROXY_VARS {
            cmd.env_remove(k);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => eprintln!("侧键动画：启动失败：{e}"),
        }
    }

    fn on_button(&mut self, code: u16) {
        // radial-menu 显示期间：侧键也忽略，避免菜单里按侧键干到桌面动作。
        if radial_menu_visible() {
            println!("侧键[{}] → 忽略（radial-menu 显示中）", btn_name(code));
            return;
        }
        // 桌面门控：只在桌面接管，非桌面保持原生行为。
        let (desktop, why, win_id) = is_desktop(&mut self.cache);
        if desktop {
            if let Some(id) = win_id {
                self.desktop_window_id = Some(id);
            }
        }
        if !desktop {
            println!("侧键[{}] → 忽略（非桌面：{why}）", btn_name(code));
            return;
        }
        // 音量模式中按侧键：先退出音量模式（结束覆盖层并刷写待定音量），再照常执行动作。
        if self.overlay_active() {
            self.terminate_overlay();
            println!("音量模式：侧键退出音量模式");
        }
        let pt = pointer_pos();
        match code {
            MUTE_BTN => {
                if let Some(kind) = toggle_mute() {
                    if let Some(pt) = pt {
                        self.spawn_flash(HaloColor::Mute, kind, pt);
                    }
                }
            }
            PLAYPAUSE_BTN => {
                if let Some(kind) = play_pause() {
                    if let Some(pt) = pt {
                        self.spawn_flash(HaloColor::PlayPause, kind, pt);
                    }
                }
            }
            _ => {}
        }
        // 侧键（被动监听不 grab）那一下仍会到达窗口/桌面，KWin ClickToFocus
        // 会把焦点切到桌面；动作做完后把焦点还回此前记住的非桌面窗口
        // （若该窗口是最小化的，windowactivate 会把它还原/置前）。
        // 只有侧键需要：滚轮不产生点击、不抢焦点，滚轮分支不要调用这里。
        self.restore_focus();
    }

    /// radial-menu 显示中或刚收起时抑制滚轮：菜单是 layer surface，
    /// kdotool 仍把光标下识别成桌面；不屏蔽的话，菜单里选 SnCoQ 的滚轮
    /// 也会被本程序同步解读成「上上/下下/上下/下上」，在刚进截图时又把
    /// radial-menu 拉起来盖住截图。返回 true 表示这格滚轮应当丢弃。
    fn menu_suppresses_wheel(&mut self, now: Instant) -> bool {
        if radial_menu_visible() {
            self.menu_last_seen = Some(now);
            self.last_dir = None;
            return true;
        }
        if let Some(t) = self.menu_last_seen {
            let grace = Duration::from_millis(MENU_CLOSE_GRACE_MS);
            if now.duration_since(t) < grace {
                self.wheel_suppress_until = Some(t + grace);
            }
            self.menu_last_seen = None;
        }
        false
    }

    /// 滚轮组合手势：指针在桌面时，
    ///   先下滚一格再上滚一格（0.8s 内）→ 发送 Ctrl+W
    ///   先上滚一格再下滚一格（0.8s 内）→ 发送 Ctrl+T
    /// 单格或同方向连续滚动不触发。按键直接发给当前焦点窗口，不切换焦点。
    /// 滚轮两格组合（指针在桌面时，相邻两格间隔 ≤ 0.8s）：
    ///   上上 → 进音量模式；下下 → 唤出 radial-menu
    ///   下上 → 发送 Ctrl+W；上下 → 发送 Ctrl+T（直接给当前焦点窗口，不切焦点）
    /// 单格、超时、三格以上都不触发。
    fn on_wheel(&mut self, dir: i32) {
        // 音量模式中由覆盖层自己接管滚轮。
        if self.overlay_active() {
            return;
        }
        // radial-menu 可见标记：显示中/刚收起的一段窗口内完全忽略滚轮。
        let t_now = Instant::now();
        if self.menu_suppresses_wheel(t_now) {
            return;
        }
        // 组合手势刚触发后的抑制期：同一串滚轮的余量（以及菜单还没显示出来的空窗期）
        // 不能再凑成第二组去把刚唤出的菜单 toggle 掉。
        if pair_suppress_active(self.wheel_suppress_until, t_now) {
            self.last_dir = None;
            return;
        }
        self.wheel_suppress_until = None;
        let (desktop, why, win_id) = is_desktop(&mut self.cache);
        if !desktop {
            return;
        }
        if let Some(id) = win_id {
            self.desktop_window_id = Some(id);
        }
        let step = dir.signum();
        if step == 0 {
            return;
        }
        let now = Instant::now();
        let prev = self.last_dir;
        let prev_dir = prev.map(|(d, _)| d);
        let elapsed = prev
            .map(|(_, t)| now.duration_since(t).as_secs_f64())
            .unwrap_or(f64::MAX);
        // 先记录本格，成组时再清空，避免连锁触发。
        self.last_dir = Some((step, now));
        let Some(action) = wheel_pair_action(prev_dir, step, elapsed, GESTURE_WINDOW) else {
            return;
        };
        self.last_dir = None;
        match action {
            WheelAction::Volume => {
                println!("滚轮 上上 → 进入音量模式（{why}）");
                self.spawn_overlay();
            }
            WheelAction::Menu => {
                // 滚轮不产生点击、不抢焦点，无需恢复焦点；
                // 此前这里调 restore_focus() 会在桌面滚「下下」时
                // windowactivate prev_active（把焦点跳回旧窗口，
                // 若旧窗口已最小化还会把它还原）。
                on_menu_button("滚轮 下下", &why);
            }
            WheelAction::CtrlW | WheelAction::CtrlT => {
                let (name, key) = if action == WheelAction::CtrlW {
                    ("下→上 Ctrl+W", KEY_W)
                } else {
                    ("上→下 Ctrl+T", KEY_T)
                };
                if send_ctrl_key(key) {
                    println!("滚轮 {name} → 已发送给当前焦点窗口（{why}）");
                } else {
                    eprintln!("滚轮 {name} → ydotool key 失败");
                }
            }
        }
        // 一次手势只触发一次：进入短暂抑制期，避免同一串滚轮余量再凑成第二组
        self.wheel_suppress_until = Some(now + Duration::from_millis(PAIR_SUPPRESS_MS));
    }

    fn run(&mut self, rx: std::sync::mpsc::Receiver<Input>) {
        while !STOP.load(Ordering::SeqCst) {
            if self.last_poll.elapsed() >= Duration::from_millis(250) {
                self.poll_active();
            }
            self.kill_overlay_if_stuck();
            let _ = self.overlay_active();
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Input::Key(code, value)) => {
                    if value == 1 && (code == MUTE_BTN || code == PLAYPAUSE_BTN) {
                        self.on_button(code);
                    }
                }
                Ok(Input::Wheel(dir)) => self.on_wheel(dir),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    eprintln!("读取线程已结束，1 秒后重试");
                    thread::sleep(Duration::from_secs(1));
                    break;
                }
            }
        }
        self.terminate_overlay();
        println!("监听已停止");
    }
}

trait ChildWaitTimeout {
    fn wait_timeout_ms(&mut self, ms: u64) -> bool;
}

impl ChildWaitTimeout for Child {
    fn wait_timeout_ms(&mut self, ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            match self.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return true,
            }
        }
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

    check(
        "button-mapping",
        (MUTE_BTN, PLAYPAUSE_BTN) == (275, 276),
        format!("mute={MUTE_BTN} playpause={PLAYPAUSE_BTN}"),
        &mut failures,
    );
    check(
        "focus-restore-to-prev",
        choose_restore_target("desktop-id", Some("desktop-id"), &Some("app-id".into()))
            == Some("app-id".into()),
        String::new(),
        &mut failures,
    );
    check(
        "focus-restore-keep-current",
        choose_restore_target("app-id", Some("desktop-id"), &Some("other-id".into()))
            == Some("app-id".into()),
        String::new(),
        &mut failures,
    );
    check(
        "focus-restore-none-without-prev",
        choose_restore_target("desktop-id", Some("desktop-id"), &None).is_none(),
        String::new(),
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

    // 视觉反馈：时序、文案、配色、渲染输出（纯逻辑，无需 Wayland/桌面）
    check(
        "render-timing",
        halo_pulse(0.0) == 1.0
            && halo_pulse(HALO_PULSE_SECS) == 0.0
            && ripple_progress(RIPPLE_TOTAL_SECS).is_none()
            && card_alpha(CARD_HOLD_SECS + CARD_FADE_SECS, CARD_HOLD_SECS).is_none()
            && card_alpha(0.0, SIDE_CARD_HOLD_SECS) == Some(1.0),
        format!("pulse={HALO_PULSE_SECS}s ripple={RIPPLE_TOTAL_SECS}s hold={CARD_HOLD_SECS}+{CARD_FADE_SECS}s"),
        &mut failures,
    );
    check(
        "render-card-text",
        volume_card_text(Some(42)) == "42%" && volume_card_text(None) == "--%",
        volume_card_text(Some(42)),
        &mut failures,
    );
    {
        let v = HaloColor::Volume.palette().glow;
        let m = HaloColor::Mute.palette().glow;
        let p = HaloColor::PlayPause.palette().glow;
        check(
            "render-colors",
            v.2 > v.0 && m.1 > m.0 && p.0 > p.1 && p.2 > p.1,
            format!("volume={v:?} mute={m:?} play={p:?}"),
            &mut failures,
        );
    }
    {
        let halo = render_halo(1.0, 1.0, 1.0, HaloColor::Volume);
        let ripple = render_ripple(0.3, 1.0, HaloColor::Mute);
        let card = render_volume_card(Some(40), 1.0);
        let side = render_side_card(SideCardKind::Play, 1.0);
        let peak = |c: &Canvas| c.px.chunks(4).map(|p| p[3]).max().unwrap_or(0);
        check(
            "render-tiles-alpha",
            halo.w == 112 && peak(&halo) > 150 && peak(&ripple) > 80 && peak(&card) > 200 && peak(&side) > 200,
            format!(
                "halo={} ripple={} card={}x{} side={}",
                peak(&halo),
                peak(&ripple),
                card.w,
                card.h,
                peak(&side)
            ),
            &mut failures,
        );
    }
    check(
        "render-font-mask",
        render_text_mask("42%", 26, 100, 40).iter().any(|&v| v > 128),
        render_text_mask("42%", 26, 100, 40).iter().filter(|&&v| v > 0).count().to_string(),
        &mut failures,
    );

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
            let (tx, rx) = channel::<Input>();
            spawn_reader(tx);
            let mut daemon = Daemon {
                overlay: None,
                cache: None,
                desktop_window_id: None,
                prev_active: None,
                last_poll: Instant::now() - Duration::from_secs(1),
                last_dir: None,
                wheel_suppress_until: None,
                menu_last_seen: None,
            };
            daemon.run(rx);
        }
        "volume" => {
            // 手动进入音量模式（供外部快捷键调用，不跟踪子进程）
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mouse-sidekey-rust"));
            let mut cmd = Command::new(exe);
            cmd.arg("overlay")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some((x, y)) = pointer_pos() {
                cmd.args(["--origin-x", &x.to_string(), "--origin-y", &y.to_string()]);
            }
            for k in PROXY_VARS {
                cmd.env_remove(k);
            }
            match cmd.spawn() {
                Ok(mut child) => {
                    println!("音量模式：覆盖层已启动 pid={}", child.id());
                    thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                Err(e) => eprintln!("音量模式：启动覆盖层失败：{e}"),
            }
        }
        "menu" => {
            // 手动唤出 radial-menu（供外部快捷键调用）
            on_menu_button("命令行", "手动触发");
        }
        "overlay" => {
            let mut origin = None;
            let get_arg = |flag: &str| -> Option<f64> {
                argv.windows(2)
                    .find(|w| w[0] == flag)
                    .and_then(|w| w[1].parse().ok())
            };
            if let (Some(x), Some(y)) = (get_arg("--origin-x"), get_arg("--origin-y")) {
                origin = Some((x, y));
            }
            std::process::exit(run_overlay(false, OVERLAY_MAX_SECONDS, origin));
        }
        "overlay-test" => {
            let mut seconds = 10.0;
            if let Some(pos) = argv.iter().position(|a| a == "--seconds") {
                if let Some(v) = argv.get(pos + 1).and_then(|s| s.parse::<f64>().ok()) {
                    seconds = v;
                }
            }
            std::process::exit(run_overlay(true, seconds, None));
        }
        "flash" => {
            // 内部子命令：侧键一次性水波纹 + 状态卡片
            let get = |flag: &str| -> Option<String> {
                argv.iter().position(|a| a == flag).and_then(|i| argv.get(i + 1)).cloned()
            };
            let color = get("--color")
                .and_then(|s| HaloColor::parse(&s))
                .unwrap_or(HaloColor::Mute);
            let card = get("--card")
                .and_then(|s| SideCardKind::parse(&s))
                .unwrap_or(SideCardKind::Mute);
            let x: f64 = get("--x").and_then(|s| s.parse().ok()).unwrap_or(0.0);
            let y: f64 = get("--y").and_then(|s| s.parse().ok()).unwrap_or(0.0);
            let work = get("--work").and_then(|s| {
                let nums: Vec<f32> = s.split(',').filter_map(|v| v.trim().parse().ok()).collect();
                (nums.len() == 4).then(|| (nums[0], nums[1], nums[2], nums[3]))
            });
            std::process::exit(run_flash(color, card, (x, y), work));
        }
        "check" => {
            let mut cache = None;
            let (desktop, why, _) = is_desktop(&mut cache);
            println!("desktop={}  {why}", if desktop { "True" } else { "False" });
        }
        "center" => match pointer_pos() {
            None => println!("拿不到指针位置"),
            Some((x, y)) => {
                let mut cache = None;
                let rects = screen_rects(&mut cache);
                println!("pointer=({x:.0},{y:.0})  screens={rects:?}");
            }
        },
        "volume-show" => {
            let v = volume_percent();
            println!("当前音量 {}%", v.map(|x| x.to_string()).unwrap_or_else(|| "-".into()));
            if let Some(v) = v {
                show_volume_osd(v);
            }
        }
        "selftest" => std::process::exit(run_selftest(false)),
        "selftest-volume" => std::process::exit(run_selftest(true)),
        _ => {
            println!("未知模式：{mode}（可用：listen/check/center/menu/volume/volume-show/overlay/overlay-test/flash/selftest/selftest-volume）");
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
    fn focus_restore_target_logic() {
        let prev = Some("app-id".to_string());
        assert_eq!(
            choose_restore_target("desktop-id", Some("desktop-id"), &prev),
            Some("app-id".to_string())
        );
        assert_eq!(
            choose_restore_target("app-id", Some("desktop-id"), &prev),
            Some("app-id".to_string())
        );
        assert_eq!(choose_restore_target("desktop-id", Some("desktop-id"), &None), None);
        assert_eq!(choose_restore_target("", Some("desktop-id"), &prev), None);
    }

    #[test]
    fn wheel_pair_actions() {
        // 单格不触发
        assert_eq!(wheel_pair_action(None, -1, 0.1, 0.8), None);
        // 超时不触发
        assert_eq!(wheel_pair_action(Some(-1), -1, 1.0, 0.8), None);
        // 同向上两格 → 音量模式
        assert_eq!(wheel_pair_action(Some(-1), -1, 0.1, 0.8), Some(WheelAction::Volume));
        // 同向下两格 → radial-menu
        assert_eq!(wheel_pair_action(Some(1), 1, 0.1, 0.8), Some(WheelAction::Menu));
        // 先下后上 → Ctrl+W
        assert_eq!(wheel_pair_action(Some(1), -1, 0.1, 0.8), Some(WheelAction::CtrlW));
        // 先上后下 → Ctrl+T
        assert_eq!(wheel_pair_action(Some(-1), 1, 0.1, 0.8), Some(WheelAction::CtrlT));
        // 0 值忽略
        assert_eq!(wheel_pair_action(Some(1), 0, 0.1, 0.8), None);
    }

    #[test]
    fn marker_pid_parsing() {
        assert_eq!(parse_marker_pid("1234\n"), Some(1234));
        assert_eq!(parse_marker_pid(" 42 "), Some(42));
        assert_eq!(parse_marker_pid("0\n"), None);
        assert_eq!(parse_marker_pid("-5\n"), None);
        assert_eq!(parse_marker_pid(""), None);
        assert_eq!(parse_marker_pid("garbage\n"), None);
    }

    #[test]
    fn wheel_pair_suppress_after_trigger() {
        // 触发一次组合手势后进入抑制期：同一串滚轮的剩余格（以及菜单还没显示出来的空窗期）
        // 不能再凑成第二组，否则会把刚唤出的菜单立刻 toggle 掉。
        let t0 = Instant::now();
        assert!(!pair_suppress_active(None, t0));
        let until = t0 + Duration::from_millis(PAIR_SUPPRESS_MS);
        assert!(pair_suppress_active(Some(until), t0));
        assert!(pair_suppress_active(
            Some(until),
            t0 + Duration::from_millis(PAIR_SUPPRESS_MS - 1)
        ));
        assert!(!pair_suppress_active(Some(until), until));
        assert!(PAIR_SUPPRESS_MS >= 200);
    }

    #[test]
    fn button_actions() {
        // 后退键 → 静音切换；前进键 → 播放/暂停
        assert_eq!(MUTE_BTN, 275);
        assert_eq!(PLAYPAUSE_BTN, 276);
    }

    #[test]
    fn parse_wpctl_volume_variants() {
        assert_eq!(parse_wpctl_volume("Volume: 0.12\n"), Some((12, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.12 [MUTED]\n"), Some((12, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.00\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.00 [MUTED]\n"), Some((0, true)));
        assert_eq!(parse_wpctl_volume("garbage"), None);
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
