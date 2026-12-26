#!/usr/bin/env bash
# Baton Layers (DSH plugin) one-click installer.
#
#   ./scripts/install-dsh-baton-layers.sh --profile web
#   ./scripts/install-dsh-baton-layers.sh --profile web --skip-service --skip-tests
#   ./scripts/install-dsh-baton-layers.sh --check-only --profile web
#
# It installs the plugin into a DSH profile, prepares $DSH_HOME/config/baton-layers,
# fetches the model if missing (public GitHub release; gh or curl), starts the local
# embedding service, auto-detects local CLI tools, and validates the layers.
# It never overwrites an existing config.toml/tools.toml unless --force-config.
set -Eeuo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
PLUGIN_DIR="$ROOT_DIR/dsh-plugins/baton-layers"
CONFIG_TEMPLATE="$PLUGIN_DIR/examples/config/config.local-model.toml"
TOOLS_CATALOG="$ROOT_DIR/scripts/install/tools_catalog.json"
TOOLS_HELPER="$ROOT_DIR/scripts/install/configure_tools.py"
REPO_SLUG="${BATON_REPO_SLUG:-SceAce/Baton}"
RELEASE_TAG="${BATON_RELEASE_TAG:-v0.2.3-dsh-layers-kb2257}"
MODEL_RELEASE_TAG="${BATON_MODEL_RELEASE_TAG:-v0.1.0-state-v2-kb-v2}"
KB_ASSET="${BATON_KB_ASSET:-baton-knowledge-data-v4.tar.zst}"
MODEL_ASSET="${BATON_MODEL_ASSET:-baton-embedding-0.6b-ctf-model.tar.zst}"

PROFILE="${DSH_PROFILE:-web}"
DSH_HOME="${DSH_HOME:-$HOME/.dsh}"
DRY_RUN=0
CHECK_ONLY=0
SKIP_PLUGIN=0
SKIP_KB=0
SKIP_MODEL=0
SKIP_TOOLS=0
SKIP_VENV=0
SKIP_SERVICE=0
SKIP_TESTS=0
SKIP_DIALOGUE_PREFLIGHT=0
FORCE_CONFIG=0
REFRESH_KB=0
KB_ARCHIVE="${BATON_KB_ARCHIVE:-}"
MODEL_ARCHIVE="${BATON_MODEL_ARCHIVE:-}"
FP_PYTHON="${BATON_FP_PYTHON:-}"
FAILURES=0

log()  { printf '\033[1;34m[baton]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[baton][warn]\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[baton][error]\033[0m %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
Usage: scripts/install-dsh-baton-layers.sh [options]

Options:
  --profile <name>         DSH profile to install into (default: $DSH_PROFILE or "web")
  --dsh-home <dir>         DSH_HOME (default: $DSH_HOME or ~/.dsh)
  --repo-dir <dir>         Baton checkout (default: repository containing this script)
  --skip-plugin            Do not run `dsh plugin --profile ... add ...`
  --skip-kb                Do not download KB archive if data/knowledge is missing
  --skip-model             Do not download the embedding model if missing
  --skip-tools             Do not generate tools.toml
  --skip-venv              Do not create an fp Python virtualenv if none exists
  --skip-service           Do not start serve_embeddings.py
  --skip-tests             Do not run plugin unit tests
  --skip-dialogue-preflight  Do not probe [dialogue] base_url/models (also: BATON_SKIP_DIALOGUE_PREFLIGHT=1)
  --force-config           Overwrite existing config.toml / tools.toml (backup as .bak-<time>)
  --refresh-kb             Re-download/extract the release KB even if local KB files already exist
  --kb-archive <file>      Use this local KB archive instead of GitHub release download
  --model-archive <file>   Use this local model archive instead of GitHub release download
  --check-only             Only run the post-install validation checks
  --dry-run                Print what would be done without changing anything
  -h, --help               Show this help
EOF
}

