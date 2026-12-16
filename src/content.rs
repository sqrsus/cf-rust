// 响应体处理：字符集探测/解码、HTML 注入、非 HTML 链接改写。
use crate::constants::{HTML_COV_FUNC_NAME, INJECT_HTML, INJECT_MAIN, REPLACE_URL_OBJ};
use std::borrow::Cow;
use std::sync::OnceLock;
use worker::web_sys;

/// 单次响应允许注入的最大正文体积。超过则放弃注入（正文仍按纯文本改写返回），
/// 避免 128 MiB 内存上限下把整页编码成 base64 导致 OOM —— 极端页面从 500 降为可用。
pub const MAX_INJECT_BYTES: usize = 8 * 1024 * 1024;

/// 探测 meta charset 时预览的字节数
const CHARSET_PROBE_BYTES: usize = 2048;

/// UTF-8 BOM 的字节序列。浏览器 `TextDecoder("utf-8")` 默认会剥掉一个前导 BOM，
/// 快路径必须保持同样的输出，否则注入载荷与响应正文会多出 U+FEFF。
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// 声明编码是否为 UTF-8（含常见简写 utf8）。只有明确声明为 UTF-8 时才走 Rust 侧快路径；
/// 字节恰好是合法 UTF-8 不能作为忽略 `charset=gbk` 等声明的理由。
fn is_utf8_label(label: &str) -> bool {
    label.eq_ignore_ascii_case("utf-8") || label.eq_ignore_ascii_case("utf8")
}

/// 按 `TextDecoder("utf-8")` 语义校验并剥离一个前导 BOM；非法 UTF-8 返回 None 由
/// TextDecoder 回退处理（替换字符行为以宿主实现为准）。
fn utf8_decoded_str(raw: &[u8]) -> Option<&str> {
    let body = raw.strip_prefix(UTF8_BOM).unwrap_or(raw);
    std::str::from_utf8(body).ok()
}

/// 等价 new TextDecoder(encoding).decode(rawBytes)，非法 encoding 回退 utf-8
fn decode_bytes(raw: &[u8], encoding: &str) -> String {
    // UTF-8 快路径：免去 wasm↔JS 往返与一次 JS 字符串编码；非法序列仍回退 TextDecoder
    if is_utf8_label(encoding) {
        if let Some(s) = utf8_decoded_str(raw) {
            return s.to_owned();
        }
    }
    let dec = web_sys::TextDecoder::new_with_label(encoding)
        .or_else(|_| web_sys::TextDecoder::new_with_label("utf-8"));
    match dec {
        Ok(d) => match d.decode_with_u8_array(raw) {
            Ok(s) => s,
            Err(e) => {
                crate::log_error(
                    "decode",
                    &format!("decode failed (encoding={}, bytes={}): {:?}", encoding, raw.len(), e),
                );
                String::from_utf8_lossy(raw).into_owned()
            }
        },
        Err(e) => {
            crate::log_error(
                "decode",
                &format!("TextDecoder init failed (encoding={}): {:?}", encoding, e),
            );
            String::from_utf8_lossy(raw).into_owned()
        }
    }
}

