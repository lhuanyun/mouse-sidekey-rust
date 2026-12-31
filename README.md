# mouse-sidekey-rust —— 鼠标侧键增强（Rust 版）

针对 CX METAWAY M5 鼠标，KDE Plasma 6 + Wayland。与桌面上的 Python 版
（`~/Desktop/mouse-sidekey/`）功能一致，但直接使用 evdev + Wayland 协议，
无 GTK 依赖、无 uinput 虚拟设备、从不 grab。

## 本地部署布局

```
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/
├── mouse-sidekey-rust   运行中的二进制
├── mouse-sidekey.sh     启动脚本（无参数默认 start，兼容 KDE“添加脚本”自启）
├── README.md            本文档
├── AGENTS.md            交接说明：约束与修改流程
└── repo/                源码仓库克隆（常驻，保留 .git，可直接改/编译/推送）
```

源码常驻在 `repo/`（GitHub 私有仓库的克隆）；`repo/target/` 只是本机编译缓存，
清理时删它即可，源码与 git 历史保留。后续修改流程和不可破坏的约束见 `AGENTS.md`。

## 功能

| 键位 | 代码 | 桌面时 | 应用窗口内 |
| --- | --- | --- | --- |
| 滚轮 上上（0.8s 内） | `REL_WHEEL -1` ×2 | 音量模式（覆盖层接管滚轮调音量，光标周围蓝色光圈 + 音量卡片显示百分比） | 原生滚动 |
| 滚轮 下下（0.8s 内） | `REL_WHEEL +1` ×2 | 唤出 `radial-menu`（不移动指针） | 原生滚动 |
| 滚轮 下→上（0.8s 内） | `REL_WHEEL +1` 后 `-1` | 向当前焦点窗口发 **Ctrl+W** | 原生滚动 |
| 滚轮 上→下（0.8s 内） | `REL_WHEEL -1` 后 `+1` | 向当前焦点窗口发 **Ctrl+T** | 原生滚动 |
| 后退 X1 | 275 | 静音 / 取消静音（先读 `wpctl` 静音值再翻转）+ 绿色水波纹 + 状态卡片 `Mute`/`Unmute` | 原生后退 |
| 前进 X2 | 276 | 播放 / 暂停（MPRIS，优先 Playing，按状态设 Play/Pause）+ 紫红色水波纹 + 状态卡片 `Play`/`Pause`/`Play/Pause` | 原生前进 |
| 滚轮中键 | 274 | 不接管，KDE 默认 | KDE 默认 |

全部动作都只在指针位于 KDE 桌面时接管（入口统一桌面门控）。

滚轮是**两格组合**：相邻两格间隔 ≤ `GESTURE_WINDOW = 0.8s` 才成组。
同向 → 音量 / radial-menu；反向 → Ctrl+W / Ctrl+T。单格、超时、三格以上都不触发。
Ctrl 键直接发给当前焦点窗口，**不切换焦点**；指针可以一直放在桌面上。
侧键（X1/X2）在桌面触发后会把焦点还回此前记住的非桌面窗口（KWin ClickToFocus 下
侧键那一下会落到桌面窗口，故用 `restore_focus()` 补救；若该窗口最小化会被还原置前）；
滚轮手势不做焦点恢复。
**一次手势触发后 600ms 抑制期**（`PAIR_SUPPRESS_MS`）：同一串快速滚轮（≥3 格）的剩余格会被丢弃，
不能立刻再凑成第二组 —— 修复「下下」唤出 radial-menu 后余量又来一次「下下」，
radial-menu 单实例把它当成第二次 `show` 切换显示、刚弹出的菜单一闪而消失的问题。