while (($#)); do
  case "$1" in
    --profile) PROFILE="${2:?}"; shift 2 ;;
    --dsh-home) DSH_HOME="${2:?}"; shift 2 ;;
    --repo-dir) ROOT_DIR="${2:?}"; shift 2 ;;
    --skip-plugin) SKIP_PLUGIN=1; shift ;;
    --skip-kb) SKIP_KB=1; shift ;;
    --skip-model) SKIP_MODEL=1; shift ;;
    --skip-tools) SKIP_TOOLS=1; shift ;;
    --skip-venv) SKIP_VENV=1; shift ;;
    --skip-service) SKIP_SERVICE=1; shift ;;
    --skip-tests) SKIP_TESTS=1; shift ;;
    --skip-dialogue-preflight) SKIP_DIALOGUE_PREFLIGHT=1; shift ;;
    --force-config) FORCE_CONFIG=1; shift ;;
    --refresh-kb) REFRESH_KB=1; shift ;;
    --kb-archive) KB_ARCHIVE="${2:?}"; shift 2 ;;
    --model-archive) MODEL_ARCHIVE="${2:?}"; shift 2 ;;
    --check-only) CHECK_ONLY=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (use --help)" ;;
  esac
done

# refresh derived paths after --repo-dir
PLUGIN_DIR="$ROOT_DIR/dsh-plugins/baton-layers"
CONFIG_TEMPLATE="$PLUGIN_DIR/examples/config/config.local-model.toml"
TOOLS_CATALOG="$ROOT_DIR/scripts/install/tools_catalog.json"
TOOLS_HELPER="$ROOT_DIR/scripts/install/configure_tools.py"
CONFIG_DIR="$DSH_HOME/config/baton-layers"
KB_FILE="$ROOT_DIR/data/knowledge/ctf_kb.jsonl"
INDEX_FILE="$ROOT_DIR/data/knowledge/embeddings.jsonl"
META_FILE="$ROOT_DIR/data/knowledge/embeddings.meta.json"
MODEL_DIR="$ROOT_DIR/models/fingerprint/qwen3-embedding-0.6b-ctf"
MODEL_SENTINEL="$MODEL_DIR/model.safetensors"
TIMESTAMP="$(date +%Y%m%d-%H%M%S)"

run() {
  if [[ "$DRY_RUN" == 1 ]]; then
    printf '[dry-run]'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}

have() { command -v "$1" >/dev/null 2>&1; }

ensure_command() {
  local c="$1" why="$2"
  if ! have "$c"; then die "missing '$c': $why"; fi
}

http_ok() {
  local url="$1"
  if have curl; then curl -fsS --max-time 2 "$url" >/dev/null 2>&1
  else python3 - "$url" >/dev/null 2>&1 <<'PY'
import sys, urllib.request
urllib.request.urlopen(sys.argv[1], timeout=2).read(1)
PY
  fi
}

gh_ready() {
  have gh && gh auth status >/dev/null 2>&1
}

fetch_asset() {
  local tag="$1" asset="$2" dest="$3"
  mkdir -p "$dest"
  log "downloading $asset ($tag) from $REPO_SLUG ..."
  if gh_ready; then
    run gh release download "$tag" -R "$REPO_SLUG" -p "$asset" -D "$dest" --clobber
    return 0
  fi
  if have curl; then
    # Public repository: direct release download without requiring gh auth.
    run curl -fL --retry 3 --retry-delay 2 -o "$dest/$asset" \
      "https://github.com/${REPO_SLUG}/releases/download/${tag}/${asset}"
    if have sha256sum; then
      local sums
      sums="$(curl -fsSL --max-time 30 "https://github.com/${REPO_SLUG}/releases/download/${tag}/SHA256SUMS" 2>/dev/null || true)"
      if [[ -n "$sums" ]] && grep -q " ${asset}$" <<<"$sums"; then
        ( cd "$dest" && grep " ${asset}$" <<<"$sums" | sha256sum -c - ) || die "SHA256 mismatch for $asset"
      fi
    fi
    return 0
  fi
  die "trying to download release asset '$asset' from $REPO_SLUG, but gh is unauthenticated and curl is missing. Install gh or curl, or download the asset manually and pass --kb-archive/--model-archive."
}

extract_archive() {
  local archive="$1" dest="$2"
  case "$archive" in
    *.tar.zst|*.tzst) run tar --zstd -xf "$archive" -C "$dest" ;;
    *.tar.gz|*.tgz) run tar -xzf "$archive" -C "$dest" ;;
    *.tar) run tar -xf "$archive" -C "$dest" ;;
    *) die "unknown archive format: $archive" ;;
  esac
}

