#!/usr/bin/env python3
"""Benchmarks on a connected iPhone or iPad, compared with the last accepted numbers.

    scripts/bench_phone.py                 run every scene and compare
    scripts/bench_phone.py 2d-20k pbr      only these scenes
    scripts/bench_phone.py --save          accept the results as the new baseline
    scripts/bench_phone.py --list          the scenes

Builds the bench examples, signs them with a development profile already on this Mac (it never
creates one or talks to Apple), installs each as `com.palmkiln.bench`, runs it and removes it.
The phone has to be unlocked, trusted by this Mac and in Developer Mode; keep it on a desk,
charged, out of Low Power Mode. Baselines are `benches/phone/<model>.json`, one per model;
every run is also kept in `target/bench_phone/`. Exits 1 if something got slower.

Python 3.9+, standard library only.
"""

import argparse
import datetime
import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BUNDLE = "com.palmkiln.bench"
TARGET = "aarch64-apple-ios"
# Slower by more than this share, and by more than this many milliseconds, is a slowdown.
SHARE, FLOOR_MS = 0.10, 0.15

# name: (example, environment)
SCENES = {
    "2d-5k": ("bench2d", {"WAVES": "5"}),
    "2d-20k": ("bench2d", {"WAVES": "20"}),
    "2d-50k": ("bench2d", {"WAVES": "50"}),
    "lights": ("lights", {}),
    "3d-10k": ("bench3d", {"COUNT": "10000"}),
    "3d-10k-shadows": ("bench3d", {"COUNT": "10000", "SHADOWS": "1"}),
    "3d-group-160k": ("bench3d", {"COUNT": "160000", "GROUP": "1"}),
    "pbr": ("model_viewer", {}),
}
FEATURES = "3d,pbr"
# What is compared: field of the [bench] line, statistic.
MEASURES = [("game", "avg"), ("render-cpu", "avg"), ("gpu", "avg"), ("frame", "p95")]


def run(args, **kw):
    return subprocess.run(args, text=True, capture_output=True, **kw)


def fail(msg):
    sys.exit(f"bench_phone: {msg}")


def devicectl(*args, check=True):
    with tempfile.NamedTemporaryFile(suffix=".json") as f:
        p = run(["xcrun", "devicectl", *args, "--quiet", "--json-output", f.name])
        try:
            out = json.load(f)
        except ValueError:
            out = {}
    if check and p.returncode:
        err = out.get("error", {}).get("userInfo", {}).get("NSLocalizedDescription", {}).get("string") or p.stderr.strip()
        fail(f"devicectl {' '.join(args[:3])}: {err}")
    return out.get("result", {})


def find_device(name):
    found = []
    for d in devicectl("list", "devices").get("devices", []):
        hw, props = d.get("hardwareProperties", {}), d.get("deviceProperties", {})
        if hw.get("reality") != "physical" or hw.get("platform") not in ("iOS", "iPadOS"):
            continue
        if d.get("connectionProperties", {}).get("pairingState") != "paired":
            continue
        if name and name not in (props.get("name"), hw.get("udid"), d.get("identifier")):
            continue
        found.append({"id": d["identifier"], "udid": hw.get("udid"), "name": props.get("name"), "model": hw.get("productType"), "os": props.get("osVersionNumber")})
    if not found:
        fail(f"no iPhone or iPad {name!r} connected" if name else "no iPhone or iPad connected")
    if len(found) > 1:
        fail("more than one device: pick one with --device " + ", ".join(repr(d["name"]) for d in found))
    return found[0]


def find_profile(udid):
    """A development profile for this device that covers BUNDLE, and its certificates' hashes."""
    dirs = ["~/Library/Developer/Xcode/UserData/Provisioning Profiles", "~/Library/MobileDevice/Provisioning Profiles"]
    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    identities = run(["security", "find-identity", "-v", "-p", "codesigning"]).stdout
    for d in map(os.path.expanduser, dirs):
        for f in sorted(os.listdir(d)) if os.path.isdir(d) else []:
            if not f.endswith(".mobileprovision"):
                continue
            path = os.path.join(d, f)
            p = subprocess.run(["security", "cms", "-D", "-i", path], capture_output=True)
            if p.returncode:
                continue
            info = plistlib.loads(p.stdout)
            ent = info["Entitlements"]
            app = ent["application-identifier"].split(".", 1)[1]
            covers = app == BUNDLE or (app.endswith("*") and BUNDLE.startswith(app[:-1]))
            if not covers or not ent.get("get-task-allow") or info["ExpirationDate"] < now or udid not in info.get("ProvisionedDevices", []):
                continue
            for cert in info["DeveloperCertificates"]:
                sha = hashlib.sha1(cert).hexdigest().upper()
                if sha in identities:
                    return path, info, sha
    fail(f"no development profile on this Mac covers {BUNDLE} on this device. Run any app of yours on it from Xcode once (automatic signing makes a wildcard profile), then try again")


