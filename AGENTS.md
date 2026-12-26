# AGENTS.md

## Goal and claim

**LinkTrain** is a local-first, zero-dependency Rust CLI that verifies coupled coding-agent branches across multiple git repositories together before any repo merges, then lands them in strict topological order with revision pinning and crash-resumable git reconciliation.

**Claim proven by this POC:**
1. A 3-repo breaking contract change (`schema-lib -> billing-svc -> reporting-cli`) that fails standalone testing on `billing-svc` passes joint pre-merge verification via isolated temporary git worktrees and non-committed overlays, with zero overlay leakage into committed git history.
2. If any downstream consumer fails verification, zero repos are merged.
3. If any repo's candidate or base branch drifts between `verify` and `land`, landing halts before merging any repo.
4. If the process crashes mid-land (even after git merges a repo and before the state file is updated), `land --resume` reconciles real git ancestry (`git merge-base --is-ancestor`) and completes the remaining repos idempotently without double-merging.

## Real vs stubbed status

- **100% real local execution:** real `git init --bare` remotes, real local git repos, real `git worktree` creation and cleanup, real `git merge --no-ff`, real `git push`, real atomic temp-file + fsync + rename state persistence, and real Node.js test execution in `tests/integration.rs` and `demo.sh`.
- **Not yet implemented (next steps):** GitHub/GitLab PR API adapter, lockfile/registry-aware overlays (Go `replace`, pnpm/npm lockfile refresh, Python editable installs), and speculative multi-train batching.

## Data shape

Core types live in `src/model.rs`:
- `TrainSpec`: `train_id`, `repos: Vec<RepoSpec>`.
- `RepoSpec`: `id`, `path`, `remote`, `base_branch`, `head_branch`, `depends_on`, `verify_cmd`, `overlays: Vec<OverlayRule>`.
- `OverlayRule`: `EnvPath { dep, var }` | `JsonField { dep, file, key_path, prefix }` | `CargoPatch { dep, crate_name, source }`.
- `TrainRun`: `train_id`, `status: TrainStatus (Verified | VerifyFailed | Landing | Landed | Halted)`, `topo_order`, `repos: Vec<PinnedRepoState>`, `last_error`.
- `PinnedRepoState`: `id`, `repo_path`, `base_branch`, `head_branch`, `expected_base_sha`, `expected_head_sha`, `verified`, `verify_exit_code`, `land_status: RepoLandStatus (Pending | Landed | Failed)`, `landed_sha`.

## Repo map

- `Cargo.toml`: Rust 2021 package, zero external dependencies.
- `src/json.rs`: Minimal RFC-8259 JSON parser and pretty-printer.
- `src/model.rs`: Domain types, JSON codecs, and Kahn topological sort with cycle/unknown-dep validation.
- `src/git.rs`: Explicit `git` CLI wrappers (`rev_parse`, `is_ancestor`, `worktree_add_*`, `worktree_remove`, `merge_sha`, `push_branch`, `is_clean`).
- `src/engine.rs`: `plan`, `verify`, `land`, overlay application, RAII `WorktreeGuard`, atomic state persistence, and crash reconciliation.
- `src/main.rs`: CLI entrypoint (`plan`, `verify`, `land`, `status`).
- `tests/integration.rs`: 5 real-git end-to-end integration tests (happy path, pre-merge breakage, TOCTOU drift, crash/resume with stale state reconciliation, cycle rejection).
- `demo.sh`: Self-contained user-workflow demo with `--break` mode.

## Fresh-clone setup, run, and verify

```bash
cargo test
./demo.sh
./demo.sh --break # must exit non-zero (1)
```

## Design decisions

1. **Zero external crates:** Compiles offline in under 1 second and works behind corporate proxies without crates.io access.
2. **Non-committed overlays in detached worktrees:** Upstream candidate worktrees are mounted into downstream worktrees only during `verify`; `WorktreeGuard` removes all temporary worktrees on exit or error so overlays can never leak into a commit.
3. **Git ancestry as source of truth on resume:** On `land --resume`, `is_ancestor(expected_head_sha, base_branch)` determines whether a repo already landed, rather than trusting the state file alone.
4. **Atomic state writes:** Every state transition writes to a hidden sibling temp file, calls `sync_all()`, and renames into place.

## Known limits

- Local git repos only; no GitHub/GitLab API transport yet.
- `land` uses `git merge --no-ff`; rebase/squash strategies are not configurable yet.
- `CargoPatch` appends `[patch.<source>]` to `Cargo.toml` without merging into an existing `[patch.<source>]` table if one is already present.
- No automatic compensating revert if repo 2 fails to merge after repo 1 has already pushed to remote `main`.

## Prioritized next steps

1. **GitHub PR transport adapter:** Add `--github` mode that resolves `head_branch` / `base_branch` SHAs via `gh api`, fetches PR refs locally for `verify`, and lands via GitHub Merge API with expected `sha` pinning.
   - *Done when:* Integration test against a mock GitHub HTTP server verifies PR SHA pinning and rejects landing on HTTP 409 SHA mismatch.
2. **Go `replace` and TOML-aware `CargoPatch` overlays:** Support `go.mod` `replace` directives and merge into existing `[patch.*]` tables in `Cargo.toml`.
   - *Done when:* Integration test runs a real 2-repo Rust workspace and 2-repo Go module train with existing `[patch]` / `replace` sections and passes `verify` + `land`.
3. **Compensating revert plan on mid-train halt:** Emit an explicit `linktrain rollback` command that generates revert commits in reverse topological order when a train halts partway through `land`.
   - *Done when:* Integration test triggers a merge conflict on repo 2 after repo 1 lands, runs `linktrain rollback`, and verifies repo 1's `main` returns to v1 behavior cleanly.
4. **Hivemind OS / `graphrun` durable adapter:** Expose `TrainRun` step execution as a `graphrun` DAG so multi-hour agent runs can checkpoint verify/land steps alongside agent coding waves.
   - *Done when:* A `graphrun` workflow invokes `verify` and `land` steps and resumes cleanly after process kill.

## Working rules

- Keep zero external runtime dependencies unless a clear feature (such as TLS HTTP for GitHub API) justifies adding one.
- Every state-changing command must be idempotent under crash and retry; test every new state transition with a simulated crash.
- Never pollute a user's or agent's checked-out working tree; refuse to merge into a dirty checkout.

## Sources

- Grok Build Cloud Agents Cross-Repo Tasks (Dec 23, 2026): https://www.remio.ai/articles/grok-build-cloud-agents-add-cross-repo-tasks
- Google SpannerCG shared cross-repo code graphs (Dec 19, 2026): https://mlq.ai/news/google-open-sources-spannercg-to-cut-ai-coding-agent-token-use-by-up-to-50/
- GitHub Agentic Workflows Cross-Repository Operations (Dec 24, 2026): https://github.github.com/gh-aw/reference/cross-repository/
- Mergify Depends-On guide (updated July 2026): https://mergify.com/guides/manage-dependent-prs-depends-on
- Merge queues and AI agents (Simon Chapman, Dec 21, 2026): https://simonchapman.tech/guides/merge-queues-and-ai-agents/
