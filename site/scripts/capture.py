import argparse
import contextlib
import difflib
import fcntl
import json
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SITE = Path(__file__).resolve().parent.parent
HOME = "/home/you"
LONGEST_STEP = 25
LONGEST_SCENARIO = 100
AT_ONCE = 4
TURN_FOR_BOXES = threading.Lock()
BASE_IMAGE = "docker.io/library/alpine:3.20"
ESCAPES = re.compile(r"\x1b\[([0-9;?]*)([a-zA-Z])")
TO_SIGN_IN = re.compile(rb"(https://\S+[?&]state=\S+)\s[\s\S]*paste it here\.")
WINDOW = struct.pack("HHHH", 50, 126, 0, 0)
CHANGING = [
    (re.compile(r"\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?Z?)?"), "<date>"),
    (re.compile(r"\b\d+(\.\d+)? ?(ms|s|m|min|h|GB|MB|KB)\b"), "<amount>"),
    (re.compile(r"_ms\W+\d+"), "<amount>"),
    (re.compile(r"\bpid \d+"), "<pid>"),
    (re.compile(r"\b\d{2}:\d{2}(:\d{2})?\b"), "<time>"),
    (re.compile(r"abi \d+"), "<abi>"),
    (re.compile(r"\b(state|code_challenge)=[\w-]+"), "<random>"),
    (re.compile(r"\b[0-9a-f]{12,64}\b"), "<digest>"),
    (re.compile(r"[ \t]+"), " "),
]


def project():
    return json.loads((SITE / "src/project.json").read_text(encoding="utf-8"))


def filled(text, facts):
    return re.sub(r"%(\w+)%", lambda found: str(facts.get(found[1], found[0])), text)


def is_asking(output):
    return bool(output) and not output.endswith(b"\n")


def open_in_a_browser(address, authority):
    subprocess.Popen(
        ["curl", "--silent", "--location", "--cacert", authority, address],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def on_a_terminal(command, answers, environment, authority=None):
    pid, terminal = pty.fork()
    if pid == 0:
        os.execvpe("bash", ["bash", "-c", f"sleep 0.2; {command}"], environment)
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, WINDOW)
    waiting = list(answers)
    output = b""
    quiet_since = time.monotonic()
    started = quiet_since
    while time.monotonic() - started < LONGEST_STEP:
        ready, _, _ = select.select([terminal], [], [], 0.1)
        if ready:
            try:
                chunk = os.read(terminal, 65536)
            except OSError:
                break
            if not chunk:
                break
            output += chunk
            quiet_since = time.monotonic()
            address = TO_SIGN_IN.search(output) if authority else None
            if address:
                open_in_a_browser(address[1].decode(), authority)
                authority = None
        elif waiting and is_asking(output) and time.monotonic() - quiet_since > 0.7:
            os.write(terminal, waiting.pop(0).encode() + b"\n")
            quiet_since = time.monotonic()
    _, status = os.waitpid(pid, 0)
    return output.decode("utf-8", "replace"), os.waitstatus_to_exitcode(status)


def piped(command, environment):
    ended = subprocess.run(
        ["bash", "-c", command],
        env=environment,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=LONGEST_STEP,
        check=False,
    )
    return ended.stdout.decode("utf-8", "replace"), ended.returncode


class Screen:
    def __init__(self):
        self.lines = [[]]
        self.row = 0
        self.column = 0

    def write(self, character):
        line = self.lines[self.row]
        line.extend(" " * (self.column - len(line)))
        line[self.column : self.column + 1] = [character]
        self.column += 1

    def next_line(self):
        self.row += 1
        if self.row == len(self.lines):
            self.lines.append([])

    def control(self, count, action):
        if action in "AF":
            self.row = max(0, self.row - (count or 1))
            self.column = 0 if action == "F" else self.column
        elif action == "B":
            self.row = min(len(self.lines) - 1, self.row + (count or 1))
        elif action == "G":
            self.column = max(0, (count or 1) - 1)
        elif action == "K":
            del self.lines[self.row][0 if count == 2 else self.column :]
        elif action == "J":
            del self.lines[self.row][self.column :]
            del self.lines[self.row + 1 :]

    def text(self):
        return "\n".join("".join(line).rstrip() for line in self.lines).strip("\n")


