#!/usr/bin/env python3
"""Drive `rustudio --serve` with a list of commands; print each reply and its time.
usage: drive.py BINARY COMMANDS.jsonl   (env passes through, e.g. VK_ICD_FILENAMES)"""
import json, subprocess, sys, time, threading, os
binary, script = sys.argv[1], sys.argv[2]
t0 = time.time()
p = subprocess.Popen([binary, "--serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=open(os.environ.get("STDERR_LOG", "/dev/null"), "w"), text=True)
peak = [0]
def watch():
    while p.poll() is None:
        try:
            for l in open(f"/proc/{p.pid}/status"):
                if l.startswith("VmRSS:"): peak[0] = max(peak[0], int(l.split()[1]) // 1024)
        except OSError: pass
        time.sleep(0.05)
threading.Thread(target=watch, daemon=True).start()
def mem_report(pid):
    """RSS by mapping (smaps): which library / heap / GPU buffers hold memory."""
    agg, name = {}, None
    for l in open(f"/proc/{pid}/smaps"):
        f = l.split()
        if len(f) >= 5 and "-" in f[0] and not l.startswith(("Rss", "Size")):
            name = f[5] if len(f) > 5 else "[anon]"
            name = name.rsplit("/", 1)[-1]
        elif f[0] == "Rss:":
            agg[name] = agg.get(name, 0) + int(f[1])
    top = sorted(agg.items(), key=lambda x: -x[1])[:10]
    if os.environ.get("MEMFD"):
        sizes, cur = [], None
        for l in open(f"/proc/{pid}/smaps"):
            f = l.split()
            if "-" in f[0] and len(f) >= 5 and not l.startswith(("Rss", "Size")):
                cur = "memfd" in l
            elif f[0] == "Rss:" and cur:
                sizes.append(int(f[1]) // 1024)
        sizes.sort(reverse=True)
        print(f"           memfd: {len(sizes)} maps, largest MB: {sizes[:25]}")
    print("           mem: " + ", ".join(f"{k} {v//1024}MB" for k, v in top))

def reply():
    while True:
        line = p.stdout.readline()
        if not line: sys.exit(f"rustudio exited ({p.wait()})")
        if line.startswith("{"): return json.loads(line)  # (wrappers like heaptrack print too)
r = reply(); print(f"{time.time()-t0:6.2f}s  ready  {json.dumps(r)}")
for line in open(script):
    if line.startswith("#mem"):
        mem_report(p.pid); continue
    if not line.strip() or line.startswith("#"): continue
    cmd = json.loads(line); s = time.time()
    p.stdin.write(json.dumps(cmd) + "\n"); p.stdin.flush()
    r = reply()
    out = r.pop("output", None)
    print(f"{time.time()-s:6.2f}s  {cmd['cmd']:<10} {json.dumps(r)[:300]}")
    for o in (out or [])[-8:]: print(f"           | {o['level']}: {o['text'][:160]}")
p.stdin.close(); p.wait()
print(f"total {time.time()-t0:.2f}s, peak RSS {peak[0]} MB")
