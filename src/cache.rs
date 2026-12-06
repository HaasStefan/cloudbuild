use anyhow::{Context, Result, ensure};
use futures::{StreamExt, stream};
use object_store::aws::AmazonS3Builder;
use object_store::azure::MicrosoftAzureBuilder;
use object_store::local::LocalFileSystem;
use object_store::path::Path as ObjectPath;
use object_store::{Error as ObjectStoreError, ObjectStore};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use walkdir::WalkDir;

use crate::fingerprint::{PathsetIndex, compute_strong_fingerprint, weak_fingerprint};
use crate::manifest::{
    ActionResult, CachedOutput, RemoteCacheConfig, ResolvedManifest, TargetSpec,
};
use crate::trace::TraceReport;

#[derive(Clone, Debug)]
pub enum CacheOutcome {
    Miss,
    LocalHit,
    RemoteHit,
}

#[derive(Clone)]
pub struct CacheManager {
    local: LocalCache,
    remote: Option<RemoteBackend>,
    read: bool,
    write: bool,
}

#[derive(Clone)]
struct LocalCache {
    root: PathBuf,
    workspace_root: PathBuf,
}

#[derive(Clone)]
enum RemoteBackend {
    Object {
        store: Arc<dyn ObjectStore>,
        prefix: String,
    },
    Command {
        program: String,
        args: Vec<String>,
        prefix: String,
    },
}

