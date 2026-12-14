"""Local screen debug UI. Serve only the debug page and the two reader assets."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FILES = {
    '/': ('text/html; charset=utf-8', ROOT / 'tools/grind_debug.html'),
    '/reader-worker.js': ('text/javascript', ROOT / 'web/grind/reader-worker.js'),
    '/reader.wasm': ('application/wasm', ROOT / 'web/grind/reader.wasm'),
}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        resource = FILES.get(self.path.split('?')[0])
        if not resource or self.headers.get('Host') != '127.0.0.1:39061':
            return self.send_error(404)
        mime, path = resource
        data = path.read_bytes()
        self.send_response(200)
        self.send_header('Content-Type', mime)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('X-Frame-Options', 'DENY')
        self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        self.wfile.write(data)


if __name__ == '__main__':
    ThreadingHTTPServer.allow_reuse_address = False
    ThreadingHTTPServer(('127.0.0.1', 39061), Handler).serve_forever()