**radial-menu 显示期间 / 收起后 800ms 余量抑制**（`MENU_CLOSE_GRACE_MS`）：
radial-menu 是 layer surface，`kdotool` 看光标下仍是 plasmashell 桌面，若不额外屏蔽，
在菜单里滚 SnCoQ 的同一串物理滚轮会被本程序同步解读成桌面手势，刚触发 Snipaste 截图
又会把 radial-menu 拉起来盖在截图上。radial-menu 现在在可见时写
`$XDG_RUNTIME_DIR/radial-menu-rs.sock.visible`（内容为 pid）、收起时删除；本程序校验
pid 与进程名后，在菜单可见和收起后的余量窗口内完全忽略滚轮与侧键。
Snipaste 截图界面的窗口 class 是 `Snipaste`（非桌面），也会被常规桌面门控直接忽略。

手动子命令（供外部快捷键绑定）：`mouse-sidekey-rust volume` 进音量模式、
`mouse-sidekey-rust menu` 唤出 radial-menu。

## 视觉反馈（动画）

对齐 Windows 版 `mouse-sidekey-rust-Windows`（配色/尺寸/时序）：

- **音量模式**：光标周围蓝色光圈（`#50A0FF` 系），每格滚轮脉冲一次（0.32s 衰减）；
  光标上方实时音量卡片（深色玻璃圆角 + 扬声器图标 + 大号百分比 + 蓝色进度条），
  每格滚轮立即更新目标百分比（不等 100ms 合并刷写），停止滚动 0.85s 后 0.24s 淡出，
  靠近屏幕顶部自动翻到光标下方并钳制在屏幕内；跟随光标移动（1 秒 + 每次滚轮 0.3 秒）。
- **X1 静音/取消静音**：指针周围荡一圈亮绿色水波纹（约 0.54s 外扩淡出）+ 绿色状态卡片
  `Mute`/`Unmute`（先读真实静音状态，再设相反值）。
- **X2 播放/暂停**：紫红色水波纹 + 紫色状态卡片 `Play`/`Pause`/`Play/Pause`
  （先读 MPRIS PlaybackStatus 再明确调 Play/Pause）。
- KDE OSD 不再弹出（由光圈/卡片替代）；卡片保持 0.72s（侧键）/0.85s（音量）后淡出。
- 渲染为纯软件光栅化（逐像素 alpha、预乘 BGRA），文字由 `ab_glyph` 加载系统字体
  （DejaVu Sans Bold，缺失时回退 Noto/Liberation，再缺失则无文字）；不引入 GTK/Cairo。

## 不抢焦点（硬性要求）

- 音量覆盖层是 `zwlr_layer_surface`，且显式设置
  `keyboard_interactivity = None` —— 合成器永不把键盘焦点给它。
- 程序从不绑定 `wl_keyboard`，不使用 xdg activation，不请求任何焦点。
- 滚轮和侧键都不产生点击，不触发 KWin 的 ClickToFocus，实测 `windowActivated` 零事件。
- 启动 radial-menu 只是拉起外部进程，不向其索要焦点。
- 测试脚本用 `kdotool getactivewindow` 在覆盖层出现前后对比焦点 id 并断言不变。

## 子进程不继承代理（硬性要求）

侧键程序及其拉起的外部命令（`radial-menu`、`command_board.py` 等）**一律不继承会话代理**：

- `mouse-sidekey.sh` 启动前 `unset http_proxy https_proxy all_proxy ...`
- `src/main.rs` 的 `spawn_detached()` 对子进程 `env_remove` 全部代理变量（`PROXY_VARS`）
- radial-menu 的 `src/proc.rs` `sh()` 同样清除；`command_board.py` 自带
  `ProxyHandler({})` 与 `curl --noproxy '*'` 兜底

原因：会话环境里带 `http_proxy/all_proxy=http://127.0.0.1:1081`，会让局部网请求
（如 Board 面板的状态源 `192.168.66.1:58118`）走代理超时，卡片全变「…」、按钮里的
`curl` 也失效。删掉这几处清理逻辑会让 Board 面板再次失常。

## 设计要点

