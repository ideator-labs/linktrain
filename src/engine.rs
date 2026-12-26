use crate::git;
use crate::json::{self, JsonValue};
use crate::model::{OverlayRule, PinnedRepoState, RepoLandStatus, RepoSpec, TrainRun, TrainSpec, TrainStatus};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "linktrain-{}-{}-{}-{}",
        prefix,
        std::process::id(),
        nanos,
        seq
    ));
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create temp dir '{}': {}", dir.display(), e))?;
    Ok(dir)
}

struct WorktreeGuard {
    root: PathBuf,
    entries: Vec<(PathBuf, PathBuf)>,
}

impl WorktreeGuard {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            entries: Vec::new(),
        }
    }

    fn track(&mut self, repo: PathBuf, worktree: PathBuf) {
        self.entries.push((repo, worktree));
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        for (repo, wt) in self.entries.iter().rev() {
            git::worktree_remove(repo, wt);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn state_file_path(state_dir: &Path, train_id: &str) -> PathBuf {
    state_dir.join(format!("{}.state.json", train_id))
}

pub fn save_state_atomic(state_dir: &Path, run: &TrainRun) -> Result<PathBuf, String> {
    fs::create_dir_all(state_dir)
        .map_err(|e| format!("failed to create state dir '{}': {}", state_dir.display(), e))?;
    let target = state_file_path(state_dir, &run.train_id);
    let tmp = state_dir.join(format!(
        ".{}.state.json.tmp.{}",
        run.train_id,
        std::process::id()
    ));
    let body = run.to_json().to_pretty_string();
    {
        let mut f = fs::File::create(&tmp)
            .map_err(|e| format!("failed to create temp state '{}': {}", tmp.display(), e))?;
        f.write_all(body.as_bytes())
            .map_err(|e| format!("failed to write temp state '{}': {}", tmp.display(), e))?;
        f.sync_all()
            .map_err(|e| format!("failed to fsync temp state '{}': {}", tmp.display(), e))?;
    }
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!(
            "failed to rename '{}' to '{}': {}",
            tmp.display(),
            target.display(),
            e
        )
    })?;
    Ok(target)
}

pub fn load_state(state_dir: &Path, train_id: &str) -> Result<TrainRun, String> {
    let target = state_file_path(state_dir, train_id);
    let raw = fs::read_to_string(&target)
        .map_err(|e| format!("failed to read state '{}': {}", target.display(), e))?;
    let val = json::parse(&raw).map_err(|e| e.to_string())?;
    TrainRun::from_json(&val)
}

#[derive(Debug)]
pub struct PlanEntry {
    pub id: String,
    pub base_branch: String,
    pub head_branch: String,
    pub base_sha: String,
    pub head_sha: String,
    pub depends_on: Vec<String>,
}

pub fn plan(spec: &TrainSpec) -> Result<Vec<PlanEntry>, String> {
    let order = spec.topo_order()?;
    let mut entries = Vec::with_capacity(order.len());
    for id in order {
        let repo = spec.repo_by_id(&id).unwrap();
        let base_sha = git::rev_parse(&repo.path, &repo.base_branch)?;
        let head_sha = git::rev_parse(&repo.path, &repo.head_branch)?;
        entries.push(PlanEntry {
            id,
            base_branch: repo.base_branch.clone(),
            head_branch: repo.head_branch.clone(),
            base_sha,
            head_sha,
            depends_on: repo.depends_on.clone(),
        });
    }
    Ok(entries)
}