find_fp_python() {
  local c
  for c in "$FP_PYTHON" "$HOME/Tools/Model/fp-venv/bin/python" "$ROOT_DIR/.venv-fp/bin/python" "$HOME/.cache/baton/fp-venv/bin/python"; do
    [[ -n "$c" && -x "$c" ]] && { printf '%s\n' "$c"; return 0; }
  done
  return 1
}

# ---------------------------------------------------------------- dialogue preflight
# Lightweight, non-blocking check of the legacy [dialogue] endpoint. Only runs
# when both an api_key (or api_key_env) and base_url are configured. It
# normalizes a root base_url to /v1 (same rule as src/llm.ts), sends GET
# <base>/models with a 5s timeout, and never prints the key or response body.
# A WARN never increments FAILURES; --check-only runs it too; skip with
# --skip-dialogue-preflight or BATON_SKIP_DIALOGUE_PREFLIGHT=1.
dialogue_preflight() {
  if [[ "$SKIP_DIALOGUE_PREFLIGHT" == 1 || "${BATON_SKIP_DIALOGUE_PREFLIGHT:-0}" == "1" ]]; then
    log "skip dialogue preflight (disabled)"
    return 0
  fi
  if [[ "$DRY_RUN" == 1 ]]; then
    log "would run dialogue preflight: GET <dialogue base_url>/models (timeout 5s, key/body not printed)"
    return 0
  fi
  if [[ ! -f "$CONFIG_DIR/config.toml" ]]; then
    log "SKIP dialogue preflight: config.toml missing"
    return 0
  fi
  local raw status url code
  raw="$(python3 - "$CONFIG_DIR/config.toml" <<'PY'
import os
import socket
import sys
import urllib.error
import urllib.request
from urllib.parse import quote, urlsplit, urlunsplit


def emit(status, url, code):
    print(f"{status}|{url}|{code}")


try:
    import tomllib
    with open(sys.argv[1], "rb") as fh:
        data = tomllib.load(fh)
except Exception:
    emit("SKIP", "-", "config_parse_error")
    raise SystemExit(0)

dlg = data.get("dialogue") if isinstance(data.get("dialogue"), dict) else {}
base = str(dlg.get("base_url") or "").strip()
key = str(dlg.get("api_key") or "").strip()
if not key:
    env_name = str(dlg.get("api_key_env") or "").strip()
    if env_name:
        key = os.environ.get(env_name, "").strip()
if not base or not key:
    emit("SKIP", "-", "dialogue api_key/base_url not both configured")
    raise SystemExit(0)

try:
    parts = urlsplit(base)
    if parts.scheme not in ("http", "https") or not parts.hostname:
        emit("WARN", "-", "invalid_url")
        raise SystemExit(0)
    host = parts.hostname
    if ":" in host and not host.startswith("["):
        host = f"[{host}]"
    netloc = host + (f":{parts.port}" if parts.port else "")
    netloc = netloc.replace("|", "%7C")
    path = parts.path.rstrip("/")
    if path.endswith("/chat/completions"):
        path = path[: -len("/chat/completions")]
    if path == "":
        path = "/v1"
    models_url = urlunsplit((parts.scheme, netloc, quote(path + "/models", safe="/%:@!$&'()*+,;=-._~"), "", ""))
except Exception:
    emit("WARN", "-", "invalid_url")
    raise SystemExit(0)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    # Never follow redirects: prevents the bearer key from being forwarded to
    # another host and keeps the probe single-request.
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


request = urllib.request.Request(
    models_url,
    method="GET",
    headers={"Authorization": f"Bearer {key}", "Accept": "application/json", "User-Agent": "Baton/0.1"},
)
opener = urllib.request.build_opener(NoRedirect)
try:
    with opener.open(request, timeout=5) as response:
        code = response.status
        response.read(1024)
    emit("OK", models_url, str(code))
except urllib.error.HTTPError as exc:
    try:
        exc.read(1024)
    except Exception:
        pass
    emit("WARN", models_url, str(exc.code))
except Exception as exc:
    reason = getattr(exc, "reason", exc)
    text = str(reason).lower()
    if isinstance(reason, (TimeoutError, socket.timeout)) or "timed out" in text or "timeout" in type(exc).__name__.lower():
        emit("WARN", models_url, "timeout")
    else:
        emit("WARN", models_url, f"error:{type(exc).__name__}")
PY
)" || raw="WARN|-|script_error"
  IFS='|' read -r status url code <<<"$raw"
  case "${status:-WARN}" in
    OK)
      log "OK  dialogue preflight: GET $url -> HTTP ${code:-200}（key 与响应体不输出）"
      ;;
    WARN)
      case "${code:-}" in
        401|403)
          warn "WARN dialogue preflight: GET $url -> HTTP $code；对话服务鉴权失败，请检查 [dialogue].api_key、模型与 base_url（不阻断安装）"
          ;;
        timeout)
          warn "WARN dialogue preflight: GET $url 超时（5s）；请检查 [dialogue].base_url、网络/代理与对话服务状态（不阻断安装）"
          ;;
        invalid_url)
          warn "WARN dialogue preflight: [dialogue].base_url 无效（需要 http/https URL）；请检查配置（不阻断安装）"
          ;;
        *)
          warn "WARN dialogue preflight: GET $url -> ${code:-unknown}；请检查 [dialogue].base_url、模型端点与对话服务状态（不阻断安装）"
          ;;
      esac
      ;;
    SKIP)
      if [[ "$code" == "config_parse_error" ]]; then
        log "SKIP dialogue preflight: 无法解析 config.toml"
      elif [[ "$code" == "dialogue api_key/base_url not both configured" ]]; then
        log "SKIP dialogue preflight: [dialogue] 未同时配置 api_key 与 base_url"
      else
        log "SKIP dialogue preflight: ${code:-not configured}"
      fi
      ;;
    *)
      warn "WARN dialogue preflight: 检查未完成（${code:-unknown}）；不阻断安装"
      ;;
  esac
  return 0
}

