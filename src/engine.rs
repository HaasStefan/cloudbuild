use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use futures::stream::{FuturesUnordered, StreamExt};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::cache::{CacheManager, CacheOutcome};
use crate::graph::BuildGraph;
use crate::manifest::ResolvedManifest;
use crate::trace;

#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub jobs: usize,
    pub memory_budget_mb: u32,
    pub force: bool,
    pub trace: bool,
    pub hermetic: bool,
    pub output_to_stderr: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionSummary {
    pub target: String,
    pub action_key: String,
    pub cache: String,
    pub duration_ms: u64,
    pub slow: bool,
    pub peak_memory_mb: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BuildSummary {
    pub elapsed_ms: u64,
    pub actions: usize,
    pub executed: usize,
    pub local_hits: usize,
    pub remote_hits: usize,
    pub details: Vec<ActionSummary>,
    pub peak_memory_mb: u64,
}

pub struct BuildEngine {
    manifest: Arc<ResolvedManifest>,
    cache: Arc<CacheManager>,
    options: BuildOptions,
}

impl BuildEngine {
    pub async fn open(manifest: ResolvedManifest, options: BuildOptions) -> Result<Self> {
        let cache = CacheManager::open(&manifest).await?;
        Ok(Self {
            manifest: Arc::new(manifest),
            cache: Arc::new(cache),
            options,
        })
    }

    pub async fn build(&self, requested: &[String]) -> Result<BuildSummary> {
        let started = Instant::now();
        let graph = BuildGraph::for_targets(&self.manifest, requested)?;
        let action_keys: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let writers: Arc<Mutex<HashMap<PathBuf, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let mut summary = BuildSummary::default();
        let semaphore = Arc::new(tokio::sync::Semaphore::new(self.options.jobs));
        let memory_budget = if self.options.memory_budget_mb == 0 {
            None
        } else {
            Some(Arc::new(tokio::sync::Semaphore::new(
                self.options.memory_budget_mb as usize,
            )))
        };
        for level in graph.levels() {
            let mut tasks = FuturesUnordered::new();
            let mut ordered = level.clone();
            ordered.sort_by(|left, right| {
                let left_priority = self
                    .manifest
                    .target(left)
                    .expect("graph target exists")
                    .priority;
                let right_priority = self
                    .manifest
                    .target(right)
                    .expect("graph target exists")
                    .priority;
                right_priority
                    .cmp(&left_priority)
                    .then_with(|| left.cmp(right))
            });
            for name in ordered {
                let target = self.manifest.target(&name)?.clone();
                let dependencies = graph.dependencies(&name).to_vec();
                let manifest = Arc::clone(&self.manifest);
                let cache = Arc::clone(&self.cache);
                let keys = Arc::clone(&action_keys);
                let writers = Arc::clone(&writers);
                let options = self.options.clone();
                let permit = Arc::clone(&semaphore);
                let memory_permit = memory_budget.clone();
                tasks.push(async move {
                    ensure!(
                        target.resources.cpu_weight <= options.jobs as u32,
                        "target {} requires cpu_weight {} but the global budget is {}",
                        target.name,
                        target.resources.cpu_weight,
                        options.jobs
                    );
                    ensure!(
                        target.resources.memory_budget_mb <= options.memory_budget_mb
                            || options.memory_budget_mb == 0,
                        "target {} requires {} MB but the global memory budget is {} MB",
                        target.name,
                        target.resources.memory_budget_mb,
                        options.memory_budget_mb
                    );
                    let _permit = permit
                        .acquire_many_owned(target.resources.cpu_weight)
                        .await?;
                    let _memory_permit = match memory_permit {
                        Some(semaphore) if target.resources.memory_budget_mb > 0 => Some(
                            semaphore
                                .acquire_many_owned(target.resources.memory_budget_mb)
                                .await?,
                        ),
                        _ => None,
                    };
                    let dependency_keys = {
                        let keys = keys.lock().await;
                        dependencies
                            .iter()
                            .cloned()
                            .map(|name| {
                                keys.get(&name)
                                    .cloned()
                                    .map(|key| (name, key))
                                    .context("dependency action key is missing")
                            })
                            .collect::<Result<BTreeMap<_, _>>>()?
                    };
                    let action_key = cache
                        .action_key(&manifest.root, &target, &dependency_keys)
                        .await?;
                    let action_started = Instant::now();
                    let mut cache_outcome = CacheOutcome::Miss;
                    if !options.force && target.cacheable {
                        if let Some((record, outcome)) =
                            cache.lookup(&action_key, &target.outputs).await?
                        {
                            if record
                                .outputs
                                .iter()
                                .all(|output| manifest.root.join(&output.path).is_file())
                            {
                                cache_outcome = outcome;
                            }
                        }
                    }
                    let execution = if matches!(cache_outcome, CacheOutcome::Miss) {
                        let mut execution = trace::execute(
                            &manifest,
                            &target,
                            cache.root(),
                            options.trace
                                || target.trace
                                || target.sandbox == crate::manifest::SandboxMode::Observe
                                || target.sandbox == crate::manifest::SandboxMode::Hermetic
                                || options.hermetic,
                            if options.hermetic {
                                crate::manifest::SandboxMode::Hermetic
                            } else {
                                target.sandbox
                            },
                            options.output_to_stderr,
                        )
                        .await?;
                        if let Some(report) = &mut execution.trace {
                            analyze_file_access(&manifest, &target, report, &dependencies)?;
                            register_writes(&manifest.root, &target, report, &writers).await?;
                            let strict = options.hermetic
                                || target.sandbox == crate::manifest::SandboxMode::Hermetic;
                            let trace_path = cache.root().join("traces").join(format!(
                                "{}-{}.json",
                                target.name.replace('/', "_"),
                                action_key
                            ));
                            if let Some(parent) = trace_path.parent() {
                                tokio::fs::create_dir_all(parent).await?;
                            }
                            tokio::fs::write(&trace_path, serde_json::to_vec_pretty(report)?)
                                .await?;
                            if !report.undeclared.is_empty() {
                                tracing::warn!(
                                    target = %target.name,
                                    count = report.undeclared.len(),
                                    "target accessed files not declared as inputs"
                                );
                            }
                            if !report.unauthorized_writes.is_empty() {
                                tracing::warn!(
                                    target = %target.name,
                                    count = report.unauthorized_writes.len(),
                                    "target wrote files outside declared outputs"
                                );
                            }
                            ensure!(
                                !strict
                                    || (report.undeclared.is_empty()
                                        && report.unauthorized_writes.is_empty()),
                                "hermetic validation failed for target {}: {} undeclared reads and {} unauthorized writes",
                                target.name,
                                report.undeclared.len(),
                                report.unauthorized_writes.len()
                            );
                        }
                        if target.cacheable {
                            let record = cache
                                .capture_outputs(
                                    &manifest.root,
                                    &target,
                                    &action_key,
                                    execution.duration_ms,
                                )
                                .await?;
                            cache.store(&record).await?;
                        }
                        Some(execution)
                    } else {
                        None
                    };
                    let duration_ms = action_started.elapsed().as_millis() as u64;
                    keys.lock()
                        .await
                        .insert(target.name.clone(), action_key.clone());
                    let slow = execution
                        .as_ref()
                        .is_some_and(|report| report.duration_ms > target.slow_threshold_ms);
                    Ok::<_, anyhow::Error>(ActionSummary {
                        target: target.name,
                        action_key,
                        cache: match cache_outcome {
                            CacheOutcome::Miss => "miss",
                            CacheOutcome::LocalHit => "local",
                            CacheOutcome::RemoteHit => "remote",
                        }
                        .to_owned(),
                        duration_ms,
                        slow,
                        peak_memory_mb: execution
                            .as_ref()
                            .map_or(0, |execution| execution.peak_memory_mb),
                    })
                });
            }
            while let Some(result) = tasks.next().await {
                let detail = result?;
                match detail.cache.as_str() {
                    "local" => summary.local_hits += 1,
                    "remote" => summary.remote_hits += 1,
                    _ => summary.executed += 1,
                }
                summary.actions += 1;
                summary.peak_memory_mb = summary.peak_memory_mb.max(detail.peak_memory_mb);
                summary.details.push(detail);
            }
            summary
                .details
                .sort_by(|left, right| left.target.cmp(&right.target));
        }
        summary.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(summary)
    }

    pub fn cache(&self) -> &CacheManager {
        &self.cache
    }
}

fn analyze_file_access(
    manifest: &ResolvedManifest,
    target: &crate::TargetSpec,
    report: &mut trace::TraceReport,
    dependencies: &[String],
) -> Result<()> {
    let declared = crate::cache::expand_patterns(&manifest.root, &target.inputs)?
        .into_iter()
        .filter_map(|path| path.strip_prefix(&manifest.root).ok().map(PathBuf::from))
        .collect::<HashSet<_>>();
    let mut dependency_outputs = HashSet::new();
    for dependency in dependencies {
        let target = manifest.target(dependency)?;
        for path in crate::cache::expand_patterns(&manifest.root, &target.outputs)? {
            if let Ok(relative) = path.strip_prefix(&manifest.root) {
                dependency_outputs.insert(relative.to_path_buf());
            }
        }
    }
    for access in &report.accesses {
        let path = Path::new(&access.path);
        let Ok(relative) = path.strip_prefix(&manifest.root) else {
            continue;
        };
        match access.kind {
            trace::AccessKind::Read
            | trace::AccessKind::Metadata
            | trace::AccessKind::Enumerate => {
                let allowed = declared.contains(relative)
                    || dependency_outputs.contains(relative)
                    || target
                        .inputs
                        .iter()
                        .any(|pattern| pattern_allows_relative(pattern, relative, access.kind))
                    || dependencies.iter().any(|dependency| {
                        manifest.target(dependency).is_ok_and(|dependency| {
                            dependency.outputs.iter().any(|pattern| {
                                pattern_allows_relative(pattern, relative, access.kind)
                            })
                        })
                    });
                if !allowed {
                    report
                        .undeclared
                        .push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
            trace::AccessKind::Write => {
                if !target
                    .outputs
                    .iter()
                    .any(|pattern| pattern_matches_relative(pattern, relative))
                {
                    report
                        .unauthorized_writes
                        .push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    report.undeclared.sort();
    report.undeclared.dedup();
    report.unauthorized_writes.sort();
    report.unauthorized_writes.dedup();
    Ok(())
}

async fn register_writes(
    root: &Path,
    target: &crate::TargetSpec,
    report: &trace::TraceReport,
    writers: &Arc<Mutex<HashMap<PathBuf, String>>>,
) -> Result<()> {
    let mut registry = writers.lock().await;
    for access in &report.accesses {
        if access.kind != trace::AccessKind::Write {
            continue;
        }
        let path = Path::new(&access.path);
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        if let Some(existing) = registry.insert(relative.to_path_buf(), target.name.clone()) {
            ensure!(
                existing == target.name,
                "targets {} and {} both wrote {}",
                existing,
                target.name,
                relative.display()
            );
        }
    }
    Ok(())
}

fn pattern_allows_relative(pattern: &str, relative: &Path, kind: trace::AccessKind) -> bool {
    let prefix = static_prefix(pattern);
    let prefix = Path::new(prefix);
    if relative == prefix
        || glob::Pattern::new(pattern).is_ok_and(|glob| glob.matches_path(relative))
    {
        return true;
    }
    kind == trace::AccessKind::Enumerate && prefix.starts_with(relative)
}

fn pattern_matches_relative(pattern: &str, relative: &Path) -> bool {
    let pattern = pattern.trim_end_matches("/**").trim_end_matches("\\**");
    if relative == Path::new(pattern) || relative.starts_with(pattern) {
        return true;
    }
    glob::Pattern::new(pattern).is_ok_and(|pattern| pattern.matches_path(relative))
}

fn static_prefix(pattern: &str) -> &str {
    let Some(index) = pattern.find(['*', '?', '[']) else {
        return pattern;
    };
    let prefix = &pattern[..index];
    prefix.trim_end_matches(['/', '\\'])
}
