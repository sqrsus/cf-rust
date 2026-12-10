# audit/ — 行为验证（注入脚本 + 服务端链路）

`resources/inject_main.js`、`resources/inject_html.js` 是随响应下发、在浏览器里执行的
脚本。它们不参与 Rust 编译，`cargo test` 覆盖不到；`node --check` 只能证明"语法能被
解析"，证明不了"行为正确"。

服务端链路（头改写、正文透传、重定向、请求体转发）同样看代码看不出来：`cargo test`
只覆盖纯函数，`Response`/`Headers` 的真实行为必须跑起来才知道——「修改 immutable
headers」导致全部二进制响应 500、「302 被缓存 4 小时而签名只有 1 小时」，都是这么暴露的。

本目录是这两类验证的入口，**改动相关代码时必须先跑通这里**。

## 用法

```bash
node audit/hooktest.js     # 注入脚本行为断言（秒级，纯 Node）
bash audit/run.sh          # 同上，另打印 node 版本与脚本 sha256（便于记录基线）
bash audit/e2e.sh          # 服务端端到端：起 echo 上游 + wrangler dev，13 项断言
```

CI（`.github/workflows/ci.yml`）跑 `cargo test --lib`、wasm release 构建与
`node audit/hooktest.js`。E2E 需要起 wrangler 与本地服务，目前靠提交前手工跑。

## 它到底做了什么

1. 建一套最小 DOM 桩（`Element`/`HTMLElement`/`Node`/`XMLHttpRequest`/`History`/
   `MutationObserver`/`document`/`window`/`fetch`），只实现被测脚本会碰到的成员；
2. `eval` 真实的 `resources/inject_main.js`。脚本顶层会同步执行全部 `install*()`，
   钩子随即装到桩对象上——这一步本身就能抓出"顶层抛错导致整页白屏"类故障；
3. 直接调用这些钩子，断言**对外可观测的行为**：传给原始 API 的参数、返回值、是否
   抛错、是否递归。

## 纪律

- 改 `resources/*.js` → 先跑 `bash audit/run.sh`，失败不提交。
- 新增钩子 / 新增脚本 → 同步新增断言。没有断言的钩子等于没有验证。
- 失败信息要能直接定位：断言名写清"输入 → 期望"，`extra` 里放实得值。
- 断言失败时禁止用改断言的方式"修绿"，先确认是被测代码错还是期望写错（历史上两种
  都发生过：一次是真 bug，一次是我把规范语义记错了）。
- 被测脚本必须用 **sloppy mode** 加载（经典 `<script>` 语义），因此 `hooktest.js`
  刻意不带 `'use strict'`；加上会让 `eval` 变成独立作用域，函数不可见，测试自身失效。

## 局限

桩只模拟被测脚本用到的 API，**不能**替代真实渲染：

- 布局、CSS、真实事件循环、真实浏览器网络行为都不覆盖；
- `e2e.sh` 里的 `wrangler dev --local` 用的是本地 Miniflare，与线上 Cloudflare
  运行时仍有差异（并发、边缘缓存、超时行为），线上问题仍需真实请求复现。

分工：`hooktest.js` 保证"脚本逻辑对"，`e2e.py` 保证"服务端产出的字节与头对"。
三次线上事故分别落在两侧——转义残留（语法）、透传响应 500（协议/字节）、
重定向被缓存导致签名过期（缓存语义）。
