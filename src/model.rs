use crate::json::{self, JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct TrainSpec {
    pub train_id: String,
    pub repos: Vec<RepoSpec>,
}

#[derive(Debug, Clone)]
pub struct RepoSpec {
    pub id: String,
    pub path: PathBuf,
    pub remote: Option<String>,
    pub base_branch: String,
    pub head_branch: String,
    pub depends_on: Vec<String>,
    pub verify_cmd: String,
    pub overlays: Vec<OverlayRule>,
}

#[derive(Debug, Clone)]
pub enum OverlayRule {
    EnvPath {
        dep: String,
        var: String,
    },
    JsonField {
        dep: String,
        file: String,
        key_path: Vec<String>,
        prefix: String,
    },
    CargoPatch {
        dep: String,
        crate_name: String,
        source: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrainStatus {
    Verified,
    VerifyFailed,
    Landing,
    Landed,
    Halted,
}

impl TrainStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TrainStatus::Verified => "verified",
            TrainStatus::VerifyFailed => "verify_failed",
            TrainStatus::Landing => "landing",
            TrainStatus::Landed => "landed",
            TrainStatus::Halted => "halted",
        }
    }

    pub fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "verified" => Ok(TrainStatus::Verified),
            "verify_failed" => Ok(TrainStatus::VerifyFailed),
            "landing" => Ok(TrainStatus::Landing),
            "landed" => Ok(TrainStatus::Landed),
            "halted" => Ok(TrainStatus::Halted),
            other => Err(format!("unknown train status '{}'", other)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoLandStatus {
    Pending,
    Landed,
    Failed,
}

impl RepoLandStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            RepoLandStatus::Pending => "pending",
            RepoLandStatus::Landed => "landed",
            RepoLandStatus::Failed => "failed",
        }
    }

    pub fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "pending" => Ok(RepoLandStatus::Pending),
            "landed" => Ok(RepoLandStatus::Landed),
            "failed" => Ok(RepoLandStatus::Failed),
            other => Err(format!("unknown repo land status '{}'", other)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PinnedRepoState {
    pub id: String,
    pub repo_path: String,
    pub base_branch: String,
    pub head_branch: String,
    pub expected_base_sha: String,
    pub expected_head_sha: String,
    pub verified: bool,
    pub verify_exit_code: Option<i32>,
    pub land_status: RepoLandStatus,
    pub landed_sha: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TrainRun {
    pub train_id: String,
    pub status: TrainStatus,
    pub topo_order: Vec<String>,
    pub repos: Vec<PinnedRepoState>,
    pub last_error: Option<String>,
}

impl TrainSpec {
    pub fn from_file(spec_path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(spec_path)
            .map_err(|e| format!("failed to read spec '{}': {}", spec_path.display(), e))?;
        let val = json::parse(&raw).map_err(|e| e.to_string())?;
        let base_dir = spec_path.parent().unwrap_or_else(|| Path::new("."));
        Self::from_json(&val, base_dir)
    }

    pub fn from_json(val: &JsonValue, base_dir: &Path) -> Result<Self, String> {
        let train_id = req_str(val, "train_id")?;
        let repos_arr = val
            .get("repos")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "spec missing 'repos' array".to_string())?;
        if repos_arr.is_empty() {
            return Err("spec 'repos' array must not be empty".to_string());
        }
        let mut repos = Vec::with_capacity(repos_arr.len());
        for item in repos_arr {
            let id = req_str(item, "id")?;
            let path_str = req_str(item, "path")?;
            let raw_path = PathBuf::from(&path_str);
            let path = if raw_path.is_absolute() {
                raw_path
            } else {
                base_dir.join(raw_path)
            };
            let remote = item.get("remote").and_then(|v| v.as_str()).map(|s| s.to_string());
            let base_branch = req_str(item, "base_branch")?;
            let head_branch = req_str(item, "head_branch")?;
            let verify_cmd = req_str(item, "verify_cmd")?;
            let depends_on = match item.get("depends_on") {
                Some(v) => v
                    .as_array()
                    .ok_or_else(|| format!("repo '{}' depends_on must be an array", id))?
                    .iter()
                    .map(|x| {
                        x.as_str()
                            .map(|s| s.to_string())
                            .ok_or_else(|| format!("repo '{}' depends_on entries must be strings", id))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                None => Vec::new(),
            };
            let overlays = match item.get("overlays") {
                Some(v) => v
                    .as_array()
                    .ok_or_else(|| format!("repo '{}' overlays must be an array", id))?
                    .iter()
                    .map(parse_overlay)
                    .collect::<Result<Vec<_>, _>>()?,
                None => Vec::new(),
            };
            repos.push(RepoSpec {
                id,
                path,
                remote,
                base_branch,
                head_branch,
                depends_on,
                verify_cmd,
                overlays,
            });
        }
        let spec = TrainSpec { train_id, repos };
        spec.topo_order()?;
        Ok(spec)
    }

    pub fn repo_by_id(&self, id: &str) -> Option<&RepoSpec> {
        self.repos.iter().find(|r| r.id == id)
    }

    pub fn topo_order(&self) -> Result<Vec<String>, String> {
        let mut ids = BTreeSet::new();
        for r in &self.repos {
            if !ids.insert(r.id.clone()) {
                return Err(format!("duplicate repo id '{}'", r.id));
            }
        }
        let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in &self.repos {
            in_degree.entry(r.id.clone()).or_insert(0);
            for dep in &r.depends_on {
                if !ids.contains(dep) {
                    return Err(format!("repo '{}' depends on unknown repo '{}'", r.id, dep));
                }
                if dep == &r.id {
                    return Err(format!("repo '{}' cannot depend on itself", r.id));
                }
                *in_degree.entry(r.id.clone()).or_insert(0) += 1;
                dependents.entry(dep.clone()).or_default().push(r.id.clone());
            }
            for ov in &r.overlays {
                let dep = match ov {
                    OverlayRule::EnvPath { dep, .. }
                    | OverlayRule::JsonField { dep, .. }
                    | OverlayRule::CargoPatch { dep, .. } => dep,
                };
                if !r.depends_on.iter().any(|d| d == dep) {
                    return Err(format!(
                        "repo '{}' overlay references '{}', which is not listed in depends_on",
                        r.id, dep
                    ));
                }
            }
        }

        let mut ready: BTreeSet<String> = in_degree
            .iter()
            .filter(|(_, &deg)| deg == 0)
            .map(|(id, _)| id.clone())
            .collect();
        let mut order = Vec::with_capacity(self.repos.len());

        while let Some(next) = ready.pop_first() {
            order.push(next.clone());
            if let Some(children) = dependents.get(&next) {
                for child in children {
                    let deg = in_degree.get_mut(child).unwrap();
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }

        if order.len() != self.repos.len() {
            let stuck: Vec<String> = in_degree
                .into_iter()
                .filter(|(_, deg)| *deg > 0)
                .map(|(id, _)| id)
                .collect();
            return Err(format!(
                "dependency cycle detected involving repos: {}",
                stuck.join(", ")
            ));
        }

        Ok(order)
    }
}

fn parse_overlay(v: &JsonValue) -> Result<OverlayRule, String> {
    let kind = req_str(v, "kind")?;
    let dep = req_str(v, "dep")?;
    match kind.as_str() {
        "env_path" => Ok(OverlayRule::EnvPath {
            dep,
            var: req_str(v, "var")?,
        }),
        "json_field" => {
            let file = req_str(v, "file")?;
            let key_path = v
                .get("key_path")
                .and_then(|x| x.as_array())
                .ok_or_else(|| "json_field overlay missing 'key_path' array".to_string())?
                .iter()
                .map(|k| {
                    k.as_str()
                        .map(|s| s.to_string())
                        .ok_or_else(|| "key_path entries must be strings".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            let prefix = v
                .get("prefix")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            Ok(OverlayRule::JsonField {
                dep,
                file,
                key_path,
                prefix,
            })
        }
        "cargo_patch" => Ok(OverlayRule::CargoPatch {
            dep,
            crate_name: req_str(v, "crate_name")?,
            source: v
                .get("source")
                .and_then(|x| x.as_str())
                .unwrap_or("crates-io")
                .to_string(),
        }),
        other => Err(format!("unknown overlay kind '{}'", other)),
    }
}

fn req_str(v: &JsonValue, key: &str) -> Result<String, String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("missing required string field '{}'", key))
}

impl TrainRun {
    pub fn to_json(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert("train_id".to_string(), JsonValue::String(self.train_id.clone()));
        root.insert(
            "status".to_string(),
            JsonValue::String(self.status.as_str().to_string()),
        );
        root.insert(
            "topo_order".to_string(),
            JsonValue::Array(
                self.topo_order
                    .iter()
                    .map(|s| JsonValue::String(s.clone()))
                    .collect(),
            ),
        );
        root.insert(
            "last_error".to_string(),
            match &self.last_error {
                Some(e) => JsonValue::String(e.clone()),
                None => JsonValue::Null,
            },
        );
        let repos_json = self
            .repos
            .iter()
            .map(|r| {
                let mut m = BTreeMap::new();
                m.insert("id".to_string(), JsonValue::String(r.id.clone()));
                m.insert("repo_path".to_string(), JsonValue::String(r.repo_path.clone()));
                m.insert("base_branch".to_string(), JsonValue::String(r.base_branch.clone()));
                m.insert("head_branch".to_string(), JsonValue::String(r.head_branch.clone()));
                m.insert(
                    "expected_base_sha".to_string(),
                    JsonValue::String(r.expected_base_sha.clone()),
                );
                m.insert(
                    "expected_head_sha".to_string(),
                    JsonValue::String(r.expected_head_sha.clone()),
                );
                m.insert("verified".to_string(), JsonValue::Bool(r.verified));
                m.insert(
                    "verify_exit_code".to_string(),
                    match r.verify_exit_code {
                        Some(c) => JsonValue::Number(c as f64),
                        None => JsonValue::Null,
                    },
                );
                m.insert(
                    "land_status".to_string(),
                    JsonValue::String(r.land_status.as_str().to_string()),
                );
                m.insert(
                    "landed_sha".to_string(),
                    match &r.landed_sha {
                        Some(s) => JsonValue::String(s.clone()),
                        None => JsonValue::Null,
                    },
                );
                JsonValue::Object(m)
            })
            .collect();
        root.insert("repos".to_string(), JsonValue::Array(repos_json));
        JsonValue::Object(root)
    }

    pub fn from_json(v: &JsonValue) -> Result<Self, String> {
        let train_id = req_str(v, "train_id")?;
        let status = TrainStatus::from_str(&req_str(v, "status")?)?;
        let topo_order = v
            .get("topo_order")
            .and_then(|x| x.as_array())
            .ok_or_else(|| "state missing topo_order".to_string())?
            .iter()
            .map(|x| {
                x.as_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| "topo_order entry must be string".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let last_error = v.get("last_error").and_then(|x| x.as_str()).map(|s| s.to_string());
        let repos = v
            .get("repos")
            .and_then(|x| x.as_array())
            .ok_or_else(|| "state missing repos".to_string())?
            .iter()
            .map(|r| {
                Ok(PinnedRepoState {
                    id: req_str(r, "id")?,
                    repo_path: req_str(r, "repo_path")?,
                    base_branch: req_str(r, "base_branch")?,
                    head_branch: req_str(r, "head_branch")?,
                    expected_base_sha: req_str(r, "expected_base_sha")?,
                    expected_head_sha: req_str(r, "expected_head_sha")?,
                    verified: r
                        .get("verified")
                        .and_then(|x| x.as_bool())
                        .ok_or_else(|| "repo state missing verified".to_string())?,
                    verify_exit_code: r
                        .get("verify_exit_code")
                        .and_then(|x| x.as_i64())
                        .map(|n| n as i32),
                    land_status: RepoLandStatus::from_str(&req_str(r, "land_status")?)?,
                    landed_sha: r.get("landed_sha").and_then(|x| x.as_str()).map(|s| s.to_string()),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(TrainRun {
            train_id,
            status,
            topo_order,
            repos,
            last_error,
        })
    }
}