def last_frame(text):
    screen = Screen()
    position = 0
    while position < len(text):
        escape = ESCAPES.match(text, position)
        if escape:
            screen.control(int(escape[1]) if escape[1].isdigit() else 0, escape[2])
            position = escape.end()
            continue
        character = text[position]
        if character == "\r":
            screen.column = 0
        elif character == "\n":
            screen.next_line()
            screen.column = 0
        elif character != "\x1b":
            screen.write(character)
        position += 1
    return screen.text()


def run_inside(scenario_path, results_path):
    scenario = json.loads(Path(scenario_path).read_text(encoding="utf-8"))
    facts = project()
    environment = dict(os.environ)
    results = {}
    subprocess.run(["bash", "-c", filled(scenario.get("setup", "true"), facts)], check=True)
    for step in scenario["steps"]:
        for name, source in step.get("values", {}).items():
            facts[name] = piped(filled(source, facts), environment)[0].strip()
        command = filled(step["run"], facts)
        if step.get("terminal", False) or "answers" in step:
            answers, authority = step.get("answers", []), step.get("browser")
            output, code = on_a_terminal(command, answers, environment, authority)
        else:
            output, code = piped(command, environment)
        if "id" in step:
            results[step["id"]] = {
                **({"live": True} if step.get("live") else {}),
                "command": filled(step.get("shown", step["run"]), facts),
                "output": last_frame(output),
                "exit": code,
            }
        if code != step.get("exit", 0):
            print(f"{step['run']}: exit {code}\n{last_frame(output)}", file=sys.stderr)
            results.setdefault("unexpected", []).append(step["run"])
    subprocess.run(["bash", "-c", filled("%ctl% daemon stop >/dev/null 2>&1; true", facts)], check=True)
    Path(results_path).write_text(json.dumps(results), encoding="utf-8")


def sandbox(work):
    kept = {
        "HOME": HOME,
        "PATH": f"{HOME}/bin:/usr/bin",
        "XDG_RUNTIME_DIR": f"{HOME}/.run",
        "TERM": "xterm",
        "LANG": "C.UTF-8",
        "COLUMNS": "100",
        "TZ": "UTC",
    }
    command = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]
    command += ["--tmpfs", "/tmp", "--tmpfs", "/home", "--tmpfs", "/run"]
    command += ["--bind", str(work), HOME, "--ro-bind", str(SITE), f"{HOME}/.site"]
    command += ["--unshare-net", "--unshare-pid", "--unshare-uts", "--hostname", "machine"]
    command += ["--die-with-parent", "--clearenv", "--chdir", HOME]
    for name, value in kept.items():
        command += ["--setenv", name, value]
    return command


def save_base_image():
    archive = SITE / ".check/alpine.tar"
    archive.parent.mkdir(exist_ok=True)
    if not archive.exists():
        subprocess.run(["podman", "save", "--quiet", "--output", str(archive), BASE_IMAGE], check=True)


def with_boxes(work):
    environment = {
        "HOME": str(work),
        "PATH": f"{work}/bin:/usr/bin",
        "XDG_RUNTIME_DIR": f"{work}/r",
        "TERM": "xterm",
        "LANG": "C.UTF-8",
        "COLUMNS": "100",
        "TZ": "UTC",
    }
    bus = os.environ.get("DBUS_SESSION_BUS_ADDRESS")
    if bus:
        environment["DBUS_SESSION_BUS_ADDRESS"] = bus
    (work / "r").mkdir(mode=0o700)
    (work / ".site").symlink_to(SITE)
    return environment


def run_with_boxes(command, work):
    environment = with_boxes(work)
    group = subprocess.Popen(command, env=environment, cwd=work, start_new_session=True)
    try:
        if group.wait(LONGEST_SCENARIO):
            raise RuntimeError("the scenario stopped: its error is above")
    finally:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(group.pid, signal.SIGTERM)
        time.sleep(1)
        subprocess.run(["podman", "system", "reset", "--force"], check=True, env=environment)


