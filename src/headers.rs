// 请求头 / 响应头改写，等价原 JS 的 handleRequest 头处理与 rewriteCookieHeader。
use crate::constants::{ACCESS_KEY_COOKIE, HEADERS_TO_DELETE, LAST_VISITED_SITE_COOKIE};
use crate::urlkit::host_port;
use std::borrow::Cow;
use url::Url;
use worker::{Headers, Result};

/// 每请求预计算的替换串：把逐头值 format! 的重复分配收敛为一次。
struct TranslationCtx<'a> {
    base: &'a str,
    base_http: String,
    base_no_slash: &'a str,
    origin_slash: String,
    origin: &'a str,
    host: &'a str,
    actual_host: &'a str,
}

impl<'a> TranslationCtx<'a> {
    fn new(base: &'a str, host: &'a str, origin: &'a str, actual_host: &'a str) -> Self {
        Self {
            base,
            base_http: format!("{}http", base),
            base_no_slash: &base[..base.len().saturating_sub(1)],
            origin_slash: format!("{}/", origin),
            origin,
            host,
            actual_host,
        }
    }

    /// 四个模式里任一出现才需要改写。绝大多数请求头一个都不含，
    /// 先做一次廉价探测即可零分配返回 —— 此前无条件跑 4 次 replace，
    /// 即使没有任何命中也会产生 4 个中间 String。
    fn may_match(&self, value: &str) -> bool {
        let b = value.as_bytes();
        [
            self.base_http.as_str(),
            self.base,
            self.base_no_slash,
            self.host,
        ]
        .iter()
        .any(|p| !p.is_empty() && memchr::memmem::find(b, p.as_bytes()).is_some())
    }

    /// 等价：value.replaceAll(baseUrl+"http","http")
    ///   .replaceAll(baseUrl, origin+"/").replaceAll(baseUrl[:-1], origin)
    ///   .replaceAll(serviceHost, actualHost)
    ///
    /// 这里刻意保留「顺序多次替换」而不是合成单遍扫描：顺序是语义的一部分。
    /// 反例：value = "https://edge/http" 时，`base+"http"` 必须比 `base` 先命中，
    /// 否则会得到 "origin//http"。真实收益来自上面的 may_match 短路。
    fn apply<'v>(&self, value: &'v str) -> Cow<'v, str> {
        if !self.may_match(value) {
            return Cow::Borrowed(value);
        }
        let v = value.replace(&self.base_http, "http");
        let v = v.replace(self.base, &self.origin_slash);
        let v = v.replace(self.base_no_slash, self.origin);
        Cow::Owned(v.replace(self.host, self.actual_host))
    }
}

/// ASCII 大小写无关前缀比较，避免 to_lowercase 的堆分配
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// 等价 cookie 过滤：split(';') -> trim -> 去掉空项与内部 Cookie -> join('; ')
fn filter_internal_cookies(value: &str, internal: &[&str]) -> String {
    let mut out = String::with_capacity(value.len());
    let mut first = true;
    for part in value.split(';') {
        let c = part.trim();
        if c.is_empty() {
            continue;
        }
        let is_internal = internal
            .iter()
            .any(|p| starts_with_ignore_ascii_case(c, p) && c.as_bytes().get(p.len()) == Some(&b'='));
        if is_internal {
            continue;
        }
        if !first {
            out.push_str("; ");
        }
        out.push_str(c);
        first = false;
    }
    out
}

/// 目标站是否为 v2ex.com（含子域）。
///
/// v2ex 的 Cloudflare Bot Management 对浏览器指纹头敏感：把访客的
/// `Sec-Fetch-Site: none`（地址栏导航）或 `Chrome UA + Accept-Language`
/// 原样转发到上游，会被判定为可疑自动化流量并触发 Managed Challenge，
/// 交互式验证在代理域名下无法完成。JS 版实测：剥离这两个头后
/// v2ex 从 403 质询恢复为 200 首页。这里与 JS 版 work.v2fix.js 保持一致，
/// **仅对 v2ex.com 目标站生效**，其它站点请求头保持不变。
fn is_v2ex_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("v2ex.com")
        || (host.len() > 8
            && host.as_bytes()[host.len() - 8..].eq_ignore_ascii_case(b".v2ex.com"))
}

