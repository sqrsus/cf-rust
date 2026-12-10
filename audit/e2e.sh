#!/bin/bash
# 本地端到端：起 echo 上游 + wrangler dev，断言请求体改写、响应透传、
# 重定向头处理、chunked 大响应等行为。失败细节看 audit/e2e.py 的输出。
set -u
DIR=$(cd "$(dirname "$0")" && pwd)
ROOT=$(dirname "$DIR")
export PATH="$HOME/.cargo/bin:$PATH"
if [ -d "$HOME/.nvm/versions/node/v26.13.1/bin" ]; then
  export PATH="$HOME/.nvm/versions/node/v26.13.1/bin:$PATH"
fi
cd "$ROOT" || exit 1

worker-build --release >/dev/null 2>&1 || { echo "build_failed"; exit 1; }

rm -f /tmp/up.log /tmp/dev.log
setsid nohup python3 "$DIR/up.py" > /tmp/up.err 2>&1 &
setsid nohup npx wrangler dev --local --port 8787 > /tmp/dev.log 2>&1 &

python3 "$DIR/e2e.py"
rc=$?

echo
echo "===== dev.log tail ====="
tail -20 /tmp/dev.log 2>&1
echo "===== up.err ====="
cat /tmp/up.err 2>&1

pkill -f "wrangler dev" 2>/dev/null
pkill -f "up.py" 2>/dev/null
exit $rc
