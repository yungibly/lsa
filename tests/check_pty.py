#!/usr/bin/env python3
"""Headless PTY checks: bytes/cursor bounds, not visible graphics."""
import base64
import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import sys
import termios
import tempfile
import time
import zlib
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("LSA_TEST_BINARY", ROOT / "target/release/lsa"))
APC = re.compile(rb"\x1b_G([^;]*);([^\x1b]*)\x1b\\")
CSI = re.compile(rb"\x1b\[[0-9]*[ABG]")
OSC = re.compile(rb"\x1b\]8;;[^\x1b]*\x1b\\")


def capture(args, *, cols=80, rows=24, pixels=(640, 384), environment=None, prefix=(), decorated=False, tty_input=False):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, *pixels))
    before = termios.tcgetattr(slave)
    env = os.environ.copy()
    for name in ["TMUX", "STY", "ZELLIJ", "LS_COLORS", "NO_COLOR", "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY",
                 "NVIM", "VIM_TERMINAL", "INSIDE_EMACS", "TERMINAL_EMULATOR", "WSL_DISTRO_NAME", "KONSOLE_VERSION",
                 "TERM_PROGRAM_VERSION"]:
        env.pop(name, None)
    # No default thumbnail cache: checks must not read or write the user's.
    env.update(TERM="xterm-ghostty", TERM_PROGRAM="ghostty", HOME="", XDG_CACHE_HOME="")
    for name, value in (environment or {}).items():
        if value is None:
            env.pop(name, None)
        else:
            env[name] = value
    start = time.perf_counter()
    def foreground():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    flags = [] if decorated else ["--color=never", "--icons=never", "--hyperlink=never", "-F"]
    # A busy machine must not turn expected previews into text.
    flags.append("--preview-time=none")
    child = subprocess.Popen([*prefix, str(BIN), *flags, *map(str, args)], cwd=ROOT, env=env,
                             stdin=slave if tty_input else subprocess.DEVNULL,
                             stdout=slave, stderr=subprocess.PIPE,
                             preexec_fn=foreground if tty_input else None)
    data = bytearray()
    after = None
    try:
        while True:
            if time.perf_counter() - start > 15:
                raise TimeoutError("lsa PTY output took more than 15 seconds")
            # Observe exit before readiness: the child may write and exit after
            # select times out. That stale empty result cannot justify closing
            # the last slave, which can discard those queued bytes on macOS.
            exited = child.poll() is not None
            readable = select.select([master], [], [], 0.001)[0]
            if readable:
                try:
                    chunk = os.read(master, 65536)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
                if not chunk:
                    break
                data.extend(chunk)
            if exited and slave is not None and not readable:
                try: after = termios.tcgetattr(slave)
                except termios.error as error:
                    if not tty_input or error.args[0] != errno.ENOTTY: raise
                # macOS can discard a queued tail when the last slave closes.
                # Keep our slave open until the exited child's master has no
                # readable bytes, then close it to obtain EOF/EIO.
                os.close(slave)
                slave = None
        code = child.wait(timeout=2)
        err = child.stderr.read()
        try:
            if slave is not None: after = termios.tcgetattr(slave)
            if after is not None: assert before == after, "terminal modes changed"
        except termios.error as error:
            # macOS revokes the controlling PTY when its session leader exits.
            # Non-controlling trials still verify unchanged termios exactly.
            if not tty_input or error.args[0] != errno.ENOTTY:
                raise
        return code, bytes(data), err, time.perf_counter() - start
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        child.stderr.close()
        os.close(master)
        if slave is not None: os.close(slave)


def check_exit_readiness_gap():
    """Force a child write/exit between empty readiness and the next loop."""
    with tempfile.TemporaryDirectory(dir=ROOT / "target", prefix="pty-exit-gap-") as temp:
        gate = Path(temp) / "release"
        process = None
        injected = False
        original_popen, original_select = subprocess.Popen, select.select

        def launch(*args, **kwargs):
            nonlocal process
            process = original_popen(*args, **kwargs)
            return process

        def readiness(*args):
            nonlocal injected
            result = original_select(*args)
            if not injected:
                assert not result[0], "child wrote before the test released it"
                gate.touch()
                process.wait(timeout=2)
                injected = True
            return result

        script = "import os,sys,time\nwhile not os.path.exists(sys.argv[1]): time.sleep(.001)\nos.write(1,b'capture tail\\n')"
        with patch.object(subprocess, "Popen", launch), patch.object(select, "select", readiness):
            code, data, err, _ = capture([], prefix=[sys.executable, "-c", script, str(gate)])
        assert injected and (code, data, err) == (0, b"capture tail\r\n", b""), (code, data, err)


