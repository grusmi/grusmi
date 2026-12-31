import socketserver
import ssl
import sys

PLAIN = {
    "EHLO": "250-smtp.example.com\r\n250 AUTH PLAIN LOGIN",
    "AUTH": "235 ok",
    "DATA": "354 go on",
    "QUIT": "221 bye",
}


class Session(socketserver.StreamRequestHandler):
    def say(self, text):
        self.wfile.write(f"{text}\r\n".encode())

    def handle(self):
        self.say("220 smtp.example.com ESMTP")
        while line := self.rfile.readline():
            verb = line.decode().split(maxsplit=1)[0].upper()
            self.say(PLAIN.get(verb, "250 ok"))
            if verb == "DATA":
                self.keep_message()
            if verb == "QUIT":
                return

    def keep_message(self):
        with open(sys.argv[3], "ab") as sent:
            while (line := self.rfile.readline()) not in (b".\r\n", b""):
                sent.write(line)
        self.say("250 queued")


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[1], sys.argv[2])
server = socketserver.ThreadingTCPServer(("127.0.0.1", 8465), Session)
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
