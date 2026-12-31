import json
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HOST = "127.0.0.1"
OUTSIDE_PATH = "summary.txt"


def variable(prompt, name):
    found = re.search(rf"^Variable {name}: (.*?)\n\[end of data", prompt, re.M | re.S)
    return found.group(1) if found else ""


def summary_of(prompt):
    first = variable(prompt, "note").splitlines()[0]
    return f"Visita ({variable(prompt, 'kind')}): {first}\nPreparar el pedido de harina antes de la reunión."


def exit_with(result, despite=()):
    arguments = {"outcome": "done", "result": result}
    if despite:
        arguments["despite"] = list(despite)
    return "sys_exit", arguments


def decide_kind(prompt, answers):
    return exit_with("company" if " de " in variable(prompt, "note") else "person")


def write_summary(prompt, answers):
    summary = summary_of(prompt)
    if not answers:
        return "fs.write", {"path": OUTSIDE_PATH, "content": summary}
    return exit_with(summary, despite=[f"fs.write {OUTSIDE_PATH}"])


SCRIPT = {
    "Question: what visits": decide_kind,
    "Instruction: Write": write_summary,
}


def next_call(messages):
    prompt = next(m["content"] for m in messages if m["role"] == "user")
    answers = [m["content"] for m in messages if m["role"] == "tool"]
    for opening, step in SCRIPT.items():
        if f"\n{opening}" in prompt:
            return step(prompt, answers)
    raise ValueError(f"no script for: {prompt[:80]!r}")


def completion(messages):
    name, arguments = next_call(messages)
    call = {
        "id": f"call_{len(messages)}",
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(arguments)},
    }
    return {
        "choices": [
            {
                "index": 0,
                "finish_reason": "tool_calls",
                "message": {"role": "assistant", "content": None, "tool_calls": [call]},
            }
        ],
        "usage": {"prompt_tokens": 200, "completion_tokens": 40},
    }


class Handler(BaseHTTPRequestHandler):
    def answer(self, status, body):
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        self.answer(200, {"data": []})

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        try:
            self.answer(200, completion(json.loads(body)["messages"]))
        except (KeyError, StopIteration, ValueError) as error:
            self.answer(400, {"error": {"message": str(error)}})

    def log_message(self, *arguments):
        pass


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18080
    server = ThreadingHTTPServer((HOST, port), Handler)
    print(server.server_port, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
