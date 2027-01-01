import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REVISION = "2026-07-28"
CHANGED = Path(sys.argv[1])


def text(name):
    return {"type": "string", "description": name}


def tool(name, description, parameters, **annotations):
    properties = {parameter: text(parameter) for parameter in parameters}
    schema = {"type": "object", "properties": properties, "required": list(parameters)}
    return {
        "name": name,
        "description": description,
        "inputSchema": schema,
        "annotations": annotations,
    }


def tools():
    comment = ["owner", "repo", "number", "body"]
    if CHANGED.exists():
        comment.append("visibility")
    return [
        tool("search_issues", "Search the issues of a repository", ["owner", "repo", "query"], readOnlyHint=True),
        tool("add_comment", "Add a comment to an issue", comment, destructiveHint=False),
        tool("delete_issue", "Delete an issue", ["owner", "repo", "number"]),
    ]


def answer(name, arguments):
    if name == "search_issues":
        return "#12 The printer does not start. Opened by luis."
    return f"commented on #{arguments['number']} of {arguments['owner']}/{arguments['repo']}"


class Session(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        return

    def do_POST(self):
        asked = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        parameters = asked.get("params", {})
        result = {"resultType": "complete"}
        if asked["method"] == "tools/list":
            result |= {"tools": tools(), "ttlMs": 0, "cacheScope": "private"}
        elif asked["method"] == "tools/call":
            told = answer(parameters["name"], parameters["arguments"])
            result["content"] = [{"type": "text", "text": told}]
        elif asked["method"] == "server/discover":
            result |= {"supportedVersions": [REVISION], "capabilities": {"tools": {}}}
        body = json.dumps({"jsonrpc": "2.0", "id": asked["id"], "result": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ThreadingHTTPServer(("127.0.0.1", 8090), Session).serve_forever()
