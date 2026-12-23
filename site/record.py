#!/usr/bin/env python3
"""Record real runs of the release binary as casts and render them to SVG."""

import codecs
import fcntl
import getpass
import json
import os
import pty
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import termios
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CASTS = ROOT / "site" / "casts"
NOST = ROOT / "target" / "release" / "nost"
RENDER = ROOT / "target" / "release" / "examples" / "cast2svg"
ROWS, COLS = 22, 80
SVG_LIMIT = 150 * 1024
PROMPT = "user@server:~$ "
PREFIX = "\x1c"
ESCAPES = re.compile(r"\x1b(\[[0-?]*[ -/]*[@-~]|\][^\x07]*\x07|.)")

SCRIPTS = {
    "install.sh": """for i in $(seq 1 30); do
  echo "installing package $i/30"
  sleep 0.7
done
echo "installation finished"
""",
    "build.sh": """for i in $(seq 1 200); do
  echo "compiling module $i"
  sleep 1
done
""",
    "server.sh": """echo "demo server ready"
i=0
while [ $i -lt 100 ]; do
  i=$((i + 1))
  sleep 2
  echo "request $i served"
done
""",
    "login.sh": """read -rsp "Password for the demo account: " word
echo
[ -n "$word" ] && echo "Signed in."
""",
}


class Shell:
    """An interactive shell on its own pseudo-terminal, whose output is kept."""

    def __init__(self, env, home):
        """Start bash with the demo environment."""
        self.events, self.seen, self.start = [], "", None
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            size = struct.pack("HHHH", ROWS, COLS, 0, 0)
            fcntl.ioctl(0, termios.TIOCSWINSZ, size)
            os.chdir(home)
            os.execve("/bin/bash", ["bash", "--noprofile"], env)

    def pump(self, seconds):
        """Record the output that arrives during `seconds`."""
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            if select.select([self.fd], [], [], left)[0]:
                self.take(os.read(self.fd, 65536))

    def take(self, data):
        """Add one chunk of output, timed from the first one."""
        now = time.monotonic()
        self.start = self.start or now
        text = self.decoder.decode(data)
        if text:
            self.events.append([round(now - self.start, 3), "o", text])
            self.seen += ESCAPES.sub("", text)

    def expect(self, text, timeout=30):
        """Wait until `text` shows in the output not yet matched."""
        end = time.monotonic() + timeout
        while text not in self.seen:
            if time.monotonic() > end:
                raise RuntimeError(f"no {text!r} in {self.seen[-600:]!r}")
            self.pump(0.05)
        self.seen = self.seen.split(text, 1)[1]

    def key(self, keys, wait=0.8):
        """Press keys that are not echoed as text, then pause."""
        os.write(self.fd, keys.encode())
        self.pump(wait)

    def type(self, text):
        """Type like a person, one character at a time."""
        for char in text:
            self.key(char, 0.04)

    def run(self, line, until=PROMPT, wait=1.5):
        """Type a command, press Enter, wait for `until` and pause."""
        self.type(line)
        self.pump(0.3)
        self.seen = ""
        self.key("\r", 0)
        self.expect(until)
        self.pump(wait)

    def detach(self):
        """Leave the session with the prefix key and `d`."""
        self.pump(0.5)
        self.seen = ""
        self.key(PREFIX, 0.4)
        self.key("d", 0)
        self.expect(PROMPT)
        self.pump(1.2)

    def close(self):
        """End the shell."""
        os.kill(self.pid, signal.SIGKILL)
        os.waitpid(self.pid, 0)
        os.close(self.fd)


def hero(sh):
    """Start a long job, leave, come back and find it still going."""
    sh.run("nost new work")
    sh.run("./install.sh", "package 3/30", 1)
    sh.detach()
    sh.run("nost list", wait=3)
    sh.run("nost open work", "/30", 4)
    sh.detach()


def switch(sh):
    """Move between three sessions with the menu."""
    sh.run("nost new build -d -- ./build.sh")
    sh.run("nost new server -d -- ./server.sh")
    sh.run("nost new notes -d")
    sh.run("nost open build", "compiling", 2)
    for number, expected in (("3", "served"), ("2", PROMPT.strip())):
        sh.key(PREFIX, 0.4)
        sh.seen = ""
        sh.key("s", 2)
        sh.key(number, 0)
        sh.expect(expected)
        sh.pump(2.5)
    sh.detach()


def listing(sh):
    """List the sessions, grouped or not."""
    sh.run("nost new build -d --group ci -- ./build.sh")
    sh.run("nost new server -d -- ./server.sh")
    sh.run("nost new notes -d")
    sh.run("nost list", wait=3)
    sh.run("nost list --group ci", wait=2)


def handoff(sh):
    """Prepare a password prompt, then let the human finish it."""
    sh.run('nost handoff login "./login.sh" --note "Sign in to the demo"', wait=2)
    sh.run("nost open login", "Password for", 1.5)
    sh.type("throwaway")
    sh.pump(1.5)
    sh.key("\r", 0)
    sh.expect("Signed in.")
    sh.pump(2)
    sh.run("nost list", wait=2)


def agent(sh):
    """Send, wait and read in limited mode, and meet one refusal."""
    sh.run("cd app", "app$ ", 0.5)
    prompt = "app$ "
    sh.run("nost new agent -d", prompt)
    sh.run('nost send agent "ls" --limited', prompt)
    sh.run("nost wait agent --state idle --timeout 10s", prompt)
    sh.run("nost read agent", prompt, 2.5)
    sh.run('nost send agent "echo forbidden" --limited', prompt, 3)


