#!/usr/bin/env python3
"""Ersatz für `vllm serve` zum Testen von Agent und Proxy ohne GPU.

Verhält sich nach außen wie vLLM: lauscht erst nach der Ladezeit, bietet /health,
/v1/models, /v1/chat/completions und /v1/completions (mit Streaming und usage) und
startet wie vLLM einen Kindprozess, der beim Stoppen mit beendet werden muss.

    python3 -I tools/fake_vllm.py --model qwen2.5-0.5b --port 8101 --startup-secs 4
"""

import argparse
import json
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

WORDS = "Dies ist eine Antwort der simulierten vLLM-Instanz".split()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--startup-secs", type=float, default=3)
    parser.add_argument("--fail", action="store_true", help="Start mit Fehler abbrechen")
    args = parser.parse_args()

    print(f"INFO Lade Modell {args.model} ...", flush=True)
    # Wie der EngineCore-Prozess von vLLM
    subprocess.Popen(["sleep", "86400"])
    time.sleep(args.startup_secs)
    if args.fail:
        print("ERROR torch.OutOfMemoryError: CUDA out of memory (simuliert)", flush=True)
        sys.exit(1)

    model = args.model

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *a):
            print("INFO", fmt % a, flush=True)

        def send_json(self, status, obj):
            body = json.dumps(obj).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path == "/health":
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()
            elif self.path == "/v1/models":
                self.send_json(200, {"object": "list", "data": [{"id": model, "object": "model", "owned_by": "vllm"}]})
            else:
                self.send_json(404, {"detail": "Not Found"})

        def do_POST(self):
            length = int(self.headers.get("Content-Length", 0))
            req = json.loads(self.rfile.read(length) or b"{}")
            if self.path not in ("/v1/chat/completions", "/v1/completions"):
                return self.send_json(404, {"detail": "Not Found"})
            if req.get("model") != model:
                return self.send_json(404, {"error": {"message": f"The model `{req.get('model')}` does not exist.", "code": 404}})
            chat = self.path == "/v1/chat/completions"
            n = int(req.get("max_tokens") or 8)
            words = [WORDS[i % len(WORDS)] + " " for i in range(n)]
            prompt_tokens = len(json.dumps(req.get("messages") or req.get("prompt"))) // 4
            usage = {"prompt_tokens": prompt_tokens, "completion_tokens": n, "total_tokens": prompt_tokens + n}
            base = {"id": "cmpl-fake", "created": int(time.time()), "model": model}

            if not req.get("stream"):
                text = "".join(words)
                choice = {"index": 0, "finish_reason": "length"}
                choice.update({"message": {"role": "assistant", "content": text}} if chat else {"text": text})
                obj = dict(base, object="chat.completion" if chat else "text_completion", choices=[choice], usage=usage)
                return self.send_json(200, obj)

            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            def chunk(obj):
                data = f"data: {obj if isinstance(obj, str) else json.dumps(obj)}\n\n".encode()
                self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
                self.wfile.flush()

            kind = "chat.completion.chunk" if chat else "text_completion"
            for w in words:
                choice = {"index": 0, "delta": {"content": w}} if chat else {"index": 0, "text": w}
                chunk(dict(base, object=kind, choices=[choice]))
                time.sleep(0.05)
            if (req.get("stream_options") or {}).get("include_usage"):
                chunk(dict(base, object=kind, choices=[], usage=usage))
            chunk("[DONE]")
            self.wfile.write(b"0\r\n\r\n")

    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"INFO Application startup complete. Port {args.port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
