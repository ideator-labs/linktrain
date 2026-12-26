# LinkTrain

Local-first cross-repo linked-PR verification and crash-resumable topological merge train for coding-agent fleets.

See [AGENTS.md](./AGENTS.md) for the full agent handoff, data shape, design decisions, and next steps.

## Problem

Coding agents increasingly work across repository boundaries (for example, updating a shared schema or SDK in `schema-lib` and its consumers in `billing-svc` and `reporting-cli`). Single-repo merge queues cannot test `billing-svc`'s unmerged branch against `schema-lib`'s unmerged branch. Commercial `Depends-On` bots only hold merges until upstream lands, meaning if `schema-lib` still breaks `reporting-cli`, `schema-lib` is already on `main`.

## What LinkTrain does

1. **Topological DAG planning (`plan`):** Validates repository dependencies and rejects missing references or cycles.
2. **Pre-merge linked verification (`verify`):** Pins every repo's candidate `HEAD` SHA and `base` SHA, creates isolated temporary git worktrees, injects non-committed dependency overlays (`json_field`, `cargo_patch`, or `env_path`) pointing downstream repos at upstream candidate worktrees, and runs every repo's test command before any repo merges.
3. **Revision-pinned, crash-resumable landing (`land`):** Refuses to merge if any repo's candidate branch or base branch drifted since verification (TOCTOU guard). Lands repos in topological order, checkpoints state atomically after each repo, and reconciles real git ancestry on `--resume` after a mid-train crash so already-merged repos are never double-merged.

## Quick start

Requirements: Rust (`cargo`), `git`, and `node` (used by the 3-repo demo fixtures). Zero external Rust crates are required.

```bash
cargo test
./demo.sh
./demo.sh --break
```

- `./demo.sh` exits `0`: proves standalone failure against unmerged `main`, pre-merge linked verification pass, simulated crash after repo 1, idempotent `--resume` landing of repos 2 and 3, remote push check, and zero overlay leakage into git history.
- `./demo.sh --break` exits `1`: introduces an un-updated contract consumer in `reporting-cli`, proves `linktrain verify` fails before any merge, and confirms `schema-lib`'s `main` stays untouched.

## Limits

- Local git repositories and remotes only in this POC; GitHub PR API integration (fetching PR refs, posting commit statuses, calling GitHub merge API) is a documented next step.
- Overlay synthesizers currently cover `json_field`, `cargo_patch`, and `env_path`. Private registries, lockfile regeneration, and multi-container Docker Compose services are not handled yet.
- If a crash or external push causes a merge conflict after an upstream repo has already landed on `main`, `linktrain` halts and reports exact repo status rather than auto-reverting upstream `main`.
