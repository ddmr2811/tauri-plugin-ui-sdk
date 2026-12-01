#!/usr/bin/env bash
# Reproducible benchmarks for uisdk-rs:
#   - Cold and warm builds per crate (using a temporary CARGO_TARGET_DIR)
#   - Dependency counts and release binary sizes
#   - End-to-end MCP tool latency (p50 / p95 over N repetitions; requires WebKitGTK + X11/Xvfb;
#     runs `npm ci` and `npm run build` in guest-js and examples/tauri-vue)
#
# Usage:
#   scripts/bench.sh [--build] [--latency] [--all] [--n N]
#
# Environment:
#   PLUGIN_TARGET   Cargo target for tauri-plugin-ui-sdk (defaults to native on macOS or when
#                   webkit2gtk-4.1 is installed, otherwise x86_64-pc-windows-msvc).
#   BENCH_DISPLAY   X11 display for Xvfb during --latency (default :98).
set -euo pipefail
export LC_ALL=C

SCRIPT_PATH="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
cd "$(dirname "$SCRIPT_PATH")/.."

MODE=auto
N=20
while [ $# -gt 0 ]; do
  case "$1" in
    --build) MODE=build ;;
    --latency) MODE=latency ;;
    --all) MODE=all ;;
    --n)
      N=${2:?--n requires a positive integer}
      [[ "$N" =~ ^[1-9][0-9]*$ ]] || {
        echo "bench.sh: --n must be a positive integer (got: $N)" >&2
        exit 2
      }
      shift
      ;;
    -h | --help)
      sed -n '2,14p' "$SCRIPT_PATH" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "usage: scripts/bench.sh [--build] [--latency] [--all] [--n N]" >&2
      exit 2
      ;;
  esac
  shift
done

has_webkit() {
  command -v pkg-config >/dev/null 2>&1 && pkg-config --exists webkit2gtk-4.1
}

if [ -n "${PLUGIN_TARGET:-}" ]; then
  PLUGIN_TARGET_ARGS=(--target "$PLUGIN_TARGET")
  PLUGIN_LABEL="$PLUGIN_TARGET"
elif [ "$(uname -s)" = "Darwin" ] || has_webkit; then
  PLUGIN_TARGET_ARGS=()
  PLUGIN_LABEL="native"
else
  PLUGIN_TARGET_ARGS=(--target x86_64-pc-windows-msvc)
  PLUGIN_LABEL="x86_64-pc-windows-msvc"
fi

REV=$(git rev-parse --short HEAD 2>/dev/null || echo "unknown")
RUSTC=$(rustc --version | awk '{print $2}')

now_s() {
  if [ -n "${EPOCHREALTIME:-}" ]; then
    printf '%s' "$EPOCHREALTIME"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import time; print(f"{time.monotonic():.6f}")'
  else
    node -e 'process.stdout.write((Number(process.hrtime.bigint()) / 1e9).toFixed(6))'
  fi
}

fmt_s() {
  awk -v a="$1" -v b="$2" 'BEGIN { printf "%.2f s", b - a }'
}

measure_cmd() {
  local log="$BENCH_TMP/cmd.log"
  local t0 t1
  t0=$(now_s) || return 1
  if ! "$@" >"$log" 2>&1; then
    echo "bench.sh: command failed: $*" >&2
    tail -30 "$log" >&2
    return 1
  fi
  t1=$(now_s) || return 1
  fmt_s "$t0" "$t1"
}

count_deps() {
  local err="$BENCH_TMP/tree.err"
  local out count
  if ! out=$(cargo tree --prefix none -f "{p}" --no-dedupe "$@" 2>"$err"); then
    echo "bench.sh: cargo tree failed for: $*" >&2
    tail -20 "$err" >&2
    return 1
  fi
  count=$(printf '%s\n' "$out" | awk 'NF' | sort -u | wc -l | tr -d ' ')
  echo $((count > 0 ? count - 1 : 0))
}

