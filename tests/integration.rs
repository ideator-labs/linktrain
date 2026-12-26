use linktrain::engine::{self, LandOptions};
use linktrain::git;
use linktrain::model::{RepoLandStatus, TrainSpec, TrainStatus};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_workspace(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "linktrain-test-{}-{}-{}-{}",
        name,
        std::process::id(),
        nanos,
        seq
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sh(dir: &Path, cmd: &str) {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cmd '{}' failed in '{}': stdout={} stderr={}",
        cmd,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo_with_remote(root: &Path, name: &str) -> (PathBuf, PathBuf) {
    let remote = root.join(format!("{}.git", name));
    let work = root.join(name);
    fs::create_dir_all(&remote).unwrap();
    fs::create_dir_all(&work).unwrap();
    sh(&remote, "git init --bare -b main");
    sh(&work, "git init -b main");
    sh(&work, "git config user.name 'Test Bot'");
    sh(&work, "git config user.email 'test@example.com'");
    sh(
        &work,
        &format!("git remote add origin '{}'", remote.display()),
    );
    (work, remote)
}

fn build_three_repo_fixture(root: &Path, break_reporting: bool) -> PathBuf {
    let (schema, _) = init_repo_with_remote(root, "schema-lib");
    let (billing, _) = init_repo_with_remote(root, "billing-svc");
    let (reporting, _) = init_repo_with_remote(root, "reporting-cli");

    fs::write(
        schema.join("index.js"),
        "exports.formatInvoice = (amount, currency) => currency + ' ' + amount.toFixed(2);\n",
    )
    .unwrap();
    fs::write(
        schema.join("test.js"),
        "const { formatInvoice } = require('./index.js');\n         if (formatInvoice(10, 'USD') !== 'USD 10.00') process.exit(1);\n",
    )
    .unwrap();
    sh(&schema, "git add . && git commit -m 'v1 schema' && git push -u origin main");

    fs::write(
        billing.join("deps.json"),
        format!("{{\"schema_lib\": \"{}\"}}\n", schema.display()),
    )
    .unwrap();
    fs::write(
        billing.join("index.js"),
        "const deps = require('./deps.json');\n         const { formatInvoice } = require(deps.schema_lib);\n         exports.createBill = (amount) => formatInvoice(amount, 'USD');\n",
    )
    .unwrap();
    fs::write(
        billing.join("test.js"),
        "const { createBill } = require('./index.js');\n         if (createBill(100) !== 'USD 100.00') process.exit(1);\n",
    )
    .unwrap();
    sh(&billing, "git add . && git commit -m 'v1 billing' && git push -u origin main");

    fs::write(
        reporting.join("deps.json"),
        format!("{{\"billing_svc\": \"{}\"}}\n", billing.display()),
    )
    .unwrap();
    fs::write(
        reporting.join("test.js"),
        "const deps = require('./deps.json');\n         const { createBill } = require(deps.billing_svc);\n         if (createBill(100) !== 'USD 100.00') process.exit(1);\n",
    )
    .unwrap();
    sh(&reporting, "git add . && git commit -m 'v1 reporting' && git push -u origin main");

    sh(&schema, "git checkout -b agent/v2");
    fs::write(
        schema.join("index.js"),
        "exports.formatInvoice = (opts) => {\n           if (!opts || typeof opts !== 'object' || typeof opts.taxRate !== 'number') {\n             throw new Error('v2 contract requires { amount, currency, taxRate }');\n           }\n           const total = opts.amount * (1 + opts.taxRate);\n           return opts.currency + ' ' + total.toFixed(2) + ' (tax ' + (opts.taxRate * 100).toFixed(0) + '%)';\n         };\n",
    )
    .unwrap();
    fs::write(
        schema.join("test.js"),
        "const { formatInvoice } = require('./index.js');\n         if (formatInvoice({ amount: 100, currency: 'USD', taxRate: 0.1 }) !== 'USD 110.00 (tax 10%)') process.exit(1);\n",
    )
    .unwrap();
    sh(&schema, "git add . && git commit -m 'v2 schema contract'");

    sh(&billing, "git checkout -b agent/v2");
    fs::write(
        billing.join("index.js"),
        "const deps = require('./deps.json');\n         const { formatInvoice } = require(deps.schema_lib);\n         exports.createBill = (amount, taxRate = 0.1) => formatInvoice({ amount, currency: 'USD', taxRate });\n",
    )
    .unwrap();
    fs::write(
        billing.join("test.js"),
        "const { createBill } = require('./index.js');\n         if (createBill(100, 0.1) !== 'USD 110.00 (tax 10%)') process.exit(1);\n",
    )
    .unwrap();
    sh(&billing, "git add . && git commit -m 'v2 billing consumer'");

    sh(&reporting, "git checkout -b agent/v2");
    if !break_reporting {
        fs::write(
            reporting.join("test.js"),
            "const deps = require('./deps.json');\n             const { createBill } = require(deps.billing_svc);\n             if (createBill(100, 0.1) !== 'USD 110.00 (tax 10%)') process.exit(1);\n",
        )
        .unwrap();
    } else {
        fs::write(
            reporting.join("test.js"),
            "const deps = require('./deps.json');\n             const { createBill } = require(deps.billing_svc);\n             if (createBill(100) !== 'USD 100.00') process.exit(1);\n",
        )
        .unwrap();
    }
    sh(&reporting, "git add . && git commit -m 'v2 reporting consumer'");

    let spec_path = root.join("train.json");
    let spec_json = r#"{
  "train_id": "invoice-v2",
  "repos": [
    {
      "id": "reporting-cli",
      "path": "reporting-cli",
      "remote": "origin",
      "base_branch": "main",
      "head_branch": "agent/v2",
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
      "head_branch": "agent/v2",
      "depends_on": [],
      "verify_cmd": "node test.js",
      "overlays": []
    },
    {
      "id": "billing-svc",
      "path": "billing-svc",
      "remote": "origin",
      "base_branch": "main",
      "head_branch": "agent/v2",
      "depends_on": ["schema-lib"],
      "verify_cmd": "node test.js",
      "overlays": [
        { "kind": "json_field", "dep": "schema-lib", "file": "deps.json", "key_path": ["schema_lib"] }
      ]
    }
  ]
}"#;
    fs::write(&spec_path, spec_json).unwrap();
    spec_path
}

#[test]
fn happy_path_verify_and_land_in_topological_order() {
    let root = temp_workspace("happy");
    let spec_path = build_three_repo_fixture(&root, false);
    let state_dir = root.join("state");
    let spec = TrainSpec::from_file(&spec_path).unwrap();

    // Check out main on schema-lib so billing-svc standalone test runs against schema-lib's unmerged main.
    sh(&root.join("schema-lib"), "git checkout main");
    let standalone = Command::new("node")
        .arg("test.js")
        .current_dir(root.join("billing-svc"))
        .status()
        .unwrap();
    assert!(!standalone.success(), "billing-svc should fail standalone against schema-lib main");

    let verified = engine::verify(&spec, &state_dir).unwrap();
    assert_eq!(verified.status, TrainStatus::Verified);
    assert_eq!(
        verified.topo_order,
        vec!["schema-lib", "billing-svc", "reporting-cli"]
    );

    let landed = engine::land(&spec, &state_dir, &LandOptions::default()).unwrap();
    assert_eq!(landed.status, TrainStatus::Landed);
    for r in &landed.repos {
        assert_eq!(r.land_status, RepoLandStatus::Landed);
        let repo_dir = PathBuf::from(&r.repo_path);
        assert!(git::is_ancestor(&repo_dir, &r.expected_head_sha, "main").unwrap());
        let remote_dir = root.join(format!("{}.git", r.id));
        let remote_main = git::rev_parse(&remote_dir, "refs/heads/main").unwrap();
        assert_eq!(remote_main, r.landed_sha.clone().unwrap());
    }

    let billing_deps = git::run_git(&root.join("billing-svc"), &["show", "main:deps.json"]).unwrap();
    assert!(!billing_deps.contains("linktrain-verify"), "overlay leaked into git history!");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pre_merge_contract_breakage_prevents_any_merge() {
    let root = temp_workspace("broken");
    let spec_path = build_three_repo_fixture(&root, true);
    let state_dir = root.join("state");
    let spec = TrainSpec::from_file(&spec_path).unwrap();

    let schema_main_before = git::rev_parse(&root.join("schema-lib"), "main").unwrap();
    let res = engine::verify(&spec, &state_dir);
    assert!(res.is_err(), "verify must fail when reporting-cli breaks");
    let err = res.unwrap_err();
    assert!(err.contains("reporting-cli"), "unexpected error: {}", err);

    let land_res = engine::land(&spec, &state_dir, &LandOptions::default());
    assert!(land_res.is_err());
    let schema_main_after = git::rev_parse(&root.join("schema-lib"), "main").unwrap();
    assert_eq!(schema_main_before, schema_main_after);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn revision_drift_after_verify_halts_land() {
    let root = temp_workspace("drift");
    let spec_path = build_three_repo_fixture(&root, false);
    let state_dir = root.join("state");
    let spec = TrainSpec::from_file(&spec_path).unwrap();

    engine::verify(&spec, &state_dir).unwrap();

    let billing = root.join("billing-svc");
    fs::write(billing.join("sneaky.txt"), "unverified edit\n").unwrap();
    sh(&billing, "git add sneaky.txt && git commit -m 'sneaky post-verify commit'");

    let schema_main_before = git::rev_parse(&root.join("schema-lib"), "main").unwrap();
    let err = engine::land(&spec, &state_dir, &LandOptions::default()).unwrap_err();
    assert!(err.contains("revision drift"), "unexpected error: {}", err);

    let schema_main_after = git::rev_parse(&root.join("schema-lib"), "main").unwrap();
    assert_eq!(schema_main_before, schema_main_after);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_mid_land_recovers_idempotently_on_resume() {
    let root = temp_workspace("crash");
    let spec_path = build_three_repo_fixture(&root, false);
    let state_dir = root.join("state");
    let spec = TrainSpec::from_file(&spec_path).unwrap();

    engine::verify(&spec, &state_dir).unwrap();

    let err = engine::land(
        &spec,
        &state_dir,
        &LandOptions {
            resume: false,
            simulate_crash_after: Some("schema-lib".to_string()),
        },
    )
    .unwrap_err();
    assert!(err.starts_with("SIMULATED_CRASH:"));

    let mid = engine::load_state(&state_dir, "invoice-v2").unwrap();
    assert_eq!(mid.status, TrainStatus::Landing);
    assert_eq!(mid.repos[0].land_status, RepoLandStatus::Landed);
    assert_eq!(mid.repos[1].land_status, RepoLandStatus::Pending);
    assert_eq!(mid.repos[2].land_status, RepoLandStatus::Pending);

    // Simulate crash AFTER git merge succeeded on schema-lib but BEFORE state file persisted!
    let mut stale = mid.clone();
    stale.repos[0].land_status = RepoLandStatus::Pending;
    stale.repos[0].landed_sha = None;
    engine::save_state_atomic(&state_dir, &stale).unwrap();

    let schema_main_before_resume = git::rev_parse(&root.join("schema-lib"), "main").unwrap();

    let resumed = engine::land(
        &spec,
        &state_dir,
        &LandOptions {
            resume: true,
            simulate_crash_after: None,
        },
    )
    .unwrap();
    assert_eq!(resumed.status, TrainStatus::Landed);
    let schema_main_after_resume = git::rev_parse(&root.join("schema-lib"), "main").unwrap();
    assert_eq!(
        schema_main_before_resume, schema_main_after_resume,
        "schema-lib must not be double-merged on resume"
    );

    let second = engine::land(
        &spec,
        &state_dir,
        &LandOptions {
            resume: true,
            simulate_crash_after: None,
        },
    )
    .unwrap();
    assert_eq!(second.status, TrainStatus::Landed);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_dependency_cycles() {
    let root = temp_workspace("cycle");
    let spec_path = root.join("cycle.json");
    fs::write(
        &spec_path,
        r#"{
  "train_id": "cyclic",
  "repos": [
    { "id": "a", "path": "a", "base_branch": "main", "head_branch": "b", "depends_on": ["b"], "verify_cmd": "true" },
    { "id": "b", "path": "b", "base_branch": "main", "head_branch": "b", "depends_on": ["a"], "verify_cmd": "true" }
  ]
}"#,
    )
    .unwrap();
    let err = TrainSpec::from_file(&spec_path).unwrap_err();
    assert!(err.contains("cycle"), "expected cycle error, got: {}", err);
    let _ = fs::remove_dir_all(&root);
}
