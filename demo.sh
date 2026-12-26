#!/usr/bin/env bash
set -euo pipefail

MODE="normal"
if [[ "${1:-}" == "--break" ]]; then
  MODE="break"
elif [[ -n "${1:-}" ]]; then
  echo "Usage: ./demo.sh [--break]" >&2
  exit 2
fi

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
echo "==> Building linktrain (release)"
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml" --quiet
BIN="$ROOT_DIR/target/release/linktrain"

WORK="$(mktemp -d /tmp/linktrain-demo-XXXXXX)"
cleanup() {
  rm -rf "$WORK"
}
trap cleanup EXIT

init_repo() {
  local name="$1"
  mkdir -p "$WORK/$name.git" "$WORK/$name"
  git -C "$WORK/$name.git" init --bare -b main --quiet
  git -C "$WORK/$name" init -b main --quiet
  git -C "$WORK/$name" config user.name "Demo Agent"
  git -C "$WORK/$name" config user.email "agent@example.com"
  git -C "$WORK/$name" remote add origin "$WORK/$name.git"
}

echo "==> Setting up 3 real git repos (schema-lib -> billing-svc -> reporting-cli)"
init_repo schema-lib
init_repo billing-svc
init_repo reporting-cli

# v1 on main
cat > "$WORK/schema-lib/index.js" <<'EOF'
exports.formatInvoice = (amount, currency) => currency + " " + amount.toFixed(2);
EOF
cat > "$WORK/schema-lib/test.js" <<'EOF'
const { formatInvoice } = require("./index.js");
if (formatInvoice(10, "USD") !== "USD 10.00") process.exit(1);
EOF
git -C "$WORK/schema-lib" add .
git -C "$WORK/schema-lib" commit -m "v1 schema" --quiet
git -C "$WORK/schema-lib" push -u origin main --quiet

cat > "$WORK/billing-svc/deps.json" <<EOF
{"schema_lib": "$WORK/schema-lib"}
EOF
cat > "$WORK/billing-svc/index.js" <<'EOF'
const deps = require("./deps.json");
const { formatInvoice } = require(deps.schema_lib);
exports.createBill = (amount) => formatInvoice(amount, "USD");
EOF
cat > "$WORK/billing-svc/test.js" <<'EOF'
const { createBill } = require("./index.js");
if (createBill(100) !== "USD 100.00") process.exit(1);
EOF
git -C "$WORK/billing-svc" add .
git -C "$WORK/billing-svc" commit -m "v1 billing" --quiet
git -C "$WORK/billing-svc" push -u origin main --quiet

cat > "$WORK/reporting-cli/deps.json" <<EOF
{"billing_svc": "$WORK/billing-svc"}
EOF
cat > "$WORK/reporting-cli/test.js" <<'EOF'
const deps = require("./deps.json");
const { createBill } = require(deps.billing_svc);
if (createBill(100) !== "USD 100.00") process.exit(1);
EOF
git -C "$WORK/reporting-cli" add .
git -C "$WORK/reporting-cli" commit -m "v1 reporting" --quiet
git -C "$WORK/reporting-cli" push -u origin main --quiet

# Agent branches: breaking v2 contract upgrade across all 3 repos
git -C "$WORK/schema-lib" checkout -b agent/invoice-v2 --quiet
cat > "$WORK/schema-lib/index.js" <<'EOF'
exports.formatInvoice = (opts) => {
  if (!opts || typeof opts !== "object" || typeof opts.taxRate !== "number") {
    throw new Error("v2 contract requires { amount, currency, taxRate }");
  }
  const total = opts.amount * (1 + opts.taxRate);
  return opts.currency + " " + total.toFixed(2) + " (tax " + (opts.taxRate * 100).toFixed(0) + "%)";
};
EOF
cat > "$WORK/schema-lib/test.js" <<'EOF'
const { formatInvoice } = require("./index.js");
if (formatInvoice({ amount: 100, currency: "USD", taxRate: 0.1 }) !== "USD 110.00 (tax 10%)") process.exit(1);
EOF
git -C "$WORK/schema-lib" add .
git -C "$WORK/schema-lib" commit -m "agent: upgrade formatInvoice to v2 contract" --quiet
# Leave schema-lib checked out on main to mirror unmerged upstream main
git -C "$WORK/schema-lib" checkout main --quiet

git -C "$WORK/billing-svc" checkout -b agent/invoice-v2 --quiet
cat > "$WORK/billing-svc/index.js" <<'EOF'
const deps = require("./deps.json");
const { formatInvoice } = require(deps.schema_lib);
exports.createBill = (amount, taxRate = 0.1) => formatInvoice({ amount, currency: "USD", taxRate });
EOF
cat > "$WORK/billing-svc/test.js" <<'EOF'
const { createBill } = require("./index.js");
if (createBill(100, 0.1) !== "USD 110.00 (tax 10%)") process.exit(1);
EOF
git -C "$WORK/billing-svc" add .
git -C "$WORK/billing-svc" commit -m "agent: adopt v2 formatInvoice" --quiet

git -C "$WORK/reporting-cli" checkout -b agent/invoice-v2 --quiet
if [[ "$MODE" == "break" ]]; then
  cat > "$WORK/reporting-cli/test.js" <<'EOF'