/// 等价 request.headers.forEach(...) 构造 clientHeaderWithChange。
/// 单个头写入失败（非法头名/值）只跳过并记录，不再让整请求 500。
pub fn rewrite_request_headers(
    incoming: &Headers,
    base: &str,
    host: &str,
    actual: &Url,
) -> Result<Headers> {
    let out = Headers::new();
    let origin = crate::urlkit::origin(actual);
    let actual_host = host_port(actual);
    let ctx = TranslationCtx::new(base, host, &origin, &actual_host);
    let internal = [LAST_VISITED_SITE_COOKIE, ACCESS_KEY_COOKIE];
    let strip_v2ex_fingerprint = is_v2ex_host(actual.host_str().unwrap_or(""));

    for (key, value) in incoming.entries() {
        // v2ex 目标站：剥离触发 CF Managed Challenge 的两个浏览器指纹头
        if strip_v2ex_fingerprint
            && (key.eq_ignore_ascii_case("accept-language")
                || key.eq_ignore_ascii_case("sec-fetch-site"))
        {
            continue;
        }
        let mut new_value = ctx.apply(&value);
        if key.eq_ignore_ascii_case("cookie") {
            let filtered = filter_internal_cookies(&new_value, &internal);
            if filtered.is_empty() {
                continue;
            }
            new_value = Cow::Owned(filtered);
        }
        if let Err(e) = out.set(&key, new_value.as_ref()) {
            crate::log_error("request_headers", &format!("skip header {}: {:?}", key, e));
        }
    }
    Ok(out)
}

/// 精确匹配 `name=value`：按 `;` 切分后逐项比较 Cookie 名。
/// 原实现用 `find("name=")`，会被 `x__LAST_VISITED_SITE__=` 这类前缀误命中。
fn cookie_value<'a>(name: &str, cookies: &'a str) -> Option<&'a str> {
    for part in cookies.split(';') {
        let c = part.trim();
        if let Some(rest) = c.strip_prefix(name) {
            if let Some(v) = rest.strip_prefix('=') {
                return Some(v);
            }
        }
    }
    None
}

/// 等价 readCookie：RegExp(name + "=[^;]+").exec + decodeURIComponent
pub fn read_cookie(name: &str, cookies: &str) -> String {
    match cookie_value(name, cookies) {
        Some(v) => worker::js_sys::decode_uri_component(v)
            .map(|v| v.as_string().unwrap_or_default())
            .unwrap_or_default(),
        None => String::new(),
    }
}

/// 错误页拼接前转义。原 JS 把 Cookie / URL 原文直接拼进 HTML，
/// 这里做最小转义，避免回显内容被浏览器当作标签或脚本执行。
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 等价 setCookieAttribute(parts,"path="/"domain=")：命中则替换，否则追加到末尾。
/// 两遍扫描（找下标 / 拼装），不收集中间 Vec。
fn rewrite_set_cookie(single: &str, base_url: &Url, service_host: &str) -> String {
    let mut path_idx: Option<usize> = None;
    let mut domain_idx: Option<usize> = None;
    for (i, p) in single.split(';').map(str::trim).enumerate() {
        if path_idx.is_none() && starts_with_ignore_ascii_case(p, "path=") {
            path_idx = Some(i);
        } else if domain_idx.is_none() && starts_with_ignore_ascii_case(p, "domain=") {
            domain_idx = Some(i);
        }
    }

    // originalPath = parts[pathIdx].substring(5) ?? undefined
    let rel = match path_idx {
        Some(i) => single
            .split(';')
            .map(str::trim)
            .nth(i)
            .map(|p| &p["path=".len()..])
            .unwrap_or("undefined"),
        None => "undefined",
    };
    // new URL(originalPath, actualUrlStr).href，前缀 "/" 与 JS 侧一致
    let absolute_path = match base_url.join(rel) {
        Ok(u) => format!("/{}", u.as_str()),
        Err(_) => format!("/{}", rel),
    };

    let mut out = String::with_capacity(single.len() + absolute_path.len() + service_host.len() + 32);
    let mut first = true;
    for (i, p) in single.split(';').map(str::trim).enumerate() {
        if !first {
            out.push_str("; ");
        }
        if Some(i) == path_idx {
            out.push_str("Path=");
            out.push_str(&absolute_path);
        } else if Some(i) == domain_idx {
            out.push_str("domain=");
            out.push_str(service_host);
        } else {
            out.push_str(p);
        }
        first = false;
    }
    if path_idx.is_none() {
        if !first {
            out.push_str("; ");
        }
        out.push_str("Path=");
        out.push_str(&absolute_path);
        first = false;
    }
    if domain_idx.is_none() {
        if !first {
            out.push_str("; ");
        }
        out.push_str("domain=");
        out.push_str(service_host);
    }
    out
}