pub fn verify(spec: &TrainSpec, state_dir: &Path) -> Result<TrainRun, String> {
    let order = spec.topo_order()?;
    let mut pinned = Vec::with_capacity(order.len());
    for id in &order {
        let repo = spec.repo_by_id(id).unwrap();
        let base_sha = git::rev_parse(&repo.path, &repo.base_branch)?;
        let head_sha = git::rev_parse(&repo.path, &repo.head_branch)?;
        pinned.push(PinnedRepoState {
            id: repo.id.clone(),
            repo_path: repo.path.to_string_lossy().to_string(),
            base_branch: repo.base_branch.clone(),
            head_branch: repo.head_branch.clone(),
            expected_base_sha: base_sha,
            expected_head_sha: head_sha,
            verified: false,
            verify_exit_code: None,
            land_status: RepoLandStatus::Pending,
            landed_sha: None,
        });
    }

    let tmp_root = fresh_temp_dir("verify")?;
    let mut guard = WorktreeGuard::new(tmp_root.clone());
    let mut worktrees: BTreeMap<String, PathBuf> = BTreeMap::new();

    for state in &pinned {
        let repo = spec.repo_by_id(&state.id).unwrap();
        let wt_dir = tmp_root.join(&state.id);
        git::worktree_add_detached(&repo.path, &wt_dir, &state.expected_head_sha)?;
        guard.track(repo.path.clone(), wt_dir.clone());
        worktrees.insert(state.id.clone(), wt_dir);
    }

    let mut run = TrainRun {
        train_id: spec.train_id.clone(),
        status: TrainStatus::VerifyFailed,
        topo_order: order.clone(),
        repos: pinned,
        last_error: None,
    };

    for state in &mut run.repos {
        let repo = spec.repo_by_id(&state.id).unwrap();
        let wt_dir = worktrees.get(&state.id).unwrap();
        let extra_env = apply_overlays(repo, wt_dir, &worktrees)?;

        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(&repo.verify_cmd).current_dir(wt_dir);
        for dep_id in &repo.depends_on {
            if let Some(dep_wt) = worktrees.get(dep_id) {
                let env_name = format!(
                    "LINKTRAIN_DEP_{}",
                    dep_id.to_uppercase().replace('-', "_")
                );
                cmd.env(env_name, dep_wt);
            }
        }
        for (k, v) in &extra_env {
            cmd.env(k, v);
        }

        let output = cmd
            .output()
            .map_err(|e| format!("failed to run verify_cmd for '{}': {}", repo.id, e))?;
        let code = output.status.code().unwrap_or(-1);
        state.verify_exit_code = Some(code);
        if !output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = format!(
                "verification failed for repo '{}' (exit {}): {}{}",
                repo.id,
                code,
                stdout.trim(),
                if stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!(" | {}", stderr.trim())
                }
            );
            run.status = TrainStatus::VerifyFailed;
            run.last_error = Some(detail.clone());
            save_state_atomic(state_dir, &run)?;
            return Err(detail);
        }
        state.verified = true;
    }

    run.status = TrainStatus::Verified;
    run.last_error = None;
    save_state_atomic(state_dir, &run)?;
    Ok(run)
}

fn apply_overlays(
    repo: &RepoSpec,
    wt_dir: &Path,
    worktrees: &BTreeMap<String, PathBuf>,
) -> Result<Vec<(String, String)>, String> {
    let mut env_pairs = Vec::new();
    for rule in &repo.overlays {
        match rule {
            OverlayRule::EnvPath { dep, var } => {
                let dep_wt = worktrees
                    .get(dep)
                    .ok_or_else(|| format!("missing worktree for dep '{}'", dep))?;
                env_pairs.push((var.clone(), dep_wt.to_string_lossy().to_string()));
            }
            OverlayRule::JsonField {
                dep,
                file,
                key_path,
                prefix,
            } => {
                let dep_wt = worktrees
                    .get(dep)
                    .ok_or_else(|| format!("missing worktree for dep '{}'", dep))?;
                let target_file = wt_dir.join(file);
                let raw = fs::read_to_string(&target_file).map_err(|e| {
                    format!(
                        "overlay json_field failed to read '{}': {}",
                        target_file.display(),
                        e
                    )
                })?;
                let mut doc = json::parse(&raw).map_err(|e| {
                    format!(
                        "overlay json_field invalid JSON in '{}': {}",
                        target_file.display(),
                        e
                    )
                })?;
                let new_val = format!("{}{}", prefix, dep_wt.to_string_lossy());
                set_json_path(&mut doc, key_path, JsonValue::String(new_val))?;
                fs::write(&target_file, doc.to_pretty_string()).map_err(|e| {
                    format!(
                        "overlay json_field failed to write '{}': {}",
                        target_file.display(),
                        e
                    )
                })?;
            }
            OverlayRule::CargoPatch {
                dep,
                crate_name,
                source,
            } => {
                let dep_wt = worktrees
                    .get(dep)
                    .ok_or_else(|| format!("missing worktree for dep '{}'", dep))?;
                let cargo_toml = wt_dir.join("Cargo.toml");
                let mut raw = fs::read_to_string(&cargo_toml).map_err(|e| {
                    format!(
                        "overlay cargo_patch failed to read '{}': {}",
                        cargo_toml.display(),
                        e
                    )
                })?;
                raw.push_str(&format!(
                    "\n[patch.{}]\n{} = {{ path = {:?} }}\n",
                    source,
                    crate_name,
                    dep_wt.to_string_lossy()
                ));
                fs::write(&cargo_toml, raw).map_err(|e| {
                    format!(
                        "overlay cargo_patch failed to write '{}': {}",
                        cargo_toml.display(),
                        e
                    )
                })?;
            }
        }
    }
    Ok(env_pairs)
}