/// ASCII 大小写不敏感子串查找，`from` 为字节下标。needle 必须为 ASCII。
fn find_ascii_ci(haystack: &str, needle: &[u8], from: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    if needle.is_empty() || from > h.len() || h.len() - from < needle.len() {
        return None;
    }
    let last = h.len() - needle.len();
    let mut i = from;
    while i <= last {
        if h[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 跳过 `\s` 对应的 Unicode 空白（与 regex crate 的 Unicode `\s` 语义一致）。
fn skip_ws(s: &str, pos: usize) -> usize {
    let mut p = pos;
    for ch in s[pos..].chars() {
        if !ch.is_whitespace() {
            break;
        }
        p += ch.len_utf8();
    }
    p
}

/// 手写等价 `(?i)charset=([^\s;]+)`：返回 `(匹配起点, 捕获组终点)`。
/// 匹配串为 `s[起点..]` 中的 `charset=<值>`，捕获值区间为 `[起点 + 8, 终点)`。
fn find_charset_param(s: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(pos) = find_ascii_ci(s, b"charset=", from) {
        let value_start = pos + "charset=".len();
        let mut value_end = value_start;
        for (off, ch) in s[value_start..].char_indices() {
            if ch.is_whitespace() || ch == ';' {
                break;
            }
            value_end = value_start + off + ch.len_utf8();
        }
        if value_end > value_start {
            return Some((pos, value_end));
        }
        // 当前位置捕获组为空，按 regex 行为从下一个字节继续查找后续出现
        from = pos + 1;
    }
    None
}

/// 手写等价 `(?i)charset\s*=\s*["']?\s*([^\s"';>]+)`：返回捕获值区间。
fn find_meta_charset_value(s: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(pos) = find_ascii_ci(s, b"charset", from) {
        let mut p = skip_ws(s, pos + "charset".len());
        if s[p..].starts_with('=') {
            p = skip_ws(s, p + 1);
            if let Some(q) = s[p..].chars().next() {
                if q == '"' || q == '\'' {
                    p = skip_ws(s, p + q.len_utf8());
                }
            }
            let value_start = p;
            let mut value_end = value_start;
            for (off, ch) in s[value_start..].char_indices() {
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | ';' | '>') {
                    break;
                }
                value_end = value_start + off + ch.len_utf8();
            }
            if value_end > value_start {
                return Some((value_start, value_end));
            }
        }
        from = pos + 1;
    }
    None
}

/// 探测编码：charset= 优先；否则 text/html 时在前 2048 字节预览中找 meta charset。
/// 预览只为跑一次扫描，用 lossy 转换即可，不必建 TextDecoder（省一次 wasm↔JS 往返）。
fn detect_encoding(content_type: &str, raw: &[u8]) -> String {
    if let Some((start, end)) = find_charset_param(content_type) {
        return content_type[start + "charset=".len()..end].to_string();
    }
    if content_type.contains("text/html") {
        let preview = String::from_utf8_lossy(&raw[..raw.len().min(CHARSET_PROBE_BYTES)]);
        if let Some((start, end)) = find_meta_charset_value(&preview) {
            return preview[start..end].to_string();
        }
    }
    "utf-8".to_string()
}

/// 5 条 location 改写，按原顺序取首个命中。
/// 无命中时返回 `Cow::Borrowed` —— 纯 HTML 页面极少出现 location 引用，
/// 此前无条件复制整串，白白多出一份与正文等长的中间字符串。
fn location_pairs() -> &'static [(&'static str, String)] {
    static PAIRS: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();
    PAIRS.get_or_init(|| {
        vec![
            ("window.location", format!("window.{}", REPLACE_URL_OBJ)),
            ("document.location", format!("document.{}", REPLACE_URL_OBJ)),
            ("location.href", format!("{}.href", REPLACE_URL_OBJ)),
            ("location.replace(", format!("{}.replace(", REPLACE_URL_OBJ)),
            ("location.assign(", format!("{}.assign(", REPLACE_URL_OBJ)),
        ]
    })
}

/// 字节级实现：只匹配 ASCII 模式，UTF-8 页面的输出与字符串版逐字节一致，
/// 且无需先把正文解码/复制为 String。
fn replace_location_refs_bytes(bytes: &[u8]) -> Cow<'_, [u8]> {
    let pairs = location_pairs();
    let mut out: Vec<u8> = Vec::new();
    let mut started = false;
    let mut last = 0;
    let mut pos = 0;
    while let Some(off) = memchr::memchr3(b'w', b'd', b'l', &bytes[pos..]) {
        let i = pos + off;
        let mut hit: Option<(usize, &str)> = None;
        for (pat, rep) in pairs.iter() {
            if bytes[i..].starts_with(pat.as_bytes()) {
                hit = Some((pat.len(), rep.as_str()));
                break;
            }
        }
        match hit {
            Some((len, rep)) => {
                if !started {
                    // 首次命中才分配，并按正文长度预取，避免多次扩容
                    out = Vec::with_capacity(bytes.len());
                    started = true;
                }
                out.extend_from_slice(&bytes[last..i]);
                out.extend_from_slice(rep.as_bytes());
                pos = i + len;
                last = pos;
            }
            None => pos = i + 1,
        }
    }
    if !started {
        return Cow::Borrowed(bytes);
    }
    out.extend_from_slice(&bytes[last..]);
    Cow::Owned(out)
}

/// 字符串版本保留给非 UTF-8 解码后的路径与单测使用。
fn replace_location_refs(text: &str) -> Cow<'_, str> {
    match replace_location_refs_bytes(text.as_bytes()) {
        Cow::Borrowed(_) => Cow::Borrowed(text),
        Cow::Owned(bytes) => Cow::Owned(
            String::from_utf8(bytes).expect("location replacement only splices ASCII into UTF-8"),
        ),
    }
}

/// 标准 base64 编码（带 = 填充），直接追加到既有缓冲。
/// 字表只有 [A-Za-z0-9+/=]，不可能构造出 </script> 或引号，内嵌 <script> 安全。
const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64_into(input: &[u8], out: &mut String) {
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64_ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
}

/// 独立分配版本，仅供单测做对照；生产路径一律走 `encode_base64_into`。
#[cfg(test)]
pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    encode_base64_into(input, &mut out);
    out
}