/// 等价 rewriteCookieHeader(modifiedResponse, isHTML, response, actualUrl)
pub fn rewrite_cookie_header(
    headers: &Headers,
    is_html: bool,
    status: u16,
    actual: &Url,
    service_host: &str,
) -> Result<()> {
    // getAll('Set-Cookie')，失败回退 get
    let raw = match headers.get_all("Set-Cookie") {
        Ok(v) => v,
        Err(_) => headers.get("Set-Cookie")?.into_iter().collect(),
    };

    if !raw.is_empty() {
        headers.delete("Set-Cookie")?;
        for single in raw {
            headers.append(
                "Set-Cookie",
                &rewrite_set_cookie(&single, actual, service_host),
            )?;
        }
    }

    if is_html && status == 200 {
        let cookie = format!(
            "{}={}; Path=/; Domain={}",
            LAST_VISITED_SITE_COOKIE,
            crate::urlkit::origin(actual),
            service_host
        );
        headers.append("Set-Cookie", &cookie)?;
    }
    Ok(())
}

/// 正文被替换或丢弃时，实体相关的头必须一起清掉：留着上游的
/// Content-Length / Content-Encoding / Transfer-Encoding 会让客户端按错误的
/// 长度或编码解析新正文。运行时多数情况下会自行重算，但不应依赖这一点。
pub fn drop_entity_headers(headers: &Headers) -> Result<()> {
    headers.delete("Content-Length")?;
    headers.delete("Content-Encoding")?;
    headers.delete("Transfer-Encoding")?;
    Ok(())
}

/// -Report-Only 变体的字面量，避免循环内 format!
const HEADERS_TO_DELETE_REPORT_ONLY: [&str; 4] = [
    "Content-Security-Policy-Report-Only",
    "Permissions-Policy-Report-Only",
    "Cross-Origin-Embedder-Policy-Report-Only",
    "Cross-Origin-Resource-Policy-Report-Only",
];