def bundle(example, profile, info, identity, out):
    app = os.path.join(out, f"{example}.app")
    os.makedirs(app)
    shutil.copy(os.path.join(ROOT, "target", TARGET, "release", "examples", example), os.path.join(app, example))
    with open(os.path.join(ROOT, "examples/hello/ios/Info.plist"), "rb") as f:
        plist = plistlib.load(f)
    plist.update(CFBundleIdentifier=BUNDLE, CFBundleExecutable=example, CFBundleName="Bench", CFBundleDisplayName="Bench", CFBundleShortVersionString="0.1.0", CFBundleVersion="1", CFBundleSupportedPlatforms=["iPhoneOS"], UIDeviceFamily=[1, 2])
    # The colour is in an asset catalog that isn't built here.
    plist["UILaunchScreen"] = {}
    with open(os.path.join(app, "Info.plist"), "wb") as f:
        plistlib.dump(plist, f)
    shutil.copy(profile, os.path.join(app, "embedded.mobileprovision"))
    team = info["TeamIdentifier"][0]
    entitlements = os.path.join(out, "entitlements.plist")
    with open(entitlements, "wb") as f:
        plistlib.dump({"application-identifier": f"{team}.{BUNDLE}", "com.apple.developer.team-identifier": team, "get-task-allow": True}, f)
    p = run(["codesign", "--force", "--sign", identity, "--entitlements", entitlements, "--generate-entitlement-der", app])
    if p.returncode:
        fail(f"codesign: {p.stderr.strip()}")
    return app


def parse(line):
    """`[bench] frames=.. fps=.. | game ms avg=.. p50=.. | ...` as a dictionary."""
    head, *parts = line.split(" | ")
    out = {k: float(v) for k, v in re.findall(r"(\w+)=([\d.]+)", head)}
    for part in parts:
        if m := re.match(r"([\w-]+) ms (.*)", part):
            out[m[1]] = {k: float(v) for k, v in re.findall(r"(\w+)=([\d.]+)", m[2])}
        else:
            out.update({k: float(v) for k, v in re.findall(r"(\w+)=([\d.]+)", part)})
    return out


def check_awake(device):
    """Stop with a useful message when the device can't run anything now."""
    r = devicectl("device", "info", "lockState", "--device", device["id"], check=False)
    if not r:
        fail(f"{device['name']} is paired but can't be reached. Wake it, or connect it with a cable")
    if r.get("passcodeRequired"):
        fail(f"{device['name']} is locked: unlock it and leave it on")


def measure(device, example, env, secs):
    env = {**env, "PK_BENCH": str(secs), "PK_BENCH_WARMUP": "3", "PK_MUTE": "1"}
    args = ["xcrun", "devicectl", "device", "process", "launch", "--device", device["id"], "--console", "--terminate-existing", "--environment-variables", json.dumps(env), BUNDLE]
    try:
        p = run(args, timeout=secs + 60)
        text = p.stdout + p.stderr
    except subprocess.TimeoutExpired as e:
        text = "".join(x.decode() if isinstance(x, bytes) else x or "" for x in (e.stdout, e.stderr))
        text += "\n(it launched but didn't finish: the screen probably went off, which pauses the game)"
    lines = [l for l in text.splitlines() if "[bench] frames=" in l]
    if not lines:
        return None, "\n".join(text.strip().splitlines()[-8:])
    return parse(lines[-1][lines[-1].index("[bench]"):]), None


