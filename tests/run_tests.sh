#!/bin/sh
# Rust 版自动化测试：单元测试 + 自检 + 桌面判定 + 覆盖层冒烟（含焦点不变断言）
set -eu
cd "$(dirname "$0")/.."
BIN=./target/release/mouse-sidekey-rust

echo "=== cargo test ==="
cargo test --quiet

echo "=== selftest ==="
"$BIN" selftest

echo "=== check ==="
"$BIN" check

echo "=== overlay 3 秒冒烟 + 焦点不变 ==="
BEFORE=$(kdotool getactivewindow 2>/dev/null || echo none)
"$BIN" overlay-test --seconds 3 > /tmp/mouse-sidekey-rust-smoke.log 2>&1 &
PID=$!
sleep 1
kill -0 "$PID"
DURING=$(kdotool getactivewindow 2>/dev/null || echo none)
if [ "$BEFORE" != "$DURING" ]; then
  echo "FAIL: 覆盖层抢占了键盘焦点 before=$BEFORE during=$DURING"
  cat /tmp/mouse-sidekey-rust-smoke.log
  kill "$PID" 2>/dev/null || true
  exit 1
fi
echo "PASS: 覆盖层期间键盘焦点不变（$BEFORE）"
timeout 5 qdbus6 org.kde.KWin /KWin org.kde.KWin.supportInformation >/dev/null 2>&1 \
  && echo "PASS: KWin 响应正常" || { echo "FAIL: KWin 无响应"; exit 1; }
wait "$PID"
AFTER=$(kdotool getactivewindow 2>/dev/null || echo none)
[ "$BEFORE" = "$AFTER" ] || { echo "FAIL: 覆盖层退出后焦点变化 $BEFORE -> $AFTER"; exit 1; }
cat /tmp/mouse-sidekey-rust-smoke.log
grep -q "overlay-exit" /tmp/mouse-sidekey-rust-smoke.log || { echo "FAIL: 无退出日志"; exit 1; }
echo "=== 全部通过 ==="
