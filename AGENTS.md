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
- **手动子命令**：`mouse-sidekey-rust volume` 进音量模式、`menu` 唤出 radial-menu
  （滚轮不再触发它们，留给外部快捷键绑定用）。
- **X1 后退键 (275)**：指针在**桌面**时静音/取消静音（`wpctl` + OSD）
- **X2 前进键 (276)**：指针在**桌面**时播放/暂停（MPRIS，优先 Playing 的播放器）
- **滚轮中键 (274)**：不接管，保持 KDE 桌面默认行为
- 指针在应用窗口内：全部忽略，保持原生行为

常量在 `src/main.rs`：`MUTE_BTN = 275`、`PLAYPAUSE_BTN = 276`、`REL_WHEEL = 8`、
`KEY_LEFTCTRL = 29`、`KEY_W = 17`、`KEY_T = 20`、`GESTURE_WINDOW = 0.8`，有单测锁定
（`button_actions`、`parse_wpctl_volume_variants`、`wheel_pair_actions`）。

## 待办事项

- **光标周围视觉反馈（待实现，详见根目录 `TODO.md`）**：下次修改 Linux 版时补上
  音量模式蓝色光圈、X1 静音绿色水波纹、X2 播放/暂停紫色水波纹（对齐 Windows 版视觉反馈；
  具体配色、时长和验收项见 `TODO.md`）。只做视觉反馈，不改现有手势映射、桌面门控与约束。

## 不可破坏的约束

1. **不 grab、不用 uinput**：evdev 只被动读。历史上 grab+uinput 转发反复卡死，禁止再走这条路。
2. **不抢键盘焦点**：layer surface 的 `keyboard_interactivity` 必须是 `None`；从不绑定 `wl_keyboard`。
3. **ClickToFocus 焦点恢复（备用）**：KWin 默认点击聚焦，**点击**会激活桌面窗口。
   滚轮和侧键都不产生点击，实测零焦点事件；`restore_focus()` 保留作备用（当前无调用点）。
   若以后改回按键触发菜单/覆盖层，必须重新接上。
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

# 6. 推送 + 同步文档副本 + 清理临时源码与构建缓存
git add -A && git commit -m "..." && git push
cp README.md AGENTS.md /home/lhuanyun/lhy_linuxapp/mouse-sidekey/
cd / && rm -rf /tmp/ms-src /tmp/ms-build
```

`/tmp` 是 3.8G 的 tmpfs；本工程构建缓存会占空间，结束后务必清理。

## 已知限制

- 侧键按下的那一下仍会到达当前窗口（被动监听固有限制）；桌面那下靠上述焦点恢复补救。
- 音量模式期间的点击会被覆盖层吞掉并退出模式。
- 只建一个 layer surface（输出由合成器决定），多屏坐标按 `wl_output` geometry 偏移换算。
- 桌面判定依赖 `kdotool`：窗口 class 为 `plasmashell` 且几何 ≈ 屏幕逻辑尺寸。

## 外部依赖

- radial-menu 二进制：`~/lhy_linuxapp/memo_rust/target/release/radial-menu`
  （其源码在 GitHub `lhuanyun/memo_rust`，不在本项目内，本项目只负责拉起它，不移动指针）
- 工具：`kdotool`、`ydotool`、`wpctl`、`qdbus6`、`kscreen-doctor`
- 设备默认路径：`/dev/input/by-id/usb-CX_METAWAY_M5-if01-event-mouse`
  （测试用 `MOUSE_SIDEKEY_DEVICE` 环境变量可临时指向 ydotool 虚拟设备）