def images(data, *, pixels=False):
    """Placements in order; with pixels, their RGBA bytes (inflating o=z)."""
    decoded = []
    pending = bytearray()
    first = None
    for match in APC.finditer(data):
        control = dict(part.split(b"=", 1) for part in match[1].split(b","))
        assert control[b"q"] == b"2"
        assert len(match[2]) <= 4096 and len(match[2]) % 4 == 0
        if b"a" in control:
            assert first is None
            first = control
            assert control[b"a"] == b"T" and control[b"C"] == b"1"
            assert control[b"t"] == b"d" and control[b"f"] == b"32"
            assert b"i" not in control and b"p" not in control
            assert control.get(b"o", b"z") == b"z"
        assert first is not None
        pending.extend(base64.b64decode(match[2], validate=True))
        if control[b"m"] == b"0":
            raw = zlib.decompress(bytes(pending)) if b"o" in first else bytes(pending)
            assert len(raw) == int(first[b"s"]) * int(first[b"v"]) * 4
            decoded.append((first, raw) if pixels else first)
            first = None
            pending.clear()
    assert first is None
    return decoded


def check_cursor(data, cols, rows, start_row):
    """Small model of the emitted subset, run on ASCII fixture labels only."""
    row, col, offset, placements = start_row, 0, 0, 0
    while offset < len(data):
        apc = APC.match(data, offset)
        csi = CSI.match(data, offset)
        osc = OSC.match(data, offset)
        if apc:
            control = dict(part.split(b"=", 1) for part in apc[1].split(b","))
            if b"a" in control:
                assert row + int(control[b"r"]) < rows, (row, control)
                assert col + int(control[b"c"]) < cols, (col, control)
                placements += 1
            offset = apc.end()
        elif osc:
            offset = osc.end()  # Hyperlink framing occupies no terminal cells.
        elif csi:
            n, op = int(csi[0][2:-1]), csi[0][-1:]
            if op == b"A":
                assert row >= n, "cursor-up clipped above reserved row"
                row -= n
            elif op == b"B":
                assert row + n < rows, "cursor-down clipped"
                row += n
            elif op == b"G":
                col = n - 1
            offset = csi.end()
        else:
            ch = data[offset]
            assert ch != 27, "unexpected terminal command"
            if ch == 13:
                col = 0
            elif ch == 10:
                row = min(rows - 1, row + 1)
            else:
                assert 32 <= ch < 127, "ASCII fixtures required for cursor model"
                col += 1
                assert col < cols, "right-edge autowrap"
            offset += 1
    assert col == 0, "prompt would begin mid-line"
    return placements


