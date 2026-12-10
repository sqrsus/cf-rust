#!/usr/bin/env bash
# 注入脚本验证入口。改动 resources/*.js 后必须跑通再提交。
set -euo pipefail
cd "$(dirname "$0")/.."

echo "node: $(node --version)"
echo "subject:"
sha256sum resources/inject_main.js resources/inject_html.js | sed 's/^/  /'
echo

node audit/hooktest.js