BENCH_TMP=""
BENCH_XVFB_PID=""
BENCH_APP_PID=""
cleanup() {
  [ -n "$BENCH_APP_PID" ] && kill "$BENCH_APP_PID" 2>/dev/null || true
  [ -n "$BENCH_XVFB_PID" ] && kill "$BENCH_XVFB_PID" 2>/dev/null || true
  [ -n "$BENCH_TMP" ] && rm -rf "$BENCH_TMP"
  wait 2>/dev/null || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

ensure_tmp() {
  if [ -z "$BENCH_TMP" ]; then
    BENCH_TMP=$(mktemp -d "${TMPDIR:-/tmp}/uisdk-bench.XXXXXX")
  fi
}

run_build_bench() {
  ensure_tmp
  local tmp="$BENCH_TMP"

  echo "## Build times (rev \`$REV\`, rustc $RUSTC, temporary CARGO_TARGET_DIR)"
  echo
  echo "| Crate / profile | Cold | Warm |"
  echo "|---|---:|---:|"

  local cold warm td
  # 1. tauri-plugin-ui-sdk-core (debug)
  td="$tmp/core-debug"
  cold=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p tauri-plugin-ui-sdk-core) || exit 1
  warm=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p tauri-plugin-ui-sdk-core) || exit 1
  echo "| \`tauri-plugin-ui-sdk-core\` (debug) | $cold | $warm |"
  rm -rf "$td"

  # 2. ui-sdk-mcp (debug)
  td="$tmp/mcp-debug"
  cold=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p ui-sdk-mcp) || exit 1
  warm=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p ui-sdk-mcp) || exit 1
  echo "| \`ui-sdk-mcp\` (debug) | $cold | $warm |"
  rm -rf "$td"

  # 3. ui-sdk-mcp (release)
  td="$tmp/mcp-release"
  cold=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p ui-sdk-mcp --release) || exit 1
  warm=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p ui-sdk-mcp --release) || exit 1
  echo "| \`ui-sdk-mcp\` (release) | $cold | $warm |"

  local bin="$td/release/ui-sdk-mcp"
  local raw_bytes stripped_bytes="n/a"
  raw_bytes=$(wc -c <"$bin" | tr -d ' ')
  if command -v strip >/dev/null 2>&1; then
    cp "$bin" "$tmp/ui-sdk-mcp-stripped"
    strip "$tmp/ui-sdk-mcp-stripped"
    stripped_bytes=$(wc -c <"$tmp/ui-sdk-mcp-stripped" | tr -d ' ')
  fi
  rm -rf "$td"

  # 4. tauri-plugin-ui-sdk (--lib --all-features)
  td="$tmp/plugin-all"
  cold=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p tauri-plugin-ui-sdk --lib --all-features "${PLUGIN_TARGET_ARGS[@]}") || exit 1
  warm=$(CARGO_TARGET_DIR="$td" measure_cmd cargo build -p tauri-plugin-ui-sdk --lib --all-features "${PLUGIN_TARGET_ARGS[@]}") || exit 1
  echo "| \`tauri-plugin-ui-sdk\` (\`--lib --all-features\`, $PLUGIN_LABEL) | $cold | $warm |"
  rm -rf "$td"

  echo
  echo "## Dependencies and binary size (rev \`$REV\`)"
  echo
  echo "| Crate / artifact | Normal deps | All deps (incl. dev/build) | Size (bytes) | Notes |"
  echo "|---|---:|---:|---:|---|"

  local core_norm core_all mcp_norm mcp_all mcp_dups plugin_norm plugin_all
  core_norm=$(count_deps -p tauri-plugin-ui-sdk-core -e normal) || exit 1
  core_all=$(count_deps -p tauri-plugin-ui-sdk-core) || exit 1
  mcp_norm=$(count_deps -p ui-sdk-mcp -e normal) || exit 1
  mcp_all=$(count_deps -p ui-sdk-mcp) || exit 1
  mcp_dups=$(cargo tree -p ui-sdk-mcp -d --depth 0 --prefix none -f "{p}" 2>/dev/null | awk 'NF' | sort -u | tr '\n' ',' | sed 's/,$//; s/,/, /g')
  plugin_norm=$(count_deps -p tauri-plugin-ui-sdk --all-features "${PLUGIN_TARGET_ARGS[@]}" -e normal) || exit 1
  plugin_all=$(count_deps -p tauri-plugin-ui-sdk --all-features "${PLUGIN_TARGET_ARGS[@]}") || exit 1

  echo "| \`tauri-plugin-ui-sdk-core\` | $core_norm | $core_all | — | — |"
  echo "| \`ui-sdk-mcp\` | $mcp_norm | $mcp_all | — | duplicates: ${mcp_dups:-none} |"
  echo "| \`tauri-plugin-ui-sdk\` (\`--all-features\`, $PLUGIN_LABEL) | $plugin_norm | $plugin_all | — | — |"
  echo "| \`ui-sdk-mcp\` binary (\`--release\`) | — | — | $raw_bytes | unstripped |"
  echo "| \`ui-sdk-mcp\` binary (\`--release\`, stripped) | — | — | $stripped_bytes | \`strip\` |"
}

