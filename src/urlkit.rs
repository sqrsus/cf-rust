// URL 解析与规范化：等价 JS 全局 URL 的行为。
use crate::constants::STR;
use std::borrow::Cow;
use url::Url;

/// 从请求 URL 中取 actualUrlStr，等价：
///   url.pathname.substring(url.pathname.indexOf("/") + 1) + url.search + url.hash
/// url crate 的 path() 已含前导 "/"，且 query()/fragment() 不含 ?/# 前缀。
pub fn actual_url_str(url: &Url) -> String {
    let path = url.path();
    let stripped = match path.find(STR) {
        Some(pos) => &path[pos + STR.len()..],
        None => path,
    };
    let query = url.query().unwrap_or("");
    let fragment = url.fragment().unwrap_or("");
    let mut out = String::with_capacity(stripped.len() + query.len() + fragment.len() + 2);
    out.push_str(stripped);
    if !query.is_empty() {
        out.push('?');
        out.push_str(query);
    }
    if !fragment.is_empty() {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// 等价 JS `new URL(test)` 的 host 合法性校验：host 必须含 "."，否则视为失败。
/// 若 test 不以 http 开头则前置 "https://"。
pub fn looks_like_valid_target(test: &str) -> Option<Url> {
    // 避免无谓的 String 拷贝：以 http 开头的常见路径走借用
    let candidate: Cow<'_, str> = if test.starts_with("http") {
        Cow::Borrowed(test)
    } else {
        Cow::Owned(format!("https://{}", test))
    };
    match Url::parse(&candidate) {
        Ok(u) => {
            // JS: u.host 含端口；判断 "." 即可，等价
            if u.host_str().map_or(false, |h| h.contains('.')) {
                Some(u)
            } else {
                None
            }
        }
        Err(_) => None,
    }
}

/// 等价 JS: new URL(response.headers.get("Location"), actualUrlStr).href
/// 直接复用入口与目标校验阶段已解析好的 base，避免同一 URL 再次解析。
pub fn resolve_location(location: &str, base: &Url) -> Option<String> {
    base.join(location).ok().map(|u| u.into())
}

/// 等价 JS URL.origin（scheme://host[:port]）
pub fn origin(u: &Url) -> String {
    u.origin().ascii_serialization()
}

/// 等价 JS URL.host（host[:port]）
pub fn host_port(u: &Url) -> String {
    match u.port() {
        Some(p) => format!("{}:{}", u.host_str().unwrap_or(""), p),
        None => u.host_str().unwrap_or("").to_string(),
    }
}

/// 等价 JS URL.href
pub fn href(u: &Url) -> String {
    u.as_str().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn actual_url_strips_leading_service_prefix() {
        // 代理路径形如 /https://target.com/p，应还原为 https://target.com/p
        assert_eq!(
            actual_url_str(&u("https://edge.example.org/https://target.com/p")),
            "https://target.com/p"
        );
        assert_eq!(
            actual_url_str(&u("https://edge.example.org/https://target.com/p?q=1#f")),
            "https://target.com/p?q=1#f"
        );
    }

    #[test]
    fn actual_url_root_is_empty() {
        assert_eq!(actual_url_str(&u("https://edge.example.org/")), "");
    }

    #[test]
    fn host_port_includes_non_default_port() {
        assert_eq!(host_port(&u("https://example.com:8443/x")), "example.com:8443");
        assert_eq!(host_port(&u("https://example.com/x")), "example.com");
    }

    #[test]
    fn origin_matches_js_semantics() {
        assert_eq!(origin(&u("https://a.com:8443/x?y#z")), "https://a.com:8443");
    }

    #[test]
    fn resolve_location_joins_relative_against_base() {
        assert_eq!(
            resolve_location("/a/b", &u("https://t.com/x/y")),
            Some("https://t.com/a/b".to_string())
        );
        assert_eq!(
            resolve_location("https://o.com/z", &u("https://t.com/x/y")),
            Some("https://o.com/z".to_string())
        );
    }

    #[test]
    fn valid_target_requires_dot_in_host() {
        assert!(looks_like_valid_target("example.com").is_some());
        assert!(looks_like_valid_target("https://example.com/a").is_some());
        // 无点主机名视为非法，等价 JS 侧 host 校验
        assert!(looks_like_valid_target("abc").is_none());
        assert!(looks_like_valid_target("").is_none());
    }
}
