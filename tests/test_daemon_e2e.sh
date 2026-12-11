#!/bin/sh
# Rust daemon 端到端：监听 ydotool 虚拟设备合成键（X1=0xC3 音量，X2=0xC4 菜单）。
# 按当前指针位置跑适用段落：应用窗口测菜单门控忽略，桌面测音量拉起+焦点不变。
set -eu
cd "$(dirname "$0")/.."
BIN=./target/release/mouse-sidekey-rust
LOG=/tmp/mouse-sidekey-rust-daemon-test.log
: >"$LOG"

MOUSE_SIDEKEY_DEVICE=/dev/input/event27 "$BIN" listen >"$LOG" 2>&1 &
PID=$!
cleanup() { kill "$PID" 2>/dev/null || true; }
trap cleanup EXIT INT TERM

sleep 2
kill -0 "$PID"
grep -q "监听 /dev/input/event27" "$LOG" || { echo "FAIL: 未开始监听"; cat "$LOG"; exit 1; }
echo "daemon 已在虚拟设备上监听"

IS_DESKTOP=$("$BIN" check)
case "$IS_DESKTOP" in
  *desktop=False*)
    ydotool click 0xC4
    sleep 1
    grep -q "侧键\[前进\] → 忽略（非桌面" "$LOG" \
      && echo "PASS: 应用内前进键(菜单)被门控忽略" \
      || { echo "FAIL: 未找到忽略日志"; cat "$LOG"; exit 1; }
    ;;
  *) echo "SKIP: 指针在桌面，跳过菜单门控段落" ;;
esac

IS_DESKTOP=$("$BIN" check)
case "$IS_DESKTOP" in
  *desktop=True*)
    BEFORE=$(kdotool getactivewindow 2>/dev/null || echo none)
    ydotool click 0xC3
    sleep 2
    grep -q "音量模式：覆盖层已启动" "$LOG" || { echo "FAIL: 覆盖层未启动"; cat "$LOG"; exit 1; }
    grep -q "overlay\[volume\] start" "$LOG" || { echo "FAIL: 覆盖层未开始"; cat "$LOG"; exit 1; }
    DURING=$(kdotool getactivewindow 2>/dev/null || echo none)
    [ "$BEFORE" = "$DURING" ] || { echo "FAIL: 音量覆盖层抢占焦点 $BEFORE -> $DURING"; cat "$LOG"; exit 1; }
    echo "PASS: 桌面上后退键(音量)拉起覆盖层且焦点不变"
    ydotool mousemove -- 200 0
    sleep 1
    ydotool mousemove -- -200 0 || true
    sleep 1
    grep -q "overlay-exit reason=鼠标移动" "$LOG" || { echo "FAIL: 覆盖层未因移动退出"; cat "$LOG"; exit 1; }
    grep -q "音量覆盖层已退出" "$LOG" || { echo "FAIL: daemon 未回收覆盖层"; cat "$LOG"; exit 1; }
    echo "PASS: 移动退出，daemon 已回收"
    ;;
  *) echo "SKIP: 指针不在桌面，跳过音量段落" ;;
esac

kill "$PID"
wait "$PID" 2>/dev/null || true
trap - EXIT INT TERM
echo "=== daemon e2e 结束（SKIP 为指针位置条件所致，不是失败）==="
cat "$LOG"
