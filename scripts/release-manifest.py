#!/usr/bin/env python3
"""The public release's manifests and its GitHub body.

  release-manifest.py <dir with the files> <name> <commit> <notes dir> <vt-ok file> <repo>
  release-manifest.py --body <dir> <repo> [sha256 scanned on VirusTotal ...]

The directory holds what the release has of:
  AlptraTV_<name>_<arch>_setup.exe and AlptraTV_<name>_<arch>.zip (x64, arm64) -> release.json
  AlptraTV_<name>_x86_64.AppImage (and _aarch64)                              -> release-linux.json
  AlptraTV_<name>_universal.dmg                                                -> release-macos.json
release.json keeps the shape the 1.5 versions read strictly; the other two list one package per
architecture. Writes the manifests and <dir>/body.md. The notes are checked as the program checks them.
"""
import datetime
import hashlib
import json
import os
import re
import sys
import unicodedata

WINDOWS = [("x64", "most PCs (Intel, AMD)"), ("arm64", "Windows on ARM (Snapdragon)")]
LINUX = [("x64", "x86_64", "most PCs"), ("arm64", "aarch64", "ARM computers")]
OTHER_LANGS = [("tr", "Türkçe", "Yenilikler"), ("de", "Deutsch", "Neuigkeiten")]
MAX_NOTES = 4000


def fail(msg):
    print("::error::" + msg)
    sys.exit(1)


def notes_of(folder, lang, required):
    path = os.path.join(folder, lang + ".txt")
    if not os.path.exists(path):
        if required:
            fail(f"{path} is missing")
        return None
    text = open(path, encoding="utf-8").read().replace("\r\n", "\n").strip()
    if not text:
        fail(f"{path} is empty")
    if len(text.encode()) > MAX_NOTES:
        fail(f"{path}: more than {MAX_NOTES} bytes")
    for ch in text:
        if ch != "\n" and unicodedata.category(ch)[0] == "C":
            fail(f"{path}: control characters other than newlines")
    return text


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def code_of(name):
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", name)
    if not m:
        fail(f"version {name!r} is not three numbers")
    major, minor, patch = (int(x) for x in m.groups())
    if minor > 99 or patch > 99:
        fail("minor and patch must be at most 99")
    return major * 10000 + minor * 100 + patch


def entry(folder, file):
    path = os.path.join(folder, file)
    if not os.path.exists(path):
        return None
    return {"file": file, "sha256": sha256(path), "size": os.path.getsize(path)}


def windows_files(folder, name):
    files = {}
    for arch, _ in WINDOWS:
        pair = {kind: e for kind, suffix in (("setup", "_setup.exe"), ("zip", ".zip"))
                if (e := entry(folder, f"AlptraTV_{name}_{arch}{suffix}"))}
        if pair and len(pair) != 2:
            fail(f"windows {arch}: setup and zip must both exist")
        if pair:
            files[arch] = pair
    if files and "x64" not in files:
        fail("windows: the x64 files are missing")
    return files


def linux_files(folder, name):
    files = {arch: {"package": e} for arch, machine, _ in LINUX
             if (e := entry(folder, f"AlptraTV_{name}_{machine}.AppImage"))}
    if files and "x64" not in files:
        fail("linux: the x86_64 AppImage is missing")
    return files


def macos_files(folder, name):
    e = entry(folder, f"AlptraTV_{name}_universal.dmg")
    return {"universal": {"package": e}} if e else {}


MANIFESTS = [("windows", "release.json", windows_files),
             ("linux", "release-linux.json", linux_files),
             ("macos", "release-macos.json", macos_files)]


def size_text(n):
    return f"{n / 1_000_000:.0f} MB"


