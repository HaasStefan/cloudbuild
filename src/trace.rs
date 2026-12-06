use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tokio::process::Command;

use crate::cache::inherited_environment_names;
use crate::manifest::{ResolvedManifest, TargetSpec};

#[derive(Clone, Debug, Serialize)]
pub struct TraceReport {
    pub backend: String,
    pub duration_ms: u64,
    pub files: Vec<String>,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undeclared: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExecutionReport {
    pub duration_ms: u64,
    pub trace: Option<TraceReport>,
}

pub async fn execute(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cache_root: &Path,
    tracing: bool,
) -> Result<ExecutionReport> {
    let cwd = crate::manifest::resolve_inside_root(
        &manifest.root,
        &target.working_directory,
        "working directory",
    )?;
    tokio::fs::create_dir_all(&cwd).await?;
    let started = Instant::now();
    let trace = if tracing {
        #[cfg(target_os = "linux")]
        {
            execute_linux_with_trace(target, &cwd, cache_root, started).await?
        }
        #[cfg(target_os = "macos")]
        {
            execute_macos_with_trace(target, &cwd, cache_root, started).await?
        }
        #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
        {
            anyhow::bail!(
                "native file tracing is not available on {}; use a Linux or macOS runner",
                std::env::consts::OS
            )
        }
    } else {
        run_process(base_command(target, &cwd), target.timeout_seconds).await?;
        None
    };
    Ok(ExecutionReport {
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        trace,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn base_command(target: &TargetSpec, cwd: &Path) -> Command {
    let mut command = Command::new(&target.command.program);
    command
        .args(&target.command.args)
        .current_dir(cwd)
        .env_clear();
    for name in inherited_environment_names(&target.pass_env) {
        if let Ok(value) = std::env::var(&name) {
            command.env(name, value);
        }
    }
    command.envs(&target.env);
    command
}

#[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
fn base_command(target: &TargetSpec, cwd: &Path) -> Command {
    let mut command = Command::new(&target.command.program);
    command
        .args(&target.command.args)
        .current_dir(cwd)
        .env_clear();
    for name in inherited_environment_names(&target.pass_env) {
        if let Ok(value) = std::env::var(&name) {
            command.env(name, value);
        }
    }
    command.envs(&target.env);
    command
}

#[cfg(target_os = "linux")]
async fn execute_linux_with_trace(
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
    started: Instant,
) -> Result<Option<TraceReport>> {
    ensure!(
        Command::new("strace")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success()),
        "file tracing requires the strace executable on Linux"
    );
    let trace_path = trace_path(cache_root, target);
    let _ = tokio::fs::remove_file(&trace_path).await;
    let mut traced = Command::new("strace");
    traced
        .args(["-f", "-yy", "-e", "trace=%file", "-s", "65535", "-o"])
        .arg(&trace_path)
        .arg(&target.command.program)
        .args(&target.command.args)
        .current_dir(cwd)
        .env_clear();
    for name in inherited_environment_names(&target.pass_env) {
        if let Ok(value) = std::env::var(&name) {
            traced.env(name, value);
        }
    }
    traced.envs(&target.env);
    run_process(traced, target.timeout_seconds).await?;
    let files = parse_paths(&tokio::fs::read_to_string(&trace_path).await?);
    Ok(Some(TraceReport {
        backend: "strace".to_owned(),
        duration_ms: started.elapsed().as_millis() as u64,
        files,
        complete: true,
        undeclared: Vec::new(),
    }))
}

#[cfg(target_os = "macos")]
async fn execute_macos_with_trace(
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
    started: Instant,
) -> Result<Option<TraceReport>> {
    let output_path = trace_path(cache_root, target);
    let _ = tokio::fs::remove_file(&output_path).await;
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut action = base_command(target, cwd).spawn().with_context(|| {
        format!(
            "failed to start {} for target {}",
            target.command.program, target.name
        )
    })?;
    let action_pid = action
        .id()
        .context("traced process exited before tracing started")?;
    let output = std::fs::File::create(&output_path)?;
    let errors = output.try_clone()?;
    let mut tracer = Command::new("fs_usage")
        .args(["-w", "-f", "pathname"])
        .arg(action_pid.to_string())
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(errors))
        .spawn()
        .context("failed to start macOS fs_usage; install Xcode command line tools")?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    if tracer.try_wait()?.is_some() {
        let diagnostic = tokio::fs::read_to_string(&output_path)
            .await
            .unwrap_or_default();
        let _ = action.kill().await;
        anyhow::bail!(
            "macOS file tracing requires root privileges: {}",
            diagnostic.trim()
        );
    }
    let status = wait_for_process(&mut action, target.timeout_seconds).await;
    let _ = tracer.kill().await;
    let _ = tracer.wait().await;
    status?;
    let files = parse_paths(&tokio::fs::read_to_string(&output_path).await?);
    Ok(Some(TraceReport {
        backend: "fs_usage".to_owned(),
        duration_ms: started.elapsed().as_millis() as u64,
        files,
        complete: true,
        undeclared: Vec::new(),
    }))
}

pub async fn run_process(mut command: Command, timeout_seconds: Option<u64>) -> Result<()> {
    let mut child = command.spawn().context("failed to start target command")?;
    wait_for_process(&mut child, timeout_seconds).await
}

async fn wait_for_process(
    child: &mut tokio::process::Child,
    timeout_seconds: Option<u64>,
) -> Result<()> {
    let status = if let Some(seconds) = timeout_seconds {
        match tokio::time::timeout(Duration::from_secs(seconds), child.wait()).await {
            Ok(status) => status?,
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                anyhow::bail!("target timed out after {seconds}s");
            }
        }
    } else {
        child.wait().await?
    };
    ensure!(status.success(), "target command exited with {status}");
    Ok(())
}

fn trace_path(cache_root: &Path, target: &TargetSpec) -> PathBuf {
    cache_root
        .join("traces")
        .join(format!("{}.trace", target.name.replace('/', "_")))
}

fn parse_paths(trace: &str) -> Vec<String> {
    let mut files = BTreeSet::new();
    for line in trace.lines() {
        for quoted in line.split('"').skip(1).step_by(2) {
            if quoted.starts_with('/') {
                files.insert(quoted.to_owned());
            }
        }
        for token in line.split_whitespace() {
            if token.starts_with('/') && token.len() > 1 {
                let cleaned = token.trim_end_matches([',', ')', ']']);
                if Path::new(cleaned).is_absolute() {
                    files.insert(cleaned.to_owned());
                }
            }
        }
    }
    files.into_iter().collect()
}
