#!/bin/sh
# ydotool 合成移动验证 Rust 覆盖层收到 motion 并退出，且不抢键盘焦点。
set -eu
cd "$(dirname "$0")/.."
BIN=./target/release/mouse-sidekey-rust
LOG=/tmp/mouse-sidekey-rust-motion.log
BEFORE=$(kdotool getactivewindow 2>/dev/null || echo none)

"$BIN" overlay-test --seconds 20 >"$LOG" 2>&1 &
PID=$!
sleep 2
kill -0 "$PID"
ydotool mousemove -- 200 0

i=0
while kill -0 "$PID" 2>/dev/null && [ "$i" -lt 50 ]; do
  sleep 0.1
  i=$((i + 1))
done
ydotool mousemove -- -200 0 || true

if kill -0 "$PID" 2>/dev/null; then
  kill "$PID" || true
  echo "FAIL: 覆盖层未因移动退出"
  cat "$LOG"
  exit 1
fi
wait "$PID" || true
AFTER=$(kdotool getactivewindow 2>/dev/null || echo none)
[ "$BEFORE" = "$AFTER" ] || { echo "FAIL: 焦点变化 $BEFORE -> $AFTER"; cat "$LOG"; exit 1; }
cat "$LOG"
grep -q "overlay-exit reason=鼠标移动" "$LOG" || { echo "FAIL: 未找到移动退出"; exit 1; }
echo "PASS: 移动退出且键盘焦点不变"
