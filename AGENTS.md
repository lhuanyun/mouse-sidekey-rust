# AGENTS.md — mouse-sidekey-rust 交接说明

写给以后修改本项目的 AI / 维护者。先读完再动手，尤其是「不可破坏的约束」。

## 这是什么

KDE Plasma 6 + Wayland 下 CX METAWAY M5 鼠标侧键工具（Rust 单二进制）。
本地只保留运行二进制、脚本和文档；源码只存 GitHub，修改时临时克隆、改完部署推送后删除克隆。

## 本地布局（部署目录）

本机同一项目只保留这一个目录，**不放源码克隆、不放 `target/`**（对齐 `script-launcher-rust`、
`voinput-rs`、`tkbd-linux-x86_64_rs` 的留存规则）：

```
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/
├── mouse-sidekey-rust   运行中的二进制
├── mouse-sidekey.sh     启动脚本（start/stop/restart/status/logs/run）
├── README.md            使用说明（仓库副本）
└── AGENTS.md            本文件：交接、约束与修改流程（仓库副本）
```

- GitHub（私有）：https://github.com/lhuanyun/mouse-sidekey-rust （`master`）
- 需要改代码时按下面「改代码流程」临时克隆到 `/tmp`，改完推送后删除。
- 运行状态：pid 与日志在 `~/.local/state/mouse-sidekey-rust/`；无参数运行脚本即 `start`
- **不要装 systemd 服务**：用户明确要求用脚本运行；`mouse-sidekey*` 的 user unit 已删，不要加回来。

## 功能映射（勿改回去）

- **滚轮两格组合**：指针在**桌面**时，相邻两格间隔 ≤ `GESTURE_WINDOW = 0.8s` 才成组：
  - **上上** → 进音量模式（覆盖层接管滚轮调音量 + OSD）
  - **下下** → 唤出 radial-menu（**不移动指针**，菜单在光标当前位置弹出）
  - **下上** → 发送 **Ctrl+W**（关标签）
  - **上下** → 发送 **Ctrl+T**（开标签）
  单格、三格以上、超时都不触发。Ctrl 键直接发给当前焦点窗口，不切换焦点。
  **一次组合手势触发后 600ms 抑制期**（`PAIR_SUPPRESS_MS`，`wheel_suppress_until` /
  `pair_suppress_active` 单测锁定）：同一串快速滚轮（≥3 格）的剩余格会被丢弃，不能立刻再凑成
  第二组 —— 防止「下下」唤出 radial-menu 后余量又来一次「下下」，radial-menu 单实例把它
  当成第二次 `show` 切换显示，刚弹出的菜单一闪而消失。
  **radial-menu 可见标记**：radial-menu 可见时写 `$XDG_RUNTIME_DIR/radial-menu-rs.sock.visible`
  （内容 pid），收起时删；本程序校验 pid 与 `/proc/<pid>/comm == radial-menu` 后，在菜单
  可见期间以及收起后 `MENU_CLOSE_GRACE_MS=800ms` 内完全忽略滚轮（`menu_suppresses_wheel`），
  侧键在菜单可见时也忽略。原因：radial-menu 是 layer surface，`kdotool` 看光标下仍是
  plasmashell 桌面，不屏蔽会把菜单里滚 SnCoQ 的同一串滚轮再解读成桌面手势，刚进
  Snipaste 截图又把菜单拉起来盖住截图。Snipaste 截图窗口 class=`Snipaste`，本身会被
  `is_desktop` 桌面门控拦掉。`RADIAL_SOCKET` 若改了 socket 名，标记名也跟着变。
- **手动子命令**：`mouse-sidekey-rust volume` 进音量模式、`menu` 唤出 radial-menu
  （滚轮不再触发它们，留给外部快捷键绑定用）。
- **X1 后退键 (275)**：指针在**桌面**时静音/取消静音：先读 `wpctl get-volume` 的
  `[MUTED]` 再 `set-mute` 设为相反值，弹**绿色水波纹 + 状态卡片**（`Mute` / `Unmute`）
- **X2 前进键 (276)**：指针在**桌面**时播放/暂停：优先 Playing 的 MPRIS 播放器，
  先读 `PlaybackStatus` 再明确调 `Play` / `Pause`（读不到状态才 `PlayPause`），
  弹**紫红色水波纹 + 状态卡片**（`Play` / `Pause` / `Play/Pause`）
- **滚轮中键 (274)**：不接管，保持 KDE 桌面默认行为
- 指针在应用窗口内：全部忽略，保持原生行为
- **音量模式视觉反馈**：光标周围蓝色光圈（每格滚轮脉冲 0.32s）+ 光标上方实时音量卡片
  （百分比 + 扬声器图标 + 蓝色进度条，立即显示目标百分比，停止滚动 0.85s 后 0.24s 淡出，
  顶部空间不够自动翻到下方）；不再弹 KDE OSD。
