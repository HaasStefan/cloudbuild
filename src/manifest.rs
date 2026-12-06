use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildManifest {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema_reference: Option<String>,
    pub version: u32,
    pub workspace: WorkspaceConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub resolver: Option<ResolverConfig>,
    #[serde(default)]
    pub targets: Vec<TargetSpec>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub name: String,
    #[serde(default = "default_workspace_root")]
    pub root: PathBuf,
}

fn default_workspace_root() -> PathBuf {
    PathBuf::from(".")
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    pub directory: Option<PathBuf>,
    pub remote: Option<RemoteCacheConfig>,
    #[serde(default = "default_true")]
    pub read: bool,
    #[serde(default = "default_true")]
    pub write: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
pub enum RemoteCacheConfig {
    Directory {
        path: PathBuf,
        #[serde(default)]
        prefix: String,
    },
    S3 {
        bucket: String,
        #[serde(default)]
        prefix: String,
        region: Option<String>,
        endpoint: Option<String>,
        #[serde(default)]
        allow_http: bool,
    },
    Azure {
        account: String,
        container: String,
        #[serde(default)]
        prefix: String,
        endpoint: Option<String>,
        #[serde(default)]
        allow_http: bool,
    },
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        prefix: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResolverConfig {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_directory: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TargetSpec {
    pub name: String,
    pub command: CommandSpec,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub resources: ResourceSpec,
    #[serde(default)]
    pub sandbox: SandboxMode,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub untracked_paths: Vec<String>,
    #[serde(default)]
    pub untracked_outputs: Vec<String>,
    #[serde(default)]
    pub untracked_env: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub working_directory: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub cacheable: bool,
    #[serde(default = "default_true")]
    pub trace: bool,
    pub timeout_seconds: Option<u64>,
    #[serde(default = "default_slow_threshold")]
    pub slow_threshold_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSpec {
    #[serde(default = "default_cpu_weight")]
    pub cpu_weight: u32,
    #[serde(default)]
    pub memory_budget_mb: u32,
    #[serde(default)]
    pub max_peak_memory_mb: Option<u32>,
}

impl Default for ResourceSpec {
    fn default() -> Self {
        Self {
            cpu_weight: 1,
            memory_budget_mb: 0,
            max_peak_memory_mb: None,
        }
    }
}

fn default_cpu_weight() -> u32 {
    1
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Default, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    #[default]
    None,
    Observe,
    Hermetic,
}

fn default_slow_threshold() -> u64 {
    5_000
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolverOutput {
    #[serde(default)]
    pub targets: Vec<TargetSpec>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedOutput {
    pub path: PathBuf,
    pub digest: String,
    pub size: u64,
    pub executable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActionResult {
    pub action_key: String,
    pub weak_fingerprint: String,
    pub pathset_fingerprint: String,
    pub observations: Vec<crate::fingerprint::ObservedInput>,
    pub duration_ms: u64,
    pub outputs: Vec<CachedOutput>,
    #[serde(default)]
    pub deleted_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ResolvedManifest {
    pub path: PathBuf,
    pub root: PathBuf,
    pub manifest: BuildManifest,
}

impl BuildManifest {
    pub async fn load(path: impl AsRef<Path>) -> Result<ResolvedManifest> {
        let path = path.as_ref();
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("failed to read manifest {}", path.display()))?;
        let manifest: Self =
            serde_json::from_slice(&bytes).context("manifest is not valid CloudBuild JSON")?;
        let manifest_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let root = tokio::fs::canonicalize(manifest_dir.join(&manifest.workspace.root))
            .await
            .with_context(|| {
                format!(
                    "workspace root {} does not exist",
                    manifest_dir.join(&manifest.workspace.root).display()
                )
            })?;
        let mut resolved = ResolvedManifest {
            path: tokio::fs::canonicalize(path).await?,
            root,
            manifest,
        };
        resolved.resolve_custom_targets().await?;
        resolved.validate()?;
        Ok(resolved)
    }
}

impl ResolvedManifest {
    async fn resolve_custom_targets(&mut self) -> Result<()> {
        let Some(resolver) = self.manifest.resolver.clone() else {
            return Ok(());
        };
        let cwd = resolve_inside_root(
            &self.root,
            &resolver.working_directory,
            "resolver working directory",
        )?;
        let request = serde_json::json!({
            "schema": 1,
            "workspace": self.manifest.workspace.name,
            "root": self.root,
            "manifest": self.path,
        });
        let output = Command::new(&resolver.program)
            .args(&resolver.args)
            .current_dir(cwd)
            .envs(&resolver.env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to start resolver {}", resolver.program))?;
        let mut child = output;
        let stdin = child.stdin.as_mut().expect("stdin is configured as piped");
        tokio::io::AsyncWriteExt::write_all(stdin, &serde_json::to_vec(&request)?).await?;
        tokio::io::AsyncWriteExt::shutdown(stdin).await?;
        let output = child.wait_with_output().await?;
        ensure!(
            output.status.success(),
            "resolver exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let resolved: ResolverOutput = serde_json::from_slice(&output.stdout)
            .context("custom resolver stdout is not valid resolver JSON")?;
        self.manifest.targets.extend(resolved.targets);
        Ok(())
    }
}

impl ResolvedManifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.manifest.version == 1, "unsupported manifest version");
        ensure!(
            !self.manifest.workspace.name.is_empty(),
            "workspace name is empty"
        );
        ensure!(
            !self.manifest.targets.is_empty(),
            "manifest contains no targets"
        );

        let mut names = HashSet::new();
        for target in &self.manifest.targets {
            ensure!(
                names.insert(target.name.as_str()),
                "duplicate target {}",
                target.name
            );
            validate_relative_path_list(&target.inputs, "input pattern", &target.name)?;
            validate_relative_path_list(&target.outputs, "output pattern", &target.name)?;
            validate_opt_out_patterns(&target.untracked_paths, "untracked path", &target.name)?;
            validate_opt_out_patterns(&target.untracked_outputs, "untracked output", &target.name)?;
            resolve_inside_root(
                &self.root,
                &target.working_directory,
                &format!("working directory for {}", target.name),
            )?;
            ensure!(
                !target.command.program.is_empty(),
                "target {} has an empty command",
                target.name
            );
            ensure!(
                target.resources.cpu_weight > 0,
                "target {} cpu_weight must be greater than zero",
                target.name
            );
            ensure!(
                !target.trace || target.inputs.iter().all(|pattern| pattern.starts_with('!')),
                "target {} cannot opt into static inputs; tracing is automatic and inputs only accepts ! exclusion patterns",
                target.name
            );
        }
        for target in &self.manifest.targets {
            for dependency in &target.dependencies {
                ensure!(
                    names.contains(dependency.as_str()),
                    "target {} depends on unknown target {}",
                    target.name,
                    dependency
                );
            }
        }
        Self::validate_output_exclusivity(&self.manifest.targets)?;
        Ok(())
    }

    fn validate_output_exclusivity(targets: &[TargetSpec]) -> Result<()> {
        let mut outputs: Vec<(String, PathBuf)> = Vec::new();
        for target in targets {
            for pattern in &target.outputs {
                let prefix = Self::static_output_prefix(pattern);
                if prefix.as_os_str().is_empty() {
                    bail!(
                        "target {} output pattern {} does not have a safe static prefix",
                        target.name,
                        pattern
                    );
                }
                for (owner, existing) in &outputs {
                    if owner != &target.name
                        && (prefix.starts_with(existing) || existing.starts_with(&prefix))
                    {
                        bail!(
                            "targets {owner} and {} have overlapping output patterns",
                            target.name
                        );
                    }
                }
                outputs.push((target.name.clone(), prefix));
            }
        }
        Ok(())
    }

    fn static_output_prefix(pattern: &str) -> PathBuf {
        let Some(index) = pattern.find(['*', '?', '[']) else {
            return PathBuf::from(pattern);
        };
        PathBuf::from(pattern[..index].trim_end_matches(['/', '\\']))
    }

    pub fn target(&self, name: &str) -> Result<&TargetSpec> {
        self.manifest
            .targets
            .iter()
            .find(|target| target.name == name)
            .with_context(|| format!("unknown target {name}"))
    }

    pub fn manifest_path(&self) -> &Path {
        &self.path
    }
}

pub fn resolve_inside_root(root: &Path, relative: &Path, label: &str) -> Result<PathBuf> {
    if relative.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        bail!(
            "{label} must stay within the workspace root: {}",
            relative.display()
        );
    }
    let joined = root.join(relative);
    if joined.exists() {
        let canonical = joined
            .canonicalize()
            .with_context(|| format!("failed to resolve {label} {}", joined.display()))?;
        ensure!(
            canonical.starts_with(root),
            "{label} escapes the workspace root"
        );
        Ok(canonical)
    } else {
        Ok(joined)
    }
}

fn validate_relative_path_list(patterns: &[String], label: &str, target: &str) -> Result<()> {
    for pattern in patterns {
        let path = Path::new(pattern);
        ensure!(
            !path.is_absolute()
                && !path
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir)),
            "{label} for target {target} must be a workspace-relative pattern without '..': {pattern}"
        );
        ensure!(
            !pattern.is_empty()
                && pattern
                    .split(['/', '\\'])
                    .all(|component| !component.is_empty()),
            "{label} for target {target} contains an invalid empty component: {pattern}"
        );
    }

    Ok(())
}

fn validate_opt_out_patterns(patterns: &[String], label: &str, target: &str) -> Result<()> {
    for pattern in patterns {
        let pattern = pattern.strip_prefix('!').unwrap_or(pattern);
        ensure!(
            !Path::new(pattern)
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir)),
            "{label} pattern for target {target} cannot contain '..': {pattern}"
        );
    }
    Ok(())
}