impl CacheManager {
    pub async fn open(manifest: &ResolvedManifest) -> Result<Self> {
        let root = manifest
            .manifest
            .cache
            .directory
            .as_deref()
            .map(|path| {
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    manifest.root.join(path)
                }
            })
            .or_else(default_cache_directory)
            .unwrap_or_else(|| manifest.root.join(".cloudbuild/cache"));
        tokio::fs::create_dir_all(root.join("actions")).await?;
        tokio::fs::create_dir_all(root.join("blobs")).await?;
        tokio::fs::create_dir_all(root.join("indexes")).await?;
        tokio::fs::create_dir_all(root.join("state")).await?;
        let remote = match manifest.manifest.cache.remote.as_ref() {
            Some(config) => Some(RemoteBackend::open(config, &manifest.root).await?),
            None => None,
        };
        Ok(Self {
            local: LocalCache {
                root,
                workspace_root: manifest.root.clone(),
            },
            remote,
            read: manifest.manifest.cache.read,
            write: manifest.manifest.cache.write,
        })
    }

    pub fn root(&self) -> &Path {
        &self.local.root
    }

    pub async fn lookup(
        &self,
        target: &TargetSpec,
        weak: &str,
    ) -> Result<Option<(ActionResult, CacheOutcome)>> {
        if !self.read {
            return Ok(None);
        }
        let mut candidates = BTreeSet::new();
        if let Some(index) = self.local.read_index(weak).await? {
            candidates.extend(index.candidates);
        }
        if let Some(remote) = &self.remote {
            if let Some(bytes) = remote.get(&format!("indexes/{weak}.json")).await? {
                let index: PathsetIndex =
                    serde_json::from_slice(&bytes).context("remote pathset index is invalid")?;
                candidates.extend(index.candidates);
            }
        }
        for candidate in candidates.into_iter().rev() {
            let (result, origin) = if let Some(result) = self.local.read_action(&candidate).await? {
                (result, CacheOutcome::LocalHit)
            } else if let Some(remote) = &self.remote {
                let Some(bytes) = remote.get(&format!("actions/{candidate}.json")).await? else {
                    continue;
                };
                let result: ActionResult =
                    serde_json::from_slice(&bytes).context("remote action record is invalid")?;
                self.local.write_action(&result).await?;
                (result, CacheOutcome::RemoteHit)
            } else {
                continue;
            };
            let strong =
                compute_strong_fingerprint(&self.local.workspace_root, weak, &result.observations)
                    .await?;
            if strong.pathset_fingerprint != result.pathset_fingerprint
                || strong.strong_fingerprint != result.action_key
                || strong.weak_fingerprint != result.weak_fingerprint
            {
                continue;
            }
            self.restore(&result, target).await?;
            self.local.write_state(&target.name, &result).await?;
            return Ok(Some((result, origin)));
        }
        Ok(None)
    }

    pub async fn store(&self, target: &TargetSpec, result: &ActionResult) -> Result<()> {
        if !self.write {
            return Ok(());
        }
        self.local.write_action(result).await?;
        self.local.write_state(&target.name, result).await?;
        let mut index = self
            .local
            .read_index(&result.weak_fingerprint)
            .await?
            .unwrap_or_else(|| PathsetIndex {
                weak_fingerprint: result.weak_fingerprint.clone(),
                candidates: Vec::new(),
            });
        if !index.candidates.contains(&result.action_key) {
            index.candidates.push(result.action_key.clone());
        }
        self.local.write_index(&index).await?;
        if let Some(remote) = &self.remote {
            for output in &result.outputs {
                let source = self.local.blob_path(&output.digest);
                remote
                    .put(
                        &format!("blobs/{}", output.digest),
                        tokio::fs::read(&source).await?,
                    )
                    .await?;
            }
            remote
                .put(
                    &format!("actions/{}.json", result.action_key),
                    serde_json::to_vec_pretty(result)?,
                )
                .await?;
            if let Some(bytes) = remote
                .get(&format!("indexes/{}.json", result.weak_fingerprint))
                .await?
            {
                let remote_index: PathsetIndex =
                    serde_json::from_slice(&bytes).context("remote pathset index is invalid")?;
                index.candidates.extend(remote_index.candidates);
                index.candidates.sort();
                index.candidates.dedup();
            }
            remote
                .put(
                    &format!("indexes/{}.json", result.weak_fingerprint),
                    serde_json::to_vec_pretty(&index)?,
                )
                .await?;
        }
        Ok(())
    }

    pub async fn capture_outputs(
        &self,
        root: &Path,
        target: &TargetSpec,
        fingerprint: crate::fingerprint::StrongFingerprint,
        trace: Option<&TraceReport>,
        duration_ms: u64,
    ) -> Result<ActionResult> {
        let mut paths = BTreeSet::new();
        let mut deleted_paths = BTreeSet::new();
        for path in expand_patterns(root, &target.outputs)? {
            paths.insert(path);
        }
        if let Some(trace) = trace {
            for access in &trace.accesses {
                if access.kind != crate::trace::AccessKind::Write {
                    continue;
                }
                let path = Path::new(&access.path);
                if !path.starts_with(root) || is_path_ignored(root, path, &target.untracked_outputs)
                {
                    continue;
                }
                if path.is_dir() {
                    for descendant in WalkDir::new(path).follow_links(false) {
                        let descendant = descendant?;
                        if descendant.file_type().is_file() {
                            paths.insert(descendant.path().to_path_buf());
                        }
                    }
                } else if path.is_file() {
                    paths.insert(path.to_path_buf());
                } else {
                    deleted_paths.insert(
                        path.strip_prefix(root)
                            .context("deleted output escapes workspace root")?
                            .to_path_buf(),
                    );
                }
            }
        }
        let files = paths.into_iter().collect::<Vec<_>>();
        ensure!(
            target.outputs.is_empty()
                || !files.is_empty()
                || trace.is_some_and(|trace| trace.accesses.is_empty()),
            "target {} completed without producing outputs",
            target.name
        );
        let mut captured = stream::iter(files)
            .map(|file| async move {
                let bytes = tokio::fs::read(&file).await?;
                let digest = blake3::hash(&bytes).to_hex().to_string();
                let metadata = tokio::fs::metadata(&file).await?;
                let relative = file
                    .strip_prefix(root)
                    .context("output escapes workspace root")?
                    .to_path_buf();
                Ok::<_, anyhow::Error>((
                    bytes,
                    CachedOutput {
                        path: relative,
                        digest,
                        size: metadata.len(),
                        executable: is_executable(&metadata),
                    },
                ))
            })
            .buffer_unordered(64);
        let mut outputs = Vec::new();
        while let Some(captured) = captured.next().await {
            let (bytes, output) = captured?;
            self.local.write_blob(&output.digest, &bytes).await?;
            outputs.push(output);
        }
        outputs.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(ActionResult {
            action_key: fingerprint.strong_fingerprint,
            weak_fingerprint: fingerprint.weak_fingerprint,
            pathset_fingerprint: fingerprint.pathset_fingerprint,
            observations: fingerprint.observations,
            duration_ms,
            outputs,
            deleted_paths: deleted_paths.into_iter().collect(),
        })
    }

    pub async fn clear_local(&self) -> Result<()> {
        if self.local.root.exists() {
            tokio::fs::remove_dir_all(&self.local.root).await?;
        }
        tokio::fs::create_dir_all(self.local.root.join("actions")).await?;
        tokio::fs::create_dir_all(self.local.root.join("blobs")).await?;
        Ok(())
    }

    pub async fn stats(&self) -> Result<CacheStats> {
        let mut action_records = 0;
        let mut blob_count = 0;
        let mut blob_bytes = 0;
        for entry in WalkDir::new(self.local.root.join("actions"))
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file() {
                action_records += 1;
            }
        }
        for entry in WalkDir::new(self.local.root.join("blobs"))
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file() {
                blob_count += 1;
                blob_bytes += entry.metadata().map_or(0, |metadata| metadata.len());
            }
        }
        Ok(CacheStats {
            root: self.local.root.clone(),
            action_records,
            blob_count,
            blob_bytes,
        })
    }

    async fn restore(&self, result: &ActionResult, target: &TargetSpec) -> Result<()> {
        for deleted in &result.deleted_paths {
            ensure!(
                !deleted.is_absolute()
                    && !deleted
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir)),
                "cache record contains an unsafe deletion path: {}",
                deleted.display()
            );
        }
        let expected_paths: std::collections::HashSet<_> = result
            .outputs
            .iter()
            .map(|output| output.path.clone())
            .collect();
        for output in &result.outputs {
            ensure!(
                !output.path.is_absolute()
                    && !output
                        .path
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir)),
                "cache record contains an unsafe output path: {}",
                output.path.display()
            );
        }
        let checks = stream::iter(&result.outputs)
            .map(|output| async move {
                let target = self.local.workspace_path(&output.path);
                output_matches(&target, output)
                    .await
                    .map(|matches| (output, matches))
            })
            .buffer_unordered(64)
            .collect::<Vec<_>>()
            .await;
        let mut verified = Vec::with_capacity(result.outputs.len());
        for check in checks {
            let (output, matches) = check?;
            if matches {
                continue;
            }
            let mut bytes = self.local.read_blob(&output.digest).await?;
            if bytes.is_none() {
                if let Some(remote) = &self.remote {
                    bytes = remote.get(&format!("blobs/{}", output.digest)).await?;
                    if let Some(data) = bytes.as_deref() {
                        self.local.write_blob(&output.digest, data).await?;
                    }
                }
            }
            let bytes = bytes.context(format!("cache blob {} is unavailable", output.digest))?;
            ensure!(
                blake3::hash(&bytes).to_hex().as_str() == output.digest,
                "cache blob {} failed digest validation",
                output.digest
            );
            ensure!(
                bytes.len() as u64 == output.size,
                "cache blob {} has an unexpected size",
                output.digest
            );
            verified.push((output, bytes));
        }
        for deleted in &result.deleted_paths {
            let path = self.local.workspace_root.join(deleted);
            match tokio::fs::symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_dir() => tokio::fs::remove_dir_all(&path).await?,
                Ok(_) => tokio::fs::remove_file(&path).await?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut stale_paths = expand_patterns(&self.local.workspace_root, &target.outputs)?;
        if let Some(previous) = self.local.read_state(&target.name).await? {
            stale_paths.extend(
                previous
                    .outputs
                    .into_iter()
                    .map(|output| self.local.workspace_root.join(output.path)),
            );
        }
        for stale in BTreeSet::from_iter(stale_paths) {
            let relative = stale
                .strip_prefix(&self.local.workspace_root)
                .context("matched output escapes workspace root")?;
            if expected_paths.contains(relative) {
                continue;
            }
            match tokio::fs::remove_file(&stale).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        for (output, bytes) in verified {
            let target = self.local.workspace_path(&output.path);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            atomic_write(&target, &bytes, output.executable).await?;
        }
        Ok(())
    }

    pub async fn weak_fingerprint(
        &self,
        target: &TargetSpec,
        dependency_keys: &BTreeMap<String, String>,
    ) -> Result<String> {
        let mut untracked_paths = target.untracked_paths.clone();
        untracked_paths.extend(
            target
                .inputs
                .iter()
                .filter(|pattern| pattern.starts_with('!'))
                .cloned(),
        );
        let mut env = std::env::vars().collect::<BTreeMap<_, _>>();
        env.extend(target.env.clone());
        env.retain(|name, _| !matches_any_pattern(name, &target.untracked_env, false));
        weak_fingerprint(&serde_json::json!({
            "schema": 2,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "name": target.name,
            "command": target.command,
            "working_directory": target.working_directory,
            "outputs": target.outputs,
            "untracked_paths": untracked_paths,
            "untracked_outputs": target.untracked_outputs,
            "untracked_env": target.untracked_env,
            "env": env,
            "dependencies": dependency_keys,
        }))
    }
}

