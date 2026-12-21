#!/usr/bin/env python3
"""Parse cached CTF-Wiki and ctf-skills sources into unified candidate entries.

This stage is deterministic and offline. It performs structural Markdown
extraction (title, headings, prose excerpt, shell commands, links, keywords,
tags, fingerprints) and marks a representative high-value subset for local-model
enrichment (`model_target`). Every candidate remains usable on its own if the
model is unavailable; the build stage falls back to these programmatic fields.

Coverage policy:
  * CTF-Wiki: `docs/zh/docs/**/*.md`; meta pages, empty/placeholder stubs are
    recorded as skipped. `docs/zh-tw` (translation duplicates) is not checked
    out; `docs/en` is checked out but not ingested.
  * ctf-skills: every `ctf-*/**/*.md` and `solve-challenge/**/*.md` (all
    SKILL.md and references), plus skill/tool scripts that carry CTF guidance.
    The 44 pwnable.tw writeups are included and script-extracted; a subset of
    references is selected for model enrichment.

Usage:
  python3 scripts/knowledge/extract_candidates.py
  python3 scripts/knowledge/extract_candidates.py --work-dir ~/.cache/baton/knowledge-work
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

import kb_common as k

WIKI_GROUP_QUOTAS = {
    "pwn": 32,
    "crypto": 20,
    "reverse": 14,
    "executable": 8,
    "assembly": 3,
    "misc": 6,
    "misc-forensics": 10,
    "misc-osint": 1,
    "web": 6,
    "ai": 5,
    "blockchain": 10,
    "android": 7,
    "ics": 2,
    "introduction": 2,
}

SKILLS_GROUP_QUOTAS = {
    "ctf-pwn": 16,
    "ctf-web": 14,
    "ctf-reverse": 13,
    "ctf-crypto": 12,
    "ctf-forensics": 10,
    "ctf-misc": 9,
    "ctf-malware": 4,
    "ctf-osint": 4,
    "ctf-ai-ml": 4,
    "ctf-similar-search": 1,
    "ctf-writeup": 1,
    "solve-challenge": 2,
}

SKILL_SCRIPT_PATHS = [
    "ctf-pwn/scripts/fmtstr_payload_suite.py",
    "ctf-pwn/scripts/ret2libc_two_stage.py",
    "ctf-pwn/scripts/seccomp_orw_generator.py",
    "ctf-pwn/scripts/shellcraft_asm.py",
    "ctf-pwn/scripts/srop_execve.py",
    "ctf-web/scripts/async_fuzz.py",
    "ctf-similar-search/search.py",
    "ctf-similar-search/search.sh",
    "scripts/install_ctf_tools.sh",
    "scripts/skill_security_auditor.py",
    "scripts/verify_crypto_examples.py",
]

WIKI_META_FILES = {"discussion.md", "index.md", "usage.md"}


def wiki_group(rel: str) -> str:
    parts = rel.split("/")
    top = parts[0] if parts else ""
    if top == "misc":
        sub = parts[1] if len(parts) > 1 else ""
        if sub in ("audio", "disk-memory", "picture", "traffic"):
            return "misc-forensics"
        if sub == "recon.md" or sub == "recon":
            return "misc-osint"
        return "misc"
    return top or "misc"


def wiki_subgroup(rel: str) -> str:
    parts = rel.split("/")
    if len(parts) >= 3:
        return "/".join(parts[1:3])
    if len(parts) == 2:
        return parts[1]
    return "_"


def score_candidate(parsed: dict[str, Any], raw_text: str) -> int:
    prose = parsed.get("prose_chars", 0)
    code = parsed.get("code_chars", 0)
    headings = len(parsed.get("headings", []))
    blocks = len(parsed.get("code_blocks", []))
    excerpt = parsed.get("excerpt", "")
    score = min(prose + code, 12000) + 250 * min(headings, 40) + 120 * min(blocks, 20)
    if len(excerpt) >= 120:
        score += 500
    if k._PLACEHOLDER_RE.search(raw_text[:1500]):
        score -= 1200
    if len(parsed.get("headings", [])) <= 1 and len(parsed.get("paragraphs", [])) <= 1:
        score -= 800
    return score


def select_wiki_model_targets(candidates: list[dict[str, Any]]) -> dict[str, Any]:
    """Round-robin by subdirectory to keep broad coverage within each group."""
    by_group: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for cand in candidates:
        by_group[cand["_wiki_group"]].append(cand)

    selection: dict[str, Any] = {}
    for group, quota in WIKI_GROUP_QUOTAS.items():
        pool = by_group.get(group, [])
        if not pool:
            selection[group] = {"quota": quota, "selected": 0, "available": 0}
            continue
        subgroups: dict[str, list[dict[str, Any]]] = defaultdict(list)
        for cand in pool:
            subgroups[cand["_subgroup"]].append(cand)
        for sub in subgroups.values():
            sub.sort(key=lambda c: (-c["_score"], c["id"]))
        ordered_subs = sorted(
            subgroups.items(),
            key=lambda kv: (-kv[1][0]["_score"], kv[0]),
        )
        picked: list[dict[str, Any]] = []
        idx = 0
        while len(picked) < quota:
            progressed = False
            for _, sub_items in ordered_subs:
                if idx < len(sub_items):
                    picked.append(sub_items[idx])
                    progressed = True
                    if len(picked) >= quota:
                        break
            if not progressed:
                break
            idx += 1
        for cand in picked:
            cand["model_target"] = True
            cand["model_priority"] = 1
            cand["selection_group"] = f"wiki:{group}"
        selection[group] = {
            "quota": quota,
            "available": len(pool),
            "selected": len(picked),
            "subgroups": len(subgroups),
        }
    return selection


def select_skills_model_targets(candidates: list[dict[str, Any]]) -> dict[str, Any]:
    by_group: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for cand in candidates:
        if cand.get("kind") != "md":
            continue
        by_group[cand["_skills_group"]].append(cand)

    selection: dict[str, Any] = {}
    for group, quota in SKILLS_GROUP_QUOTAS.items():
        pool = by_group.get(group, [])
        must = [c for c in pool if c["source_path"].endswith("/SKILL.md") or c["source_path"] == "SKILL.md"]
        must.sort(key=lambda c: c["id"])
        refs = [
            c
            for c in pool
            if c not in must and not c["source_path"].startswith("ctf-pwn/pwnable-tw/")
        ]
        refs.sort(key=lambda c: (-c["_score"], c["id"]))
        picked = list(must)
        for cand in refs:
            if len(picked) >= quota:
                break
            picked.append(cand)
        for cand in picked:
            cand["model_target"] = True
            cand["model_priority"] = 0 if cand in must else 1
            cand["selection_group"] = f"skills:{group}"
        selection[group] = {
            "quota": quota,
            "available_md": len(pool),
            "skill_md": len(must),
            "selected": len(picked),
            "refs_available_excluding_pwnable_tw": len(refs),
        }
    return selection


def build_wiki_candidates(cache_dir: Path, repo_meta: dict[str, Any]) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    spec = k.SOURCE_SPECS["ctf-wiki"]
    repo_dir = cache_dir / spec["dir"]
    content_root = repo_dir / spec["content_root"]
    if not content_root.is_dir():
        raise SystemExit(f"missing CTF-Wiki content root: {content_root}; run fetch_sources.py")

    commit = repo_meta["commit"]
    branch = repo_meta["branch"]
    skipped: Counter = Counter()
    skipped_samples: dict[str, list[str]] = defaultdict(list)
    candidates: list[dict[str, Any]] = []
    all_md = sorted(content_root.rglob("*.md"))
    total_md = len(all_md)

    for path in all_md:
        rel = path.relative_to(content_root).as_posix()
        source_path = f"docs/zh/docs/{rel}"
        if rel in WIKI_META_FILES or rel.startswith("contribute/"):
            skipped["meta_page"] += 1
            if len(skipped_samples["meta_page"]) < 10:
                skipped_samples["meta_page"].append(rel)
            continue
        raw_text = path.read_text(encoding="utf-8", errors="replace")
        stripped = re.sub(r"!\[[^\]]*\]\([^)]*\)", "", raw_text)
        stripped = re.sub(r"```.*?```", "", stripped, flags=re.S)
        stripped = re.sub(r"\s+", "", stripped)
        if len(stripped) < 80:
            skipped["empty_stub"] += 1
            if len(skipped_samples["empty_stub"]) < 10:
                skipped_samples["empty_stub"].append(rel)
            continue
        if len(stripped) < 300 and k._PLACEHOLDER_RE.search(raw_text):
            skipped["placeholder_stub"] += 1
            if len(skipped_samples["placeholder_stub"]) < 10:
                skipped_samples["placeholder_stub"].append(rel)
            continue

        parsed = k.parse_markdown_document(raw_text, fallback_title="", path_hint=source_path)
        default_category = k.path_category("ctf-wiki", source_path)
        title_hint = k.clean_text(parsed["title"], max_len=100)
        if not title_hint or title_hint.casefold() in k._GENERIC_TITLES:
            title_hint = k.clean_text(Path(source_path).stem, max_len=100)
        excerpt = k.clean_text(parsed["excerpt"], max_len=420)
        summary_script = k.clean_text(parsed["summary_script"], max_len=280)
        if not summary_script:
            summary_script = excerpt[:280] or title_hint
        keywords = k.programmatic_keywords(parsed, source_path, default_category, "ctf-wiki")
        tags = k.programmatic_tags(parsed, source_path, default_category, "ctf-wiki")
        commands = k.clean_list(parsed["commands"], max_items=10, max_len=240, min_len=2)
        fingerprints = k.programmatic_fingerprints(parsed, keywords, commands, title_hint)
        highlights = k.clean_list(parsed["highlights_script"], max_items=4, max_len=200, min_len=4)
        if not highlights:
            highlights = [excerpt[:160]]
        main_url, sources = k.make_sources("ctf-wiki", source_path, commit, parsed.get("links"))
        cand: dict[str, Any] = {
            "id": k.make_entry_id("ctf-wiki", source_path),
            "repo_key": "ctf-wiki",
            "source_repo": spec["repo"],
            "source_path": source_path,
            "source_commit": commit,
            "source_branch": branch,
            "source": main_url,
            "sources": sources,
            "license": spec["license"],
            "default_category": default_category,
            "title_hint": title_hint,
            "language": parsed["language"],
            "excerpt": excerpt,
            "summary_script": summary_script,
            "keywords_script": keywords,
            "tags_script": tags,
            "commands": commands,
            "fingerprints_script": fingerprints,
            "highlights_script": highlights,
            "headings": parsed["headings"][:40],
            "links": parsed["links"][:12],
            "kind": "md",
            "char_len": len(raw_text),
            "body_chars": parsed["prose_chars"] + parsed["code_chars"],
            "content_hash": k.sha256_text(raw_text + "\n" + source_path),
            "model_target": False,
            "model_mode": "digest",
            "model_priority": 9,
            "selection_group": "wiki:unselected",
            "_wiki_group": wiki_group(rel),
            "_subgroup": wiki_subgroup(rel),
            "_score": score_candidate(parsed, raw_text),
        }
        candidates.append(cand)

    selection = select_wiki_model_targets(candidates)
    for cand in candidates:
        cand.pop("_score", None)
        cand.pop("_wiki_group", None)
        cand.pop("_subgroup", None)

    stats = {
        "repo": spec["repo"],
        "branch": branch,
        "commit": commit,
        "license": spec["license"],
        "total_md_in_docs_zh": total_md,
        "ingested_md": len(candidates),
        "skipped": dict(skipped),
        "skipped_samples": dict(skipped_samples),
        "not_checked_out": {
            "docs/zh-tw": "translation duplicates excluded from sparse checkout (~360 md / ~75 MB)",
            "docs/en": "12 md checked out for reference, not ingested (stale/incomplete translation)",
            "images": "~121 MB image assets excluded from sparse checkout",
        },
        "model_selection": selection,
        "model_selected_total": sum(v.get("selected", 0) for v in selection.values()),
    }
    return candidates, stats


def build_skills_candidates(cache_dir: Path, repo_meta: dict[str, Any]) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    spec = k.SOURCE_SPECS["ctf-skills"]
    repo_dir = cache_dir / spec["dir"]
    if not repo_dir.is_dir():
        raise SystemExit(f"missing ctf-skills checkout: {repo_dir}; run fetch_sources.py")

    commit = repo_meta["commit"]
    branch = repo_meta["branch"]
    candidates: list[dict[str, Any]] = []

    md_paths: list[Path] = []
    for child in sorted(repo_dir.iterdir()):
        if child.is_dir() and (child.name.startswith("ctf-") or child.name == "solve-challenge"):
            md_paths.extend(sorted(child.rglob("*.md")))
    md_rels = sorted(p.relative_to(repo_dir).as_posix() for p in md_paths)

    skill_md_count = 0
    pwnable_tw_md = 0
    for rel in md_rels:
        path = repo_dir / rel
        raw_text = path.read_text(encoding="utf-8", errors="replace")
        parsed = k.parse_markdown_document(raw_text, fallback_title="", path_hint=rel)
        if rel.endswith("/SKILL.md") or rel == "SKILL.md":
            skill_md_count += 1
        if rel.startswith("ctf-pwn/pwnable-tw/"):
            pwnable_tw_md += 1
        default_category = k.path_category("ctf-skills", rel)
        title_hint = k.clean_text(parsed["title"], max_len=100)
        if not title_hint or title_hint.casefold() in k._GENERIC_TITLES:
            title_hint = k.clean_text(k._humanize_slug(Path(rel).stem), max_len=100)
        excerpt = k.clean_text(parsed["excerpt"], max_len=420)
        summary_script = k.clean_text(parsed["summary_script"], max_len=280)
        if not summary_script:
            summary_script = excerpt[:280] or title_hint
        keywords = k.programmatic_keywords(parsed, rel, default_category, "ctf-skills")
        tags = k.programmatic_tags(parsed, rel, default_category, "ctf-skills", kind="md")
        commands = k.clean_list(parsed["commands"], max_items=10, max_len=240, min_len=2)
        fingerprints = k.programmatic_fingerprints(parsed, keywords, commands, title_hint)
        highlights = k.clean_list(parsed["highlights_script"], max_items=4, max_len=200, min_len=4)
        if not highlights:
            highlights = [excerpt[:160]]
        main_url, sources = k.make_sources("ctf-skills", rel, commit, parsed.get("links"))
        group = rel.split("/")[0]
        cand = {
            "id": k.make_entry_id("ctf-skills", rel),
            "repo_key": "ctf-skills",
            "source_repo": spec["repo"],
            "source_path": rel,
            "source_commit": commit,
            "source_branch": branch,
            "source": main_url,
            "sources": sources,
            "license": spec["license"],
            "default_category": default_category,
            "title_hint": title_hint,
            "language": parsed["language"],
            "excerpt": excerpt,
            "summary_script": summary_script,
            "keywords_script": keywords,
            "tags_script": tags,
            "commands": commands,
            "fingerprints_script": fingerprints,
            "highlights_script": highlights,
            "headings": parsed["headings"][:40],
            "links": parsed["links"][:12],
            "kind": "md",
            "char_len": len(raw_text),
            "body_chars": parsed["prose_chars"] + parsed["code_chars"],
            "content_hash": k.sha256_text(raw_text + "\n" + rel),
            "model_target": False,
            "model_mode": "digest",
            "model_priority": 9,
            "selection_group": "skills:unselected",
            "_skills_group": group,
            "_score": score_candidate(parsed, raw_text),
        }
        candidates.append(cand)

    # Skill / tool scripts with practical CTF guidance.
    script_seen: list[str] = []
    script_skipped: list[str] = []
    for rel in SKILL_SCRIPT_PATHS:
        path = repo_dir / rel
        if not path.is_file():
            script_skipped.append(rel)
            continue
        script_seen.append(rel)
        raw_text = path.read_text(encoding="utf-8", errors="replace")
        parsed = k.parse_script_document(raw_text, rel)
        default_category = k.path_category("ctf-skills", rel)
        title_hint = k.clean_text(parsed["title"], max_len=100) or k._humanize_slug(Path(rel).stem)
        excerpt = k.clean_text(parsed["excerpt"], max_len=420) or title_hint
        summary_script = k.clean_text(parsed["summary_script"], max_len=280) or excerpt
        keywords = k.programmatic_keywords(parsed, rel, default_category, "ctf-skills")
        tags = k.programmatic_tags(parsed, rel, default_category, "ctf-skills", kind="script")
        commands = k.clean_list(parsed["commands"], max_items=10, max_len=240, min_len=2)
        fingerprints = k.programmatic_fingerprints(parsed, keywords, commands, title_hint)
        highlights = k.clean_list(parsed["highlights_script"], max_items=4, max_len=200, min_len=4)
        if not highlights:
            highlights = [excerpt[:160]]
        main_url, sources = k.make_sources("ctf-skills", rel, commit, parsed.get("links"))
        cand = {
            "id": k.make_entry_id("ctf-skills", rel),
            "repo_key": "ctf-skills",
            "source_repo": spec["repo"],
            "source_path": rel,
            "source_commit": commit,
            "source_branch": branch,
            "source": main_url,
            "sources": sources,
            "license": spec["license"],
            "default_category": default_category,
            "title_hint": title_hint,
            "language": parsed["language"],
            "excerpt": excerpt,
            "summary_script": summary_script,
            "keywords_script": keywords,
            "tags_script": tags,
            "commands": commands,
            "fingerprints_script": fingerprints,
            "highlights_script": highlights,
            "headings": parsed["headings"][:20],
            "links": parsed["links"][:12],
            "kind": "script",
            "char_len": len(raw_text),
            "body_chars": len(raw_text),
            "content_hash": k.sha256_text(raw_text + "\n" + rel),
            "model_target": False,
            "model_mode": "digest",
            "model_priority": 9,
            "selection_group": "skills:unselected",
        }
        candidates.append(cand)

    selection = select_skills_model_targets(candidates)
    for cand in candidates:
        cand.pop("_score", None)
        cand.pop("_skills_group", None)

    skipped_other = [
        "README.md (repository overview; not a knowledge entry)",
        ".opencode/agents/*.md (agent prompts; not CTF reference content)",
        "evals/** (fixtures and test harness)",
        "tests/**",
        "scripts/generate_catalog.py (repository site-generation tooling)",
        "CONTRIBUTING.md / SECURITY.md / CODE_OF_CONDUCT.md (not checked out in sparse cache)",
    ]
    stats = {
        "repo": spec["repo"],
        "branch": branch,
        "commit": commit,
        "license": spec["license"],
        "content_md_ingested": len([c for c in candidates if c["kind"] == "md"]),
        "skill_md_ingested": skill_md_count,
        "references_ingested": len([c for c in candidates if c["kind"] == "md"]) - skill_md_count,
        "pwnable_tw_writeups_ingested": pwnable_tw_md,
        "scripts_ingested": len(script_seen),
        "scripts_ingested_paths": script_seen,
        "scripts_missing": script_skipped,
        "skipped": skipped_other,
        "model_selection": selection,
        "model_selected_total": sum(v.get("selected", 0) for v in selection.values()),
    }
    return candidates, stats


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cache-dir", type=Path, default=k.DEFAULT_CACHE_DIR)
    parser.add_argument("--work-dir", type=Path, default=k.DEFAULT_WORK_DIR)
    parser.add_argument("--max-map-reduce", type=int, default=10)
    args = parser.parse_args()

    cache_dir = args.cache_dir.expanduser().resolve()
    work_dir = k.ensure_dir(args.work_dir.expanduser().resolve())
    meta_path = cache_dir / "sources_metadata.json"
    if not meta_path.exists():
        print(f"error: {meta_path} not found; run scripts/knowledge/fetch_sources.py first", file=sys.stderr)
        return 2
    metadata = k.load_json(meta_path)
    repos_meta = metadata.get("repos", {})
    for key in ("ctf-wiki", "ctf-skills"):
        if key not in repos_meta:
            print(f"error: source {key} missing from metadata; run fetch_sources.py", file=sys.stderr)
            return 2

    wiki_candidates, wiki_stats = build_wiki_candidates(cache_dir, repos_meta["ctf-wiki"])
    skills_candidates, skills_stats = build_skills_candidates(cache_dir, repos_meta["ctf-skills"])
    candidates = wiki_candidates + skills_candidates

    # Pick the longest high-value model-targeted entries for map-reduce chunk summaries.
    model_targets = [c for c in candidates if c["model_target"]]
    model_targets.sort(key=lambda c: (-c["body_chars"], c["id"]))
    map_reduce_ids: set[str] = set()
    for cand in model_targets[: max(0, args.max_map_reduce)]:
        if cand["body_chars"] >= 12000:
            cand["model_mode"] = "map_reduce"
            map_reduce_ids.add(cand["id"])

    # Deterministic ordering: repo, category, id.
    repo_order = {"ctf-wiki": 0, "ctf-skills": 1}
    candidates.sort(key=lambda c: (repo_order.get(c["repo_key"], 9), c["default_category"], c["id"]))

    # Validate uniqueness and required fields early.
    ids = [c["id"] for c in candidates]
    if len(ids) != len(set(ids)):
        dupes = [i for i, n in Counter(ids).items() if n > 1]
        raise SystemExit(f"duplicate candidate ids: {dupes[:10]}")
    for cand in candidates:
        if not cand["source"].startswith("https://"):
            raise SystemExit(f"non-https source for {cand['id']}: {cand['source']}")
        if not cand["keywords_script"]:
            raise SystemExit(f"empty keywords for {cand['id']}")
        if not cand["excerpt"] or not cand["summary_script"] or not cand["title_hint"]:
            raise SystemExit(f"empty title/summary/excerpt for {cand['id']}")

    by_category = Counter(c["default_category"] for c in candidates)
    by_language = Counter(c["language"] for c in candidates)
    by_repo = Counter(c["repo_key"] for c in candidates)
    model_by_repo = Counter(c["repo_key"] for c in candidates if c["model_target"])
    model_by_mode = Counter(c["model_mode"] for c in candidates if c["model_target"])
    model_by_group = Counter(c["selection_group"] for c in candidates if c["model_target"])

    out_path = work_dir / "candidates.jsonl"
    k.atomic_write_jsonl(out_path, candidates)

    stats = {
        "generated_at": k.utc_now(),
        "cache_dir": str(cache_dir),
        "work_dir": str(work_dir),
        "total_candidates": len(candidates),
        "by_repo": dict(by_repo),
        "by_category": dict(sorted(by_category.items())),
        "by_language": dict(by_language),
        "model_targets_total": len(model_targets),
        "model_targets_by_repo": dict(model_by_repo),
        "model_modes": dict(model_by_mode),
        "model_targets_by_group": dict(sorted(model_by_group.items())),
        "map_reduce_ids": sorted(map_reduce_ids),
        "ctf_wiki": wiki_stats,
        "ctf_skills": skills_stats,
        "sources_metadata": {
            key: {
                "repo": info.get("repo"),
                "url": info.get("url"),
                "branch": info.get("branch"),
                "commit": info.get("commit"),
                "commit_date": info.get("commit_date"),
                "license": info.get("license"),
                "checked_out_md": info.get("checked_out_md"),
                "checked_out_bytes": info.get("checked_out_bytes"),
            }
            for key, info in repos_meta.items()
        },
    }
    stats_path = work_dir / "candidate_stats.json"
    k.atomic_write_json(stats_path, stats)

    print(f"[extract] wrote {len(candidates)} candidates -> {out_path}")
    print(f"[extract] model targets: {len(model_targets)} "
          f"(wiki={model_by_repo.get('ctf-wiki', 0)}, skills={model_by_repo.get('ctf-skills', 0)}, "
          f"map_reduce={len(map_reduce_ids)})")
    print("[extract] categories: " + ", ".join(f"{k_}={v}" for k_, v in sorted(by_category.items())))
    print("[extract] languages: " + ", ".join(f"{k_}={v}" for k_, v in sorted(by_language.items())))
    print(f"[extract] CTF-Wiki: {wiki_stats['ingested_md']}/{wiki_stats['total_md_in_docs_zh']} md kept; "
          f"skipped={wiki_stats['skipped']}")
    print(f"[extract] ctf-skills: md={skills_stats['content_md_ingested']} "
          f"(SKILL.md={skills_stats['skill_md_ingested']}, refs={skills_stats['references_ingested']}), "
          f"scripts={skills_stats['scripts_ingested']}")
    print(f"[extract] stats -> {stats_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