# ---------------------------------------------------------------- basic checks
[[ -f "$PLUGIN_DIR/package.json" ]] || die "not a Baton checkout (missing $PLUGIN_DIR/package.json)"
ensure_command python3 "required for config/tool generation and validation"
if [[ "$CHECK_ONLY" == 0 && "$SKIP_PLUGIN" == 0 ]]; then
  ensure_command dsh "DSH CLI is required (install DeepSeek Harness first)"
  ensure_command node "DSH plugin runtime needs Node >= 26"
fi
ensure_command node "Needed for plugin test / fingerprint smoke check"

log "repo:        $ROOT_DIR"
log "DSH_HOME:    $DSH_HOME"
log "profile:     $PROFILE"
log "config dir:  $CONFIG_DIR"
[[ "$DRY_RUN" == 1 ]] && log "mode:        DRY RUN (no files changed)"

# ---------------------------------------------------------------- plugin install
if [[ "$CHECK_ONLY" == 0 && "$SKIP_PLUGIN" == 0 ]]; then
  log "installing dsh-baton-layers into profile '$PROFILE' (link: $PLUGIN_DIR)"
  run env DSH_HOME="$DSH_HOME" dsh plugin --profile "$PROFILE" add "$PLUGIN_DIR"
  if [[ "$DRY_RUN" == 0 ]]; then
    if DSH_HOME="$DSH_HOME" dsh --profile "$PROFILE" --dump-config 2>/dev/null | grep -q 'dsh-baton-layers'; then
      log "plugin is present in profile '$PROFILE'"
    else
      warn "dsh --dump-config did not show dsh-baton-layers; check the profile and plugin install output"
      FAILURES=$((FAILURES+1))
    fi
  fi
elif [[ "$CHECK_ONLY" == 0 ]]; then
  log "skip plugin install (--skip-plugin)"
fi

