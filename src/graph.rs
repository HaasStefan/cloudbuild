use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::{Result, bail};

use crate::manifest::ResolvedManifest;

#[derive(Clone, Debug)]
pub struct BuildGraph {
    dependencies: HashMap<String, Vec<String>>,
    levels: Vec<Vec<String>>,
}

impl BuildGraph {
    pub fn for_targets(manifest: &ResolvedManifest, requested: &[String]) -> Result<Self> {
        let all: HashMap<&str, &crate::TargetSpec> = manifest
            .manifest
            .targets
            .iter()
            .map(|target| (target.name.as_str(), target))
            .collect();
        let mut included = HashSet::new();
        for name in requested {
            visit(name, &all, &mut included, &mut HashSet::new())?;
        }
        let mut dependencies = HashMap::new();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
        let mut indegree = HashMap::new();
        for target in &manifest.manifest.targets {
            if !included.contains(target.name.as_str()) {
                continue;
            }
            dependencies.insert(target.name.clone(), target.dependencies.clone());
            indegree.insert(target.name.clone(), target.dependencies.len());
            for dependency in &target.dependencies {
                dependents
                    .entry(dependency.clone())
                    .or_default()
                    .push(target.name.clone());
            }
        }
        let mut queue: VecDeque<String> = indegree
            .iter()
            .filter(|(_, degree)| **degree == 0)
            .map(|(name, _)| name.clone())
            .collect();
        let mut levels = Vec::new();
        let mut visited = 0;
        while !queue.is_empty() {
            let current: Vec<String> = queue.drain(..).collect();
            visited += current.len();
            levels.push(current.clone());
            for name in current {
                for dependent in dependents.get(&name).into_iter().flatten() {
                    let degree = indegree.get_mut(dependent).expect("dependency exists");
                    *degree -= 1;
                    if *degree == 0 {
                        queue.push_back(dependent.clone());
                    }
                }
            }
        }
        if visited != included.len() {
            bail!("target graph contains a dependency cycle");
        }
        for level in &mut levels {
            level.sort();
        }
        Ok(Self {
            dependencies,
            levels,
        })
    }

    pub fn levels(&self) -> &[Vec<String>] {
        &self.levels
    }

    pub fn dependencies(&self, target: &str) -> &[String] {
        self.dependencies
            .get(target)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

fn visit(
    name: &str,
    all: &HashMap<&str, &crate::TargetSpec>,
    included: &mut HashSet<String>,
    active: &mut HashSet<String>,
) -> Result<()> {
    let target = all
        .get(name)
        .copied()
        .ok_or_else(|| anyhow::anyhow!("unknown target {name}"))?;
    if included.contains(name) {
        return Ok(());
    }
    if !active.insert(name.to_owned()) {
        bail!("dependency cycle includes {name}");
    }
    for dependency in &target.dependencies {
        visit(dependency, all, included, active)?;
    }
    active.remove(name);
    included.insert(name.to_owned());
    Ok(())
}