/// 注入载荷的固定片段。拆成三段是为了让 base64 直接写进最终缓冲，
/// 省掉一个与载荷等长的中间 String（此前占比最大的一次冗余分配）。
const INJECT_PREFIX: &str = r#"
        <!DOCTYPE html>
        <script>

        (function () {

          "#;
const INJECT_MID: &str = r#"

          const originalBodyBase64Encoded = ""#;
const INJECT_SUFFIX: &str = r#"";

          const bytes = Uint8Array.from(atob(originalBodyBase64Encoded), (c) => c.charCodeAt(0));

          "#;

/// 构造 HTML 注入载荷，等价原 JS 的 inject 模板字符串。
/// 直接接收字节：UTF-8 页面无需先构造 String 再取回字节。
fn build_injection_bytes(body: &[u8]) -> String {
    let payload_len = body.len().div_ceil(3) * 4;
    let mut out = String::with_capacity(
        INJECT_PREFIX.len()
            + INJECT_MAIN.len()
            + INJECT_HTML.len()
            + INJECT_MID.len()
            + payload_len
            + INJECT_SUFFIX.len()
            + HTML_COV_FUNC_NAME.len()
            + 128,
    );
    out.push_str(INJECT_PREFIX);
    out.push_str(INJECT_MAIN);
    out.push_str("\n\n          ");
    out.push_str(INJECT_HTML);
    out.push_str(INJECT_MID);
    encode_base64_into(body, &mut out);
    out.push_str(INJECT_SUFFIX);
    out.push_str(HTML_COV_FUNC_NAME);
    out.push_str(
        r#"(new TextDecoder().decode(bytes));

        })();
          </script>
        "#,
    );
    out
}

/// 字节级全量替换：只在原始字节上匹配与拼接，不经过 UTF-8 解码，
/// 因此二进制载荷（压缩流、图片、protobuf 等）中未命中的字节保持逐字节不变。
pub fn replace_all_bytes(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() {
        return haystack.to_vec();
    }
    let finder = memchr::memmem::Finder::new(from);
    let mut out = Vec::with_capacity(haystack.len());
    let mut last = 0;
    while let Some(rel) = finder.find(&haystack[last..]) {
        let start = last + rel;
        out.extend_from_slice(&haystack[last..start]);
        out.extend_from_slice(to);
        last = start + from.len();
    }
    out.extend_from_slice(&haystack[last..]);
    out
}

/// 非 HTML 文本链接改写（含 w3.org 豁免）。无匹配时零拷贝返回。
///
/// 手写等价 `(https?://[^\s'"]+)` 的全局替换：从左侧起找不重叠匹配，贪婪消耗到
/// 空白或单双引号；`)`、`,`、`}` 等普通标点属于 URL 字符（与原正则一致）。
fn rewrite_text_links<'a>(text: &'a str, base: &str, host: &str) -> Cow<'a, str> {
    let _ = host; // 保留签名：正则只匹配 http(s)，不会走 host 分支
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = memchr::memchr(b'h', &bytes[i..]) else {
            break;
        };
        let start = i + rel;
        let scheme_len = if bytes[start..].starts_with(b"https://") {
            8
        } else if bytes[start..].starts_with(b"http://") {
            7
        } else {
            0
        };
        if scheme_len == 0 {
            i = start + 1;
            continue;
        }
        let body_start = start + scheme_len;
        let mut end = body_start;
        for (off, ch) in text[body_start..].char_indices() {
            if ch.is_whitespace() || ch == '\'' || ch == '"' {
                break;
            }
            end = body_start + off + ch.len_utf8();
        }
        if end == body_start {
            // `+` 要求至少一个字符；本起点不构成匹配，从下一字节继续找
            i = start + 1;
            continue;
        }
        let m = &text[start..end];
        if !(m.starts_with("http://www.w3.org/") || m.starts_with("https://www.w3.org/")) {
            let o = out.get_or_insert_with(|| String::with_capacity(text.len() + base.len()));
            o.push_str(&text[last..start]);
            o.push_str(base);
            o.push_str(m);
            last = end;
        }
        i = end;
    }
    match out {
        Some(mut o) => {
            o.push_str(&text[last..]);
            Cow::Owned(o)
        }
        None => Cow::Borrowed(text),
    }
}

/// 是否对正文做 HTML 注入。媒体类型为 text/html 即注入：HTML 解析器对
/// 缺少 <html> 根标签的文档同样会补全根元素，此前要求正文含 `<html` 会让
/// 这类页面（片段式产出、极简文档）完全拿不到链接改写。
fn should_inject_html(ct_lower: &str, body: &str) -> bool {
    ct_lower.contains("text/html") && !body.is_empty()
}

/// 注入还受体积上限约束：超限时降级为「只改写链接、不注入」而非整请求失败。
fn injection_enabled(is_html: bool, len: usize) -> bool {
    is_html && len > 0 && len <= MAX_INJECT_BYTES
}

/// 一次响应体处理的结果
pub struct ProcessedBody {
    pub text: String,
    pub is_html: bool,
}