const deps = require("./deps.json");
const { createBill } = require(deps.billing_svc);
// Deliberate un-updated consumer expectation: expects v1 output against v2 upstream
if (createBill(100) !== "USD 100.00") {
  console.error("Contract mismatch: reporting-cli expected v1 output but got", createBill(100));
  process.exit(1);
}
EOF
else
  cat > "$WORK/reporting-cli/test.js" <<'EOF'
const deps = require("./deps.json");
const { createBill } = require(deps.billing_svc);
if (createBill(100, 0.1) !== "USD 110.00 (tax 10%)") process.exit(1);
EOF
fi
git -C "$WORK/reporting-cli" add .
git -C "$WORK/reporting-cli" commit -m "agent: update reporting-cli" --quiet

cat > "$WORK/train.json" <<'EOF'
{
  "train_id": "invoice-v2",
  "repos": [
    {
      "id": "reporting-cli",
      "path": "reporting-cli",
      "remote": "origin",
      "base_branch": "main",
      "head_branch": "agent/invoice-v2",
      "depends_on": ["billing-svc"],
      "verify_cmd": "node test.js",
      "overlays": [
        { "kind": "json_field", "dep": "billing-svc", "file": "deps.json", "key_path": ["billing_svc"] }
      ]
    },
    {
      "id": "schema-lib",
      "path": "schema-lib",
      "remote": "origin",
      "base_branch": "main",
      "head_branch": "agent/invoice-v2",
      "depends_on": [],
      "verify_cmd": "node test.js",
      "overlays": []
    },
    {
      "id": "billing-svc",
      "path": "billing-svc",
      "remote": "origin",
      "base_branch": "main",
      "head_branch": "agent/invoice-v2",
      "depends_on": ["schema-lib"],
      "verify_cmd": "node test.js",
      "overlays": [
        { "kind": "json_field", "dep": "schema-lib", "file": "deps.json", "key_path": ["schema_lib"] }
      ]
    }
  ]
}
EOF

echo "==> Step 1: Confirm standalone billing-svc test fails against unmerged schema-lib main"
if (cd "$WORK/billing-svc" && node test.js >/dev/null 2>&1); then
  echo "FAIL: expected standalone billing-svc test to fail" >&2
  exit 1
fi
echo "PASS: standalone billing-svc test failed as expected against unmerged schema-lib main"

echo "==> Step 2: linktrain plan (topological DAG resolution)"
"$BIN" plan --spec "$WORK/train.json"

STATE_DIR="$WORK/state"

if [[ "$MODE" == "break" ]]; then
  echo "==> Step 3 (--break): linktrain verify must catch reporting-cli breakage and leave schema-lib main untouched"
  SCHEMA_BEFORE="$(git -C "$WORK/schema-lib" rev-parse main)"
  if "$BIN" verify --spec "$WORK/train.json" --state-dir "$STATE_DIR"; then
    echo "UNEXPECTED PASS: verify should have failed in --break mode" >&2
    exit 0
  fi
  SCHEMA_AFTER="$(git -C "$WORK/schema-lib" rev-parse main)"
  if [[ "$SCHEMA_BEFORE" != "$SCHEMA_AFTER" ]]; then
    echo "FAIL: schema-lib main moved despite verify failure" >&2
    exit 2
  fi
  echo "OBSERVED EXPECTED FAILURE: train blocked pre-merge and schema-lib main stayed at ${SCHEMA_AFTER:0:12}"
  exit 1
fi

echo "==> Step 3: linktrain verify (isolated worktree overlays across all 3 unmerged branches)"
"$BIN" verify --spec "$WORK/train.json" --state-dir "$STATE_DIR"

echo "==> Step 4: linktrain land with simulated crash after schema-lib"
set +e
"$BIN" land --spec "$WORK/train.json" --state-dir "$STATE_DIR" --simulate-crash-after schema-lib
CRASH_CODE=$?
set -e
if [[ "$CRASH_CODE" -ne 99 ]]; then
  echo "FAIL: expected simulated crash exit 99, got $CRASH_CODE" >&2
  exit 1
fi
"$BIN" status --spec "$WORK/train.json" --state-dir "$STATE_DIR"

echo "==> Step 5: linktrain land --resume (reconciles git ancestry and finishes remaining repos)"
"$BIN" land --spec "$WORK/train.json" --state-dir "$STATE_DIR" --resume

echo "==> Step 6: Verify remotes received all 3 main branches and zero overlay paths leaked"
for r in schema-lib billing-svc reporting-cli; do
  REMOTE_SHA="$(git -C "$WORK/$r.git" rev-parse refs/heads/main)"
  LOCAL_SHA="$(git -C "$WORK/$r" rev-parse main)"
  if [[ "$REMOTE_SHA" != "$LOCAL_SHA" ]]; then
    echo "FAIL: remote main mismatch for $r" >&2
    exit 1
  fi
  echo "  [OK] $r remote main = ${REMOTE_SHA:0:12}"
done

if git -C "$WORK/billing-svc" show main:deps.json | grep -q "linktrain-verify"; then
  echo "FAIL: temporary overlay leaked into committed deps.json" >&2
  exit 1
fi
echo "PASS: LinkTrain verified, crash-recovered, and landed all 3 repos cleanly."