- **侧键视觉反馈**：由内部子命令 `flash` 子进程绘制水波纹（约 0.54s）+ 状态卡片
  （保持 0.72s + 0.24s 淡出，约 0.96s 后退出）。
- **音量模式中按侧键**：先结束音量覆盖层（SIGTERM，覆盖层捕获后 flush）再执行侧键动作。

常量在 `src/main.rs`：`MUTE_BTN = 275`、`PLAYPAUSE_BTN = 276`、`REL_WHEEL = 8`、
`KEY_LEFTCTRL = 29`、`KEY_W = 17`、`KEY_T = 20`、`GESTURE_WINDOW = 0.8`、
`PAIR_SUPPRESS_MS = 600`、`MENU_CLOSE_GRACE_MS = 800`，有单测锁定
（`button_actions`、`parse_wpctl_volume_variants`、`wheel_pair_actions`、
`wheel_pair_suppress_after_trigger`）。

## 视觉反馈实现（已完成，勿改回去）

- 渲染逻辑在 `src/render.rs`（纯软件光栅化、逐像素 alpha、预乘 BGRA，输出即
  `wl_shm::Format::Argb8888`）：`render_halo`、`render_ripple`、`render_volume_card`、
  `render_side_card`、时序函数 `halo_pulse` / `ripple_progress` / `card_alpha`、
  布局 `card_position`；配色 `HaloColor::{Volume,Mute,PlayPause}`，
  状态文案 `SideCardKind::{Mute,Unmute,Play,Pause,PlayPause}`。
- 文字由 `ab_glyph` 读系统字体（DejaVuSans-Bold → NotoSans-Bold → LiberationSans-Bold）
  栅格化，无 GTK/Cairo 依赖；字体缺失时卡片仍渲染（仅无文字）。
- 常量（与 Windows 版一致）：`HALO_SIZE=112`、`HALO_RADIUS=24`、`HALO_GLOW=12`、
  `CARD_WIDTH=156`、`CARD_HEIGHT=62`、`SIDE_CARD_HEIGHT=54`、`CARD_PAD=12`、
  `HALO_PULSE_SECS=0.32`、`RIPPLE_TOTAL_SECS=0.54`、`CARD_HOLD_SECS=0.85`、
  `SIDE_CARD_HOLD_SECS=0.72`、`CARD_FADE_SECS=0.24`、`FRAME_MS=30`。
- 音量覆盖层仍是全屏 `Overlay` layer surface，同时承担输入捕获与绘制：`wl_shm`
  双缓冲（`FrameBuffers`，监听 `wl_buffer::Release`），每帧只重绘 + `damage_buffer`
  前一帧脏矩形与当前光圈/卡片区域，其余保持透明。
- `flash` 子进程：全屏 layer surface + **空输入 region（`set_input_region(Some(empty))`，
  完全点击穿透）** + `keyboard_interactivity=None`，约 0.96s 自动退出；daemon 启动它时
  传 `--x/--y/--work`（工作区来自 daemon 已缓存的 `kscreen-doctor` 结果，避免子进程再起）。
- KDE OSD（`show_text_osd` 已删除；`VolumeSession::new()` 的 osd 回调为空操作，
  `show_volume_osd` 只留给 `volume-show` 子命令）不要改回去弹 OSD。
- `VolumeSession::display_pct()` 给出「当前值 + pending」的即时百分比供卡片显示；
  实际 `wpctl` 刷写仍保持 100ms 合并，不要改成每格都 subprocess。

## 不可破坏的约束

1. **不 grab、不用 uinput**：evdev 只被动读。历史上 grab+uinput 转发反复卡死，禁止再走这条路。
2. **不抢键盘焦点**：layer surface 的 `keyboard_interactivity` 必须是 `None`；从不绑定 `wl_keyboard`。
   `flash` 水波纹/卡片 surface 还必须保持**空输入区域**（点击穿透），不能给它输入区域。
3. **ClickToFocus 焦点恢复（仅侧键）**：KWin 默认点击聚焦，侧键按下的那一下仍会到达桌面窗口
   （被动监听不 grab），可能把焦点切到桌面；因此**侧键**（X1 静音 / X2 播放暂停）动作后调用
   `restore_focus()` 把焦点还回此前记住的非桌面窗口（若它最小化会被还原置前）。
   **滚轮不产生点击、不抢焦点，滚轮分支一律不要调用 `restore_focus()`** —— 曾在「下下」
   分支误接，导致在桌面滚两格向下时 `windowactivate prev_active`：焦点跳回旧窗口、
   若旧窗口最小化还会把它还原。若以后改回点击/按键触发菜单/覆盖层，才需要重新考虑接上。
4. **ydotool 用户级服务不要动**：`ydotool.service`（用户级，enabled）提供 socket，
   用户明确要求只检查、不修改。不要在启动脚本里接管/拉起 ydotoold。
