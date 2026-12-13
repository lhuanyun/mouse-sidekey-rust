# mouse-sidekey-rust —— 鼠标侧键增强（Rust 版）

针对 CX METAWAY M5 鼠标，KDE Plasma 6 + Wayland。在桌面上铺一个透明垫层接收按键，
不读 /dev/input、不 grab、不用 uinput。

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

| 键位 | 桌面时 | 应用窗口内 |
| --- | --- | --- |
| 中键 | 静音 / 取消静音 | 原生行为 |
| 前进 X2 | 唤出 `radial-menu` 并归中 | 原生行为 |
| 后退 X1 | 播放 / 暂停（MPRIS） | 原生后退 |
| 滚轮 | 调音量（每格 ±5%，带 OSD） | 原生滚动 |

## 不抢焦点

垫层位于 `Bottom` 层且 `keyboard_interactivity = None`，点击它不会转移焦点。
代价：运行期间桌面图标、右键菜单、框选、拖放到桌面都不可用。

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

- 音量会话缓存当前值、100ms 合并刷写，空闲时 flush。
- 垫层常驻；被合成器关闭（显示器变化、连接中断）时 1 秒后自动重建。
- 播放/暂停走 MPRIS（`qdbus6`），不依赖 `playerctl`。

## 构建与测试

```bash
cd ~/lhy_linuxapp/mouse-sidekey/repo
cargo build --release
cargo test
./target/release/mouse-sidekey-rust selftest
sh tests/run_tests.sh              # 单元测试+自检+冒烟+焦点断言
sh tests/test_overlay_motion.sh    # 合成移动验证覆盖层退出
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

- 多显示器时垫层只覆盖其中一块屏幕。