/// 主处理函数。按值接收原始字节，解码后立即释放，使注入阶段的内存峰值
/// 只保留「解码文本 + 最终载荷」两份（此前为 5 份）。
pub fn process_text_body(raw: Vec<u8>, content_type: &str, base: &str, host: &str) -> ProcessedBody {
    // 媒体类型大小写不敏感：统一按小写比较，避免 Text/HTML 之类漏判
    let ct = content_type.to_ascii_lowercase();
    let encoding = detect_encoding(&ct, &raw);

    // UTF-8 快路径 + 注入路径字节级化：合法 UTF-8 的 HTML 页无需解码为 String，
    // 直接在原始字节上改写 location 引用并 base64 注入。
    // 语义对齐：TextDecoder("utf-8") 剥掉一个前导 BOM；随后原有逻辑再剥一个
    // U+FEFF 并以 BOM 开头输出，这里保持同样的双重 BOM 行为。
    if is_utf8_label(&encoding) {
        if let Some(decoded) = utf8_decoded_str(&raw) {
            let is_html = ct.contains("text/html") && !decoded.is_empty();
            if injection_enabled(is_html, decoded.len()) {
                let (has_bom, body) = match decoded.strip_prefix('\u{FEFF}') {
                    Some(rest) => (true, rest.as_bytes()),
                    None => (false, decoded.as_bytes()),
                };
                let payload: Cow<'_, [u8]> = if ct.contains("html") || ct.contains("javascript") {
                    replace_location_refs_bytes(body)
                } else {
                    Cow::Borrowed(body)
                };
                let inject = build_injection_bytes(payload.as_ref());
                let text = if has_bom {
                    let mut with_bom = String::with_capacity(inject.len() + 3);
                    with_bom.push('\u{FEFF}');
                    with_bom.push_str(&inject);
                    with_bom
                } else {
                    inject
                };
                return ProcessedBody { text, is_html: true };
            }
        }
    }

    let mut text = decode_bytes(&raw, &encoding);
    drop(raw);

    let is_html = should_inject_html(&ct, &text);

    if ct.contains("html") || ct.contains("javascript") {
        if let Cow::Owned(s) = replace_location_refs(&text) {
            text = s;
        }
    }

    if injection_enabled(is_html, text.len()) {
        // 非 UTF-8 页面（或回退路径）仍走字符串注入；BOM 用切片剥掉，避免 remove(0)
        let (has_bom, body) = match text.strip_prefix('\u{FEFF}') {
            Some(rest) => (true, rest),
            None => (false, text.as_str()),
        };
        let inject = build_injection_bytes(body.as_bytes());
        text = if has_bom {
            let mut with_bom = String::with_capacity(inject.len() + 3);
            with_bom.push('\u{FEFF}');
            with_bom.push_str(&inject);
            with_bom
        } else {
            inject
        };
    } else if is_html {
        crate::log_error(
            "inject",
            &format!("body {} B exceeds limit {} B, skipped", text.len(), MAX_INJECT_BYTES),
        );
        if let Cow::Owned(s) = rewrite_text_links(&text, base, host) {
            text = s;
        }
    } else if let Cow::Owned(s) = rewrite_text_links(&text, base, host) {
        text = s;
    }

    ProcessedBody { text, is_html }
}

/// 无 Content-Type 时按内容嗅探：DOCTYPE 或根元素出现在预览里才当作 HTML。
/// 部分后端不返回媒体类型，此前一律走透传 → 页面拿不到注入，链接全部失效。
pub fn sniff_is_html(raw: &[u8]) -> bool {
    let preview = &raw[..raw.len().min(1024)];
    let head = String::from_utf8_lossy(preview);
    let head = head.trim_start_matches('\u{FEFF}').trim_start();
    if head.len() >= 9 && head.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
        return true;
    }
    contains_html_root(head)
}

/// 等价 contentType.replace(/charset=([^\s;]+)/i, "charset=utf-8")
pub fn force_utf8_charset(content_type: &str) -> String {
    match find_charset_param(content_type) {
        Some((start, end)) => {
            let mut out = String::with_capacity(content_type.len() + "charset=utf-8".len());
            out.push_str(&content_type[..start]);
            out.push_str("charset=utf-8");
            out.push_str(&content_type[end..]);
            out
        }
        None => content_type.to_string(),
    }
}

/// ASCII 大小写不敏感的子串查找（needle 须为小写）。
/// HTTP 媒体类型按 RFC 2045 大小写不敏感，不能直接 contains。
fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// 大小写不敏感地查找根元素起始标签 `<html`。
fn contains_html_root(haystack: &str) -> bool {
    let b = haystack.as_bytes();
    let mut i = 0;
    while let Some(rel) = memchr::memchr(b'<', &b[i..]) {
        let p = i + rel;
        let rest = &b[p..];
        if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"<html") {
            return true;
        }
        i = p + 1;
    }
    false
}