5. **唤出 radial-menu 不得移动指针**：用户明确要求不要归中/不要 `ydotool mousemove`；
   菜单在光标当前位置弹出，靠边贴边与完整显示由 radial-menu 自己处理。
6. **滚轮帧逻辑**：`wl_pointer` 原始帧，`axis_discrete` 优先（每格 ±1，该格的 `axis` 是孪生重复、忽略）；
   无离散时用 `axis` 兜底，`AXIS_PER_NOTCH = 15.0`（实测原始 axis 每格 15.0）。方向：>0 为向下滚（音量 −）。
7. **音量会话**：`VolumeSession` 缓存当前值、100ms 合并刷写、退出时 flush、钳制 0–100；
   evdev 数值一律按有符号解析（历史无符号 bug 导致音量冲爆）。
8. **子进程不继承代理**：`mouse-sidekey.sh` 启动前 `unset http_proxy/...`，
   `spawn_detached()` 对子进程 `env_remove` 全部代理变量（`PROXY_VARS`）。
   会话代理（`127.0.0.1:1081`）会让 radial-menu / command_board 里的局部网请求
   走代理超时（Board 卡片全变「…」）；radial-menu 的 `proc::sh()` 和
   `command_board.py` 里也有对应清理/绕过，三处都不能删。

## 改代码流程（本机不留源码、不留 target）

需要改代码时才拉取源码，临时克隆与构建缓存都在 `/tmp` 里，改完推送后删除：

```bash
# 1. 拉取源码到临时目录
git clone git@github.com:lhuanyun/mouse-sidekey-rust.git /tmp/ms-src
cd /tmp/ms-src

# 2. 改 src/main.rs；纯逻辑必须加 #[cfg(test)] 单测
CARGO_TARGET_DIR=/tmp/ms-build/target cargo test --locked
CARGO_TARGET_DIR=/tmp/ms-build/target cargo build --release --locked
/tmp/ms-build/target/release/mouse-sidekey-rust selftest
sh tests/run_tests.sh        # 会真实映射约 3 秒透明覆盖层，期间勿做重要操作

# 3. 备份旧二进制
cp /home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey-rust \
   ~/.cache/pi-sandbox/mouse-sidekey-rust-$(git rev-parse --short=7 HEAD).bak

# 4. 先停再拷：运行中的二进制不能被覆写（ETXTBSY）
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh stop
cp /tmp/ms-build/target/release/mouse-sidekey-rust /home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey-rust
cp mouse-sidekey.sh /home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh start

# 5. 按改动范围实测：桌面滚轮组合 / X1 静音 / X2 播放暂停、应用内保持原生
#    （视觉反馈可手动跑：mouse-sidekey-rust flash --color mute --card Unmute --x 1000 --y 500）

# 6. 推送 + 同步文档副本 + 清理临时源码与构建缓存
git add -A && git commit -m "..." && git push
cp README.md AGENTS.md /home/lhuanyun/lhy_linuxapp/mouse-sidekey/
cd / && rm -rf /tmp/ms-src /tmp/ms-build
```

`/tmp` 是 3.8G 的 tmpfs；本工程构建缓存会占空间，结束后务必清理。

## 已知限制

- 侧键按下的那一下仍会到达当前窗口（被动监听固有限制）；桌面那下靠上述焦点恢复补救。
- 音量模式期间的点击会被覆盖层吞掉并退出模式（`flash` 水波纹/卡片是点击穿透的）。
- 只建一个 layer surface（输出由合成器决定），多屏坐标按 `wl_output` geometry 偏移换算。
- 桌面判定依赖 `kdotool`：窗口 class 为 `plasmashell` 且几何 ≈ 屏幕逻辑尺寸。
- 卡片按光标所在屏幕完整范围钳制（未扣 KDE 面板工作区）。
- 分数缩放（本机 KDE 1.25x）：`wl_output` 只报整数 scale，动画按 1x 渲染后由合成器上采样。
- 侧键 `flash` 每次触发都会新起一个短命子进程（Wayland 连接 + configure 约几十毫秒），
  连续快速按会短暂重叠显示。

## 外部依赖

- radial-menu 二进制：`~/lhy_linuxapp/memo_rust/target/release/radial-menu`
  （其源码在 GitHub `lhuanyun/memo_rust`，不在本项目内，本项目只负责拉起它，不移动指针）
- 工具：`kdotool`、`ydotool`、`wpctl`、`qdbus6`、`kscreen-doctor`
- 设备默认路径：`/dev/input/by-id/usb-CX_METAWAY_M5-if01-event-mouse`
  （测试用 `MOUSE_SIDEKEY_DEVICE` 环境变量可临时指向 ydotool 虚拟设备）

## CI 约定

- 本仓库**没有配置 CI workflow**，不需要触发 CI，也不要额外创建 CI 配置。
- 修改过程中不要等待 CI 或主动触发 CI；全部改动完成、清理完本机临时文件/构建残留即可收尾。确实需要等待或查询 CI（如果以后配置了）先征得用户确认。
