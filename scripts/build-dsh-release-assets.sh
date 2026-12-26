#!/usr/bin/env bash
# Build release assets for the DSH Baton Layers + KB snapshot.
#   ./scripts/build-dsh-release-assets.sh [--out release]
# Assets are written to <out>/ and checksummed in SHA256SUMS.
# The embedding model is unchanged and reused from release v0.1.0-state-v2-kb-v2;
# this script intentionally does not duplicate the ~953 MB asset.
set -Eeuo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${ROOT}/release"
while (($#)); do
  case "$1" in
    --out) OUT="${2:?}"; shift 2 ;;
    -h|--help) echo "Usage: $0 [--out dir]"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
KB_COUNT="$(wc -l < "$ROOT/data/knowledge/ctf_kb.jsonl" | tr -d ' ')"
TAG="${BATON_RELEASE_TAG:-v0.2.2-dsh-layers-kb${KB_COUNT}}"
VER="${BATON_RELEASE_VERSION:-v0.2.2}"
STAMP="${BATON_RELEASE_STAMP:-20261226}"
if [[ -n "$(git -C "$ROOT" status --porcelain --untracked-files=normal | grep -vE '^\?\? (release/|scrape/|docs/reports/.*\.jsonl|docs/reports/.*\.json)$' || true)" ]]; then
  echo "[build] error: working tree has uncommitted changes; commit first so git archive HEAD matches the KB/cards." >&2
  git -C "$ROOT" status --short >&2
  exit 1
fi
mkdir -p "$OUT"
rm -f "$OUT"/baton-source-*.tar.gz "$OUT"/baton-dsh-plugin-*.tar.gz "$OUT"/baton-knowledge-data-v*.tar.zst "$OUT"/baton-reports-and-cards-*.tar.gz "$OUT/SHA256SUMS"

SOURCE="$OUT/baton-source-${TAG}.tar.gz"
PLUGIN="$OUT/baton-dsh-plugin-${VER}.tar.gz"
KB="$OUT/baton-knowledge-data-v4.tar.zst"
PACK="$OUT/baton-reports-and-cards-${STAMP}.tar.gz"

echo "[build] source archive (tracked tree at HEAD)"
git -C "$ROOT" archive --format=tar.gz --prefix="Baton-${TAG}/" -o "$SOURCE" HEAD

echo "[build] plugin archive"
tar -czf "$PLUGIN" -C "$ROOT/dsh-plugins" baton-layers

echo "[build] knowledge archive (ctf_kb + embeddings + meta + docs)"
tar --zstd -cf "$KB" -C "$ROOT" \
  data/knowledge/ctf_kb.jsonl \
  data/knowledge/embeddings.jsonl \
  data/knowledge/embeddings.meta.json \
  data/knowledge/README.md \
  data/knowledge/eval_queries.jsonl \
  data/knowledge/sources_lock.json \
  data/knowledge/kb_stats.json \
  data/knowledge/trap_registry.jsonl \
  data/knowledge/eval

echo "[build] reports + card pack"
tar -czf "$PACK" -C "$ROOT" docs/reports

(
  cd "$OUT"
  sha256sum baton-source-*.tar.gz baton-dsh-plugin-*.tar.gz baton-knowledge-data-v4.tar.zst baton-reports-and-cards-${STAMP}.tar.gz > SHA256SUMS
)
echo "[build] done:"
ls -lh "$OUT"
echo
echo "Model asset is reused: gh release download v0.1.0-state-v2-kb-v2 -R SceAce/Baton -p baton-embedding-0.6b-ctf-model.tar.zst"