def capture(name, binaries, drivers, scratch):
    scenario = json.loads((SITE / "scenarios" / f"{name}.json").read_text(encoding="utf-8"))
    with TURN_FOR_BOXES if scenario.get("boxes", False) else contextlib.nullcontext():
        return captured(name, scenario, binaries, drivers, scratch)


def captured(name, scenario, binaries, drivers, scratch):
    boxes = scenario.get("boxes", False)
    work = SITE / ".b" if boxes else scratch / name
    if work.exists():
        shutil.rmtree(work)
    (work / ".run").mkdir(parents=True, mode=0o700)
    facts = project()
    (work / "bin").mkdir()
    for path in (*(binaries / facts[name] for name in ("ctl", "daemon", "fakeModel")), drivers / facts["launcher"]):
        shutil.copy2(path, work / "bin")
    shutil.copytree(drivers, work / "drivers")
    shutil.copytree(SITE / "tutorial", work / "tutorial")
    shutil.copytree(SITE / "programs", work / "programs")
    shutil.copytree(SITE.parent / "examples", work / "examples")
    home = str(work) if boxes else HOME
    command = ["python3", f"{home}/.site/scripts/capture.py", "--inside"]
    command += [f"{home}/.site/scenarios/{name}.json", f"{home}/results.json"]
    if boxes:
        save_base_image()
        run_with_boxes(command, work)
    else:
        subprocess.run([*sandbox(work), *command], check=True, timeout=LONGEST_SCENARIO)
    results = (work / "results.json").read_text(encoding="utf-8")
    shutil.rmtree(work)
    return json.loads(results.replace(f"{home}/r/", f"{HOME}/.run/").replace(home, HOME))


def masked(line):
    for pattern, mark in CHANGING:
        line = pattern.sub(mark, line)
    return line.strip()


def without_changes(captured):
    steps = {
        name: {
            **step,
            "command": masked(step["command"]),
            "output": []
            if step.get("live")
            else sorted(masked(line) for line in step["output"].split("\n")),
        }
        for name, step in captured.items()
    }
    return json.dumps(steps, ensure_ascii=False, sort_keys=True, indent=1)


def print_difference(before, now):
    texts = [without_changes(captured).split("\n") for captured in (before, now)]
    print("\n".join(difflib.unified_diff(*texts, "saved", "now", lineterm="", n=0)))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--inside", nargs=2, metavar=("SCENARIO", "RESULTS"))
    parser.add_argument("--binaries", type=Path)
    parser.add_argument("--drivers", type=Path)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--scratch", type=Path, default=SITE / ".check/capture")
    parser.add_argument("names", nargs="*")
    options = parser.parse_args()
    if options.inside:
        run_inside(*options.inside)
        return 0
    if not options.binaries or not options.drivers:
        parser.error("--binaries and --drivers are required")
    names = options.names or sorted(path.stem for path in (SITE / "scenarios").glob("*.json"))
    failed = False
    with ThreadPoolExecutor(AT_ONCE) as pool:
        running = {
            name: pool.submit(capture, name, options.binaries, options.drivers, options.scratch)
            for name in names
        }
    for name, ended in running.items():
        if ended.exception():
            print(f"failed  {name}: {str(ended.exception())[-200:]}")
            failed = True
            continue
        found = ended.result()
        unexpected = found.pop("unexpected", [])
        target = SITE / "src/captures" / f"{name}.json"
        if options.check:
            same = target.exists() and without_changes(
                json.loads(target.read_text(encoding="utf-8"))
            ) == without_changes(found)
            print(f"{'ok' if same else 'changed'}  {name}")
            if not same and target.exists():
                print_difference(json.loads(target.read_text(encoding="utf-8")), found)
            failed |= not same
        else:
            target.write_text(json.dumps(found, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
            print(f"captured  {name}: {len(found)} steps")
        failed |= bool(unexpected)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