# ---------------------------------------------------------------- KB / model
if [[ "$CHECK_ONLY" == 0 ]]; then
  if [[ ! -f "$KB_FILE" || ! -f "$INDEX_FILE" || ! -f "$META_FILE" || "$REFRESH_KB" == 1 ]]; then
    if [[ "$SKIP_KB" == 1 ]]; then
      warn "data/knowledge is incomplete and --skip-kb was set"
    else
      TMP="$(mktemp -d)"
      trap 'rm -rf "$TMP"' EXIT
      if [[ -n "$KB_ARCHIVE" ]]; then
        [[ -f "$KB_ARCHIVE" ]] || die "KB archive not found: $KB_ARCHIVE"
        log "extracting local KB archive $KB_ARCHIVE"
        extract_archive "$KB_ARCHIVE" "$ROOT_DIR"
      else
        fetch_asset "$RELEASE_TAG" "$KB_ASSET" "$TMP"
        log "extracting KB archive $KB_ASSET"
        extract_archive "$TMP/$KB_ASSET" "$ROOT_DIR"
      fi
    fi
  else
    log "KB files present: $(wc -l < "$KB_FILE" | tr -d ' ') entries"
  fi

  if [[ ! -f "$MODEL_SENTINEL" ]]; then
    if [[ "$SKIP_MODEL" == 1 ]]; then
      warn "embedding model not found and --skip-model was set: $MODEL_SENTINEL"
    else
      TMP_M="$(mktemp -d)"
      if [[ -n "$MODEL_ARCHIVE" ]]; then
        [[ -f "$MODEL_ARCHIVE" ]] || die "model archive not found: $MODEL_ARCHIVE"
        log "extracting local model archive $MODEL_ARCHIVE"
        extract_archive "$MODEL_ARCHIVE" "$ROOT_DIR"
      else
        fetch_asset "$MODEL_RELEASE_TAG" "$MODEL_ASSET" "$TMP_M"
        log "extracting model archive (this can take a minute; ~1 GB)"
        extract_archive "$TMP_M/$MODEL_ASSET" "$ROOT_DIR"
      fi
      rm -rf "$TMP_M"
    fi
  else
    log "embedding model present: $MODEL_DIR"
  fi
fi

# ---------------------------------------------------------------- fp python env
if [[ "$CHECK_ONLY" == 0 ]]; then
  if FP_PYTHON="$(find_fp_python 2>/dev/null || true)" && [[ -n "$FP_PYTHON" ]]; then
    log "fp python: $FP_PYTHON"
  elif [[ "$SKIP_VENV" == 0 && -f "$MODEL_SENTINEL" ]]; then
    FP_DIR="$ROOT_DIR/.venv-fp"
    if have uv; then
      log "creating fp virtualenv at $FP_DIR (Python 3.12) and installing torch/transformers/numpy ..."
      run uv venv --python 3.12 "$FP_DIR"
      run uv pip install --python "$FP_DIR/bin/python" torch --index-url https://download.pytorch.org/whl/cpu
      run uv pip install --python "$FP_DIR/bin/python" transformers numpy
    else
      log "creating fp virtualenv at $FP_DIR with python3 -m venv ..."
      run python3 -m venv "$FP_DIR"
      run "$FP_DIR/bin/pip" install --no-cache-dir torch --index-url https://download.pytorch.org/whl/cpu
      run "$FP_DIR/bin/pip" install --no-cache-dir transformers numpy
    fi
    FP_PYTHON="$FP_DIR/bin/python"
  else
    warn "no fp Python found (set BATON_FP_PYTHON or omit --skip-venv); the embedding service will not start"
    FP_PYTHON="$(command -v python3)"
  fi
fi

# ---------------------------------------------------------------- config + tools
if [[ "$CHECK_ONLY" == 0 ]]; then
  mkdir -p "$CONFIG_DIR"
  if [[ -f "$CONFIG_DIR/config.toml" && "$FORCE_CONFIG" == 0 ]]; then
    log "config.toml exists; keeping it (use --force-config to regenerate)"
  else
    if [[ -f "$CONFIG_DIR/config.toml" ]]; then
      run cp -p "$CONFIG_DIR/config.toml" "$CONFIG_DIR/config.toml.bak-$TIMESTAMP"
    fi
    log "writing $CONFIG_DIR/config.toml from local-model template"
    run python3 - "$CONFIG_TEMPLATE" "$CONFIG_DIR/config.toml" "$ROOT_DIR" "$FP_PYTHON" <<'PY'
