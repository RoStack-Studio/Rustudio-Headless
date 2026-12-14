#!/usr/bin/env python3
"""End-to-end check of `rustudio --serve`: starts it, drives the core commands
and fails on any reply that isn't what PROTOCOL.md says.
usage: smoke.py BINARY [WORKDIR]   (needs no GPU, network or Studio content)"""
import json, os, subprocess, sys, tempfile

binary = sys.argv[1]
work = sys.argv[2] if len(sys.argv) > 2 else tempfile.mkdtemp()
env = dict(os.environ, RUSTUDIO_NO_AUDIO="1", RUSTUDIO_NO_UPDATE_CHECK="1")
p = subprocess.Popen([binary, "--serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.DEVNULL, text=True, env=env)


def read():
    line = p.stdout.readline()
    if not line:
        sys.exit(f"FAIL: server exited (code {p.wait()})")
    return json.loads(line)


def call(cmd, **fields):
    p.stdin.write(json.dumps({"cmd": cmd, "id": cmd, **fields}) + "\n")
    p.stdin.flush()
    r = read()
    if not r.get("ok") or r.get("id") != cmd:
        sys.exit(f"FAIL: {cmd}: {r}")
    print(f"ok  {cmd:<8} {r.get('ms', '')} ms")
    return r


def expect(cond, what):
    if not cond:
        sys.exit(f"FAIL: {what}")


ready = read()
expect(ready.get("ready") and ready.get("protocol") == 1, f"ready line: {ready}")
call("ping")
v = call("version")
expect(v["protocol"] == 1 and v["rustudio"], f"version: {v}")
call("new")
r = call("luau", code="local p = Instance.new('Part'); p.Name = 'SmokePart'; p.Parent = workspace; return 'made'")
expect(r.get("result") == "made", f"luau result: {r}")
place = os.path.join(work, "smoke.rbxlx")
call("save", path=place)
call("new")
r = call("open", path=place)
expect(r.get("lossless") is True, f"open: {r}")
r = call("luau", code="return workspace:FindFirstChild('SmokePart') ~= nil")
expect(r.get("result") is True, f"part survived save/open: {r}")
call("run")
r = call("luau", side="server", code="print('hello from server')")
r = call("step", seconds=0.5)
expect(r.get("playing") is not None and r.get("game_time", 0) >= 0.5, f"step: {r}")
out = call("output", since=0)["output"]
expect(any("hello from server" in str(l) for l in out), f"server print in output: {out[-5:]}")
call("stop")
call("stats")
r = None
p.stdin.write(json.dumps({"cmd": "nope"}) + "\n"); p.stdin.flush()
r = read()
expect(r.get("ok") is False and r.get("error"), f"unknown command must fail: {r}")
call("quit")
expect(p.wait(timeout=30) == 0, "clean exit")
print("PASS")
