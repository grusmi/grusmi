import socket
import sys

client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
client.settimeout(5)
client.connect(sys.argv[1])
try:
    client.sendall(sys.argv[2].encode())
except BrokenPipeError:
    pass
received = b""
try:
    while chunk := client.recv(4096):
        received += chunk
except ConnectionResetError:
    pass
sys.stdout.write(received.decode())