/// 等价 listHeaderDel.forEach：delete(name) + delete(name + "-Report-Only")
pub fn strip_restrictive_headers(headers: &Headers) -> Result<()> {
    for (i, name) in HEADERS_TO_DELETE.iter().enumerate() {
        headers.delete(name)?;
        headers.delete(HEADERS_TO_DELETE_REPORT_ONLY[i])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn ctx() -> TranslationCtx<'static> {
        TranslationCtx::new(
            "https://edge.example.org/",
            "edge.example.org",
            "https://t.com",
            "t.com",
        )
    }

    /// 参考实现：无条件 4 次串行 replace
    fn apply_reference(value: &str) -> String {
        let c = ctx();
        let v = value.replace(&c.base_http, "http");
        let v = v.replace(c.base, &c.origin_slash);
        let v = v.replace(c.base_no_slash, c.origin);
        v.replace(c.host, c.actual_host)
    }

    #[test]
    fn header_translation_matches_reference() {
        let cases = [
            "https://edge.example.org/https://t.com/a",
            "https://edge.example.org/http://t.com/a",
            "edge.example.org/path",
            "https://edge.example.org",
            "plain value",
            "",
            "https://edge.example.org/https://edge.example.org/x",
        ];
        for c in cases {
            assert_eq!(ctx().apply(c), apply_reference(c), "case={c:?}");
        }
    }

    #[test]
    fn header_translation_borrows_when_no_pattern() {
        // 常见头（Accept、User-Agent、Content-Type…）一个模式都不含，
        // 必须零分配返回，否则每请求白白产生 4 个中间 String
        for v in ["gzip, br", "text/html; charset=utf-8", "Mozilla/5.0 (X11)", ""] {
            assert!(matches!(ctx().apply(v), Cow::Borrowed(_)), "value={v:?}");
        }
        assert!(matches!(
            ctx().apply("https://edge.example.org/"),
            Cow::Owned(_)
        ));
    }

    #[test]
    fn base_http_pattern_takes_priority_over_base() {
        // 顺序敏感用例：base+"http" 必须先于 base 命中
        assert_eq!(ctx().apply("https://edge.example.org/http://x"), "http://x");
    }

    #[test]
    fn cookie_filter_drops_internal_and_empty() {
        let internal = ["__LAST_VISITED_SITE__", "__ACCESS_KEY__"];
        let got = filter_internal_cookies(
            "a=1; __ACCESS_KEY__=x; b=2; __LAST_VISITED_SITE__=http://t.com; ",
            &internal,
        );
        assert_eq!(got, "a=1; b=2");
    }

    #[test]
    fn cookie_filter_keeps_similar_prefix_but_not_exact_name() {
        let internal = ["__ACCESS_KEY__"];
        // 前缀相同但非同名（缺 '='）应保留
        assert_eq!(filter_internal_cookies("__ACCESS_KEY__X=1", &internal), "__ACCESS_KEY__X=1");
    }

    #[test]
    fn cookie_value_requires_exact_name() {
        // 回归：此前用 find("name=")，"x__LAST_VISITED_SITE__=" 会被误命中
        let jar = "x__LAST_VISITED_SITE__=bad; __LAST_VISITED_SITE__=https%3A%2F%2Ft.com; a=1";
        assert_eq!(
            cookie_value("__LAST_VISITED_SITE__", jar),
            Some("https%3A%2F%2Ft.com")
        );
        assert_eq!(cookie_value("__ACCESS_KEY__", jar), None);
        assert_eq!(cookie_value("a", jar), Some("1"));
        // 无值或畸形不影响后续项
        assert_eq!(cookie_value("n", "n; a=2"), None);
        assert_eq!(cookie_value("a", "n; a=2"), Some("2"));
    }

    #[test]
    fn set_cookie_path_and_domain_are_rewritten() {
        let got = rewrite_set_cookie("a=1; Path=/; Domain=x.com", &u("https://t.com/p"), "edge.example.org");
        assert_eq!(got, "a=1; Path=/https://t.com/; domain=edge.example.org");
    }

    #[test]
    fn set_cookie_appends_when_attributes_missing() {
        // 等价 JS new URL("undefined", base) === base + "/undefined"
        let got = rewrite_set_cookie("a=1", &u("https://t.com/p"), "edge.example.org");
        assert_eq!(got, "a=1; Path=/https://t.com/undefined; domain=edge.example.org");
    }

    #[test]
    fn set_cookie_is_case_insensitive_on_attribute_names() {
        // Path=/old 经 new URL 解析后保留 /old 段
        let got = rewrite_set_cookie("a=1; PATH=/old; DOMAIN=old.com", &u("https://t.com/p"), "edge");
        assert_eq!(got, "a=1; Path=/https://t.com/old; domain=edge");
    }

    #[test]
    fn escaped_html_is_not_executable_markup() {
        let got = escape_html("<script>alert('x')</script> & \"q\"");
        assert_eq!(
            got,
            "&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;q&quot;"
        );
        // 普通 URL 文本保持可读，仅转义必要字符
        assert_eq!(escape_html("https://a.com/p?q=1&r=2"), "https://a.com/p?q=1&amp;r=2");
    }

    #[test]
    fn header_prefix_compare_is_ascii_case_insensitive() {
        assert!(starts_with_ignore_ascii_case("Path=/x", "path="));
        assert!(!starts_with_ignore_ascii_case("Pat", "path="));
    }

    #[test]
    fn v2ex_host_match_is_exact_or_subdomain() {
        assert!(is_v2ex_host("v2ex.com"));
        assert!(is_v2ex_host("www.v2ex.com"));
        assert!(is_v2ex_host("V2EX.COM"));
        assert!(!is_v2ex_host("notv2ex.com"));
        assert!(!is_v2ex_host("v2ex.com.evil.net"));
        assert!(!is_v2ex_host(""));
    }
}
