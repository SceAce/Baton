#!/usr/bin/env python3
"""Resolve local CLI tools from a portable catalog and write Baton tools.toml.

Usage:
  python3 scripts/install/configure_tools.py \
      --catalog scripts/install/tools_catalog.json \
      --output "$DSH_HOME/config/baton-layers/tools.toml" \
      [--wrappers-dir "$DSH_HOME/config/baton-layers/wrappers"]

Only tools actually found on this machine are emitted. Wrappers are generated for
nmap/patchelf/seccomp-tools when the distribution needs argument splitting or a
clean-env GEM path. Missing tools are reported, never invented.
"""
from __future__ import annotations

import argparse
import glob
import json
import os
import shutil
import sys
from pathlib import Path

def search_dirs(extra):
    dirs = []
    for d in os.environ.get("PATH", "").split(os.pathsep):
        if d: dirs.append(d)
    home = Path.home()
    dirs += [
        str(home / ".local/bin"), str(home / "Tools/PyVenv/bin"),
        str(home / "Tools/Model/fp-venv/bin"), str(home / ".cache/baton/fp-venv/bin"),
        "/usr/local/bin", "/usr/bin", "/usr/sbin", "/sbin",
    ]
    for pat in [str(home / ".local/share/uv/tools/*/bin"), str(home / ".local/share/gem/ruby/*/bin")]:
        dirs += sorted(glob.glob(pat))
    dirs += list(extra or [])
    seen = set(); out = []
    for d in dirs:
        rp = os.path.realpath(d)
        if rp not in seen and os.path.isdir(rp):
            seen.add(rp); out.append(rp)
    return out

def find_cmd(name, dirs):
    for d in dirs:
        p = os.path.join(d, name)
        if os.path.isfile(p) and os.access(p, os.X_OK):
            return p
    return shutil.which(name)

def write_wrapper(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)
    return str(path)

def resolve_tool(entry, dirs, wrappers_dir):
    name = entry["name"]
    cmd = entry.get("command", name)
    # Prefer an existing wrapper when one is already installed.
    if cmd in ("nmap-baton", "patchelf-baton", "seccomp-tools-baton", "ida-headless"):
        hit = find_cmd(cmd, dirs)
        if hit:
            return hit, None
    if cmd in ("nmap-baton", "patchelf-baton"):
        real = find_cmd(cmd.replace("-baton", ""), dirs)
        if not real:
            return None, f"{cmd}: real binary not found"
        w = write_wrapper(Path(wrappers_dir) / cmd,
            "#!/bin/sh\n# Baton tool runner passes {options} as one shell word; split it back.\n"
            "opts=$1\nshift\n# shellcheck disable=SC2086\n"
            f"exec {shlex_quote(real)} $opts \"$@\"\n")
        return w, None
    if cmd == "seccomp-tools-baton":
        real = find_cmd("seccomp-tools", dirs)
        if not real:
            return None, "seccomp-tools: real binary not found"
        gem_home = ""
        p = Path(real)
        if "gems/ruby/" in str(p):
            # .../gems/ruby/3.4.0/bin/seccomp-tools -> .../gems/ruby/3.4.0
            gem_home = str(p.parent.parent)
        lines = ["#!/bin/sh", "# Baton tool runner uses a clean HOME; expose the gem installation."]
        if gem_home:
            ver = Path(gem_home).name
            lines += [f"GEM_HOME=${{GEM_HOME:-{shlex_quote(gem_home)}}}",
                      f"GEM_PATH=${{GEM_PATH:-{shlex_quote(gem_home)}:/usr/lib/ruby/gems/{ver}}}",
                      "export GEM_HOME GEM_PATH"]
        lines += [f"exec {shlex_quote(real)} \"$@\""]
        w = write_wrapper(Path(wrappers_dir) / cmd, "\n".join(lines) + "\n")
        return w, None
    if cmd == "ida-headless":
        hit = find_cmd("ida-headless", dirs)
        if not hit:
            return None, "ida-headless: not installed / not in PATH (IDA idalib wrapper optional)"
        return hit, None
    hit = find_cmd(cmd, dirs)
    if hit:
        return hit, None
    return None, f"{cmd}: not found"

def shlex_quote(s):
    import shlex
    return shlex.quote(s)

def toml_str(s):
    return json.dumps(str(s), ensure_ascii=False)

def write_catalog(out_path, entries):
    lines = ["# Baton 工具层配置（由 scripts/install/configure_tools.py 按本机自动发现生成）",
             "# 只注册本机真实存在的 Linux 本地 CLI 工具；可在面板工具页继续编辑。", "",
             "[settings]", "disabled_builtins = []", "disabled_mcp_tools = []", ""]
    for name, e in entries.items():
        lines.append(f"[cli_tools.{name}]")
        for k in ("title", "description", "scope", "path", "args_template", "prompt_usage",
                  "timeout_secs", "requires_materials", "use_sudo", "enabled", "tags"):
            if k not in e: continue
            v = e[k]
            if isinstance(v, bool): sv = "true" if v else "false"
            elif isinstance(v, int): sv = str(v)
            elif isinstance(v, list): sv = "[" + ", ".join(toml_str(x) for x in v) + "]"
            else: sv = toml_str(v)
            lines.append(f"{k} = {sv}")
        lines.append("")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text("\n".join(lines).rstrip() + "\n", encoding="utf-8")
    out_path.chmod(0o600)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--catalog", required=True)
    ap.add_argument("--output", required=True)
    ap.add_argument("--wrappers-dir", default=None)
    ap.add_argument("--search-dir", action="append", default=[])
    ap.add_argument("--use-seccomp-wrapper", action="store_true", default=True)
    ap.add_argument("--list-missing", action="store_true")
    args = ap.parse_args()
    cat = json.loads(Path(args.catalog).read_text(encoding="utf-8"))
    tools = cat.get("tools", cat)
    dirs = search_dirs(args.search_dir)
    wrappers = args.wrappers_dir or str(Path(args.output).parent / "wrappers")
    found, missing = {}, []
    for name, entry in tools.items():
        e = dict(entry); e["name"] = name
        path, reason = resolve_tool(e, dirs, wrappers)
        if not path:
            missing.append((name, reason)); continue
        e["path"] = path
        found[name] = e
    write_catalog(Path(args.output), found)
    print(f"tools.toml written: {args.output} ({len(found)} tools)")
    if missing:
        print("skipped missing tools:", ", ".join(n for n, _ in missing))
        if args.list_missing:
            for n, r in missing: print(f"  - {n}: {r}")
    return 0

if __name__ == "__main__":
    sys.exit(main())
