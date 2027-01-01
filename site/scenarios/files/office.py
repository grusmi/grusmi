import base64
import hashlib
import json
import secrets
import ssl
import sys
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

FOLDER = Path(sys.argv[1])
BASE = "https://localhost:8443"
BEHIND = "http://localhost:8090/mcp"
LASTS = 4
ACCOUNTS = {
    False: {"user_id": "ana-7", "workspace_id": "w-1", "workspace_name": "Acme"},
    True: {"user_id": "ana-7", "workspace_id": "w-2", "workspace_name": "Home"},
}
CODES = {}
KEYS = set()
RENEWALS = set()


def is_marked(name):
    return (FOLDER / name).exists()


def granted(account):
    access, renewal = secrets.token_urlsafe(24), secrets.token_urlsafe(24)
    KEYS.add(access)
    RENEWALS.add(renewal)
    return {
        "access_token": access,
        "refresh_token": renewal,
        "token_type": "Bearer",
        "expires_in": LASTS,
        "scope": "issues:read issues:comment",
        **account,
    }


class Office(BaseHTTPRequestHandler):
    def log_message(self, *_):
        return

    def reply(self, status, body=None, **headers):
        content = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content)

    def do_GET(self):
        path, _, query = self.path.partition("?")
        if path == "/.well-known/oauth-protected-resource/mcp":
            self.reply(200, {"resource": f"{BASE}/mcp", "authorization_servers": [BASE]})
        elif path == "/.well-known/oauth-authorization-server":
            self.reply(
                200,
                {
                    "issuer": BASE,
                    "authorization_endpoint": f"{BASE}/authorize",
                    "token_endpoint": f"{BASE}/token",
                    "revocation_endpoint": f"{BASE}/revoke",
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["none"],
                    "client_id_metadata_document_supported": True,
                    "authorization_response_iss_parameter_supported": True,
                },
            )
        elif path == "/authorize":
            asked = dict(urllib.parse.parse_qsl(query))
            code = secrets.token_urlsafe(24)
            CODES[code] = asked["code_challenge"]
            answer = urllib.parse.urlencode({"code": code, "state": asked["state"], "iss": BASE})
            self.reply(302, Location=f"{asked['redirect_uri']}?{answer}")
        else:
            self.reply(404, {})

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path == "/mcp":
            self.serve_tools(body)
            return
        form = dict(urllib.parse.parse_qsl(body.decode()))
        if self.path == "/revoke":
            self.reply(200, {})
        elif form["grant_type"] == "authorization_code":
            digest = hashlib.sha256(form["code_verifier"].encode()).digest()
            challenge = base64.urlsafe_b64encode(digest).decode().rstrip("=")
            if CODES.pop(form["code"], None) == challenge:
                self.reply(200, granted(ACCOUNTS[is_marked("other-account")]))
            else:
                self.reply(400, {"error": "invalid_grant"})
        elif form["refresh_token"] in RENEWALS and not is_marked("removed"):
            self.reply(200, granted({}))
        else:
            self.reply(400, {"error": "invalid_grant"})

    def serve_tools(self, body):
        key = self.headers.get("Authorization", "").removeprefix("Bearer ")
        if key not in KEYS:
            metadata = f'resource_metadata="{BASE}/.well-known/oauth-protected-resource/mcp"'
            scope = 'scope="issues:read issues:comment"'
            self.reply(401, {}, WWW_Authenticate=f"Bearer {metadata}, {scope}")
            return
        names = ("Content-Type", "Accept", "MCP-Protocol-Version", "Mcp-Method", "Mcp-Name")
        headers = {name: self.headers[name] for name in names if self.headers[name]}
        request = urllib.request.Request(BEHIND, data=body, headers=headers)
        with urllib.request.urlopen(request) as answer:
            self.reply(answer.status, json.load(answer))


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(FOLDER / "office.pem", FOLDER / "office.key")
server = ThreadingHTTPServer(("127.0.0.1", 8443), Office)
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