fn set_json_path(root: &mut JsonValue, path: &[String], value: JsonValue) -> Result<(), String> {
    if path.is_empty() {
        return Err("json_field overlay key_path must not be empty".to_string());
    }
    let mut cur = root;
    for key in &path[..path.len() - 1] {
        let obj = cur
            .as_object_mut()
            .ok_or_else(|| format!("json_field path segment '{}' is not an object", key))?;
        cur = obj
            .entry(key.clone())
            .or_insert_with(|| JsonValue::Object(BTreeMap::new()));
    }
    let last = &path[path.len() - 1];
    let obj = cur
        .as_object_mut()
        .ok_or_else(|| format!("json_field parent of '{}' is not an object", last))?;
    obj.insert(last.clone(), value);
    Ok(())
}

#[derive(Debug, Default)]
pub struct LandOptions {
    pub resume: bool,
    pub simulate_crash_after: Option<String>,
}

pub fn land(spec: &TrainSpec, state_dir: &Path, opts: &LandOptions) -> Result<TrainRun, String> {
    let mut run = load_state(state_dir, &spec.train_id)?;
    if run.status == TrainStatus::Landed {
        return Ok(run);
    }
    if run.status != TrainStatus::Verified && !opts.resume {
        return Err(format!(
            "train '{}' has status '{}' (run 'verify' first, or pass --resume if recovering a partial land)",
            run.train_id,
            run.status.as_str()
        ));
    }
    if run.status == TrainStatus::VerifyFailed {
        return Err(format!(
            "train '{}' failed verification and cannot be landed; fix and re-run 'verify'",
            run.train_id
        ));
    }

    for state in &mut run.repos {
        let repo = spec
            .repo_by_id(&state.id)
            .ok_or_else(|| format!("state references unknown repo '{}'", state.id))?;
        if !state.verified {
            return Err(format!(
                "repo '{}' was not verified in train '{}'",
                state.id, run.train_id
            ));
        }

        let already_merged =
            git::is_ancestor(&repo.path, &state.expected_head_sha, &state.base_branch)?;
        if already_merged {
            let current_base = git::rev_parse(&repo.path, &state.base_branch)?;
            state.land_status = RepoLandStatus::Landed;
            state.landed_sha = Some(current_base);
            if let Some(ref remote) = repo.remote {
                git::push_branch(&repo.path, remote, &state.base_branch)?;
            }
            continue;
        }

        let current_head = git::rev_parse(&repo.path, &state.head_branch)?;
        if current_head != state.expected_head_sha {
            let msg = format!(
                "revision drift detected on repo '{}' branch '{}': verified {}, current {} (re-run verify)",
                state.id, state.head_branch, state.expected_head_sha, current_head
            );
            run.status = TrainStatus::Halted;
            run.last_error = Some(msg.clone());
            save_state_atomic(state_dir, &run)?;
            return Err(msg);
        }
        let current_base = git::rev_parse(&repo.path, &state.base_branch)?;
        if current_base != state.expected_base_sha {
            let msg = format!(
                "base branch drift detected on repo '{}' branch '{}': verified {}, current {} (re-run verify)",
                state.id, state.base_branch, state.expected_base_sha, current_base
            );
            run.status = TrainStatus::Halted;
            run.last_error = Some(msg.clone());
            save_state_atomic(state_dir, &run)?;
            return Err(msg);
        }
        state.land_status = RepoLandStatus::Pending;
    }

    run.status = TrainStatus::Landing;
    run.last_error = None;
    save_state_atomic(state_dir, &run)?;

    for i in 0..run.repos.len() {
        if run.repos[i].land_status == RepoLandStatus::Landed {
            continue;
        }
        let repo_id = run.repos[i].id.clone();
        let expected_head = run.repos[i].expected_head_sha.clone();
        let base_branch = run.repos[i].base_branch.clone();
        let head_branch = run.repos[i].head_branch.clone();
        let repo = spec.repo_by_id(&repo_id).unwrap();

        let msg = format!(
            "linktrain({}): land {} ({})",
            run.train_id,
            head_branch,
            &expected_head[..expected_head.len().min(12)]
        );

        let merge_result = land_single_repo(repo, &base_branch, &expected_head, &msg);
        match merge_result {
            Ok(landed_sha) => {
                run.repos[i].land_status = RepoLandStatus::Landed;
                run.repos[i].landed_sha = Some(landed_sha);
                save_state_atomic(state_dir, &run)?;
            }
            Err(err) => {
                run.repos[i].land_status = RepoLandStatus::Failed;
                run.status = TrainStatus::Halted;
                run.last_error = Some(err.clone());
                save_state_atomic(state_dir, &run)?;
                return Err(err);
            }
        }

        if opts.simulate_crash_after.as_deref() == Some(repo_id.as_str()) {
            return Err(format!(
                "SIMULATED_CRASH: terminated immediately after landing '{}' (re-run with --resume)",
                repo_id
            ));
        }
    }

    run.status = TrainStatus::Landed;
    run.last_error = None;
    save_state_atomic(state_dir, &run)?;
    Ok(run)
}

