use std::path::Path;
use std::process::Command;

pub fn run_git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn git in '{}': {}", repo.display(), e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "git {:?} failed in '{}' (exit {:?}): {}{}",
            args,
            repo.display(),
            out.status.code(),
            stdout.trim(),
            if stderr.trim().is_empty() {
                String::new()
            } else {
                format!(" | {}", stderr.trim())
            }
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn rev_parse(repo: &Path, rev: &str) -> Result<String, String> {
    run_git(repo, &["rev-parse", "--verify", rev])
}

pub fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .output()
        .map_err(|e| format!("failed to spawn git merge-base in '{}': {}", repo.display(), e))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        other => Err(format!(
            "git merge-base failed in '{}' (exit {:?}): {}",
            repo.display(),
            other,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

pub fn worktree_add_detached(repo: &Path, dest: &Path, sha: &str) -> Result<(), String> {
    let dest_s = dest.to_str().ok_or_else(|| "non-utf8 worktree path".to_string())?;
    run_git(repo, &["worktree", "add", "--detach", dest_s, sha])?;
    Ok(())
}

pub fn worktree_add_branch(repo: &Path, dest: &Path, branch: &str) -> Result<(), String> {
    let dest_s = dest.to_str().ok_or_else(|| "non-utf8 worktree path".to_string())?;
    run_git(repo, &["worktree", "add", dest_s, branch])?;
    Ok(())
}

pub fn worktree_remove(repo: &Path, dest: &Path) {
    if let Some(dest_s) = dest.to_str() {
        let _ = run_git(repo, &["worktree", "remove", "--force", dest_s]);
    }
    let _ = std::fs::remove_dir_all(dest);
    let _ = run_git(repo, &["worktree", "prune"]);
}

pub fn is_clean(worktree: &Path) -> Result<bool, String> {
    let out = run_git(worktree, &["status", "--porcelain"])?;
    Ok(out.is_empty())
}

pub fn merge_sha(worktree: &Path, sha: &str, message: &str) -> Result<String, String> {
    run_git(worktree, &["merge", "--no-ff", "-m", message, sha])?;
    rev_parse(worktree, "HEAD")
}

pub fn push_branch(worktree: &Path, remote: &str, branch: &str) -> Result<(), String> {
    run_git(worktree, &["push", remote, branch])?;
    Ok(())
}

pub fn branch_checked_out_in_main(repo: &Path, branch: &str) -> Result<bool, String> {
    let head_ref = run_git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    Ok(matches!(head_ref, Ok(ref b) if b == branch))
}
