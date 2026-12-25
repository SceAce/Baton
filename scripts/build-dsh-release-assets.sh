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
TAG="${BATON_RELEASE_TAG:-v0.2.0-dsh-layers-kb2069}"
VER="${BATON_RELEASE_VERSION:-v0.2.0}"
mkdir -p "$OUT"
rm -f "$OUT"/baton-source-*.tar.gz "$OUT"/baton-dsh-plugin-*.tar.gz "$OUT"/baton-knowledge-data-v3.tar.zst "$OUT"/baton-reports-and-cards-20261225.tar.gz "$OUT/SHA256SUMS"

SOURCE="$OUT/baton-source-${TAG}.tar.gz"
PLUGIN="$OUT/baton-dsh-plugin-${VER}.tar.gz"
KB="$OUT/baton-knowledge-data-v3.tar.zst"
PACK="$OUT/baton-reports-and-cards-20261225.tar.gz"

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
  data/knowledge/sources_lock.json

echo "[build] reports + card pack"
tar -czf "$PACK" -C "$ROOT" docs/reports

(
  cd "$OUT"
  sha256sum baton-source-*.tar.gz baton-dsh-plugin-*.tar.gz baton-knowledge-data-v3.tar.zst baton-reports-and-cards-20261225.tar.gz > SHA256SUMS
)
echo "[build] done:"
ls -lh "$OUT"
echo
echo "Model asset is reused: gh release download v0.1.0-state-v2-kb-v2 -R SceAce/Baton -p baton-embedding-0.6b-ctf-model.tar.zst"
