import http.server
import socketserver
import hashlib
import json

LOG = "/tmp/up.log"


class H(http.server.BaseHTTPRequestHandler):
    def _handle(self):
        n = int(self.headers.get("content-length") or 0)
        b = self.rfile.read(n) if n else b""
        rec = {
            "method": self.command,
            "path": self.path,
            "len": len(b),
            "sha256": hashlib.sha256(b).hexdigest(),
            "hex": b.hex() if len(b) <= 8192 else "",
        }
        with open(LOG, "a") as f:
            f.write(json.dumps(rec) + "\n")

        if "binary" in self.path:
            # 全字节取值域，覆盖 NUL 与非法 UTF-8：用于验证非文本响应的透传
            blob = bytes(range(256)) * 4
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(blob)))
            self.send_header("Content-Disposition", 'attachment; filename="t.bin"')
            self.end_headers()
            self.wfile.write(blob)
            return

        if "htmlpage" in self.path:
            page = b'<!DOCTYPE html><html><head><title>t</title></head><body><a href="https://x.com/p">a</a><img srcset="https://x.com/a.png 2x"></body></html>'
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.send_header("Set-Cookie", "sid=abc; Path=/; Domain=127.0.0.1")
            self.end_headers()
            self.wfile.write(page)
            return

        if "noct" in self.path:
            # 完全不带 Content-Type 的 HTML：代理应按内容嗅探后仍注入
            page = b'<!DOCTYPE html><html><body><a href="https://x.com/p">n</a></body></html>'
            self.send_response(200)
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)
            return

        if "frag" in self.path:
            # 有 text/html 但没有 <html> 根标签的文档
            page = b'<div id="x">frag only</div>'
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)
            return

        if "redir" in self.path:
            # 3xx 且带正文与 Content-Length：验证代理丢弃正文后不残留实体头。
            # 同时模拟 GitHub release 的 302：自带长缓存与一大串 CSP，
            # 代理必须把跳转改成不可缓存、并把 CSP 清掉。
            body = b"moved"
            self.send_response(302)
            self.send_header("Location", "/echo")
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "max-age=14400")
            self.send_header("Content-Security-Policy", "default-src 'none'; frame-ancestors 'none'")
            self.send_header("X-Frame-Options", "deny")
            self.end_headers()
            self.wfile.write(body)
            return

        if "chunky" in self.path:
            # chunked + 不带 Content-Type 的大响应：代理不得把整个正文读进内存
            self.protocol_version = "HTTP/1.1"
            blob = bytes(range(256)) * 16384  # 4 MiB
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for i in range(0, len(blob), 65536):
                part = blob[i:i + 65536]
                self.wfile.write(("%x\r\n" % len(part)).encode() + part + b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            return

        self.send_response(200)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.end_headers()
        self.wfile.write(b"ok")

    do_GET = _handle
    do_POST = _handle

    def log_message(self, *a):
        pass


socketserver.ThreadingTCPServer.allow_reuse_address = True
with socketserver.ThreadingTCPServer(("127.0.0.1", 18080), H) as srv:
    srv.serve_forever()
