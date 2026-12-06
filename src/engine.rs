use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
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
    pub force: bool,
    pub trace: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionSummary {
    pub target: String,
    pub action_key: String,
    pub cache: String,
    pub duration_ms: u64,
    pub slow: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BuildSummary {
    pub elapsed_ms: u64,
    pub actions: usize,
    pub executed: usize,
    pub local_hits: usize,
    pub remote_hits: usize,
    pub details: Vec<ActionSummary>,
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
        let mut summary = BuildSummary::default();
        let semaphore = Arc::new(tokio::sync::Semaphore::new(self.options.jobs));
        for level in graph.levels() {
            let mut tasks = FuturesUnordered::new();
            for name in level {
                let target = self.manifest.target(name)?.clone();
                let dependencies = graph.dependencies(name).to_vec();
                let manifest = Arc::clone(&self.manifest);
                let cache = Arc::clone(&self.cache);
                let keys = Arc::clone(&action_keys);
                let options = self.options.clone();
                let permit = Arc::clone(&semaphore);
                tasks.push(async move {
                    let _permit = permit.acquire_owned().await?;
                    let dependency_keys = {
                        let keys = keys.lock().await;
                        dependencies
                            .into_iter()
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
                        if let Some((record, outcome)) = cache.lookup(&action_key).await? {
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
                            options.trace || target.trace,
                        )
                        .await?;
                        if let Some(report) = &mut execution.trace {
                            let declared =
                                crate::cache::expand_patterns(&manifest.root, &target.inputs)?
                                    .into_iter()
                                    .filter_map(|path| path.canonicalize().ok())
                                    .collect::<std::collections::HashSet<_>>();
                            report.undeclared = report
                                .files
                                .iter()
                                .filter_map(|file| {
                                    let path = std::path::Path::new(file);
                                    path.canonicalize().ok().filter(|path| {
                                        path.starts_with(&manifest.root)
                                            && path.is_file()
                                            && !declared.contains(path)
                                    })
                                })
                                .filter_map(|path| {
                                    path.strip_prefix(&manifest.root)
                                        .ok()
                                        .map(|path| path.to_string_lossy().replace('\\', "/"))
                                })
                                .collect();
                            report.undeclared.sort();
                            report.undeclared.dedup();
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
