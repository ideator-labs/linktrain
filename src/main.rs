use linktrain::engine::{self, LandOptions};
use linktrain::model::TrainSpec;
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() {
    eprintln!(
        "linktrain - cross-repo linked-PR verification and crash-resumable merge train\n\n         USAGE:\n           linktrain plan   --spec <train.json>\n           linktrain verify --spec <train.json> [--state-dir <dir>]\n           linktrain land   --spec <train.json> [--state-dir <dir>] [--resume] [--simulate-crash-after <repo_id>]\n           linktrain status --spec <train.json> [--state-dir <dir>]"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        usage();
        return ExitCode::SUCCESS;
    }

    let cmd = args[0].as_str();
    let mut spec_path: Option<PathBuf> = None;
    let mut state_dir = PathBuf::from(".linktrain");
    let mut resume = false;
    let mut simulate_crash_after: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--spec" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --spec requires a path");
                    return ExitCode::from(2);
                }
                spec_path = Some(PathBuf::from(&args[i]));
            }
            "--state-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --state-dir requires a path");
                    return ExitCode::from(2);
                }
                state_dir = PathBuf::from(&args[i]);
            }
            "--resume" => resume = true,
            "--simulate-crash-after" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --simulate-crash-after requires a repo id");
                    return ExitCode::from(2);
                }
                simulate_crash_after = Some(args[i].clone());
            }
            other => {
                eprintln!("error: unknown argument '{}'", other);
                usage();
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let spec_path = match spec_path {
        Some(p) => p,
        None => {
            eprintln!("error: --spec <train.json> is required");
            return ExitCode::from(2);
        }
    };

    let spec = match TrainSpec::from_file(&spec_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::from(1);
        }
    };

    match cmd {
        "plan" => match engine::plan(&spec) {
            Ok(entries) => {
                println!("train: {} ({} repos)", spec.train_id, entries.len());
                for (idx, e) in entries.iter().enumerate() {
                    let deps = if e.depends_on.is_empty() {
                        "-".to_string()
                    } else {
                        e.depends_on.join(",")
                    };
                    println!(
                        "  {}. {} ({} -> {}) base={} head={} deps=[{}]",
                        idx + 1,
                        e.id,
                        e.head_branch,
                        e.base_branch,
                        &e.base_sha[..12.min(e.base_sha.len())],
                        &e.head_sha[..12.min(e.head_sha.len())],
                        deps
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {}", e);
                ExitCode::from(1)
            }
        },
        "verify" => match engine::verify(&spec, &state_dir) {
            Ok(run) => {
                println!(
                    "VERIFIED train '{}' ({} repos in topological order: {})",
                    run.train_id,
                    run.repos.len(),
                    run.topo_order.join(" -> ")
                );
                for r in &run.repos {
                    println!(
                        "  [PASS] {} head={} base={}",
                        r.id,
                        &r.expected_head_sha[..12.min(r.expected_head_sha.len())],
                        &r.expected_base_sha[..12.min(r.expected_base_sha.len())]
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("VERIFY FAILED: {}", e);
                ExitCode::from(1)
            }
        },
        "land" => {
            let opts = LandOptions {
                resume,
                simulate_crash_after,
            };
            match engine::land(&spec, &state_dir, &opts) {
                Ok(run) => {
                    println!(
                        "LANDED train '{}' ({} repos in topological order: {})",
                        run.train_id,
                        run.repos.len(),
                        run.topo_order.join(" -> ")
                    );
                    for r in &run.repos {
                        let sha = r.landed_sha.as_deref().unwrap_or("-");
                        println!(
                            "  [LANDED] {} -> {} ({})",
                            r.id,
                            r.base_branch,
                            &sha[..12.min(sha.len())]
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("LAND HALTED: {}", e);
                    if e.starts_with("SIMULATED_CRASH:") {
                        ExitCode::from(99)
                    } else {
                        ExitCode::from(1)
                    }
                }
            }
        }
        "status" => match engine::load_state(&state_dir, &spec.train_id) {
            Ok(run) => {
                println!("train: {} status={}", run.train_id, run.status.as_str());
                if let Some(err) = &run.last_error {
                    println!("last_error: {}", err);
                }
                for r in &run.repos {
                    println!(
                        "  {} verified={} land_status={} head={} landed={}",
                        r.id,
                        r.verified,
                        r.land_status.as_str(),
                        &r.expected_head_sha[..12.min(r.expected_head_sha.len())],
                        r.landed_sha
                            .as_deref()
                            .map(|s| &s[..12.min(s.len())])
                            .unwrap_or("-")
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {}", e);
                ExitCode::from(1)
            }
        },
        other => {
            eprintln!("error: unknown subcommand '{}'", other);
            usage();
            ExitCode::from(2)
        }
    }
}