import sys
from pathlib import Path
tpl, out, repo, py = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4]
s = tpl.read_text(encoding='utf-8')
s = s.replace('__REPO_DIR__', repo).replace('__FP_PYTHON__', py)
out.write_text(s, encoding='utf-8')
out.chmod(0o600)
PY
  fi

  if [[ "$SKIP_TOOLS" == 0 ]]; then
    if [[ -f "$CONFIG_DIR/tools.toml" && "$FORCE_CONFIG" == 0 ]]; then
      log "tools.toml exists; keeping it (use --force-config to regenerate)"
    else
      if [[ -f "$CONFIG_DIR/tools.toml" ]]; then
        run cp -p "$CONFIG_DIR/tools.toml" "$CONFIG_DIR/tools.toml.bak-$TIMESTAMP"
      fi
      run python3 "$TOOLS_HELPER" \
        --catalog "$TOOLS_CATALOG" \
        --output "$CONFIG_DIR/tools.toml" \
        --wrappers-dir "$CONFIG_DIR/wrappers" \
        --list-missing
    fi
  else
    log "skip tools.toml generation (--skip-tools)"
  fi
fi

port_from_config() {
  python3 - "$CONFIG_DIR/config.toml" <<'PY' 2>/dev/null || printf '8090\n'
import sys, tomllib
try:
    d = tomllib.load(open(sys.argv[1], 'rb'))
    print(int(d.get('embedding_service', {}).get('port', 8090)))
except Exception:
    print(8090)
PY
}
PORT="$(port_from_config)"
HEALTH_URL="http://127.0.0.1:$PORT/health"

# ---------------------------------------------------------------- embedding service
if [[ "$CHECK_ONLY" == 0 && "$SKIP_SERVICE" == 0 ]]; then
  if http_ok "$HEALTH_URL"; then
    log "embedding service already healthy on 127.0.0.1:$PORT"
  elif [[ ! -f "$MODEL_SENTINEL" ]]; then
    warn "embedding model missing; cannot start embedding service"
    FAILURES=$((FAILURES+1))
  else
    RUN_PY="$(find_fp_python 2>/dev/null || true)"; RUN_PY="${RUN_PY:-$FP_PYTHON}"
    mkdir -p "$CONFIG_DIR/logs"
    if [[ "$DRY_RUN" == 1 ]]; then
      log "would start: (cd $ROOT_DIR && $RUN_PY scripts/fingerprint/serve_embeddings.py --host 127.0.0.1 --port $PORT --model $MODEL_DIR)"
    else
      log "starting local embedding service on 127.0.0.1:$PORT ..."
      ( cd "$ROOT_DIR" && nohup "$RUN_PY" scripts/fingerprint/serve_embeddings.py \
          --host 127.0.0.1 --port "$PORT" --model "$MODEL_DIR" \
          > "$CONFIG_DIR/logs/embedding.log" 2>&1 & echo $! > "$CONFIG_DIR/embedding.pid" )
      ok=0
      for _ in $(seq 1 90); do
        if http_ok "$HEALTH_URL"; then ok=1; break; fi
        sleep 2
      done
      if [[ "$ok" == 1 ]]; then
        log "embedding service healthy (pid $(cat "$CONFIG_DIR/embedding.pid" 2>/dev/null || echo '?'))"
      else
        warn "embedding service failed to become healthy in 180s; see $CONFIG_DIR/logs/embedding.log"
        FAILURES=$((FAILURES+1))
      fi
    fi
  fi
elif [[ "$CHECK_ONLY" == 0 ]]; then
  log "skip embedding service (--skip-service)"
fi

