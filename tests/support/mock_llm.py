#!/usr/bin/env python3
"""Tiny OpenAI-compatible model server for end-to-end tests of Gumshoe + Hermes.

Used by CI (.github/workflows/ci.yml, job "stack") in place of a real model,
so the full chain Gumshoe -> Hermes API -> model -> Hermes MCP client ->
Gumshoe /mcp runs with the real Hermes containers.

Behaviour:
  * If the request offers a tool named like *gumshoe*web_search* and no tool
    result is in the conversation yet, answer with a tool call to it.
  * Otherwise answer with text that quotes the last tool result.
Supports streaming (SSE) and non-streaming responses, and GET /v1/models.

  python3 tests/support/mock_llm.py --host 0.0.0.0 --port 8081
"""
import argparse
import json
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODEL = "mock-model"
NAME = "mock"  # --name: shows which endpoint answered


def decide(body):
    msgs = body.get("messages", [])
    tools = [t["function"]["name"] for t in body.get("tools", []) if t.get("type") == "function"]
    tool_results = [m for m in msgs if m.get("role") == "tool"]
    search = [t for t in tools if "web_search" in t and "gumshoe" in t]
    if search and not tool_results:
        return {"tool": search[0], "args": {"query": "ci test query", "max_results": 3}}
    last = tool_results[-1]["content"] if tool_results else "no tool was called"
    if isinstance(last, list):
        last = json.dumps(last)
    return {"text": f"MOCK ANSWER from {NAME} based on: " + str(last)[:160].replace("\n", " ")}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        print("mock_llm:", fmt % args, flush=True)

    def _json(self, obj, status=200):
        data = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self._json({"object": "list", "data": [{"id": MODEL, "object": "model", "owned_by": "ci"}]})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0)) or b"{}"))
        d = decide(body)
        cid = "chatcmpl-" + uuid.uuid4().hex[:8]
        base = {"id": cid, "created": int(time.time()), "model": MODEL}
        usage = {"prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20}
        call = None
        if "tool" in d:
            call = {"id": "call_1", "type": "function",
                    "function": {"name": d["tool"], "arguments": json.dumps(d["args"])}}
        if not body.get("stream"):
            msg = {"role": "assistant", "content": d.get("text")}
            if call:
                msg["tool_calls"] = [call]
            self._json({**base, "object": "chat.completion", "usage": usage,
                        "choices": [{"index": 0, "message": msg,
                                     "finish_reason": "tool_calls" if call else "stop"}]})
            return
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def send(choices, extra=None):
            obj = {**base, "object": "chat.completion.chunk", "choices": choices, **(extra or {})}
            self.wfile.write(b"data: " + json.dumps(obj).encode() + b"\n\n")
            self.wfile.flush()

        if call:
            send([{"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, **call}]},
                   "finish_reason": None}])
            send([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])
        else:
            for word in d["text"].split(" "):
                send([{"index": 0, "delta": {"content": word + " "}, "finish_reason": None}])
            send([{"index": 0, "delta": {}, "finish_reason": "stop"}])
        send([], {"usage": usage})
        self.wfile.write(b"data: [DONE]\n\n")


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8081)
    ap.add_argument("--name", default="mock")
    a = ap.parse_args()
    NAME = a.name
    print(f"mock_llm listening on {a.host}:{a.port}", flush=True)
    ThreadingHTTPServer((a.host, a.port), Handler).serve_forever()
