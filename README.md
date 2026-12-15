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
| 滚轮 上上（0.8s 内） | `REL_WHEEL -1` ×2 | 音量模式（覆盖层接管滚轮调音量，弹 OSD） | 原生滚动 |
| 滚轮 下下（0.8s 内） | `REL_WHEEL +1` ×2 | 唤出 `radial-menu`（不移动指针） | 原生滚动 |
| 滚轮 下→上（0.8s 内） | `REL_WHEEL +1` 后 `-1` | 向当前焦点窗口发 **Ctrl+W** | 原生滚动 |
| 滚轮 上→下（0.8s 内） | `REL_WHEEL -1` 后 `+1` | 向当前焦点窗口发 **Ctrl+T** | 原生滚动 |
| 后退 X1 | 275 | 静音 / 取消静音（`wpctl` + OSD） | 原生后退 |
| 前进 X2 | 276 | 播放 / 暂停（MPRIS，优先 Playing） | 原生前进 |
| 滚轮中键 | 274 | 不接管，KDE 默认 | KDE 默认 |

全部动作都只在指针位于 KDE 桌面时接管（入口统一桌面门控）。

滚轮是**两格组合**：相邻两格间隔 ≤ `GESTURE_WINDOW = 0.8s` 才成组。
同向 → 音量 / radial-menu；反向 → Ctrl+W / Ctrl+T。单格、超时、三格以上都不触发。
Ctrl 键直接发给当前焦点窗口，**不切换焦点**；指针可以一直放在桌面上。

手动子命令（供外部快捷键绑定）：`mouse-sidekey-rust volume` 进音量模式、
`mouse-sidekey-rust menu` 唤出 radial-menu。

## 待办

- [ ] 光标周围视觉反馈：音量模式蓝色光圈，X1 静音绿色水波纹、X2 播放/暂停紫色水波纹
  （尚未实现，规格与验收项见 `TODO.md`）。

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

## 构建与测试

```bash
cd ~/Desktop/mouse-sidekey-rust
cargo build --release
cargo test
./target/release/mouse-sidekey-rust selftest
./target/release/mouse-sidekey-rust check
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
