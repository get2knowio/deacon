import json, sys, os, re
G = "<G>"
cid = sys.argv[1]
R = f"{G}/runs/{cid}"

def rd(side, name):
    p = f"{R}/{side}/{name}"
    try:
        return open(p).read()
    except FileNotFoundError:
        return None

def norm(s, side):
    if s is None: return None
    return s.replace(f"{R}/{side}", "<R>")

def loadj(side, name):
    s = norm(rd(side, name), side)
    if not s: return None
    try:
        return json.loads(s)
    except Exception:
        # take last JSON line
        for line in reversed(s.strip().splitlines()):
            try: return json.loads(line)
            except Exception: pass
        return {"__unparsed__": s[-400:]}

def diff(a, b, path="", out=None):
    if out is None: out = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in list(a.keys()) + [k for k in b if k not in a]:
            if k not in a: out.append((path + "." + k, "<absent>", b[k]))
            elif k not in b: out.append((path + "." + k, a[k], "<absent>"))
            else: diff(a[k], b[k], path + "." + k, out)
    elif a != b:
        out.append((path, a, b))
    return out

def show(title, a, b):
    d = diff(a, b)
    print(f"== {title}: {'IDENTICAL' if not d else str(len(d)) + ' diff(s)'}")
    for p, x, y in d:
        sx, sy = json.dumps(x)[:300], json.dumps(y)[:300]
        print(f"   {p}\n      ref:    {sx}\n      deacon: {sy}")

for side in ("ref", "deacon", "deacon_warm"):
    for step in ("rc", "up", "exec", "exec_env", "down", "build"):
        rc = rd(side, step + ".rc")
        if rc is not None:
            print(f"{side:6} {step:8} exit={rc.strip()}")
w = rd("deacon_warm", "exec.out")
if w is not None: print("deacon_warm exec stdout:", norm(w, "deacon_warm").strip().replace("\n", " | "))
xw = norm(rd("deacon_warm", "exec_env.out"), "deacon_warm"); xr = norm(rd("ref", "exec_env.out"), "ref")
if xw is not None and xr is not None:
    ign = {"HOSTNAME", "REMOTE_CONTAINERS_IPC", "REMOTE_CONTAINERS_SOCKETS", "SHLVL", "_", "OLDPWD", "TERM"}
    ew = {k: v for k, v in (l.split("=", 1) for l in xw.splitlines() if "=" in l) if k not in ign}
    er = {k: v for k, v in (l.split("=", 1) for l in xr.splitlines() if "=" in l) if k not in ign}
    show("WARM exec env (ref vs deacon_warm)", er, ew)
a, b = loadj("ref", "rc.out"), loadj("deacon", "rc.out")
if a is not None or b is not None:
    show("read-configuration", a, b)
a, b = loadj("ref", "up.out"), loadj("deacon", "up.out")
if a is not None or b is not None:
    if isinstance(a, dict): a = {k: v for k, v in a.items()}
    show("up result", a, b)
for step in ("exec",):
    x, y = norm(rd("ref", step + ".out"), "ref"), norm(rd("deacon", step + ".out"), "deacon")
    if x is not None or y is not None:
        print(f"== exec stdout: {'IDENTICAL' if x == y else 'DIFFERENT'}")
        if x != y:
            print("   ref:\n" + "".join("      " + l + "\n" for l in (x or "").splitlines()))
            print("   deacon:\n" + "".join("      " + l + "\n" for l in (y or "").splitlines()))
x, y = norm(rd("ref", "exec_env.out"), "ref"), norm(rd("deacon", "exec_env.out"), "deacon")
if x is not None and y is not None:
    ex = dict(l.split("=", 1) for l in x.splitlines() if "=" in l)
    ey = dict(l.split("=", 1) for l in y.splitlines() if "=" in l)
    ign = {"HOSTNAME", "REMOTE_CONTAINERS_IPC", "REMOTE_CONTAINERS_SOCKETS", "SHLVL", "_", "OLDPWD", "TERM"}
    show("exec env", {k: v for k, v in ex.items() if k not in ign}, {k: v for k, v in ey.items() if k not in ign})

def insp(side):
    j = loadj(side, "inspect.json")
    if not j: return None
    c = j[0]
    labels = dict(c["Config"].get("Labels") or {})
    meta = labels.pop("devcontainer.metadata", None)
    for k in list(labels):
        if k.startswith("com.docker.compose") or k.startswith("org.opencontainers") or k in ("version",):
            labels.pop(k)
    hc = c["HostConfig"]
    mounts = sorted([(m["Type"], m.get("Destination"), re.sub(r"[0-9a-f]{64}", "<vol>", m.get("Source", "")) if m["Type"] != "volume" else (m.get("Name") if len(m.get("Name",""))<64 else "<anon>"), m.get("RW")) for m in c["Mounts"]], key=str)
    return {
        "User": c["Config"]["User"],
        "Env": sorted(c["Config"]["Env"] or []),
        "Cmd": c["Config"]["Cmd"], "Entrypoint": c["Config"]["Entrypoint"],
        "WorkingDir": c["Config"]["WorkingDir"],
        "Labels(non-metadata)": labels,
        "metadata": json.loads(meta) if meta else None,
        "Mounts": [list(m) for m in mounts],
        "CapAdd": hc.get("CapAdd"), "SecurityOpt": hc.get("SecurityOpt"), "Privileged": hc.get("Privileged"),
        "Init": hc.get("Init"), "PortBindings": hc.get("PortBindings"), "NetworkMode": hc.get("NetworkMode") if not hc.get("NetworkMode","").startswith("container:") else "container:<id>",
        "ImageName": c["Config"]["Image"],
        "State": c["State"]["Status"],
    }
a, b = insp("ref"), insp("deacon")
if a is not None or b is not None:
    show("container inspect (subset)", a, b)

def binsp(side):
    j = loadj(side, "build_image.json")
    if not j: return None
    c = j[0]["Config"]
    labels = dict(c.get("Labels") or {})
    meta = labels.pop("devcontainer.metadata", None)
    return {"User": c.get("User"), "Env": sorted(c.get("Env") or []), "Labels": labels,
            "metadata": json.loads(meta) if meta else None, "Entrypoint": c.get("Entrypoint"), "Cmd": c.get("Cmd")}
a, b = binsp("ref"), binsp("deacon")
if a is not None or b is not None:
    show("build image (subset)", a, b)
a, b = loadj("ref", "build.out"), loadj("deacon", "build.out")
if a is not None or b is not None:
    show("build result", a, b)