run_step() {
  local log="$BENCH_TMP/latency-build.log"
  if ! "$@" >"$log" 2>&1; then
    echo "bench.sh: failed: $*" >&2
    tail -30 "$log" >&2
    return 1
  fi
}

run_latency_bench() {
  if ! has_webkit; then
    echo "bench.sh: latency benchmark requires webkit2gtk-4.1 (run on a Linux machine with WebKitGTK)" >&2
    return 1
  fi
  ensure_tmp
  local target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
  local app="$target_dir/debug/ui-sdk-tauri-vue-example"
  local mcp="$target_dir/debug/ui-sdk-mcp"

  run_step bash -c 'cd guest-js && npm ci --no-audit --no-fund'
  run_step bash -c 'cd examples/tauri-vue && npm ci --no-audit --no-fund && npm run build'
  run_step env TAURI_CONFIG='{"build":{"frontendDist":"../../tauri-vue/dist"}}' \
    cargo build -p ui-sdk-tauri-vue-example -p ui-sdk-mcp

  if [ -z "${DISPLAY:-}" ]; then
    command -v Xvfb >/dev/null 2>&1 || {
      echo "bench.sh: DISPLAY is unset and Xvfb is not installed" >&2
      return 1
    }
    export DISPLAY="${BENCH_DISPLAY:-:98}"
    Xvfb "$DISPLAY" -screen 0 1280x1024x24 -nolisten tcp >/dev/null 2>&1 &
    BENCH_XVFB_PID=$!
    sleep 1
    kill -0 "$BENCH_XVFB_PID" 2>/dev/null || {
      echo "bench.sh: Xvfb failed to start on $DISPLAY" >&2
      return 1
    }
  fi

  # Isolate discovery files so ui-sdk-mcp can only talk to the app started by this benchmark.
  local run_dir="$BENCH_TMP/run"
  mkdir -m 0700 "$run_dir"
  local app_log="$BENCH_TMP/app.log"
  XDG_RUNTIME_DIR="$run_dir" UI_SDK_AGENT=1 "$app" >"$app_log" 2>&1 &
  BENCH_APP_PID=$!
  sleep 1
  kill -0 "$BENCH_APP_PID" 2>/dev/null || {
    echo "bench.sh: example app exited early:" >&2
    tail -30 "$app_log" >&2
    return 1
  }

  echo "## MCP latency (rev \`$REV\`, debug build, Vue example, N=$N)"
  echo
  echo "| Tool / case | N | min (ms) | p50 (ms) | p95 (ms) | max (ms) |"
  echo "|---|---:|---:|---:|---:|---:|"

  XDG_RUNTIME_DIR="$run_dir" BENCH_N="$N" BENCH_MCP="$mcp" BENCH_APP_PID="$BENCH_APP_PID" \
    node --input-type=module <<'EOF'
import { performance } from "node:perf_hooks"
import { start } from "./examples/tauri-vue/e2e/mcp-client.mjs"

const N = Number(process.env.BENCH_N || 20)
const WAIT_N = Math.min(N, 10)
const mcpBin = process.env.BENCH_MCP
const appPid = Number(process.env.BENCH_APP_PID)

const { mcp, request } = await start(mcpBin, [], "bench", (tools) => {
  try {
    process.kill(appPid, 0)
  } catch {
    throw new Error("benchmark app exited before publishing its tools")
  }
  const enumVals = tools[0]?.inputSchema?.properties?.window?.enum ?? []
  return tools.length >= 4 && enumVals.includes("main")
})

async function call(name, args) {
  const res = await request("tools/call", { name, arguments: { window: "main", ...args } }).reply
  if (res.error || res.result?.isError) {
    throw new Error(`${name} failed: ${JSON.stringify(res)}`)
  }
  return JSON.parse(res.result.content[0].text)
}

function stats(samples) {
  const s = [...samples].sort((a, b) => a - b)
  const pct = (p) => s[Math.min(s.length - 1, Math.ceil((p / 100) * s.length) - 1)]
  return {
    n: s.length,
    min: s[0].toFixed(2),
    p50: pct(50).toFixed(2),
    p95: pct(95).toFixed(2),
    max: s[s.length - 1].toFixed(2),
  }
}

async function bench(label, count, fn) {
  for (let i = 0; i < 2; i++) await fn(-i - 1)
  const samples = []
  for (let i = 0; i < count; i++) {
    const t0 = performance.now()
    await fn(i)
    samples.push(performance.now() - t0)
  }
  const st = stats(samples)
  console.log(`| ${label} | ${st.n} | ${st.min} | ${st.p50} | ${st.p95} | ${st.max} |`)
}

try {
  let cursor = (await call("changes", {})).next
  await bench("`changes` (poll)", N, async () => {
    const r = await call("changes", { since: cursor })
    cursor = r.next
  })
  await bench("`query` (`within: Region`)", N, async () => {
    await call("query", { within: "Region" })
  })
  await bench("`snapshot`", N, async () => {
    await call("snapshot", {})
  })
  await bench("`act` (`setValue`)", N, async (i) => {
    await call("act", { steps: [{ ref: "Project name", action: "setValue", args: [`Bench ${i}`] }] })
  })
  await bench("`query` (`closed: true`)", N, async () => {
    await call("query", { text: "Weekly digest", closed: true })
  })
  const waitSamples = []
  for (let i = -1; i < WAIT_N; i++) {
    const cur = (await call("changes", {})).next
    const waiting = call("changes", { since: cur, wait: 10 })
    await new Promise((r) => setTimeout(r, 50))
    const t0 = performance.now()
    await call("act", { steps: [{ ref: "Project name", action: "setValue", args: [`Wake ${i}`] }] })
    await waiting
    if (i >= 0) waitSamples.push(performance.now() - t0)
  }
  const wst = stats(waitSamples)
  console.log(`| \`changes\` (\`wait\`, woken by \`act\`) | ${wst.n} | ${wst.min} | ${wst.p50} | ${wst.p95} | ${wst.max} |`)
} finally {
  mcp.kill()
}
EOF
}

case "$MODE" in
  build)
    run_build_bench
    ;;
  latency)
    run_latency_bench
    ;;
  all)
    run_build_bench
    echo
    run_latency_bench
    ;;
  auto)
    run_build_bench
    if has_webkit && { [ -n "${DISPLAY:-}" ] || command -v Xvfb >/dev/null 2>&1; }; then
      echo
      run_latency_bench
    else
      echo
      echo "> Note: skipped MCP latency (requires webkit2gtk-4.1 and X11/Xvfb; run \`scripts/bench.sh --latency\` on a machine with WebKitGTK)."
    fi
    ;;
esac
