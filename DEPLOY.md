# cf-edge-rewrite 部署到 Cloudflare Workers

本目录为原 `_worker.js` 的 Rust（WASM）等价重写版本。以下为部署步骤。

## 一、前置条件

- Cloudflare 账号（免费版即可）
- Node.js ≥ 22.12（Wrangler 4.x 要求；本机 `/home/rsus/.nvm/versions/node/v26.13.1` 已满足）
- Rust 工具链 + `wasm32-unknown-unknown` target（本机已装）
- `worker-build`：`cargo install worker-build --locked`（本机已装 0.9.0）

## 二、项目结构

```
cf-edge-rewrite/
├── Cargo.toml / Cargo.lock      Rust 依赖
├── wrangler.toml                Cloudflare 部署配置
├── src/
│   ├── lib.rs                   入口 + 请求路由主流水线
│   ├── constants.rs             常量与内嵌资源（include_str!）
│   ├── urlkit.rs                URL 解析/规范化/编码还原
│   ├── headers.rs               请求/响应头与 Cookie 改写
│   └── content.rs               文本解码、HTML 注入、链接改写
├── resources/                   从原 JS 逐字节提取的 4 个模板
│   ├── inject_main.js           浏览器端主注入脚本
│   ├── inject_html.js           HTML DOMParser 注入脚本
│   ├── main_page.html           nginx 欢迎页
│   └── redirect_error.html      重定向错误页
└── build/                       worker-build 产物（自动生成，勿手工修改）
    ├── worker/shim.mjs           wrangler main 入口
    ├── index.js / index_bg.wasm  WASM 绑定与二进制
```

## 三、本地验证（可选但建议）

```bash
cd /home/rsus/cf-edge-rewrite
export PATH="$HOME/.nvm/versions/node/v26.13.1/bin:$HOME/.cargo/bin:$PATH"
cargo build --target wasm32-unknown-unknown --release   # 编译校验
worker-build --release                                  # 生成 build/
npx --yes wrangler@latest dev --local                   # 本地 workerd 运行
# 另开终端：
curl http://localhost:8787/                             # nginx 欢迎页
curl http://localhost:8787/robots.txt                   # robots.txt
curl -A 'Bytespider' http://localhost:8787/any.com/     # 返回 "0"
wrangler deploy 前若改过 wrangler.toml 的 main，确认指向 build/worker/shim.mjs
```

> 注意：本机默认 `node` 为 v20，不满足 Wrangler 4.x。务必将 Node 26 的 bin 前置到 PATH，
> 或升级系统 Node 至 ≥22.12。

## 四、部署到 Cloudflare

1. 登录 Cloudflare：
   ```bash
   export PATH="$HOME/.nvm/versions/node/v26.13.1/bin:$HOME/.cargo/bin:$PATH"
   npx --yes wrangler@latest login
   ```
   浏览器打开授权页并完成登录。

2. 确认账号（可选）：
   ```bash
   npx --yes wrangler@latest whoami
   ```

3. 部署：
   ```bash
   cd /home/rsus/cf-edge-rewrite
   npx --yes wrangler@latest deploy
   ```
   `wrangler.toml` 中的 `[build] command = "bash build.sh"` 会在部署时自动
   编译 Rust → WASM 并生成 `build/worker/shim.mjs`，随后上传。

4. 部署成功后，Wrangler 输出 Worker URL（形如 `https://cf-edge-rewrite.<subdomain>.workers.dev`）。
   访问该 URL 根路径应显示 nginx 欢迎页。

> **通过 GitHub 仓库自动部署（Workers Builds）**：Cloudflare 的构建镜像只预装
> Node/Python/Ruby/Go，**没有 Rust/Cargo**，直接执行 `worker-build` 会报
> `worker-build: not found`（exit 127）。`build.sh` 会先安装 rustup、
> `wasm32-unknown-unknown` target 和 `worker-build 0.9.0`，再执行构建，因此
> 仓库本身即可完成构建。
>
> 在 **Settings → Build → Build configuration** 中，Build command 留空，
> Deploy command 保持 `npx wrangler deploy`（不要在那里再写 `worker-build`，
> 否则会绕过 `build.sh` 再次报错）。
>
> 免费版构建机为 2 vCPU，每次构建都要从零安装工具链，约需 8–15 分钟（上限 20 分钟）。
> 如果构建超时或想加快部署，可以改用：
> - **提交预构建产物**：本地执行 `worker-build --release`，把 `build/` 纳入 Git，
>   并删除 `wrangler.toml` 的 `[build]` 段；Cloudflare 只上传，几秒完成。
> - **GitHub Actions 部署**：在 CI 中构建后用 `wrangler deploy` 上传，仓库只存源码。

## 五、绑定自定义域名（可选）

在 Cloudflare 控制台：Workers & Pages → cf-edge-rewrite → Settings → Domains & Routes
→ Add Custom Domain，填入已接入 Cloudflare 的域名即可。

## 六、关键注意事项

- `compatibility_date` 保持 `2025-07-13` 与原项目一致；如需使用新特性再调整。
- `resources/` 下 4 个文件是原 JS 模板的逐字节副本，**不要手工编辑**；若需修改注入逻辑，
  应同时修改原 `_worker.js` 并重新提取。
- 本 Worker 无环境变量/Secret 依赖，无需配置 `[vars]`。
- 若部署报 `import source` 语法错误，说明 Wrangler 版本过旧，请使用 Wrangler 4.x + Node ≥22.12。