def compare(old, new):
    """(measure, before, after) for what got slower and what got faster."""
    slower, faster = [], []
    for scene, r in new.items():
        for field, stat in MEASURES:
            a, b = old.get(scene, {}).get(field, {}).get(stat), r.get(field, {}).get(stat)
            if a is None or b is None or abs(b - a) <= max(FLOOR_MS, a * SHARE):
                continue
            (slower if b > a else faster).append((f"{scene} {field} {stat}", a, b))
    return slower, faster


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("scenes", nargs="*", metavar="scene")
    ap.add_argument("--device", help="its name or UDID, when several are connected")
    ap.add_argument("--secs", type=int, default=8, help="seconds measured per scene (default 8)")
    ap.add_argument("--save", action="store_true", help="make the results the baseline")
    ap.add_argument("--keep", action="store_true", help="leave the last app on the device")
    ap.add_argument("--list", action="store_true")
    a = ap.parse_args()
    if a.list:
        for n, (ex, env) in SCENES.items():
            print(f"{n:16} {ex} {' '.join(f'{k}={v}' for k, v in env.items())}")
        return
    unknown = [s for s in a.scenes if s not in SCENES]
    if unknown:
        fail(f"no scene {', '.join(unknown)} (--list shows them)")
    scenes = {n: SCENES[n] for n in (a.scenes or SCENES)}
    device = find_device(a.device)
    print(f"{device['name']}: {device['model']}, iOS {device['os']}")
    check_awake(device)
    profile, info, identity = find_profile(device["udid"])
    examples = sorted({ex for ex, _ in scenes.values()})
    build = ["cargo", "build", "--release", "-p", "palmkiln", "--features", FEATURES, "--target", TARGET]
    for ex in examples:
        build += ["--example", ex]
    if subprocess.run(build, cwd=ROOT, env={**os.environ, "IPHONEOS_DEPLOYMENT_TARGET": "16.0"}).returncode:
        fail("the build failed")

    results, problems = {}, []
    with tempfile.TemporaryDirectory() as tmp:
        try:
            for ex in examples:
                devicectl("device", "install", "app", "--device", device["id"], bundle(ex, profile, info, identity, os.path.join(tmp, ex)))
                for name, (e, env) in scenes.items():
                    if e != ex:
                        continue
                    check_awake(device)
                    r, err = measure(device, ex, env, a.secs)
                    if r is None:
                        problems.append(f"{name}: no result\n{err}")
                        print(f"{name:16} failed")
                        continue
                    results[name] = r
                    note = "  (Low Power Mode or hot: not a fair run)" if r.get("constrained") else ""
                    ms = lambda f, s: f"{r[f][s]:6.2f}" if r.get(f) else "   n/a"
                    print(f"{name:16} fps {r['fps']:6.1f}  game {ms('game', 'avg')}  render {ms('render-cpu', 'avg')}  gpu {ms('gpu', 'avg')}  frame p95 {ms('frame', 'p95')} ms{note}")
                    time.sleep(2)
        finally:
            if not a.keep:
                devicectl("device", "uninstall", "app", "--device", device["id"], BUNDLE, check=False)

    commit = run(["git", "-C", ROOT, "describe", "--always", "--dirty"]).stdout.strip()
    report = {"model": device["model"], "os": device["os"], "commit": commit, "date": datetime.date.today().isoformat(), "secs": a.secs, "scenes": results}
    keep = os.path.join(ROOT, "target/bench_phone")
    os.makedirs(keep, exist_ok=True)
    with open(os.path.join(keep, f"{device['model']}-{time.strftime('%Y%m%d-%H%M%S')}.json"), "w") as f:
        json.dump(report, f, indent=1)

    base_path = os.path.join(ROOT, "benches/phone", f"{device['model']}.json")
    base = json.load(open(base_path)) if os.path.exists(base_path) else None
    slower = []
    if base:
        slower, faster = compare(base["scenes"], results)
        for title, items in (("slower", slower), ("faster", faster)):
            for what, x, y in items:
                print(f"{title}: {what} {x:.2f} -> {y:.2f} ms ({(y / x - 1) * 100 if x else 100:+.0f}%)")
        if not slower and not faster:
            print(f"no change from {base['commit']} ({base['date']})")
    for p in problems:
        print(p)
    if a.save and results:
        if any(r.get("constrained") for r in results.values()):
            fail("not saved: the device was in Low Power Mode or hot")
        merged = {**(base or {}), **report, "scenes": {**(base or {}).get("scenes", {}), **results}}
        with open(base_path, "w") as f:
            json.dump(merged, f, indent=1, sort_keys=True)
            f.write("\n")
        print(f"saved {os.path.relpath(base_path, ROOT)}")
    elif not base:
        print("no baseline for this model yet: --save makes one")
    sys.exit(1 if problems or (slower and not a.save) else 0)


if __name__ == "__main__":
    main()