fn default_cache_directory() -> Option<PathBuf> {
    dirs::cache_dir().map(|path| path.join("cloudbuild"))
}

impl LocalCache {
    async fn read_action(&self, key: &str) -> Result<Option<ActionResult>> {
        let path = self.root.join("actions").join(format!("{key}.json"));
        match tokio::fs::read(path).await {
            Ok(bytes) => {
                Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
                    format!("local action record {key} is invalid")
                })?))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_action(&self, result: &ActionResult) -> Result<()> {
        let path = self
            .root
            .join("actions")
            .join(format!("{}.json", result.action_key));
        atomic_write(&path, &serde_json::to_vec_pretty(result)?, false).await
    }

    async fn read_index(&self, weak: &str) -> Result<Option<PathsetIndex>> {
        let path = self.root.join("indexes").join(format!("{weak}.json"));
        match tokio::fs::read(path).await {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes).context("local pathset index is invalid")?,
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_index(&self, index: &PathsetIndex) -> Result<()> {
        let path = self
            .root
            .join("indexes")
            .join(format!("{}.json", index.weak_fingerprint));
        atomic_write(&path, &serde_json::to_vec_pretty(index)?, false).await
    }

    async fn read_state(&self, target: &str) -> Result<Option<ActionResult>> {
        let path = self.root.join("state").join(format!("{target}.json"));
        match tokio::fs::read(path).await {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes).context("local target state is invalid")?,
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_state(&self, target: &str, result: &ActionResult) -> Result<()> {
        let path = self.root.join("state").join(format!("{target}.json"));
        atomic_write(&path, &serde_json::to_vec_pretty(result)?, false).await
    }

    fn workspace_path(&self, relative: &Path) -> PathBuf {
        self.workspace_root.join(relative)
    }

    fn blob_path(&self, digest: &str) -> PathBuf {
        self.root.join("blobs").join(&digest[..2]).join(digest)
    }

    async fn read_blob(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        match tokio::fs::read(self.blob_path(digest)).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_blob(&self, digest: &str, bytes: &[u8]) -> Result<()> {
        let path = self.blob_path(digest);
        if path.exists() {
            return Ok(());
        }
        atomic_write(&path, bytes, false).await
    }
}

impl RemoteBackend {
    async fn open(config: &RemoteCacheConfig, root: &Path) -> Result<Self> {
        let (store, prefix): (Arc<dyn ObjectStore>, String) = match config {
            RemoteCacheConfig::Directory { path, prefix } => {
                let base = if path.is_absolute() {
                    path.clone()
                } else {
                    root.join(path)
                };
                tokio::fs::create_dir_all(&base).await?;
                (
                    Arc::new(LocalFileSystem::new_with_prefix(base)?),
                    prefix.clone(),
                )
            }
            RemoteCacheConfig::S3 {
                bucket,
                prefix,
                region,
                endpoint,
                allow_http,
            } => {
                let mut builder = AmazonS3Builder::from_env().with_bucket_name(bucket);
                if let Some(region) = region {
                    builder = builder.with_region(region);
                }
                if let Some(endpoint) = endpoint {
                    builder = builder.with_endpoint(endpoint);
                }
                builder = builder.with_allow_http(*allow_http);
                (Arc::new(builder.build()?), prefix.clone())
            }
            RemoteCacheConfig::Azure {
                account,
                container,
                prefix,
                endpoint,
                allow_http,
            } => {
                let mut builder = MicrosoftAzureBuilder::from_env()
                    .with_account(account)
                    .with_container_name(container)
                    .with_allow_http(*allow_http);
                if let Some(endpoint) = endpoint {
                    builder = builder.with_endpoint(endpoint.clone());
                }
                (Arc::new(builder.build()?), prefix.clone())
            }
            RemoteCacheConfig::Command {
                program,
                args,
                prefix,
            } => {
                return Ok(Self::Command {
                    program: program.clone(),
                    args: args.clone(),
                    prefix: prefix.clone(),
                });
            }
        };
        Ok(Self::Object { store, prefix })
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let key = self.key(key);
        match self {
            Self::Object { store, .. } => match store.get(&ObjectPath::from(key)).await {
                Ok(result) => Ok(Some(result.bytes().await?.to_vec())),
                Err(ObjectStoreError::NotFound { .. }) => Ok(None),
                Err(error) => Err(error.into()),
            },
            Self::Command { program, args, .. } => {
                let output = Command::new(program)
                    .args(args)
                    .arg("get")
                    .arg(&key)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .output()
                    .await?;
                if output.status.success() {
                    Ok(Some(output.stdout))
                } else if output.status.code() == Some(44) {
                    Ok(None)
                } else {
                    anyhow::bail!(
                        "remote cache command failed: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    )
                }
            }
        }
    }

    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let key = self.key(key);
        match self {
            Self::Object { store, .. } => {
                store.put(&ObjectPath::from(key), bytes.into()).await?;
            }
            Self::Command { program, args, .. } => {
                let mut child = Command::new(program)
                    .args(args)
                    .arg("put")
                    .arg(&key)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()?;
                child
                    .stdin
                    .take()
                    .expect("stdin is piped")
                    .write_all(&bytes)
                    .await?;
                let output = child.wait_with_output().await?;
                ensure!(
                    output.status.success(),
                    "remote cache command failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
        Ok(())
    }

    fn key(&self, key: &str) -> String {
        let prefix = match self {
            Self::Object { prefix, .. } | Self::Command { prefix, .. } => prefix,
        };
        if prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{}/{}", prefix.trim_matches('/'), key)
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CacheStats {
    pub root: PathBuf,
    pub action_records: usize,
    pub blob_count: usize,
    pub blob_bytes: u64,
}

pub fn expand_patterns(root: &Path, patterns: &[String]) -> Result<Vec<PathBuf>> {
    let mut files = BTreeMap::new();
    for pattern in patterns {
        let recursive_root = pattern
            .strip_suffix("/**")
            .or_else(|| pattern.strip_suffix("\\**"));
        let absolute = root.join(recursive_root.unwrap_or(pattern));
        for entry in glob::glob(
            absolute
                .to_str()
                .context("workspace contains non-UTF-8 path")?,
        )
        .with_context(|| format!("invalid glob pattern {pattern}"))?
        {
            let entry = entry?;
            if entry.is_dir() {
                for descendant in WalkDir::new(&entry).follow_links(false) {
                    let descendant = descendant?;
                    if descendant.file_type().is_file() {
                        files.insert(
                            descendant.path().to_path_buf(),
                            descendant.path().to_path_buf(),
                        );
                    }
                }
            } else if entry.is_file() || entry.symlink_metadata()?.file_type().is_symlink() {
                files.insert(entry.clone(), entry);
            }
        }
    }
    Ok(files.into_values().collect())
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    false
}

async fn output_matches(path: &Path, output: &CachedOutput) -> Result<bool> {
    let metadata = match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if metadata.len() != output.size || is_executable(&metadata) != output.executable {
        return Ok(false);
    }
    let bytes = tokio::fs::read(path).await?;
    Ok(blake3::hash(&bytes).to_hex().as_str() == output.digest)
}

async fn atomic_write(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let temporary = path.with_extension(format!(
        "{}.cloudbuild-{}-{nonce}",
        path.extension().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .await?;
    file.write_all(bytes).await?;
    file.flush().await?;
    drop(file);
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755)).await?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    tokio::fs::rename(temporary, path).await?;
    Ok(())
}

fn is_path_ignored(root: &Path, path: &Path, patterns: &[String]) -> bool {
    patterns.iter().any(|raw| {
        let pattern = raw
            .strip_prefix('!')
            .unwrap_or(raw)
            .trim_start_matches("./");
        glob::Pattern::new(pattern).is_ok_and(|pattern| {
            path.strip_prefix(root)
                .is_ok_and(|relative| pattern.matches_path(relative))
                || pattern.matches_path(path)
        })
    })
}

fn matches_any_pattern(value: &str, patterns: &[String], _default: bool) -> bool {
    patterns.iter().any(|pattern| {
        let pattern = pattern.strip_prefix('!').unwrap_or(pattern);
        glob::Pattern::new(pattern).is_ok_and(|glob| glob.matches(value))
    })
}

#[cfg(test)]
mod tests {
    use super::expand_patterns;

    #[test]
    fn expands_recursive_directory_outputs() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("out")).unwrap();
        std::fs::write(root.path().join("out/result.txt"), b"result").unwrap();
        let files = expand_patterns(root.path(), &["out/**".to_owned()]).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("out/result.txt"));
    }
}