pub fn is_text_content(content_type: &str) -> bool {
    ["text/", "application/json", "application/javascript"]
        .iter()
        .any(|x| contains_ascii_ci(content_type, x))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        // RFC 4648 §10 标准向量
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        // 非 ASCII 按原始 UTF-8 字节编码，与浏览器 atob 解码一致
        assert_eq!(encode_base64("中".as_bytes()), "5Lit");
        // 字表不含 < > " ' ，内嵌 <script> 不可能提前闭合
        let s = encode_base64(b"</script>'\"");
        assert!(!s.contains('<') && !s.contains('>') && !s.contains('"') && !s.contains('\''));
    }

    #[test]
    fn base64_append_keeps_existing_content() {
        let mut s = String::from("prefix:");
        encode_base64_into(b"foobar", &mut s);
        assert_eq!(s, "prefix:Zm9vYmFy");
    }

    /// 参考实现：原 5 次串行 replace，仅用于证明单次扫描等价
    fn location_refs_reference(text: &str) -> String {
        let mut s = text.to_string();
        s = s.replace("window.location", &format!("window.{}", REPLACE_URL_OBJ));
        s = s.replace("document.location", &format!("document.{}", REPLACE_URL_OBJ));
        s = s.replace("location.href", &format!("{}.href", REPLACE_URL_OBJ));
        s = s.replace("location.replace(", &format!("{}.replace(", REPLACE_URL_OBJ));
        s = s.replace("location.assign(", &format!("{}.assign(", REPLACE_URL_OBJ));
        s
    }

    #[test]
    fn location_refs_single_pass_matches_five_replaces() {
        let cases = [
            "window.location.href",
            "document.location.assign(x)",
            "location.replace(a)",
            "if (window.location == x) location.href = y",
            "abcwindow.locationdef",
            "window.location.href=location.href",
            "location.assign(location.href)",
            "window.location document.location location.href location.replace( location.assign(",
            "无匹配的中文文本",
            "",
            "w d l",
            "loc",
            "WINDOW.LOCATION",
            "window.locationwindow.location",
            "x</script><script>location.href</script>",
        ];
        for c in cases {
            assert_eq!(replace_location_refs(c), location_refs_reference(c), "case={c:?}");
        }
    }

    #[test]
    fn location_refs_borrow_when_nothing_matches() {
        // 无命中不得复制整串：大页面省一份与正文等长的中间字符串
        let big = "<div>".repeat(100_000);
        assert!(matches!(replace_location_refs(&big), Cow::Borrowed(_)));
        assert!(matches!(replace_location_refs("window.location"), Cow::Owned(_)));
    }

    #[test]
    fn text_links_are_prefixed_and_w3_exempt() {
        let out = rewrite_text_links(
            "a https://x.com/p b http://www.w3.org/ns c",
            "https://edge.example.org/",
            "edge.example.org",
        );
        assert_eq!(
            out,
            "a https://edge.example.org/https://x.com/p b http://www.w3.org/ns c"
        );
    }

    #[test]
    fn text_links_borrow_when_no_url() {
        assert!(matches!(rewrite_text_links("no link here", "b/", "h"), Cow::Borrowed(_)));
    }

    #[test]
    fn charset_is_forced_to_utf8() {
        assert_eq!(force_utf8_charset("text/html; charset=gbk"), "text/html; charset=utf-8");
        assert_eq!(force_utf8_charset("text/html"), "text/html");
    }

    #[test]
    fn text_content_detection_matches_keyword_list() {
        assert!(is_text_content("text/html; charset=utf-8"));
        assert!(is_text_content("application/json"));
        assert!(is_text_content("application/javascript"));
        assert!(!is_text_content("image/png"));
        assert!(!is_text_content(""));
    }

    #[test]
    fn mime_type_match_is_case_insensitive() {
        // HTTP 媒体类型按 RFC 2045 大小写不敏感
        assert!(is_text_content("TEXT/HTML; Charset=UTF-8"));
        assert!(is_text_content("Application/JSON"));
        assert!(is_text_content("application/JavaScript"));
        assert!(!is_text_content("IMAGE/PNG"));
    }

    #[test]
    fn html_root_detection_is_case_insensitive() {
        assert!(contains_html_root("<html><body>x</body></html>"));
        assert!(contains_html_root("<!DOCTYPE html>\n<HTML lang=\"zh\">"));
        assert!(contains_html_root("<Html>"));
        assert!(!contains_html_root("<body>no root tag</body>"));
        assert!(!contains_html_root(""));
    }

    #[test]
    fn uppercase_html_page_still_gets_injected() {
        // 回归：原实现 ct.contains("text/html") && bd.contains("<html") 均区分大小写，
        // 大写页面或 Text/HTML 响应会被判为非 HTML，从而不做注入。
        let raw = "<!DOCTYPE html>\n<HTML><head><title>t</title></head><body>hi</body></HTML>";
        assert!(!raw.contains("<html"), "样本中确实不存在小写 <html");
        assert!(should_inject_html(&"TEXT/HTML".to_ascii_lowercase(), raw));
        assert!(should_inject_html("text/html", raw));
        // 非 HTML 类型仍不注入
        assert!(!should_inject_html("application/json", raw));
    }

    #[test]
    fn fragment_html_without_root_tag_is_injected() {
        // 只有 text/html 才知道是文档；缺 <html> 的文档浏览器同样会补全根元素，
        // 因此这里必须注入，否则链接改写整体失效。
        let raw = "<div>fragment</div>";
        assert!(!raw.contains("<html"));
        assert!(should_inject_html("text/html", raw));
        // 空正文不注入（没有可编码的内容）
        assert!(!should_inject_html("text/html", ""));
    }

    #[test]
    fn injection_is_capped_by_size() {
        assert!(injection_enabled(true, 1024));
        assert!(!injection_enabled(true, 0));
        assert!(!injection_enabled(false, 1024));
        assert!(!injection_enabled(true, MAX_INJECT_BYTES + 1));
    }

    #[test]
    fn sniff_detects_html_without_content_type() {
        assert!(sniff_is_html(b"<!DOCTYPE html><html><body>x</body></html>"));
        assert!(sniff_is_html(b"  \n<HTML><body>x</body>"));
        assert!(sniff_is_html(b"\xef\xbb\xbf<!doctype html>"));
        assert!(!sniff_is_html(b"{\"json\":true}"));
        assert!(!sniff_is_html(&[0x1f, 0x8b, 0x08, 0x00]));
        assert!(!sniff_is_html(b""));
    }

    #[test]
    fn injected_scripts_are_not_double_escaped() {
        // 这两段在原 JS 版里是「外层模板字符串的源码」（`\/` 会被写成 `\\/`）。
        // include_str! 是原样拼接，若保留源码级转义，下发脚本中正则字面量的
        // `\\` 会把其后的 `/` 当作结束符，导致整个 <script> SyntaxError → 全页空白。
        //
        // 注意：rewriteTextAddresses 里的 `\\/` 是「嵌套模板字符串」所需，浏览器
        // 会再解一层，属正确写法；不能一刀切禁止双反斜杠。这里只锁定真正会出
        // 问题的那处：正则字面量中的 charset 匹配。
        assert!(
            !INJECT_HTML.contains(r"text\\/html"),
            "inject_html.js 的正则字面量残留源码级转义 text\\\\/html"
        );
        assert!(
            !INJECT_HTML.contains("\\`") && !INJECT_MAIN.contains("\\`"),
            "注入脚本残留源码级转义反引号"
        );

        let out = build_injection_bytes(
            r#"<html><head><meta name="Content-Type" content="text/html;charset=gbk"></head></html>"#
                .as_bytes(),
        );
        assert!(out.contains(r#"/content="text\/html;\s*charset=[^"]*"/"#));
    }

    #[test]
    fn injection_keeps_required_markers() {
        let out = build_injection_bytes(b"<html>x</html>");
        assert!(out.contains("<!DOCTYPE html>"));
        assert!(out.contains("parseAndInsertDoc"));
        assert!(out.contains("Uint8Array.from(atob("));
        // 原始 body 以 base64 内嵌，浏览器 atob 后可无损还原
        assert!(out.contains("\"PGh0bWw+eDwvaHRtbD4=\""));
        // 十进制数组方案已移除
        assert!(!out.contains("split(',')"));
    }

    #[test]
    fn injection_writes_payload_directly_into_output() {
        // 载荷直接写进最终缓冲：base64 串只应出现一次，且结构完整
        let body = "<html><body>x</body></html>";
        let out = build_injection_bytes(body.as_bytes());
        let b64 = encode_base64(body.as_bytes());
        assert_eq!(out.matches(&b64).count(), 1);
        assert!(out.starts_with("\n        <!DOCTYPE html>\n        <script>"));
        assert!(out.contains("const originalBodyBase64Encoded = \""));
        assert!(out.trim_end().ends_with("</script>"));
    }

    #[test]
    fn base64_payload_roundtrips_to_original_bytes() {
        // 模拟浏览器端：atob → charCodeAt → Uint8Array，应还原原始 HTML 字节
        let src = "<html><body>中文 &amp; 符号</body></html>";
        let encoded = encode_base64(src.as_bytes());
        // 用纯 Rust 反解验证编码无损（与 atob 语义一致：每 4 字符 → 3 字节）
        let mut decoded = Vec::new();
        let raw = encoded.as_bytes();
        let mut i = 0;
        while i < raw.len() {
            let mut n = 0u32;
            let mut pad = 0;
            for k in 0..4 {
                let c = raw[i + k];
                let v = match c {
                    b'=' => {
                        pad += 1;
                        0
                    }
                    _ => B64_ALPHABET.iter().position(|&x| x == c).unwrap() as u32,
                };
                n = (n << 6) | v;
            }
            decoded.push((n >> 16) as u8);
            if pad < 2 {
                decoded.push((n >> 8) as u8);
            }
            if pad < 1 {
                decoded.push(n as u8);
            }
            i += 4;
        }
        assert_eq!(decoded, src.as_bytes().to_vec());
    }

    #[test]
    fn byte_replace_matches_string_replace_on_utf8() {
        // 文本场景下必须与 String::replace 逐字节一致（等价 JS replaceAll）
        let cases = [
            ("a https://edge.example.org/https://t.com/p b", "https://edge.example.org/"),
            ("https://edge.example.org/", "https://edge.example.org/"),
            ("nothing here", "https://edge.example.org/"),
            ("中文 https://edge.example.org/ 后缀", "https://edge.example.org/"),
            ("", "x"),
        ];
        for (src, from) in cases {
            assert_eq!(
                replace_all_bytes(src.as_bytes(), from.as_bytes(), b"https://t.com/p"),
                src.replace(from, "https://t.com/p").into_bytes()
            );
        }
    }

    #[test]
    fn byte_replace_preserves_non_utf8_payload() {
        // 二进制载荷：0xFF / 0x00 / 非法序列必须原样保留
        let mut src = vec![0xFF, 0x00, 0xFE];
        src.extend_from_slice(b"https://edge.example.org/x");
        src.extend_from_slice(&[0x80, 0x81]);
        let out = replace_all_bytes(&src, b"https://edge.example.org", b"https://t.com");
        let mut expect = vec![0xFF, 0x00, 0xFE];
        expect.extend_from_slice(b"https://t.com/x");
        expect.extend_from_slice(&[0x80, 0x81]);
        assert_eq!(out, expect);
        // 未被命中的字节序列不做任何改动
        let untouched = vec![0xFF, 0x00, 0xFE, 0x80];
        assert_eq!(
            replace_all_bytes(&untouched, b"https://edge.example.org", b"https://t.com"),
            untouched
        );
    }

    #[test]
    fn byte_replace_empty_pattern_is_identity() {
        assert_eq!(replace_all_bytes(b"abc", b"", b"x"), b"abc".to_vec());
    }

    #[test]
    fn utf8_fast_decode_strips_one_bom_and_rejects_invalid() {
        assert_eq!(decode_bytes(b"abc", "utf-8"), "abc");
        assert_eq!(decode_bytes("中文".as_bytes(), "UTF-8"), "中文");
        assert_eq!(decode_bytes(b"\xEF\xBB\xBFabc", "utf-8"), "abc");
        // 只剥一个 BOM，与 TextDecoder 一致
        assert_eq!(decode_bytes(b"\xEF\xBB\xBF\xEF\xBB\xBFabc", "utf-8"), "\u{FEFF}abc");
        // 非法 UTF-8 不走快路径（返回 None，交由 TextDecoder 回退）
        assert!(utf8_decoded_str(&[0xFF, 0xFE]).is_none());
        assert!(!is_utf8_label("gbk"));
        assert!(is_utf8_label("utf8"));
    }

    #[test]
    fn location_refs_bytes_match_string_version_on_utf8() {
        let cases = [
            "window.location.href",
            "中文 window.location 后缀 document.location",
            "无匹配",
            "",
        ];
        for c in cases {
            assert_eq!(
                replace_location_refs_bytes(c.as_bytes()).as_ref(),
                replace_location_refs(c).as_bytes(),
                "case={c:?}"
            );
        }
    }

    #[test]
    fn utf8_html_injection_uses_body_bytes_and_rewrites_location() {
        let raw = b"<html><body>window.location.href='https://a'</body></html>";
        let p = process_text_body(
            raw.to_vec(),
            "text/html; charset=utf-8",
            "https://edge.example.org/",
            "edge.example.org",
        );
        assert!(p.is_html);
        let expected = b"<html><body>window.__location__shadow__.href='https://a'</body></html>";
        let marker = format!(
            "const originalBodyBase64Encoded = \"{}\";",
            encode_base64(expected)
        );
        assert!(p.text.contains(&marker));
        assert!(!p.text.starts_with('\u{FEFF}'));
    }

    #[test]
    fn utf8_bom_behavior_matches_text_decoder() {
        // 单个 BOM：TextDecoder 剥掉，注入载荷不含 BOM，输出也不带 BOM
        let mut raw = UTF8_BOM.to_vec();
        raw.extend_from_slice(b"<html>x</html>");
        let p = process_text_body(
            raw,
            "text/html; charset=utf-8",
            "https://edge.example.org/",
            "edge.example.org",
        );
        assert!(p.text.starts_with("\n        <!DOCTYPE html>"));
        assert!(p.text.contains(&format!(
            "const originalBodyBase64Encoded = \"{}\";",
            encode_base64(b"<html>x</html>")
        )));

        // 两个 BOM：第二个 U+FEFF 由注入前逻辑剥掉并作为输出前缀补回
        let mut raw2 = UTF8_BOM.to_vec();
        raw2.extend_from_slice(UTF8_BOM);
        raw2.extend_from_slice(b"<html>x</html>");
        let p2 = process_text_body(
            raw2,
            "text/html; charset=utf-8",
            "https://edge.example.org/",
            "edge.example.org",
        );
        assert!(p2.text.starts_with('\u{FEFF}'));
        assert!(p2.text["\u{FEFF}".len()..].starts_with("\n        <!DOCTYPE html>"));
        assert!(p2.text.contains(&format!(
            "const originalBodyBase64Encoded = \"{}\";",
            encode_base64(b"<html>x</html>")
        )));
    }

    #[test]
    fn utf8_plain_text_rewrites_links_without_decoding_detour() {
        let p = process_text_body(
            b"a https://x.com/p b".to_vec(),
            "text/plain; charset=utf-8",
            "https://edge.example.org/",
            "edge.example.org",
        );
        assert!(!p.is_html);
        assert_eq!(p.text, "a https://edge.example.org/https://x.com/p b");
    }

    #[test]
    fn charset_scanner_boundary_cases() {
        assert_eq!(
            force_utf8_charset("text/html; CHARSET=GBK; x=1"),
            "text/html; charset=utf-8; x=1"
        );
        // regex 的 [^\s;]+ 要求至少一个字符：charset=; 不构成匹配
        assert_eq!(force_utf8_charset("text/html; charset=; x"), "text/html; charset=; x");
        assert_eq!(force_utf8_charset("text/html; charset= "), "text/html; charset= ");
        // 只替换第一处
        assert_eq!(
            force_utf8_charset("charset=gbk; charset=big5"),
            "charset=utf-8; charset=big5"
        );
        // charset= 之前出现失败点后仍应找到后续有效声明
        assert_eq!(
            force_utf8_charset("charset=; charset=gbk"),
            "charset=; charset=utf-8"
        );
        assert_eq!(
            detect_encoding("text/html; charset=GBK", b"<meta charset=utf-8>"),
            "GBK"
        );
    }

    #[test]
    fn meta_charset_scanner_matches_documented_cases() {
        assert_eq!(detect_encoding("text/html", b"<meta CHARSET = \"GBK\">"), "GBK");
        assert_eq!(detect_encoding("text/html", b"<meta charset=;>"), "utf-8");
        // 无引号且含 >：捕获在 > 处终止
        assert_eq!(detect_encoding("text/html", b"<meta charset=gbk>"), "gbk");
        assert_eq!(detect_encoding("text/html", b"<meta charset='utf-8'>"), "utf-8");
        assert_eq!(detect_encoding("text/html", b"<meta charset = \"gbk\" >"), "gbk");
        // \s* 覆盖 Unicode 空白
        assert_eq!(detect_encoding("text/html", "<meta charset=\u{3000}gbk>".as_bytes()), "gbk");
        // 后续出现有效声明时仍能命中
        assert_eq!(
            detect_encoding("text/html", b"charset=; <meta charset=\"big5\">"),
            "big5"
        );
        // 没有合法值时保持默认
        assert_eq!(detect_encoding("text/html", b"<meta charset=>"), "utf-8");
        assert_eq!(detect_encoding("text/html", b"<meta charset=gbk"), "gbk");
    }

    #[test]
    fn text_link_scanner_boundary_cases() {
        let base = "https://edge.example.org/";
        // 文档要求的边界：URL 以 ) , } 结尾仍在匹配内；http:// 后紧跟引号不匹配
        assert_eq!(
            rewrite_text_links(
                "see https://a.com/x) and http://b.com/y,}",
                base,
                "edge.example.org"
            ),
            "see https://edge.example.org/https://a.com/x) and https://edge.example.org/http://b.com/y,}"
        );
        assert!(matches!(
            rewrite_text_links("http://\"x https://'y", base, "edge.example.org"),
            Cow::Borrowed(_)
        ));
        // Unicode 空白（与 regex \s 一致）终止匹配
        assert_eq!(
            rewrite_text_links("https://a.com/x\u{3000}tail", base, "edge.example.org"),
            "https://edge.example.org/https://a.com/x\u{3000}tail"
        );
        // 不可重叠：整个 URL 被吞掉一次，内部不再二次匹配
        assert_eq!(
            rewrite_text_links("http://http://x", base, "edge.example.org"),
            "https://edge.example.org/http://http://x"
        );
    }
}
