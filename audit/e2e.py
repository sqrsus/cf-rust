"""端到端验证：worker 转发 POST 请求体时的字节保真度。

前提：本脚本运行时 127.0.0.1:18080 有 echo 上游，127.0.0.1:8787 有 wrangler dev。
"""
import base64
import hashlib
import json
import re
import sys
import time
import urllib.request
import urllib.error

EDGE = "http://127.0.0.1:8787"
TARGET = "http://127.0.0.1:18080/echo"
ENTRY = EDGE + "/" + TARGET
LOG = "/tmp/up.log"


def wait_ready(timeout=180):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(EDGE + "/", timeout=3) as r:
                if r.status == 200:
                    return True
        except Exception:
            pass
        time.sleep(2)
    return False


def post(data: bytes, ctype: str):
    req = urllib.request.Request(
        ENTRY, data=data, method="POST", headers={"Content-Type": ctype}
    )
    with urllib.request.urlopen(req, timeout=20) as r:
        return r.status


def read_log():
    out = []
    try:
        with open(LOG) as f:
            for line in f:
                line = line.strip()
                if line:
                    out.append(json.loads(line))
    except FileNotFoundError:
        pass
    return out


def main():
    if not wait_ready():
        print("RESULT=FAIL reason=edge_not_ready")
        return 1

    # 1) 文本体：含入口基址，应被改写为目标地址
    text = "hello http://127.0.0.1:8787/X tail"
    st1 = post(text.encode(), "text/plain")

    # 2) 二进制体：含入口基址 + 非法 UTF-8 字节，应仅替换匹配段
    binary = b"\xff\x00" + b"http://127.0.0.1:8787/x" + b"\xfe\x80"
    st2 = post(binary, "application/octet-stream")

    # 3) 无匹配的二进制体：应逐字节原样转发
    untouched = bytes([0xFF, 0x00, 0xFE, 0x80, 0x01, 0x7F])
    st3 = post(untouched, "application/octet-stream")

    time.sleep(1)
    recs = read_log()
    print("status_codes=%s" % [st1, st2, st3])
    print("upstream_records=%d" % len(recs))

    ok = True

    # serviceBaseUrl 本身含尾斜杠，替换时该斜杠一并被消耗，故期望中不再补 "/"
    expect_text = ("hello " + TARGET + "X tail").encode()
    expect_bin = b"\xff\x00" + TARGET.encode() + b"x\xfe\x80"

    checks = [
        ("text_rewritten", 0, expect_text),
        ("binary_only_match_replaced", 1, expect_bin),
        ("binary_untouched", 2, untouched),
    ]
    for name, idx, expect in checks:
        if idx >= len(recs):
            print("%s=MISSING" % name)
            ok = False
            continue
        got_hex = recs[idx]["hex"]
        exp_hex = expect.hex()
        same = got_hex == exp_hex
        print(
            "%s=%s len_got=%d len_exp=%d"
            % (name, "OK" if same else "MISMATCH", recs[idx]["len"], len(expect))
        )
        if not same:
            print("  got=%s" % got_hex)
            print("  exp=%s" % exp_hex)
            ok = False

    # 4) HTML 注入回归：注入标记、Cookie 改写、Content-Type 强制 utf-8
    try:
        req = urllib.request.Request(EDGE + "/" + "http://127.0.0.1:18080/htmlpage")
        with urllib.request.urlopen(req, timeout=20) as r:
            html = r.read()
            ctype = r.headers.get("Content-Type", "")
            cookies = r.headers.get_all("Set-Cookie") or []
        joined = " ".join(cookies)
        inj_ok = (
            b"parseAndInsertDoc" in html
            and b"__location__shadow__" in html
            and b"<!DOCTYPE html>" in html
            and "charset=utf-8" in ctype.lower()
            and "__LAST_VISITED_SITE__" in joined
        )
        print(
            "html_injection=%s len=%d ctype=%s"
            % ("OK" if inj_ok else "MISMATCH", len(html), ctype)
        )
        if not inj_ok:
            print("  cookie=%s" % joined)
            ok = False
    except Exception as e:
        print("html_injection=ERROR %s" % e)
        ok = False

    # 5) base64 载荷可还原原始字节（等价浏览器 atob + Uint8Array）
    try:
        with urllib.request.urlopen("http://127.0.0.1:18080/htmlpage", timeout=10) as r:
            orig = r.read()
        m = re.search(rb'const originalBodyBase64Encoded = "([A-Za-z0-9+/=]*)";', html)
        if not m:
            print("base64_payload=MISSING")
            ok = False
        else:
            payload = m.group(1)
            dec = base64.b64decode(payload)
            same = dec == orig
            ratio = len(payload) / max(1, len(orig))
            print(
                "base64_payload=%s payload=%d orig=%d expansion=%.2fx"
                % ("OK" if same else "MISMATCH", len(payload), len(orig), ratio)
            )
            if not same:
                print("  dec=%r" % dec[:120])
                print("  org=%r" % orig[:120])
                ok = False
    except Exception as e:
        print("base64_payload=ERROR %s" % e)
        ok = False

    # 6) 下发脚本必须通过 JS 语法检查：注入脚本一旦 SyntaxError，页面整页空白
    try:
        import os
        import shutil
        import subprocess

        i = html.find(b"<script>")
        j = html.find(b"</script>", i)
        js = html[i + len(b"<script>"):j]
        path = "/tmp/e2e_injected.js"
        with open(path, "wb") as f:
            f.write(js)
        node = shutil.which("node") or os.path.expanduser(
            "~/.nvm/versions/node/v26.13.1/bin/node"
        )
        r = subprocess.run([node, "--check", path], capture_output=True, text=True)
        syn_ok = r.returncode == 0
        print(
            "injected_js_syntax=%s bytes=%d"
            % ("OK" if syn_ok else "MISMATCH", len(js))
        )
        if not syn_ok:
            for line in (r.stderr or "").strip().splitlines()[:3]:
                print("  stderr=%s" % line)
            ok = False
    except Exception as e:
        print("injected_js_syntax=ERROR %s" % e)
        ok = False

    # 7) 非文本响应透传（回归：头部不可变导致 500）
    #    fetch 的 Response 头部是 immutable guard，透传分支若直接改头会抛
    #    TypeError: Can't modify immutable headers —— 曾使所有二进制响应 500。
    try:
        req = urllib.request.Request(EDGE + "/" + "http://127.0.0.1:18080/binary")
        with urllib.request.urlopen(req, timeout=20) as r:
            st = r.status
            ctype = r.headers.get("Content-Type", "")
            acao = r.headers.get("Access-Control-Allow-Origin", "")
            body = r.read()
        expect = bytes(range(256)) * 4
        bin_ok = st == 200 and ctype == "application/octet-stream" and body == expect
        print(
            "binary_passthrough=%s status=%d ctype=%s acao=%s len=%d"
            % ("OK" if bin_ok else "MISMATCH", st, ctype, acao, len(body))
        )
        if not bin_ok:
            print("  expect_len=%d" % len(expect))
            ok = False
        # 头部仍应被成功改写（证明 guard 问题已解决）
        if acao != "*":
            print("  acao_missing=%r" % acao)
            ok = False
    except Exception as e:
        print("binary_passthrough=ERROR %s" % e)
        ok = False

    # 8) 大请求体：超过改写阈值（1 MiB）应原样流式转发，逐字节不变。
    #    契约：超阈值不做 URL 改写（否则整包进内存），入口基址会原样到达上游。
    big = b"Z" * (1024 * 1024 + 4096) + b" http://127.0.0.1:8787/x"
    st8 = post(big, "application/octet-stream")
    time.sleep(1)
    recs = read_log()
    big_rec = next((r for r in recs if r["len"] == len(big)), None)
    big_ok = big_rec is not None and big_rec["sha256"] == hashlib.sha256(big).hexdigest()
    print("large_body_streamed=%s len=%d status=%d" % ("OK" if big_ok else "MISMATCH", len(big), st8))
    if not big_ok:
        print("  got=%s" % (big_rec and (big_rec["len"], big_rec["sha256"]),))
        ok = False

    # 9) 无 Content-Type 的 HTML：按内容嗅探后仍注入
    try:
        with urllib.request.urlopen(EDGE + "/" + "http://127.0.0.1:18080/noct", timeout=20) as r:
            nb = r.read()
            nct = r.headers.get("Content-Type", "")
        noct_ok = b"parseAndInsertDoc" in nb and nct.lower().startswith("text/html")
        print("no_content_type_html=%s len=%d ctype=%r" % ("OK" if noct_ok else "MISMATCH", len(nb), nct))
        if not noct_ok:
            ok = False
    except Exception as e:
        print("no_content_type_html=ERROR %s" % e)
        ok = False

    # 10) 只有 text/html、没有 <html> 根标签的文档同样要注入
    try:
        with urllib.request.urlopen(EDGE + "/" + "http://127.0.0.1:18080/frag", timeout=20) as r:
            fb = r.read()
        frag_ok = b"parseAndInsertDoc" in fb
        print("fragment_html_injected=%s len=%d" % ("OK" if frag_ok else "MISMATCH", len(fb)))
        if not frag_ok:
            ok = False
    except Exception as e:
        print("fragment_html_injected=ERROR %s" % e)
        ok = False

    # 11) 上游不可达：必须是 502 + 可读原因，而不是统一 500
    try:
        urllib.request.urlopen(EDGE + "/" + "http://127.0.0.1:1/x", timeout=25)
        code = 200
    except urllib.error.HTTPError as e:
        code = e.code
    except Exception:
        code = -1
    print("upstream_failure_status=%d %s" % (code, "OK" if code == 502 else "MISMATCH"))
    if code != 502:
        ok = False

    # 12) 3xx 带正文：代理丢弃正文后不得残留实体头，Location 需被改写
    class _NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *a, **k):
            return None

    try:
        opener = urllib.request.build_opener(_NoRedirect)
        try:
            r = opener.open(EDGE + "/" + "http://127.0.0.1:18080/redir", timeout=20)
        except urllib.error.HTTPError as e:
            r = e
        rcode = getattr(r, "status", getattr(r, "code", 0))
        cl = r.headers.get("Content-Length")
        loc = r.headers.get("Location", "")
        cc = r.headers.get("Cache-Control", "")
        csp = r.headers.get("Content-Security-Policy")
        xfo = r.headers.get("X-Frame-Options", "")
        racao = r.headers.get("Access-Control-Allow-Origin", "")
        rbody = r.read()
        # 重定向指向带时效签名的地址时不得被缓存（上游 302 常带 max-age=14400，
        # 而 GitHub 签名有效期只有 1 小时）；同时必须与主路径一样清掉上游 CSP。
        redir_ok = (
            rcode == 302
            and rbody == b""
            and cl in (None, "0")
            and loc == EDGE + "/http://127.0.0.1:18080/echo"
            and "no-store" in cc.lower()
            and csp is None
            and xfo == "ALLOWALL"
            and racao == "*"
        )
        print(
            "redirect_with_body=%s status=%d content_length=%r body=%d cache_control=%r csp=%r xfo=%r acao=%r"
            % (
                "OK" if redir_ok else "MISMATCH",
                rcode,
                cl,
                len(rbody),
                cc,
                csp,
                xfo,
                racao,
            )
        )
        if not redir_ok:
            print("  location=%r" % loc)
            ok = False
    except Exception as e:
        print("redirect_with_body=ERROR %s" % e)
        ok = False

    # 13) chunked 且无 Content-Type 的大响应：必须完整透传，不能整包读入内存。
    #     回归点：此前长度未知被判为「可嗅探」，会把整个正文缓冲后才判断大小。
    try:
        req = urllib.request.Request(EDGE + "/" + "http://127.0.0.1:18080/chunky")
        with urllib.request.urlopen(req, timeout=60) as r:
            cst = r.status
            ccl = r.headers.get("Content-Length")
            cbody = r.read()
        expect_c = bytes(range(256)) * 16384
        chunky_ok = cst == 200 and cbody == expect_c
        # 走流式透传时上游是 chunked，代理不会补 content-length；
        # 若出现 4194304 说明走了「全量读入再 .fixed()」的缓冲路径。
        print(
            "chunked_no_ctype=%s status=%d len=%d expect=%d content_length=%r"
            % ("OK" if chunky_ok else "MISMATCH", cst, len(cbody), len(expect_c), ccl)
        )
        if not chunky_ok:
            ok = False
    except Exception as e:
        print("chunked_no_ctype=ERROR %s" % e)
        ok = False

    print("RESULT=%s" % ("PASS" if ok else "FAIL"))
    return 0 if ok else 1

if __name__ == "__main__":
    sys.exit(main())
