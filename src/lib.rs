mod constants;
mod content;
mod headers;
mod urlkit;

use constants::*;
use urlkit::*;
use wasm_bindgen::JsValue;
use worker::js_sys;
use worker::web_sys;
use worker::*;

/// 请求体允许读入内存改写的最大体积。未知长度（chunked）或超限时直接转发原始流，
/// 避免大上传出现「原始字节 + JS 堆副本」两份峰值。
const MAX_REWRITE_BODY: usize = 1024 * 1024;
/// 响应缺少 Content-Type 时，允许读入嗅探的最大体积。
const MAX_SNIFF_BODY: usize = 1024 * 1024;
/// 文本类响应允许读入并改写的上限（独立于 MAX_INJECT_BYTES）。
/// 声明的 Content-Length 超过该值直接透传，避免把超大文本整份读入 wasm 内存；
/// 长度未知时仍按常规读入（不牺牲 chunked HTML 的注入），但读完后超过该值也原样返回、
/// 不再解码/改写，防止声明缺失或失实导致后续处理无界。
const MAX_TEXT_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// 统一错误上报：`[阶段] 信息`，便于在 Workers 日志里直接定位环节。
pub(crate) fn log_error(stage: &str, msg: &str) {
    web_sys::console::error_1(&JsValue::from_str(&format!("[{}] {}", stage, msg)));
}

fn html_response(body: &str) -> Result<Response> {
    html_response_bytes(body.as_bytes().to_vec())
}

fn html_response_bytes(body: Vec<u8>) -> Result<Response> {
    Ok(Response::builder()
        .with_header("Content-Type", "text/html; charset=utf-8")?
        .fixed(body))
}

/// 纯文本错误响应：带明确状态码与原因，不再让异常统一退化成 500 空响应。
fn error_page(status: u16, msg: &str) -> Result<Response> {
    Ok(Response::builder()
        .with_status(status)
        .with_header("Content-Type", "text/plain; charset=utf-8")?
        .fixed(msg.as_bytes().to_vec()))
}

/// 重建响应时的正文来源
enum Payload {
    Empty,
    Text(String),
    Stream(web_sys::ReadableStream),
}

/// 以构造器重建响应：复制 status/statusText/headers，正文可换可复用。
/// fetch 得到的 Response 头部带 immutable guard，直接 set 会抛
/// `TypeError: Can't modify immutable headers` —— 新建对象才能拿到可写头部。
///
/// 接收 `web_sys::Response` 而不是 `&Response`：正文一旦被 `bytes()` 消费，
/// Rust 侧包装体就不可再借用，但底层 JS 对象仍在，模板要提前取出来。
fn rebuild_sys(sys: &web_sys::Response, payload: Payload) -> Result<Response> {
    let init = web_sys::ResponseInit::new();
    init.set_status(sys.status());
    init.set_status_text(&sys.status_text());
    init.set_headers(&sys.headers());
    let new_sys = match payload {
        Payload::Empty => web_sys::Response::new_with_opt_str_and_init(None, &init),
        Payload::Text(ref s) => {
            web_sys::Response::new_with_opt_str_and_init(Some(s.as_str()), &init)
        }
        Payload::Stream(ref st) => {
            web_sys::Response::new_with_opt_readable_stream_and_init(Some(st), &init)
        }
    }
    .map_err(|e| Error::JsError(format!("{:?}", e)))?;
    Ok(Response::from(new_sys))
}

fn rebuild(template: &Response, payload: Payload) -> Result<Response> {
    let sys: web_sys::Response = template.into();
    rebuild_sys(&sys, payload)
}

/// 透传响应：body 复用同一 ReadableStream，不缓冲、不拷贝。
fn passthrough(response: Response) -> Result<Response> {
    match response.body() {
        // body() 返回借用，流句柄克隆一次即可（同一底层 JS 流，不产生新数据）
        ResponseBody::Stream(s) => {
            let stream = s.clone();
            rebuild(&response, Payload::Stream(stream))
        }
        _ => rebuild(&response, Payload::Empty),
    }
}

/// 用已读入的字节重建响应（正文未改变，实体头保持原样）。
fn response_bytes(status: u16, hdrs: Headers, bytes: Vec<u8>) -> Result<Response> {
    Ok(Response::builder()
        .with_status(status)
        .with_headers(hdrs)
        .fixed(bytes))
}

