#!/usr/bin/env python3
"""cads-web 测试页 + 「十六 CAD 预览」插件本地模拟服务。

- 根目录 = crates/cads-web（test.html / demo/ / pkg/ 照旧）
- /shiliu-cad/dist/<f>   ← crates/cads-web/dist/ 平铺文件（插件 distDir 的路由形态）
- /shiliu-cad/file?src=  ← 图纸字节，支持插件契约的 `user:<文件名>` 前缀
- /shiliu-cad/view?src=&theme= ← 等价插件 view 页的最小接线页（暗/亮主题）
- /shiliu-cad/api/files  ← 最小版文件索引（给排障用）

只是本地验证用的模拟服务：不读 DSH 插件源码、不改用户 profile。
"""
import http.server
import json
import os
import socketserver
import sys
import urllib.parse

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DIST = os.path.join(ROOT, "dist")
# 测试图目录：只读地暴露成 /shiliu-cad/file?src=，验证「浏览器直接打开 DWG 原始字节」。
DWG_DIR = os.environ.get("CADS_WEB_DWG_DIR", os.path.expanduser("~/示例文件"))

VIEW_HTML = """<!doctype html>
<html lang="zh-CN" data-theme="__THEME__">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>十六 CAD 预览 · 本地视图</title>
<style>
  html,body{margin:0;padding:0;width:100%;height:100%;background:__BG__;overflow:hidden}
  #host{position:fixed;inset:0}
  #err{position:absolute;inset:0;display:none;align-items:center;justify-content:center;padding:24px;
       font:13px/1.7 ui-monospace,SFMono-Regular,Menlo,monospace;color:#ff7b72;
       background:__BG__;white-space:pre-wrap;z-index:9}
</style>
</head>
<body>
<div id="host"></div>
<div id="err"></div>
<script type="module">
// —— 与 DSH 插件 view 页等价的最小接线（参考实现） ——
const q = new URLSearchParams(location.search);
const src = q.get("src") || "builtin:0";
const theme = q.get("theme") === "dark" ? "dark" : "light";
globalThis.__shiliuCadTheme = theme;
document.documentElement.dataset.theme = theme;

const host = document.getElementById("host");
const errBox = document.getElementById("err");
function fail(err) {
  const msg = (err && (err.stack || err.message)) || String(err);
  errBox.style.display = "flex";
  errBox.textContent = "预览加载失败：\\n" + msg + "\\n\\n（本地模拟服务；核对 dist/ 与图纸文件名）";
  console.error(err);
}
window.addEventListener("unhandledrejection", (ev) => fail(ev.reason));

async function boot() {
  const base = new URL("/shiliu-cad/dist/", location.href);
  if (src.startsWith("user:")) {
    const res = await fetch("/shiliu-cad/file?src=" + encodeURIComponent(src), { cache: "no-store" });
    if (!res.ok) throw new Error("图纸读取失败 HTTP " + res.status + "：" + src);
    const data = new Uint8Array(await res.arrayBuffer());
    globalThis.__shiliuCadDWG = { name: src.slice(5), data };
  }
  const res = await fetch(new URL("nsgo.json", base), { cache: "no-store" });
  if (!res.ok) throw new Error("nsgo.json 读取失败 HTTP " + res.status);
  const config = await res.json();
  const { mount } = await import(new URL(config.loader, base).href);
  const api = await mount(host, base.href, { config, doc: null });
  globalThis.__shiliuCadApi = api;
  console.log("[view] mounted", config.version, config.kernel || "", config.loader, api.getCamera());
}
boot().catch(fail);
</script>
</body>
</html>
"""


class Handler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript",
        ".mjs": "text/javascript",
        ".html": "text/html; charset=utf-8",
        ".cads": "application/octet-stream",
        ".png": "image/png",
    }

    def __init__(self, *a, **kw):
        super().__init__(*a, directory=ROOT, **kw)

    # ---- 路由 ---------------------------------------------------------------

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path
        if path.startswith("/shiliu-cad/dist/"):
            self.serve_dist(path[len("/shiliu-cad/dist/"):])
            return
        if path == "/shiliu-cad/view":
            self.serve_view(urllib.parse.parse_qs(parsed.query))
            return
        if path == "/shiliu-cad/file":
            self.serve_file(urllib.parse.parse_qs(parsed.query))
            return
        if path == "/shiliu-cad/api/files":
            self.serve_api_files()
            return
        super().do_GET()

    def send_bytes(self, data, content_type):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def serve_dist(self, rel):
        """dist 契约：插件按平铺文件名逐条注册路由，这里一一对应。"""
        name = urllib.parse.unquote(rel)
        if not name or "/" in name or name.startswith(".") or name != os.path.basename(name):
            self.send_error(400, "bad dist path")
            return
        file_path = os.path.join(DIST, name)
        try:
            with open(file_path, "rb") as f:
                data = f.read()
        except OSError as error:
            self.send_error(404, f"dist 缺文件: {name} ({error})")
            return
        ctype = self.extensions_map.get(os.path.splitext(name)[1], "application/octet-stream")
        self.send_bytes(data, ctype)

    def serve_view(self, query):
        theme = "dark" if query.get("theme", [""])[0] == "dark" else "light"
        bg = "#0c0c0e" if theme == "dark" else "#fafaf8"
        html = VIEW_HTML.replace("__THEME__", theme).replace("__BG__", bg)
        self.send_bytes(html.encode("utf-8"), "text/html; charset=utf-8")

    def serve_file(self, query):
        raw = query.get("src", [""])[0]
        # 插件契约只认 user:<文件名>；兼容裸文件名，方便手工调试。
        name = raw[len("user:"):] if raw.startswith("user:") else raw
        if not name or name != os.path.basename(name) or name.startswith(".") or os.sep in name:
            self.send_error(400, "bad src")
            return
        candidates = [os.path.join(DWG_DIR, name), os.path.join(ROOT, "data", name)]
        for file_path in candidates:
            if os.path.isfile(file_path):
                with open(file_path, "rb") as f:
                    data = f.read()
                self.send_bytes(data, "application/octet-stream")
                return
        self.send_error(404, f"not found: {name}（查找目录 {DWG_DIR} / data/）")

    def serve_api_files(self):
        try:
            dwgs = sorted(f for f in os.listdir(DWG_DIR) if f.upper().endswith((".DWG", ".DXF")))
        except OSError:
            dwgs = []
        body = {
            "coreReady": os.path.isfile(os.path.join(DIST, "nsgo.json")),
            "coreDir": DIST,
            "dwgDir": DWG_DIR,
            "dwgs": dwgs,
        }
        data = json.dumps(body, ensure_ascii=False).encode("utf-8")
        self.send_bytes(data, "application/json; charset=utf-8")

    # ---- 响应头 -------------------------------------------------------------

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        self.send_header("Access-Control-Allow-Origin", "*")
        super().end_headers()

    def log_message(self, fmt, *args):
        sys.stderr.write("%s\n" % (fmt % args))


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8099
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    with socketserver.ThreadingTCPServer(("127.0.0.1", port), Handler) as srv:
        print(f"cads-web: http://127.0.0.1:{port}/test.html  (root={ROOT})", flush=True)
        print(f"plugin view: http://127.0.0.1:{port}/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark", flush=True)
        print(f"dist: {DIST}", flush=True)
        srv.serve_forever()


if __name__ == "__main__":
    main()
