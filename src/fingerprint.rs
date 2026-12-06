use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::trace::{AccessKind, TraceReport};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedInputKind {
    FileContentRead,
    DirectoryEnumeration,
    ExistingFileProbe,
    ExistingDirectoryProbe,
    AbsentPathProbe,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ObservedInput {
    pub path: String,
    pub kind: ObservedInputKind,
    #[serde(default)]
    pub excluded_members: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StrongFingerprint {
    pub weak_fingerprint: String,
    pub pathset_fingerprint: String,
    pub strong_fingerprint: String,
    pub observations: Vec<ObservedInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathsetIndex {
    pub weak_fingerprint: String,
    #[serde(default)]
    pub candidates: Vec<String>,
}

pub async fn observe_inputs(
    root: &Path,
    trace: &TraceReport,
    untracked_paths: &[String],
) -> Result<Vec<ObservedInput>> {
    let writes = trace
        .accesses
        .iter()
        .filter(|access| access.kind == AccessKind::Write)
        .map(|access| PathBuf::from(&access.path))
        .collect::<Vec<_>>();
    let mut observations = BTreeMap::<String, (ObservedInputKind, Vec<String>)>::new();
    for access in &trace.accesses {
        if access.kind == AccessKind::Write {
            continue;
        }
        let absolute = Path::new(&access.path);
        if !absolute.is_absolute() || is_ignored_path(root, absolute, untracked_paths) {
            continue;
        }
        if writes.iter().any(|written| written == absolute) {
            continue;
        }
        let stored_path = store_path(root, absolute);
        let kind = classify_observation(absolute, access.kind).await?;
        let mut excluded_members = Vec::new();
        if kind == ObservedInputKind::DirectoryEnumeration {
            excluded_members = writes
                .iter()
                .filter_map(|written| {
                    written
                        .strip_prefix(absolute)
                        .ok()
                        .and_then(|relative| relative.components().next())
                })
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect();
            excluded_members.sort();
            excluded_members.dedup();
        }
        observations
            .entry(stored_path.clone())
            .and_modify(|(existing, exclusions)| {
                if kind_precedence(kind) < kind_precedence(*existing) {
                    *existing = kind;
                    exclusions.clone_from(&excluded_members);
                } else if kind == *existing {
                    exclusions.extend(excluded_members.iter().cloned());
                    exclusions.sort();
                    exclusions.dedup();
                }
            })
            .or_insert((kind, excluded_members));
    }
    Ok(observations
        .into_iter()
        .map(|(path, (kind, excluded_members))| ObservedInput {
            path,
            kind,
            excluded_members,
        })
        .collect())
}

pub async fn compute_strong_fingerprint(
    root: &Path,
    weak_fingerprint: &str,
    observations: &[ObservedInput],
) -> Result<StrongFingerprint> {
    let pathset_fingerprint = blake3::hash(&serde_json::to_vec(observations)?)
        .to_hex()
        .to_string();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"CloudBuildStrongFingerprint/1");
    hasher.update(weak_fingerprint.as_bytes());
    hasher.update(pathset_fingerprint.as_bytes());
    for observation in observations {
        hasher.update(observation.path.as_bytes());
        hasher.update(&[0]);
        hasher.update(observation_kind_label(observation.kind));
        hasher.update(&[0]);
        let path = resolve_path(root, &observation.path);
        match observation.kind {
            ObservedInputKind::FileContentRead => {
                match fs::read(&path).await {
                    Ok(bytes) => hasher.update(blake3::hash(&bytes).as_bytes()),
                    Err(_) => hasher.update(b"missing"),
                };
            }
            ObservedInputKind::DirectoryEnumeration => {
                hasher.update(
                    directory_fingerprint(&path, &observation.excluded_members)
                        .await?
                        .as_bytes(),
                );
            }
            ObservedInputKind::ExistingFileProbe => {
                match fs::symlink_metadata(&path).await {
                    Ok(metadata) if metadata.is_file() => hasher.update(b"file"),
                    Ok(_) => hasher.update(b"different-kind"),
                    Err(_) => hasher.update(b"missing"),
                };
            }
            ObservedInputKind::ExistingDirectoryProbe => {
                match fs::symlink_metadata(&path).await {
                    Ok(metadata) if metadata.is_dir() => hasher.update(b"directory"),
                    Ok(_) => hasher.update(b"different-kind"),
                    Err(_) => hasher.update(b"missing"),
                };
            }
            ObservedInputKind::AbsentPathProbe => {
                if path.exists() {
                    hasher.update(b"present");
                } else {
                    hasher.update(b"absent");
                }
            }
        }
        hasher.update(&[0]);
    }
    Ok(StrongFingerprint {
        weak_fingerprint: weak_fingerprint.to_owned(),
        pathset_fingerprint,
        strong_fingerprint: hasher.finalize().to_hex().to_string(),
        observations: observations.to_vec(),
    })
}

pub fn weak_fingerprint<T: Serialize>(value: &T) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

async fn classify_observation(path: &Path, access: AccessKind) -> Result<ObservedInputKind> {
    match access {
        AccessKind::Read => match fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => Ok(ObservedInputKind::ExistingDirectoryProbe),
            Ok(_) => Ok(ObservedInputKind::FileContentRead),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ObservedInputKind::AbsentPathProbe)
            }
            Err(error) => Err(error).with_context(|| format!("probe {}", path.display())),
        },
        AccessKind::Metadata => match fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => Ok(ObservedInputKind::ExistingDirectoryProbe),
            Ok(_) => Ok(ObservedInputKind::ExistingFileProbe),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ObservedInputKind::AbsentPathProbe)
            }
            Err(error) => Err(error).with_context(|| format!("probe {}", path.display())),
        },
        AccessKind::Enumerate => match fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => Ok(ObservedInputKind::DirectoryEnumeration),
            Ok(_) => Ok(ObservedInputKind::ExistingFileProbe),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ObservedInputKind::AbsentPathProbe)
            }
            Err(error) => Err(error).with_context(|| format!("enumerate {}", path.display())),
        },
        AccessKind::Write => unreachable!("writes are not observed inputs"),
    }
}