/// 跳转响应收尾：与主流程第 12/13 步保持一致，并可强制不缓存。
///
/// `no_store` 对「转发上游 3xx」是必需的：Location 常指向带时效签名的地址
/// （GitHub release 的签名只有 1 小时），而上游 302 自带 `max-age=14400`。
/// 客户端一旦缓存这条跳转，签名过期后重试就会直接跳到失效链接，表现为
/// 「刚才能下、过一会儿 403、清缓存又好了」。
///
/// 自己生成的 301（补协议、URL 规范化）是确定性的，保持可缓存。
fn finish_redirect(
    mut res: Response,
    target: &str,
    cookie_base: Option<&Url>,
    rt: &Runtime,
    no_store: bool,
) -> Result<Response> {
    let status = res.status_code();
    let h = res.headers_mut();
    // 正文丢弃后实体头不再成立，必须清掉，否则客户端会按旧长度等一个不存在的 body
    headers::drop_entity_headers(h)?;
    if let Some(actual) = cookie_base {
        headers::rewrite_cookie_header(h, false, status, actual, &rt.service_host)?;
    }
    h.set("Location", target)?;
    if no_store {
        h.set("Cache-Control", "no-store")?;
    }
    // 与主路径对齐：3xx 同样不该把上游的 CSP / X-Frame-Options 透给客户端
    h.set("Access-Control-Allow-Origin", "*")?;
    h.set("X-Frame-Options", "ALLOWALL")?;
    headers::strip_restrictive_headers(h)?;
    Ok(res)
}

/// 跳转响应，等价 buildRedirect
fn build_redirect(
    target: &str,
    original: Option<&Response>,
    actual: &Url,
    rt: &Runtime,
) -> Result<Response> {
    match original {
        Some(orig) => {
            let res = rebuild(orig, Payload::Empty)?;
            finish_redirect(res, target, Some(actual), rt, true)
        }
        None => {
            // 先解析再构造：拒绝非法 Location，且不依赖 redirect_with_status 的头部可变性
            let u = Url::parse(target).map_err(|e| Error::RustError(e.to_string()))?;
            let res = Response::builder()
                .with_status(301)
                .with_header("Location", u.as_str())?
                .empty();
            finish_redirect(res, u.as_str(), None, rt, false)
        }
    }
}

/// 统一「拼接 serviceBaseUrl + 目标 → 解析 → 301」三步
fn redirect_to(target: String, request_url: &Url, rt: &Runtime) -> Result<Response> {
    let u = Url::parse(&target).map_err(|e| Error::RustError(e.to_string()))?;
    build_redirect(u.as_str(), None, request_url, rt)
}

/// 目标地址不合法时的兜底：优先跳回上次访问的站点，否则给出诊断页。
/// Cookie 只在这个分支读取，正常路径不再无谓地取整条 Cookie 头。
fn invalid_target_response(
    request: &Request,
    rt: &Runtime,
    request_url: &Url,
    actual_str: &str,
) -> Result<Response> {
    let jar = request.headers().get("Cookie")?.unwrap_or_default();
    let last_visit = if jar.is_empty() {
        String::new()
    } else {
        headers::read_cookie(LAST_VISITED_SITE_COOKIE, &jar)
    };
    if !last_visit.is_empty() {
        return redirect_to(
            format!("{}{}/{}", rt.service_base_url, last_visit, actual_str),
            request_url,
            rt,
        );
    }
    let msg = format!(
        "Something is wrong while trying to get your cookie: <br> siteCookie: {}<br>lastSite: {}",
        headers::escape_html(&jar),
        headers::escape_html(&last_visit)
    );
    html_response_bytes(msg.into_bytes())
}

/// 请求体已读入后的字节级改写：先探测再按需替换，不解码为字符串。
fn rewrite_body_bytes(bytes: Vec<u8>, rt: &Runtime, actual: &Url, actual_str: &str) -> Vec<u8> {
    let actual_host = host_port(actual);
    let base_hit = memchr::memmem::find(&bytes, rt.service_base_url.as_bytes()).is_some();
    let host_hit = memchr::memmem::find(&bytes, rt.service_host.as_bytes()).is_some();
    if base_hit {
        let v = content::replace_all_bytes(&bytes, rt.service_base_url.as_bytes(), actual_str.as_bytes());
        if host_hit {
            content::replace_all_bytes(&v, rt.service_host.as_bytes(), actual_host.as_bytes())
        } else {
            v
        }
    } else if host_hit {
        content::replace_all_bytes(&bytes, rt.service_host.as_bytes(), actual_host.as_bytes())
    } else {
        bytes
    }
}

/// 上游请求体：要么是已改写的字节，要么是原始流（大体积/未知长度时）
enum RequestBody {
    None,
    Bytes(Vec<u8>),
    Stream(web_sys::ReadableStream),
}