- 被动读 evdev（独立读取线程只转发按键事件），主线程做桌面门控与分发。
- 滚轮直接处理 `wl_pointer` 原始帧：有 `axis_discrete` 时以它为准（每格 ±1），
  它缺席时用高分辨率 `axis` 按每格 15 单位累计（实测原始 axis 每格 15.0）。
  不再需要 GTK 的双路去重校准。
- 音量会话缓存当前值、100ms 合并刷写（与 Python 版同语义），退出时 flush 收尾。
- 移动退出带落位跟随（进入后 1 秒 + 每次滚轮后 0.3 秒原点跟随），阈值 10px。
- 覆盖层自带 15 秒上限，父进程 20 秒看门狗强杀；进程死亡时 KWin 自动回收 surface。
- 音量覆盖层用一个全屏 `Overlay` 层 surface：既接收 `wl_pointer` 事件，也在同一
  `wl_shm` 全屏双缓冲上绘制光圈与卡片；每帧只重绘 + `damage_buffer` 发生变化的小矩形，
  其余像素保持透明。
- 侧键水波纹/状态卡片由一次性子进程 `flash` 绘制：全屏 layer surface，
  `keyboard_interactivity = None` 且**输入区域设为空 region（完全点击穿透）**，
  动画结束（约 0.96s）自动退出；子进程不继承代理环境变量。
- 侧键在音量模式中按下：先结束音量覆盖层（SIGTERM，覆盖层捕获后 flush 待定音量），
  再照常执行静音/播放暂停动作。
- 显示缩放：按 `wl_output` 的整数 scale 渲染；本机 KDE 分数缩放（1.25x）下合成器
  会把 1x 缓冲上采样到物理分辨率（正常显示，略微软化）。

## 构建与测试

```bash
cd ~/Desktop/mouse-sidekey-rust
cargo build --release
cargo test
./target/release/mouse-sidekey-rust selftest
./target/release/mouse-sidekey-rust check
./target/release/mouse-sidekey-rust flash --color mute --card Unmute --x 1000 --y 500  # 手动看水波纹/卡片
sh tests/run_tests.sh              # 单元测试+自检+冒烟+焦点断言
sh tests/test_overlay_motion.sh    # 合成移动验证覆盖层退出
sh tests/test_daemon_e2e.sh        # 合成侧键端到端（指针位置决定跑哪段）
```

实测覆盖层首行日志延迟：Rust 约 14~27ms，Python+GTK 约 200~221ms。

## 用脚本运行（不装 systemd 服务）

已部署的二进制与脚本在 `/home/lhuanyun/lhy_linuxapp/mouse-sidekey/`：

```bash
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh start     # 后台启动
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh status    # 状态 + 最近日志
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh stop      # 停止
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh restart   # 重启
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh logs      # 跟随日志
/home/lhuanyun/lhy_linuxapp/mouse-sidekey/mouse-sidekey.sh run       # 前台运行（调试）
```

脚本按顺序找二进制：同目录的 `mouse-sidekey-rust` → 仓库内
`target/release/mouse-sidekey-rust`，也可用环境变量 `MOUSE_SIDEKEY_BIN` 覆盖。
pid 与日志在 `~/.local/state/mouse-sidekey-rust/`。
注意脚本方式不会开机自启；Python 版已停用，需要时在桌面项目里手动运行。

## 已知限制

- 覆盖层只建在一个 layer surface 上（输出由合成器选择），多显示器时
  事件坐标按该输出的几何偏移换算；当前实测环境为单显示器。
- 按下侧键的那一下仍会先到达当前应用（被动监听的固有限制），与 Python 版相同。
- 音量模式期间的点击会被覆盖层吞掉并退出模式（与旧版相同）；侧键 `flash`
  子进程输入区域为空，完全点击穿透、不吞事件。
- 卡片位置按光标所在屏幕的完整范围钳制（未扣除 KDE 面板工作区）。
- 分数缩放（如 1.25x）下 `wl_output` 只报整数 scale，动画按 1x 渲染后由合成器上采样。