async fn directory_fingerprint(path: &Path, excluded_members: &[String]) -> Result<String> {
    match fs::read_dir(path).await {
        Ok(mut entries) => {
            let mut membership = Vec::new();
            while let Some(entry) = entries.next_entry().await? {
                if excluded_members
                    .iter()
                    .any(|excluded| entry.file_name().to_string_lossy() == *excluded)
                {
                    continue;
                }
                let file_type = entry.file_type().await?;
                membership.push(format!(
                    "{}:{}",
                    entry.file_name().to_string_lossy(),
                    if file_type.is_dir() {
                        "d"
                    } else if file_type.is_symlink() {
                        "l"
                    } else {
                        "f"
                    }
                ));
            }
            membership.sort();
            Ok(blake3::hash(&serde_json::to_vec(&membership)?)
                .to_hex()
                .to_string())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("missing".to_owned()),
        Err(error) => Err(error.into()),
    }
}

fn store_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|relative| format!("@/{}", relative.to_string_lossy().replace('\\', "/")))
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"))
}

fn resolve_path(root: &Path, stored: &str) -> PathBuf {
    stored
        .strip_prefix("@/")
        .map(|relative| root.join(relative))
        .unwrap_or_else(|| PathBuf::from(stored))
}

fn is_ignored_path(root: &Path, path: &Path, patterns: &[String]) -> bool {
    let relative = path.strip_prefix(root).ok();
    for raw in patterns {
        let pattern = raw
            .strip_prefix('!')
            .unwrap_or(raw)
            .trim_start_matches("./");
        if let Ok(pattern) = glob::Pattern::new(pattern) {
            let matches = relative.is_some_and(|relative| pattern.matches_path(relative))
                || pattern.matches_path(path);
            if matches {
                return true;
            }
        }
    }
    false
}

fn kind_precedence(kind: ObservedInputKind) -> u8 {
    match kind {
        ObservedInputKind::FileContentRead => 0,
        ObservedInputKind::DirectoryEnumeration => 1,
        ObservedInputKind::ExistingFileProbe => 2,
        ObservedInputKind::ExistingDirectoryProbe => 3,
        ObservedInputKind::AbsentPathProbe => 4,
    }
}

fn observation_kind_label(kind: ObservedInputKind) -> &'static [u8] {
    match kind {
        ObservedInputKind::FileContentRead => b"read",
        ObservedInputKind::DirectoryEnumeration => b"enumeration",
        ObservedInputKind::ExistingFileProbe => b"file-probe",
        ObservedInputKind::ExistingDirectoryProbe => b"directory-probe",
        ObservedInputKind::AbsentPathProbe => b"absent-probe",
    }
}

#[cfg(test)]
mod tests {
    use super::{ObservedInput, ObservedInputKind, compute_strong_fingerprint};

    #[tokio::test]
    async fn strong_fingerprint_revalidates_observed_content() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(root.path().join("src"))
            .await
            .unwrap();
        tokio::fs::write(root.path().join("src/input.txt"), b"one")
            .await
            .unwrap();
        let observations = vec![ObservedInput {
            path: "@/src/input.txt".to_owned(),
            kind: ObservedInputKind::FileContentRead,
            excluded_members: Vec::new(),
        }];
        let first = compute_strong_fingerprint(root.path(), "weak", &observations)
            .await
            .unwrap();
        tokio::fs::write(root.path().join("src/input.txt"), b"two")
            .await
            .unwrap();
        let second = compute_strong_fingerprint(root.path(), "weak", &observations)
            .await
            .unwrap();
        assert_ne!(
            first.strong_fingerprint, second.strong_fingerprint,
            "observed content must invalidate the strong fingerprint"
        );
    }

    #[tokio::test]
    async fn strong_fingerprint_revalidates_directory_membership_and_absence() {
        let root = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(root.path().join("config"))
            .await
            .unwrap();
        let observations = vec![
            ObservedInput {
                path: "@/config".to_owned(),
                kind: ObservedInputKind::DirectoryEnumeration,
                excluded_members: vec!["generated".to_owned()],
            },
            ObservedInput {
                path: "@/config/optional.json".to_owned(),
                kind: ObservedInputKind::AbsentPathProbe,
                excluded_members: Vec::new(),
            },
        ];
        let before = compute_strong_fingerprint(root.path(), "weak", &observations)
            .await
            .unwrap();
        tokio::fs::write(root.path().join("config/generated"), b"output")
            .await
            .unwrap();
        let ignored_output = compute_strong_fingerprint(root.path(), "weak", &observations)
            .await
            .unwrap();
        assert_eq!(
            before.strong_fingerprint, ignored_output.strong_fingerprint,
            "directory membership must project out dynamically written outputs"
        );
        tokio::fs::write(root.path().join("config/optional.json"), b"{}")
            .await
            .unwrap();
        let after = compute_strong_fingerprint(root.path(), "weak", &observations)
            .await
            .unwrap();
        assert_ne!(before.strong_fingerprint, after.strong_fingerprint);
    }
}
