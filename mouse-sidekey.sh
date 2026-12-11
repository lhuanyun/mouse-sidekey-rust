#!/bin/sh
# mouse-sidekey-rust 启动脚本（替代 systemd 服务）
# 用法: mouse-sidekey.sh start|stop|restart|status|logs|run
# 无参数时默认 start（供 KDE“添加脚本”自启直接运行本文件）
set -eu

# 一律不继承会话里的代理：本程序及其子进程（radial-menu / command_board 等）只做
# 本地与局域网操作（如 192.168.66.1 的排插状态源），带 http_proxy/all_proxy
# 会让这些请求走代理超时，面板状态卡片全变「…」。
unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY ftp_proxy FTP_PROXY

SCRIPT_DIR=$(dirname "$(readlink -f "$0")")
if [ -n "${MOUSE_SIDEKEY_BIN:-}" ]; then
  BIN="$MOUSE_SIDEKEY_BIN"
elif [ -x "$SCRIPT_DIR/mouse-sidekey-rust" ]; then
  BIN="$SCRIPT_DIR/mouse-sidekey-rust"
else
  BIN="$SCRIPT_DIR/target/release/mouse-sidekey-rust"
fi

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/mouse-sidekey-rust"
PID_FILE="$STATE_DIR/daemon.pid"
LOG_FILE="$STATE_DIR/daemon.log"

export WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-wayland-0}"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

is_ours() {
  [ -f "/proc/$1/cmdline" ] && tr '\0' ' ' < "/proc/$1/cmdline" | grep -q "mouse-sidekey-rust listen"
}

running_pid() {
  [ -f "$PID_FILE" ] || return 1
  pid=$(cat "$PID_FILE" 2>/dev/null || true)
  case "$pid" in
    "" | *[!0-9]*) return 1 ;;
  esac
  if kill -0 "$pid" 2>/dev/null && is_ours "$pid"; then
    echo "$pid"
    return 0
  fi
  return 1
}

start() {
  if pid=$(running_pid); then
    echo "已在运行 pid=$pid"
    return 0
  fi
  if [ ! -x "$BIN" ]; then
    echo "找不到可执行文件: $BIN（先在仓库目录 cargo build --release 并拷贝二进制，或设置 MOUSE_SIDEKEY_BIN）" >&2
    exit 1
  fi
  mkdir -p "$STATE_DIR"
  setsid nohup "$BIN" listen >>"$LOG_FILE" 2>&1 < /dev/null &
  echo $! >"$PID_FILE"
  sleep 0.5
  if running_pid >/dev/null; then
    echo "已启动 pid=$(cat "$PID_FILE")，日志: $LOG_FILE"
  else
    echo "启动失败，日志: $LOG_FILE" >&2
    tail -20 "$LOG_FILE" >&2 || true
    exit 1
  fi
}

stop() {
  if ! pid=$(running_pid); then
    echo "未在运行"
    rm -f "$PID_FILE"
    return 0
  fi
  kill "$pid" 2>/dev/null || true
  i=0
  while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 50 ]; do
    sleep 0.1
    i=$((i + 1))
  done
  kill -9 "$pid" 2>/dev/null || true
  rm -f "$PID_FILE"
  echo "已停止 pid=$pid"
}

case "${1:-start}" in
  start) start ;;
  stop) stop ;;
  restart)
    stop
    start
    ;;
  status)
    if pid=$(running_pid); then
      echo "运行中 pid=$pid"
    else
      echo "未运行"
    fi
    tail -5 "$LOG_FILE" 2>/dev/null || true
    ;;
  logs) tail -f "$LOG_FILE" ;;
  run) exec "$BIN" listen ;;
  *)
    echo "用法: $0 start|stop|restart|status|logs|run" >&2
    exit 2
    ;;
esac