def render_body(manifests, vt_ok, repo):
    """English first; the other languages folded (GitHub has no tabs)."""
    first = next(iter(manifests.values()))
    name, notes = first["name"], first["notes"]
    body = ["## What's new", "", notes["en"], ""]
    if repo.endswith("/alptra-tv-windows"):
        body = ["> Alptra TV has moved to [alptra-tv-desktop](https://github.com/xacnio/alptra-tv-desktop), with Linux and",
                "> macOS beside Windows. This release takes the 1.x versions there; later ones come from there.", ""] + body
    for lang, label, title in OTHER_LANGS:
        if lang in notes:
            body += [f"<details><summary><b>{label}</b></summary>", "", f"### {title}", "", notes[lang], "", "</details>", ""]
    rows = []
    if "windows" in manifests:
        files = manifests["windows"]["files"]
        # The zip stays in release.json for the 1.x updater but is not listed for download.
        for arch, label in WINDOWS:
            if arch in files:
                extra = ". **Not sure? Take this one.**" if arch == "x64" else ""
                rows.append((files[arch]["setup"], f"Windows installer, {label}{extra}"))
    if "linux" in manifests:
        files = manifests["linux"]["files"]
        rows += [(files[arch]["package"], f"Linux AppImage, {label}") for arch, _, label in LINUX if arch in files]
    if "macos" in manifests:
        rows.append((manifests["macos"]["files"]["universal"]["package"], "macOS 13 or later, Apple silicon and Intel"))
    body += ["## Download", "", "| File | For | Size | VirusTotal |", "|---|---|---|---|"]
    for a, what in rows:
        url = f"https://github.com/{repo}/releases/download/v{name}/{a['file']}"
        vt = f"[Scan](https://www.virustotal.com/gui/file/{a['sha256']})" if a["sha256"] in vt_ok else "&mdash;"
        body.append(f"| [{a['file']}]({url}) | {what} | {size_text(a['size'])} | {vt} |")
    body += [""]
    if "windows" in manifests:
        body += ["Windows 10 (version 2004) or later. If SmartScreen stops the first start, click **More info**, then **Run anyway**.", ""]
    if "macos" in manifests:
        body += ["macOS: the first time, right-click Alptra TV in Applications and choose **Open**.", ""]
    body += ["<details><summary>SHA-256 checksums</summary>", "", "```"]
    body += [f"{a['sha256']}  {a['file']}" for a, _ in rows]
    body += ["```", "", "</details>", ""]
    return "\n".join(body)


def read_manifests(folder):
    return {platform: json.load(open(os.path.join(folder, file), encoding="utf-8"))
            for platform, file, _ in MANIFESTS if os.path.exists(os.path.join(folder, file))}


def main():
    if sys.argv[1] == "--body":
        sys.stdout.write(render_body(read_manifests(sys.argv[2]), set(sys.argv[4:]), sys.argv[3]))
        return
    out, name, commit, notes_dir, vt_file, repo = sys.argv[1:7]
    code = code_of(name)
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        fail("bad commit")
    notes = {lang: t for lang, req in (("tr", True), ("en", True), ("de", False))
             if (t := notes_of(notes_dir, lang, req)) is not None}
    vt_ok = set(open(vt_file).read().split()) if os.path.exists(vt_file) else set()
    date = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    manifests = {}
    for platform, file, files_of in MANIFESTS:
        files = files_of(out, name)
        if not files:
            continue
        manifest = {"v": 1, "platform": platform, "code": code, "name": name, "commit": commit,
                    "date": date, "files": files, "notes": notes}
        with open(os.path.join(out, file), "w", encoding="utf-8") as f:
            json.dump(manifest, f, ensure_ascii=False, indent=2)
            f.write("\n")
        manifests[platform] = manifest
        print(file, json.dumps({a: {k: (v["size"], v["sha256"][:12]) for k, v in e.items()} for a, e in files.items()}))
    if not manifests:
        fail("no release files in " + out)
    with open(os.path.join(out, "body.md"), "w", encoding="utf-8") as f:
        f.write(render_body(manifests, vt_ok, repo))


main()