def copy(sh):
    """Send a line to the local clipboard."""
    sh.run('echo "meet at noon" | nost copy', wait=3)


def doctor(sh):
    """Check the environment, skipping the paste test."""
    sh.run("nost doctor", "press Enter to skip", 2)
    sh.seen = ""
    sh.key("\r", 0)
    sh.expect(PROMPT)
    sh.pump(3)


def new(sh):
    """Create a session, detached or not."""
    sh.run("nost new build -d --group ci -- ./build.sh")
    sh.run("nost new work")
    sh.run("echo inside work")
    sh.detach()
    sh.run("nost list", wait=3)


def open_(sh):
    """Enter a session by name."""
    sh.run("nost new server -d -- ./server.sh", wait=3)
    sh.run("nost open server", "served", 3)
    sh.detach()


def stop(sh):
    """Stop one session, then a group."""
    sh.run("nost new server -d -- ./server.sh")
    sh.run("nost new build -d --group ci -- ./build.sh")
    sh.run("nost list", wait=2)
    sh.run("nost stop server")
    sh.run("nost stop --group ci")
    sh.run("nost list", wait=2.5)


def rename(sh):
    """Give a session another name."""
    sh.run("nost new work -d")
    sh.run("nost list", wait=2)
    sh.run("nost rename work api")
    sh.run("nost list", wait=2.5)


def detach(sh):
    """Leave a session with the command."""
    sh.run("nost new work")
    sh.run("nost detach", wait=1.5)
    sh.run("nost list", wait=3)


def policy(sh):
    """Show the rules of a project."""
    sh.run("cd app", "app$ ", 0.5)
    sh.run("nost policy show", "app$ ", 4)


SCENARIOS = {
    "hero": hero, "switch": switch, "list": listing, "handoff": handoff,
    "agent": agent, "copy": copy, "doctor": doctor, "new": new,
    "open": open_, "stop": stop, "rename": rename, "detach": detach,
    "policy": policy,
}


def write_files(home):
    """Write the demo scripts, the project and the shell settings."""
    for name, body in SCRIPTS.items():
        script = home / name
        script.write_text(f"#!/bin/bash\n{body}")
        script.chmod(0o700)
    (home / "app" / "README.md").write_text("demo project\n")
    (home / "app" / ".nost.toml").write_text('[policy]\ndeny = ["echo forbidden"]\n')
    (home / ".bashrc").write_text("PS1='user@server:\\w$ '\nHISTFILE=\n")
    (home / ".sudo_as_admin_successful").touch()


def prepare(base):
    """Fill a throwaway home and return it with the environment for it."""
    home, bin_dir = base / "home", base / "bin"
    for path in (home / "app" / "src", bin_dir, base / "run"):
        path.mkdir(parents=True, mode=0o700)
    (bin_dir / "nost").symlink_to(NOST)
    write_files(home)
    env = {
        "HOME": str(home), "PATH": f"{bin_dir}:/usr/bin:/bin", "SHELL": "/bin/bash",
        "TERM": "xterm-256color", "LANG": "C.UTF-8",
        "NOST_RUNTIME_DIR": str(base / "run"),
    }
    return home, env


def stop_sessions(env):
    """Stop every session of the demo runtime directory."""
    listed = subprocess.run(
        [NOST, "list", "--json"], env=env, capture_output=True, text=True, check=True
    )
    data = json.loads(listed.stdout)
    sessions = data["sessions"] if isinstance(data, dict) else data
    for session in sessions:
        subprocess.run([NOST, "stop", session["name"]], env=env, check=True, capture_output=True)


def record(name, scenario):
    """Run one scenario in a fresh home and return its output events."""
    base = Path(tempfile.gettempdir()) / "nost-demo"
    base.mkdir(mode=0o700)
    try:
        home, env = prepare(base)
        shell = Shell(env, home)
        try:
            shell.expect(PROMPT)
            shell.pump(0.8)
            scenario(shell)
            return shell.events
        finally:
            shell.close()
            stop_sessions(env)
    finally:
        shutil.rmtree(base)


def check_private(name, text):
    """Fail if a cast names the real user, host or home."""
    private = [getpass.getuser(), socket.gethostname(), str(Path.home())]
    for word in private:
        if word != "user" and word in text:
            raise RuntimeError(f"{name}: the cast holds a private word")


def write_cast(name, events):
    """Write asciicast v2 and render it."""
    header = {"version": 2, "width": COLS, "height": ROWS, "env": {"TERM": "xterm-256color"}}
    lines = [json.dumps(item, ensure_ascii=False) for item in [header, *events]]
    text = "\n".join(lines) + "\n"
    check_private(name, text)
    cast, svg = CASTS / f"{name}.cast", CASTS / f"{name}.svg"
    cast.write_text(text, encoding="utf-8")
    subprocess.run([RENDER, cast, svg], check=True)
    size = svg.stat().st_size
    print(f"{name}: {events[-1][0]:.1f}s, svg {size} bytes")
    if size >= SVG_LIMIT:
        raise RuntimeError(f"{name}: SVG over {SVG_LIMIT} bytes")


def main():
    """Build the binary and the renderer, then record every scenario."""
    cargo = shutil.which("cargo") or str(Path.home() / ".cargo" / "bin" / "cargo")
    for target in (["--bin", "nost"], ["--example", "cast2svg"]):
        subprocess.run([cargo, "build", "--release", "-q", *target], cwd=ROOT, check=True)
    CASTS.mkdir(parents=True, exist_ok=True)
    for name, scenario in SCENARIOS.items():
        write_cast(name, record(name, scenario))


if __name__ == "__main__":
    main()
