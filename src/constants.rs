// 静态常量与内嵌资源。所有注入脚本以 include_str! 引入，保证与源 JS 逐字节一致。

pub const STR: &str = "/";
pub const LAST_VISITED_SITE_COOKIE: &str = "__LAST_VISITED_SITE__";
pub const ACCESS_KEY_COOKIE: &str = "__ACCESS_KEY__";
pub const REPLACE_URL_OBJ: &str = "__location__shadow__";

pub const INJECT_MAIN: &str = include_str!("../resources/inject_main.js");
pub const INJECT_HTML: &str = include_str!("../resources/inject_html.js");
pub const HTML_COV_FUNC_NAME: &str = "parseAndInsertDoc";

// 运行时全局：由入口按请求设置，等价于原 JS 的模块级 var。
pub struct Runtime {
    pub service_base_url: String,
    pub service_host: String,
}

pub const MAIN_PAGE: &str = include_str!("../resources/main_page.html");
pub const REDIRECT_ERROR: &str = include_str!("../resources/redirect_error.html");

pub const ROBOTS_TXT: &str = "User-Agent: *\n  Disallow: /";
pub const FAVICON_REDIRECT: &str = "https://nginx.org/favicon.ico";

// 响应头删除清单（等价 listHeaderDel.forEach，含 -Report-Only 变体）
pub const HEADERS_TO_DELETE: [&str; 4] = [
    "Content-Security-Policy",
    "Permissions-Policy",
    "Cross-Origin-Embedder-Policy",
    "Cross-Origin-Resource-Policy",
];