# ---------------------------------------------------------------- validation
validate() {
  log "===== validation ====="
  if [[ "$SKIP_PLUGIN" == 0 || "$CHECK_ONLY" == 1 ]]; then
    if have dsh; then
      if DSH_HOME="$DSH_HOME" dsh --profile "$PROFILE" --dump-config 2>/dev/null | grep -q 'dsh-baton-layers'; then
        log "OK  dsh profile '$PROFILE' loads dsh-baton-layers"
      else
        warn "FAIL dsh profile '$PROFILE' does not show dsh-baton-layers"
        FAILURES=$((FAILURES+1))
      fi
    else
      warn "FAIL dsh not found; cannot verify profile composition"
      FAILURES=$((FAILURES+1))
    fi
  fi
  if [[ -f "$KB_FILE" && -f "$INDEX_FILE" && -f "$META_FILE" ]]; then
    if python3 - "$KB_FILE" "$INDEX_FILE" "$META_FILE" <<'PY'
import json,sys,hashlib
kb,emb,meta=sys.argv[1:4]
n=sum(1 for _ in open(kb)); e=sum(1 for _ in open(emb)); m=json.load(open(meta))
assert n==e==m['count'], f'count mismatch kb={n} emb={e} meta={m["count"]}'
assert hashlib.sha256(open(kb,'rb').read()).hexdigest()==m['kb_sha256']
assert hashlib.sha256(open(emb,'rb').read()).hexdigest()==m['index_sha256'], 'index_sha256 mismatch'
assert m.get('doc_text_version')=='kbtext-v1', f'doc_text_version={m.get("doc_text_version")}'
assert m.get('max_length')==320 and m.get('doc_text_max_chars')==800, 'index text limits mismatch'
hashes=m.get('entry_doc_hashes') or {}
assert len(hashes)==n, f'entry_doc_hashes={len(hashes)} != {n}'
kb_ids=[json.loads(l)['id'] for l in open(kb)]
emb_ids=[json.loads(l)['kb_id'] for l in open(emb)]
assert kb_ids==emb_ids, 'KB/index id order mismatch'
assert all(i in hashes for i in kb_ids), 'entry_doc_hashes missing ids'
stats_path=kb.rsplit('/',1)[0]+'/kb_stats.json'
try:
    st=json.load(open(stats_path))
    assert st.get('total_entries')==n, f'kb_stats total={st.get("total_entries")} != {n}'
except FileNotFoundError:
    pass
print(f'OK  KB {n} entries / index {e} / meta {m["count"]}; kb/index sha256 + doc_text_version + entry_doc_hashes match')
PY
    then :; else warn "FAIL KB/index/meta consistency"; FAILURES=$((FAILURES+1)); fi
  else
    warn "FAIL KB/index/meta missing"; FAILURES=$((FAILURES+1))
  fi
  if [[ -f "$CONFIG_DIR/tools.toml" ]]; then
    COUNT="$(python3 - "$CONFIG_DIR/tools.toml" <<'PY'
import sys,tomllib
d=tomllib.load(open(sys.argv[1],'rb')); print(len(d.get('cli_tools',{})))
PY
)"
    log "OK  tools.toml parsed, $COUNT local tools configured"
  else
    warn "tools.toml missing (use without --skip-tools or run configure_tools.py)"
  fi
  if http_ok "$HEALTH_URL"; then
    log "OK  embedding service healthy at $HEALTH_URL"
    if [[ -f "$CONFIG_DIR/config.toml" ]]; then
      if node --input-type=module - "$PLUGIN_DIR" "$CONFIG_DIR" <<'NODE'
