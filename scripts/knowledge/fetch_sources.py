#!/usr/bin/env python3
"""Fetch and cache the public CTF knowledge sources outside the Baton repo.

Sources:
  * CTF-Wiki/CTF-Wiki      (Chinese docs, CC BY-NC-SA 4.0)
  * ljagiello/ctf-skills   (agent skills / references, MIT)

The cache lives outside the repository by default:
  ~/.cache/baton/knowledge-sources/<repo-dir>/

Only Markdown / license / skill-script files are checked out via a partial
(`--filter=blob:none`) shallow clone with sparse-checkout, so the ~121 MB of
CTF-Wiki images and the zh-tw / zh duplicate translations are not downloaded.
The repository records the resolved commits and cache metadata, never the raw
source trees.

Usage:
  python3 scripts/knowledge/fetch_sources.py
  python3 scripts/knowledge/fetch_sources.py --update
  python3 scripts/knowledge/fetch_sources.py --cache-dir /path/to/cache
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

DEFAULT_CACHE_DIR = Path(
    os.environ.get(
        "BATON_KB_CACHE_DIR",
        str(Path.home() / ".cache" / "baton" / "knowledge-sources"),
    )
)

REPOS = {
    "ctf-wiki": {
        "name": "CTF-Wiki/CTF-Wiki",
        "url": "https://github.com/CTF-Wiki/CTF-Wiki.git",
        "web_url": "https://github.com/CTF-Wiki/CTF-Wiki",
        "branch": "master",
        "dir": "ctf-wiki",
        "license": "CC-BY-NC-SA-4.0",
        "license_file": "LICENSE",
        "sparse_patterns": [
            "/*.md",
            "/LICENSE",
            "/docs/zh/**/*.md",
            "/docs/zh/*.md",
            "/docs/en/**/*.md",
            "/docs/en/*.md",
        ],
        "verify": {
            "required_files": ["LICENSE", "README-zh_CN.md"],
            "min_md": 300,
            "max_tree_mb": 80,
        },
    },
    "ctf-skills": {
        "name": "ljagiello/ctf-skills",
        "url": "https://github.com/ljagiello/ctf-skills.git",
        "web_url": "https://github.com/ljagiello/ctf-skills",
        "branch": "main",
        "dir": "ctf-skills",
        "license": "MIT",
        "license_file": "LICENSE",
        "sparse_patterns": [
            "/ctf-*",
            "/solve-challenge",
            "/scripts",
            "/README.md",
            "/LICENSE",
        ],
        "verify": {
            "required_files": ["LICENSE", "README.md", "ctf-pwn/SKILL.md"],
            "min_md": 150,
            "max_tree_mb": 30,
        },
    },
}


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def run_git(args: list[str], cwd: Path | None = None, timeout: int = 300) -> str:
    """Run git with prompts disabled; never prints secrets (public repos only)."""
    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_LFS_SKIP_SMUDGE"] = "1"
    env.setdefault("GIT_ASKPASS", "true")
    proc = subprocess.run(
        ["git", *args],
        cwd=str(cwd) if cwd else None,
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )
    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout or "").strip()
        raise RuntimeError(f"git {' '.join(args)} failed (exit {proc.returncode}): {err[:800]}")
    return proc.stdout.strip()


def tree_stats(root: Path) -> tuple[int, int]:
    """Return (file_count, total_bytes) excluding .git."""
    files = 0
    size = 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d != ".git"]
        for fn in filenames:
            p = Path(dirpath) / fn
            try:
                st = p.stat()
            except OSError:
                continue
            files += 1
            size += st.st_size
    return files, size


def verify_checkout(repo_dir: Path, spec: dict) -> dict:
    required = spec["verify"]["required_files"]
    missing = [r for r in required if not (repo_dir / r).exists()]
    if missing:
        raise RuntimeError(f"missing required files after checkout: {missing}")

    md_files = list(repo_dir.rglob("*.md"))
    # .git is excluded implicitly because it contains no .md files.
    min_md = spec["verify"]["min_md"]
    if len(md_files) < min_md:
        raise RuntimeError(f"only {len(md_files)} markdown files checked out (< {min_md})")

    files, total_bytes = tree_stats(repo_dir)
    max_mb = spec["verify"]["max_tree_mb"]
    if total_bytes > max_mb * 1024 * 1024:
        raise RuntimeError(
            f"working tree is {total_bytes / 1e6:.1f} MB (> {max_mb} MB); sparse checkout likely failed"
        )

    # Guard against accidentally checking out large image blobs.
    image_exts = {".png", ".jpg", ".jpeg", ".gif", ".webp", ".pdf", ".zip"}
    images = [p for p in repo_dir.rglob("*") if p.suffix.lower() in image_exts]
    if len(images) > 200:
        raise RuntimeError(f"unexpected {len(images)} image/archive files in sparse checkout")

    return {
        "checked_out_files": files,
        "checked_out_bytes": total_bytes,
        "checked_out_md": len(md_files),
        "checked_out_images": len(images),
    }


def discover_commit(repo_dir: Path) -> dict:
    commit = run_git(["rev-parse", "HEAD"], cwd=repo_dir)
    meta = run_git(["log", "-1", "--format=%cI%x00%s"], cwd=repo_dir)
    parts = meta.split("\x00", 1)
    return {
        "commit": commit,
        "commit_date": parts[0] if parts else "",
        "commit_subject": parts[1] if len(parts) > 1 else "",
    }


def clone_sparse(repo_dir: Path, spec: dict, clone_timeout: int, checkout_timeout: int) -> dict:
    """Clone into a temp directory then atomically place it at repo_dir."""
    tmp_dir = repo_dir.with_name(repo_dir.name + ".tmp")
    if tmp_dir.exists():
        shutil.rmtree(tmp_dir)

    last_error: Exception | None = None
    for attempt in range(1, 4):
        try:
            print(f"[fetch] {spec['name']}: cloning {spec['branch']} (shallow, blob:none), attempt {attempt}")
            # Start from a clean temp dir for each attempt.
            if tmp_dir.exists():
                shutil.rmtree(tmp_dir)
            run_git(
                [
                    "clone",
                    "--depth",
                    "1",
                    "--filter=blob:none",
                    "--no-checkout",
                    "--branch",
                    spec["branch"],
                    spec["url"],
                    str(tmp_dir),
                ],
                timeout=clone_timeout,
            )
            run_git(["sparse-checkout", "init", "--no-cone"], cwd=tmp_dir, timeout=60)
            run_git(
                ["sparse-checkout", "set", *spec["sparse_patterns"]],
                cwd=tmp_dir,
                timeout=120,
            )
            print(f"[fetch] {spec['name']}: checking out sparse files")
            run_git(["checkout", spec["branch"]], cwd=tmp_dir, timeout=checkout_timeout)
            verify = verify_checkout(tmp_dir, spec)
            commit_meta = discover_commit(tmp_dir)
            sparse_list = run_git(["sparse-checkout", "list"], cwd=tmp_dir).splitlines()

            if repo_dir.exists():
                shutil.rmtree(repo_dir)
            tmp_dir.rename(repo_dir)
            return {
                **commit_meta,
                "sparse_patterns": sparse_list,
                **verify,
            }
        except Exception as exc:  # noqa: BLE001 - retry git/network errors
            last_error = exc
            print(f"[fetch] {spec['name']}: attempt {attempt} failed: {exc}")
            if tmp_dir.exists():
                shutil.rmtree(tmp_dir, ignore_errors=True)
            if attempt < 3:
                time.sleep(2 * attempt)
    raise RuntimeError(f"failed to fetch {spec['name']}: {last_error}")


def load_existing(repo_dir: Path, spec: dict) -> dict | None:
    if not (repo_dir / ".git").exists():
        return None
    try:
        verify = verify_checkout(repo_dir, spec)
        commit_meta = discover_commit(repo_dir)
        sparse_list = run_git(["sparse-checkout", "list"], cwd=repo_dir).splitlines()
        return {
            **commit_meta,
            "sparse_patterns": sparse_list,
            **verify,
        }
    except Exception as exc:  # noqa: BLE001
        print(f"[fetch] {spec['name']}: existing cache invalid ({exc}); will re-fetch")
        return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cache-dir", type=Path, default=DEFAULT_CACHE_DIR)
    parser.add_argument("--update", action="store_true", help="Re-fetch even when cache exists")
    parser.add_argument("--force", action="store_true", help="Alias for --update (replace cache)")
    parser.add_argument("--repo", action="append", choices=sorted(REPOS), help="Limit to selected repo(s)")
    parser.add_argument("--clone-timeout", type=int, default=300)
    parser.add_argument("--checkout-timeout", type=int, default=240)
    args = parser.parse_args()

    if shutil.which("git") is None:
        print("error: git is required", file=sys.stderr)
        return 2

    cache_dir: Path = args.cache_dir.expanduser().resolve()
    cache_dir.mkdir(parents=True, exist_ok=True)
    meta_path = cache_dir / "sources_metadata.json"
    metadata: dict = {
        "schema": 1,
        "fetched_at": utc_now(),
        "repos": {},
    }
    if meta_path.exists():
        try:
            old = json.loads(meta_path.read_text(encoding="utf-8"))
            if isinstance(old, dict) and isinstance(old.get("repos"), dict):
                metadata["repos"] = old["repos"]
                metadata["fetched_at"] = old.get("fetched_at", metadata["fetched_at"])
        except Exception:  # noqa: BLE001 - corrupted metadata is rebuilt
            print("[fetch] existing sources_metadata.json unreadable; rebuilding")

    selected = args.repo or list(REPOS)
    refresh = args.update or args.force
    for key in selected:
        spec = REPOS[key]
        repo_dir = cache_dir / spec["dir"]
        print(f"[fetch] {spec['name']} -> {repo_dir}")
        reused = False
        info = None
        if not refresh:
            info = load_existing(repo_dir, spec)
            reused = info is not None
        if info is None:
            info = clone_sparse(repo_dir, spec, args.clone_timeout, args.checkout_timeout)
        else:
            print(f"[fetch] {spec['name']}: reusing cached checkout @ {info['commit'][:12]}")

        metadata["repos"][key] = {
            "repo": spec["name"],
            "url": spec["web_url"],
            "clone_url": spec["url"],
            "branch": spec["branch"],
            "dir": spec["dir"],
            "license": spec["license"],
            "license_file": spec["license_file"],
            "fetched_at": metadata.get("fetched_at", utc_now()),
            "checked_at": utc_now(),
            "reused_existing": reused,
            **info,
        }
        print(
            f"[fetch] {spec['name']}: commit {info['commit']} "
            f"({info['checked_out_md']} md, {info['checked_out_bytes'] / 1e6:.2f} MB)"
        )

    metadata["updated_at"] = utc_now()
    tmp = meta_path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(metadata, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, meta_path)
    print(f"[fetch] metadata written to {meta_path}")

    # Concise summary table.
    print("\nSource cache summary:")
    for key, info in metadata["repos"].items():
        print(
            f"  - {info['repo']:<26} branch={info['branch']:<6} commit={info['commit'][:12]} "
            f"md={info['checked_out_md']:<4} size={info['checked_out_bytes'] / 1e6:.2f}MB license={info['license']}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