def main():
    many = ROOT / "img-test/generated/many"
    assert many.is_dir(), "Run target/release/examples/fixtures first"
    check_exit_readiness_gap()
    runs = 1
    for cols, rows in [(80, 24), (80, 8), (12, 8), (200, 50)]:
        code, data, err, _ = capture(["--grid", "--preview-limit=64", many], cols=cols, rows=rows, pixels=(cols * 8, rows * 16))
        assert code == 0 and not err, err
        assert len(images(data)) == 40
        for start in [0, rows - 1]:
            assert check_cursor(data, cols, rows, start) == 40
        runs += 1
    code, data, err, _ = capture(["--grid", "--preview-limit=2", many])
    assert code == 0 and len(images(data)) == 3 and not err
    text = CSI.sub(b"", APC.sub(b"", data))
    for i in range(40):
        assert f"image-{i:02}.png@".encode() in text
    runs += 1
    # Large cell pixels no longer hit the former 8 MiB cap at forty entries.
    # Pixels are counted uncompressed; flat fixtures compress far below that.
    code, data, err, _ = capture(["--grid", "--preview-limit=64", many], pixels=(2560, 1920))
    frames = images(data, pixels=True)
    assert code == 0 and len(frames) == 40 and not err
    assert sum(len(raw) for _, raw in frames) > 8 * 1024 * 1024
    assert sum(len(m[0]) for m in APC.finditer(data)) <= 128 * 1024 * 1024
    runs += 1
    for args, env, cols, rows, reason in [
        (["--no-images"], {}, 80, 24, b"--no-images"), (["-1"], {}, 80, 24, b"text lines"),
        (["-l", "--no-images"], {}, 80, 24, b"long output"), (["--protocol=none"], {}, 80, 24, b"--protocol=none"),
        ([], {"TMUX": "test"}, 80, 24, b"multiplexer"), ([], {"SSH_CONNECTION": "remote"}, 80, 24, b"SSH session"),
        ([], {"TERM": "dumb", "TERM_PROGRAM": "unknown"}, 80, 24, b"unknown terminal"),
        ([], {}, 11, 24, b"too small"), ([], {}, 80, 5, b"too small"),
    ]:
        code, data, err, _ = capture(["--grid", *args, many], environment=env, cols=cols, rows=rows)
        assert code == 0
        if not args and not env and rows == 5:
            assert len(images(data)) == 40  # Long fallback miniatures still fit.
        else:
            assert b"\x1b" not in data
        # Every explicit grid request that cannot apply explains itself once;
        # detection limits also name the explicit override.
        assert err.startswith(b'lsa: --grid ignored:') and err.count(b'\n') == 1 and reason in err, err
        assert (b"--protocol=kitty" in err) == bool(env), err
        runs += 1
    # SSH sessions keep text by default, like links; an explicit protocol forces
    # graphics, and ordinary listings print no notice.
    for name in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]:
        code, data, err, _ = capture([many], environment={name: "remote"})
        assert code == 0 and not err and not images(data) and b"image-00.png" in data
        code, data, err, _ = capture(["--protocol=kitty", "--grid", many], environment={name: "remote"})
        assert code == 0 and not err and len(images(data)) == 40
        runs += 1
    # Rex supports Kitty graphics (user-verified), so either of its hints
    # enables graphics without an override. A nested multiplexer, SSH or a dumb
    # TERM still selects text, with the usual single --grid notice.
    for env in [{"TERM_PROGRAM": "rex", "TERM": "xterm-rex"}, {"TERM_PROGRAM": "rex", "TERM": "xterm-256color"},
                {"TERM_PROGRAM": None, "TERM": "xterm-rex"}]:
        for args in [[], ["--grid"]]:
            code, data, err, _ = capture([*args, many], environment=env)
            assert code == 0 and not err and len(images(data)) == 40, (env, args, err)
            # The automatic path emits exactly what the user checked with the override.
            assert data == capture(["--protocol=kitty", *args, many], environment=env)[1]
            runs += 1
    # Terminals that claim support, from a version that keeps images in place.
    for env in [{"TERM_PROGRAM": "WezTerm", "TERM_PROGRAM_VERSION": "20240203-110809-5046fc22"},
                {"TERM_PROGRAM": "iTerm.app", "TERM_PROGRAM_VERSION": "3.7.10"},
                {"TERM_PROGRAM": None, "KONSOLE_VERSION": "251201"}]:
        code, data, err, _ = capture([many], environment={"TERM": "xterm-256color", **env})
        assert code == 0 and not err and len(images(data)) == 40, (env, err)
        runs += 1
    for env in [{"TERM_PROGRAM": "iTerm.app", "TERM_PROGRAM_VERSION": "3.5.0"}, {"NVIM": "/tmp/nvim.sock"}]:
        code, data, err, _ = capture([many], environment={"TERM": "xterm-256color", **env})
        assert code == 0 and not err and not images(data) and b"image-00.png" in data, env
        runs += 1
    for env, reason in [({"TERM_PROGRAM": "rex", "TERM": "tmux-256color", "TMUX": "test"}, b"multiplexer"),
                        ({"TERM_PROGRAM": "rex", "TERM": "xterm-rex", "SSH_TTY": "/dev/pts/1"}, b"SSH session"),
                        ({"TERM_PROGRAM": "rex", "TERM": "dumb"}, b"unknown terminal")]:
        code, data, err, _ = capture(["--grid", many], environment=env)
        assert code == 0 and not images(data) and b"image-00.png" in data, env
        assert err.startswith(b"lsa: --grid ignored:") and reason in err and err.count(b"\n") == 1, err
        runs += 1
    code, data, err, _ = capture(["--grid", ROOT / "img-test/generated"])
    assert code == 0 and len(images(data)) == 15 and not err, err
    runs += 1
    with tempfile.TemporaryDirectory(dir=ROOT / "target", prefix="pty-inputs-") as temp:
        temp = Path(temp)
        (temp / "oversized.png").touch()
        with (temp / "oversized.png").open("wb") as file:
            file.truncate(32 * 1024 * 1024 + 1)
        os.mkfifo(temp / "fifo.png")
        (temp / "linked-fifo.png").symlink_to("fifo.png")
        code, data, err, _ = capture(["--grid", temp])
        assert code == 0 and len(images(data)) == 3 and not err, err
        assert b"fifo.png|" in data and b"oversized.png" in data
        runs += 1
    print(f"{runs} PTY checks passed; frames, budgets, fallback, cursor bounds, modes, and special files. Visual rendering unverified.")


if __name__ == "__main__":
    main()