fn land_single_repo(
    repo: &RepoSpec,
    base_branch: &str,
    expected_head_sha: &str,
    message: &str,
) -> Result<String, String> {
    if git::branch_checked_out_in_main(&repo.path, base_branch)? {
        if !git::is_clean(&repo.path)? {
            return Err(format!(
                "repo '{}' has uncommitted changes on checked-out branch '{}'; refusing to merge",
                repo.id, base_branch
            ));
        }
        let sha = git::merge_sha(&repo.path, expected_head_sha, message)?;
        if !git::is_clean(&repo.path)? {
            return Err(format!(
                "repo '{}' working tree not clean after merge",
                repo.id
            ));
        }
        if let Some(ref remote) = repo.remote {
            git::push_branch(&repo.path, remote, base_branch)?;
        }
        Ok(sha)
    } else {
        let tmp_root = fresh_temp_dir("land")?;
        let mut guard = WorktreeGuard::new(tmp_root.clone());
        let wt_dir = tmp_root.join(&repo.id);
        git::worktree_add_branch(&repo.path, &wt_dir, base_branch)?;
        guard.track(repo.path.clone(), wt_dir.clone());
        let sha = git::merge_sha(&wt_dir, expected_head_sha, message)?;
        if !git::is_clean(&wt_dir)? {
            return Err(format!(
                "repo '{}' landing worktree not clean after merge",
                repo.id
            ));
        }
        if let Some(ref remote) = repo.remote {
            git::push_branch(&wt_dir, remote, base_branch)?;
        }
        Ok(sha)
    }
}