import { pathToFileURL } from 'node:url'
const pluginDir = process.argv[2]
const { loadAppConfig } = await import(pathToFileURL(`${pluginDir}/src/config.ts`).href)
const { FingerprintService } = await import(pathToFileURL(`${pluginDir}/src/fingerprint/index.ts`).href)
const { makeSharePolicy } = await import(pathToFileURL(`${pluginDir}/src/privacy.ts`).href)
const loaded = loadAppConfig(process.argv[3])
const svc = new FingerprintService(loaded.config.fingerprint)
const r = await svc.matchText('Java 反序列化 CommonsCollections6 TiedMapEntry LazyMap HashSet Runtime.exec 链', makeSharePolicy([]))
if (r.status !== 'ok' || !r.candidates.length) throw new Error('fingerprint smoke failed: ' + JSON.stringify({status:r.status,error:r.error}))
const t = await svc.matchText('fuzz 扫不到 www.zip 备份文件 目录扫描无结果 软404 二进制', makeSharePolicy([]))
const trap = t.candidates.find(c => c.kb_id === 'tech:trap-web-backup-source-recon')
if (!trap) throw new Error('trap smoke failed: expected tech:trap-web-backup-source-recon in top candidates: ' + t.candidates.map(c => c.kb_id).join(','))
if (!(trap.steps?.length && trap.pitfalls?.length && trap.negative_result_checks?.length && trap.commands?.length)) {
  throw new Error('trap candidate missing v2 fields: ' + JSON.stringify({steps: trap.steps?.length, pitfalls: trap.pitfalls?.length, checks: trap.negative_result_checks?.length}))
}
console.log(`OK  fingerprint smoke: ${r.candidates[0].kb_id} (${r.candidates[0].score.toFixed(3)}); trap card + v2 fields OK`)
NODE
      then :; else warn "FAIL fingerprint smoke query (see above)"; FAILURES=$((FAILURES+1)); fi
    fi
  else
    warn "WARN embedding service not healthy at $HEALTH_URL; fingerprint live smoke skipped"
  fi
  # Config/service checks are done; probe the optional [dialogue] endpoint.
  # WARN only (never increments FAILURES) and runs with --check-only too.
  dialogue_preflight
  if [[ -f "$ROOT_DIR/scripts/eval/run_trap_eval.py" && -f "$ROOT_DIR/data/knowledge/eval/trap_cases.jsonl" ]]; then
    if http_ok "$HEALTH_URL"; then
      if ( cd "$ROOT_DIR" && python3 scripts/eval/run_trap_eval.py --tier smoke >/tmp/baton-trap-smoke.log 2>&1 ); then
        log "OK  trap replay smoke: $(grep -E '^summary:' /tmp/baton-trap-smoke.log | tail -1)"
      else
        warn "FAIL trap replay smoke; see /tmp/baton-trap-smoke.log"
        FAILURES=$((FAILURES+1))
      fi
    else
      warn "WARN trap replay smoke skipped (embedding service not healthy)"
    fi
  fi
  if [[ "$SKIP_TESTS" == 0 && "$DRY_RUN" == 0 ]]; then
    log "running plugin unit tests (node --test test/*.test.ts) ..."
    if ( cd "$PLUGIN_DIR" && node --test test/*.test.ts >/tmp/baton-layers-install-tests.log 2>&1 ); then
      log "OK  plugin tests: $(grep -E '^ℹ pass ' /tmp/baton-layers-install-tests.log | tail -1)"
    else
      warn "FAIL plugin tests; see /tmp/baton-layers-install-tests.log"
      FAILURES=$((FAILURES+1))
    fi
  elif [[ "$SKIP_TESTS" == 0 ]]; then
    log "would run plugin unit tests"
  fi
}

validate

echo
if [[ "$FAILURES" -gt 0 ]]; then
  warn "installation completed with $FAILURES validation failure(s); inspect the messages above."
else
  log "all automated checks passed."
fi
KB_COUNT="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["count"])' "$META_FILE" 2>/dev/null || echo "<meta count>")"
cat <<EOF

Next steps:
  1. Restart DSH if it was already running, e.g.  dsh web
  2. Open the Web UI -> sidebar "Baton Layers" -> 总览 / 指纹 / 工具 / 搜索 / 对话 / 观察.
  3. In a new session, verify layers:
       baton_fingerprint_status      -> entries should be ${KB_COUNT}
       baton_fingerprint_match       -> e.g. 'Java 反序列化 CommonsCollections6...'
                                        or trap symptom 'fuzz 扫不到 www.zip 备份 软404'
       baton_tools_list              -> local tools from $CONFIG_DIR/tools.toml
       baton_tool_run                -> e.g. checksec/file; pcap_triage overview on a .pcap; ffuf with extra_args
       baton_search                  -> only if DEEPSEEK_API_KEY (or configured provider) is set
       baton_dialogue_ask            -> only if a dialogue model is configured
  4. For full tool/layer configuration + live validation, give the README agent
     prompt in README.md or docs/DSH_BATON_LAYERS_INSTALL.md to another Agent.
  5. Embedding service log: $CONFIG_DIR/logs/embedding.log
     If it is not running after a reboot, start it in the panel's fingerprint page
     or re-run this script (it detects an existing healthy service first).

EOF
exit "$([[ "$FAILURES" -gt 0 ]] && echo 1 || echo 0)"