#[event(fetch)]
pub async fn main(request: Request, _env: Env, _ctx: Context) -> Result<Response> {
    // 入口只解析一次 URL，后续阶段复用，避免重复解析与跨边界调用
    let url = match request.url() {
        Ok(u) => u,
        Err(e) => {
            log_error("entry", &format!("request.url() failed: {:?}", e));
            return error_page(400, "bad request url");
        }
    };
    // 等价 JS url.host（含非默认端口）：host_str() 会丢掉端口
    let host = host_port(&url);
    let rt = Runtime {
        service_base_url: format!("{}://{}/", url.scheme(), host),
        service_host: host,
    };
    route_request(request, &rt, url).await
}

async fn route_request(mut request: Request, rt: &Runtime, request_url: Url) -> Result<Response> {
    // 1) Bytespider 拦截
    if request
        .headers()
        .get("User-Agent")?
        .unwrap_or_default()
        .contains("Bytespider")
    {
        return html_response("0");
    }

    // 2) 特殊路径：只看 path，避免为整条 URL 再分配一个字符串
    let path = request_url.path();
    if path.ends_with("favicon.ico") {
        return build_redirect(FAVICON_REDIRECT, None, &request_url, rt);
    }
    if path.ends_with("robots.txt") {
        return Ok(Response::builder()
            .with_header("Content-Type", "text/plain")?
            .fixed(ROBOTS_TXT.as_bytes().to_vec()));
    }

    // 3) 根路径 -> 首页
    let actual_str = actual_url_str(&request_url);
    if actual_str.is_empty() {
        return html_response(MAIN_PAGE);
    }

    // 4) 目标 URL 合法性校验。这里解析出的 Url 在后续步骤直接复用，
    //    不再对同一字符串做第二次解析。
    let Some(actual) = looks_like_valid_target(&actual_str) else {
        return invalid_target_response(&request, rt, &request_url, &actual_str);
    };

    // 5) 补齐 http(s) 前缀
    if !actual_str.starts_with("http") && !actual_str.contains("://") {
        return redirect_to(
            format!("{}https://{}", rt.service_base_url, actual_str),
            &request_url,
            rt,
        );
    }

    // 6) URL 规范化：href 不一致则跳转
    let actual_href = href(&actual);
    if actual_str != actual_href {
        return redirect_to(
            format!("{}{}", rt.service_base_url, actual_href),
            &request_url,
            rt,
        );
    }

    // 7) 请求头改写
    let changed_headers = headers::rewrite_request_headers(
        request.headers(),
        &rt.service_base_url,
        &rt.service_host,
        &actual,
    )?;

    // 8) 请求体准备：非 GET/HEAD 才涉及；小体积读入改写，大体积/未知长度直接流式转发
    let method = request.method();
    let is_bodyless = matches!(method, Method::Get | Method::Head);
    let mut body = RequestBody::None;
    if !is_bodyless {
        let declared = request
            .headers()
            .get("Content-Length")?
            .and_then(|v| v.trim().parse::<usize>().ok());
        if declared.map_or(true, |n| n > MAX_REWRITE_BODY) {
            // 长度未知或过大：不读入内存，原样转发流（峰值与正文大小无关）
            if let Some(stream) = request.inner().body() {
                body = RequestBody::Stream(stream);
            }
        } else {
            match request.bytes().await {
                Ok(bytes) => {
                    if !bytes.is_empty() {
                        body = RequestBody::Bytes(rewrite_body_bytes(bytes, rt, &actual, &actual_str));
                    }
                }
                Err(e) => {
                    // 读取失败绝不静默转发空 body：那会让客户端以为成功、上游收不到内容
                    log_error("request_body", &format!("read failed: {:?}", e));
                    return error_page(500, "request body read failed");
                }
            }
        }
    }

    // 9) 构造上游请求并 fetch（redirect: manual）
    let mut init = RequestInit::new();
    init.with_headers(changed_headers)
        .with_method(method)
        .with_redirect(RequestRedirect::Manual);
    match body {
        RequestBody::Bytes(b) => {
            init.with_body(Some(js_sys::Uint8Array::from(b.as_slice()).into()));
        }
        RequestBody::Stream(s) => {
            init.with_body(Some(JsValue::from(s)));
        }
        RequestBody::None => {}
    }
    let modified = match Request::new_with_init(&actual_str, &init) {
        Ok(r) => r,
        Err(e) => {
            log_error("upstream_request", &format!("build failed: {:?}", e));
            return error_page(500, "build upstream request failed");
        }
    };
    let mut response = match Fetch::Request(modified).send().await {
        Ok(r) => r,
        Err(e) => {
            log_error("upstream", &format!("fetch failed: {:?}", e));
            return error_page(502, "upstream fetch failed");
        }
    };

    // 10) 3xx 重定向处理
    let status = response.status_code();
    if (300..400).contains(&status) {
        if let Some(loc) = response.headers().get("Location")? {
            return match resolve_location(&loc, &actual) {
                Some(resolved) => {
                    let target = format!("{}{}", rt.service_base_url, resolved);
                    build_redirect(&target, Some(&response), &actual, rt)
                }
                None => {
                    let msg = format!(
                        "{}{}<br>the redirect url:{};the url you are now at:{}",
                        REDIRECT_ERROR,
                        "<br>",
                        headers::escape_html(&loc),
                        headers::escape_html(&actual_str)
                    );
                    html_response_bytes(msg.into_bytes())
                }
            };
        }
    }

    // 11) 响应体处理
    let content_type = response.headers().get("Content-Type")?.unwrap_or_default();
    let has_body = !matches!(response.body(), ResponseBody::Empty);
    let mut is_html = false;

    let mut modified_response = if has_body && !content_type.is_empty() && content::is_text_content(&content_type) {
        let declared = response
            .headers()
            .get("Content-Length")?
            .and_then(|v| v.trim().parse::<usize>().ok());
        if declared.is_some_and(|n| n > MAX_TEXT_RESPONSE_BYTES) {
            // 声明长度已超限：流式透传，不读入内存
            passthrough(response)?
        } else {
            // 先取模板：bytes() 会消费 response，但底层 JS 对象仍可复用
            let tpl: web_sys::Response = (&response).into();
            let raw = match response.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    log_error("response_body", &format!("read failed: {:?}", e));
                    return error_page(502, "read upstream body failed");
                }
            };
            if raw.len() > MAX_TEXT_RESPONSE_BYTES {
                // 实际体积超限（长度缺失或声明不实）：不再解码/注入，按原字节返回
                let hdrs = Headers(tpl.headers()).clone();
                response_bytes(status, hdrs, raw)?
            } else {
                let p = content::process_text_body(raw, &content_type, &rt.service_base_url, &rt.service_host);
                is_html = p.is_html;
                let mut r = rebuild_sys(&tpl, Payload::Text(p.text))?;
                r.headers_mut()
                    .set("Content-Type", &content::force_utf8_charset(&content_type))?;
                headers::drop_entity_headers(r.headers_mut())?;
                r
            }
        }
    } else if has_body && content_type.is_empty() {
        // 没有媒体类型：限额读入嗅探，命中 HTML 才改写，否则原样返回已读字节。
        // 长度未知（chunked）一律按「可能超大」处理：嗅探一个不确定大小的响应，
        // 收益远低于把整个正文读进内存的风险（下载场景会直接 OOM）。
        let declared = response
            .headers()
            .get("Content-Length")?
            .and_then(|v| v.trim().parse::<usize>().ok());
        if declared.map_or(true, |n| n > MAX_SNIFF_BODY) {
            passthrough(response)?
        } else {
            let tpl: web_sys::Response = (&response).into();
            let raw = match response.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    log_error("response_body", &format!("read failed: {:?}", e));
                    return error_page(502, "read upstream body failed");
                }
            };
            if raw.len() <= MAX_SNIFF_BODY && content::sniff_is_html(&raw) {
                let p = content::process_text_body(
                    raw,
                    "text/html",
                    &rt.service_base_url,
                    &rt.service_host,
                );
                is_html = p.is_html;
                let mut r = rebuild_sys(&tpl, Payload::Text(p.text))?;
                r.headers_mut()
                    .set("Content-Type", "text/html; charset=utf-8")?;
                headers::drop_entity_headers(r.headers_mut())?;
                r
            } else {
                let hdrs = Headers(tpl.headers()).clone();
                response_bytes(status, hdrs, raw)?
            }
        }
    } else {
        passthrough(response)?
    };

    // 12) Cookie 头改写
    let final_status = modified_response.status_code();
    headers::rewrite_cookie_header(
        modified_response.headers_mut(),
        is_html,
        final_status,
        &actual,
        &rt.service_host,
    )?;

    // 13) 通用响应头
    modified_response
        .headers_mut()
        .set("Access-Control-Allow-Origin", "*")?;
    modified_response
        .headers_mut()
        .set("X-Frame-Options", "ALLOWALL")?;
    headers::strip_restrictive_headers(modified_response.headers_mut())?;

    Ok(modified_response)
}
