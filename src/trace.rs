use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tokio::process::Command;

use crate::manifest::{ResolvedManifest, SandboxMode, TargetSpec};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessKind {
    Read,
    Write,
    Metadata,
    Enumerate,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileAccess {
    pub path: String,
    pub kind: AccessKind,
}

#[derive(Clone, Debug, Serialize)]
pub struct TraceReport {
    pub backend: String,
    pub duration_ms: u64,
    pub files: Vec<String>,
    pub accesses: Vec<FileAccess>,
    pub complete: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExecutionReport {
    pub duration_ms: u64,
    pub trace: Option<TraceReport>,
    pub peak_memory_mb: u64,
}

pub async fn execute(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cache_root: &Path,
    tracing: bool,
    sandbox: SandboxMode,
    output_to_stderr: bool,
) -> Result<ExecutionReport> {
    let cwd = crate::manifest::resolve_inside_root(
        &manifest.root,
        &target.working_directory,
        "working directory",
    )?;
    tokio::fs::create_dir_all(&cwd).await?;
    let started = Instant::now();
    let sandbox = if sandbox == SandboxMode::None {
        SandboxMode::None
    } else {
        sandbox
    };
    let (trace, peak_memory_mb) = if tracing {
        #[cfg(target_os = "linux")]
        {
            execute_linux_with_trace(
                manifest,
                target,
                &cwd,
                cache_root,
                started,
                sandbox,
                output_to_stderr,
            )
            .await?
        }
        #[cfg(target_os = "macos")]
        {
            execute_macos_with_trace(
                manifest,
                target,
                &cwd,
                cache_root,
                started,
                sandbox,
                output_to_stderr,
            )
            .await?
        }
        #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
        {
            let _ = (manifest, cache_root);
            anyhow::bail!(
                "native file tracing is not available on {}; use a Linux or macOS runner",
                std::env::consts::OS
            )
        }
    } else {
        let mut command = configured_command(
            manifest,
            target,
            &cwd,
            cache_root,
            sandbox,
            output_to_stderr,
        )
        .await?;
        let process = run_process(
            &mut command,
            target.timeout_seconds,
            target.resources.max_peak_memory_mb,
        )
        .await?;
        (None, process.peak_memory_mb)
    };
    Ok(ExecutionReport {
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        trace,
        peak_memory_mb,
    })
}

async fn configured_command(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
    sandbox: SandboxMode,
    output_to_stderr: bool,
) -> Result<Command> {
    let mut command = match sandbox {
        SandboxMode::Hermetic => sandboxed_invocation(manifest, target, cwd, cache_root).await?,
        SandboxMode::None | SandboxMode::Observe => base_command(target, cwd),
    };
    command.current_dir(cwd);
    if output_to_stderr {
        command.stdout(Stdio::from(std::io::stderr()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.as_std_mut().process_group(0);
    }
    Ok(command)
}

fn base_command(target: &TargetSpec, cwd: &Path) -> Command {
    let mut command = Command::new(&target.command.program);
    command.args(&target.command.args).current_dir(cwd);
    command.envs(&target.env);
    command
}

#[cfg(target_os = "macos")]
async fn sandboxed_invocation(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
) -> Result<Command> {
    let profile = macos_profile(&manifest.root, target)?;
    let profile_path = cache_root
        .join("sandbox")
        .join(format!("{}.sb", target.name.replace('/', "_")));
    if let Some(parent) = profile_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&profile_path, profile).await?;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-p")
        .arg(&profile_path)
        .arg(&target.command.program)
        .args(&target.command.args)
        .current_dir(cwd);
    command.envs(&target.env);
    Ok(command)
}

#[cfg(target_os = "linux")]
async fn sandboxed_invocation(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cwd: &Path,
    _cache_root: &Path,
) -> Result<Command> {
    ensure!(
        Command::new("bwrap")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success()),
        "hermetic Linux builds require bubblewrap (bwrap)"
    );
    let mut command = Command::new("bwrap");
    command
        .args([
            "--die-with-parent",
            "--unshare-all",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
        ])
        .args(["--tmpfs", "/tmp", "--ro-bind", "/", "/"]);
    for output in writable_roots(&manifest.root, target) {
        tokio::fs::create_dir_all(&output).await?;
        command.arg("--bind").arg(&output).arg(&output);
    }
    command
        .arg("--chdir")
        .arg(cwd)
        .arg(&target.command.program)
        .args(&target.command.args);
    command.envs(&target.env);
    Ok(command)
}

#[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
async fn sandboxed_invocation(
    _manifest: &ResolvedManifest,
    _target: &TargetSpec,
    _cwd: &Path,
    _cache_root: &Path,
) -> Result<Command> {
    anyhow::bail!(
        "hermetic execution is not yet available on {}",
        std::env::consts::OS
    )
}

#[cfg(target_os = "linux")]
async fn execute_linux_with_trace(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
    started: Instant,
    sandbox: SandboxMode,
    output_to_stderr: bool,
) -> Result<(Option<TraceReport>, u64)> {
    if std::env::var_os("CLOUDBUILD_ALLOW_PTRACE").is_some() {
        return execute_linux_with_strace(
            manifest,
            target,
            cwd,
            cache_root,
            started,
            sandbox,
            output_to_stderr,
        )
        .await;
    }
    let trace_path = trace_path(cache_root, target);
    let _ = tokio::fs::remove_file(&trace_path).await;
    let script_path = trace_path.with_extension("bt");
    tokio::fs::write(&script_path, bpftrace_program()).await?;
    ensure!(
        Command::new("bpftrace")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success()),
        "kernel file tracing on Linux requires bpftrace with CAP_BPF; set CLOUDBUILD_ALLOW_PTRACE=1 only for an explicit fallback"
    );
    let mut tracer = Command::new("bpftrace")
        .args(["-q", "-o"])
        .arg(&trace_path)
        .arg(&script_path)
        .stdin(Stdio::null())
        .spawn()
        .context("failed to start Linux eBPF tracer")?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    if tracer.try_wait()?.is_some() {
        let diagnostic = tokio::fs::read_to_string(&trace_path)
            .await
            .unwrap_or_default();
        anyhow::bail!("Linux eBPF tracing could not attach: {}", diagnostic.trim());
    }
    let mut action =
        configured_command(manifest, target, cwd, cache_root, sandbox, output_to_stderr).await?;
    let process = run_process(
        &mut action,
        target.timeout_seconds,
        target.resources.max_peak_memory_mb,
    )
    .await;
    let _ = tracer.kill().await;
    let _ = tracer.wait().await;
    let process = process?;
    let accesses = parse_bpftrace_process_tree(
        &tokio::fs::read_to_string(&trace_path).await?,
        process.pid,
        cwd,
    );
    Ok((
        Some(report_from_accesses("bpftrace", started, accesses)),
        process.peak_memory_mb,
    ))
}

#[cfg(target_os = "linux")]
async fn execute_linux_with_strace(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
    started: Instant,
    sandbox: SandboxMode,
    output_to_stderr: bool,
) -> Result<(Option<TraceReport>, u64)> {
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
    let prepared = configured_command(manifest, target, cwd, cache_root, sandbox, false).await?;
    let (program, args) = command_parts(&prepared);
    let mut traced = Command::new("strace");
    traced
        .args([
            "-f",
            "-yy",
            "-e",
            "trace=%file,read,write",
            "-s",
            "65535",
            "-o",
        ])
        .arg(&trace_path)
        .arg(program)
        .args(args)
        .current_dir(cwd);
    traced.envs(&target.env);
    if output_to_stderr {
        traced.stdout(Stdio::from(std::io::stderr()));
    }
    configure_process_group(&mut traced);
    let process = run_process(
        &mut traced,
        target.timeout_seconds,
        target.resources.max_peak_memory_mb,
    )
    .await?;
    let accesses = parse_trace(&tokio::fs::read_to_string(&trace_path).await?, "strace");
    Ok((
        Some(report_from_accesses("strace", started, accesses)),
        process.peak_memory_mb,
    ))
}

#[cfg(target_os = "linux")]
fn bpftrace_program() -> &'static str {
    r#"
tracepoint:syscalls:sys_enter_openat
{
  @open_path[pid] = str(args->filename);
  @open_flags[pid] = args->flags;
}
tracepoint:syscalls:sys_exit_openat
/@open_path[pid] != "" && args->ret >= 0/
{
  @fd_path[pid, args->ret] = @open_path[pid];
  if ((@open_flags[pid] & 3) != 1) {
    printf("CB|R|%d|%s\n", pid, @open_path[pid]);
  }
  if ((@open_flags[pid] & 3) > 0) {
    printf("CB|W|%d|%s\n", pid, @open_path[pid]);
  }
  delete(@open_path[pid]);
  delete(@open_flags[pid]);
}
tracepoint:syscalls:sys_enter_read
{
  if (@fd_path[pid, args->fd] != "") {
    printf("CB|R|%d|%s\n", pid, @fd_path[pid, args->fd]);
  }
}
tracepoint:syscalls:sys_enter_write
{
  if (@fd_path[pid, args->fd] != "") {
    printf("CB|W|%d|%s\n", pid, @fd_path[pid, args->fd]);
  }
}
tracepoint:syscalls:sys_enter_getdents64
{
  if (@fd_path[pid, args->fd] != "") {
    printf("CB|E|%d|%s\n", pid, @fd_path[pid, args->fd]);
  }
}
tracepoint:syscalls:sys_enter_newfstatat
{
  printf("CB|M|%d|%s\n", pid, str(args->filename));
}
tracepoint:syscalls:sys_enter_statx
{
  printf("CB|M|%d|%s\n", pid, str(args->filename));
}
tracepoint:syscalls:sys_enter_rename
{
  printf("CB|W|%d|%s\n", pid, str(args->newname));
}
tracepoint:syscalls:sys_enter_unlink
{
  printf("CB|W|%d|%s\n", pid, str(args->pathname));
}
tracepoint:syscalls:sys_enter_mkdir
{
  printf("CB|W|%d|%s\n", pid, str(args->pathname));
}
tracepoint:sched:sched_process_fork
{
  printf("CBP|%d|%d\n", args->parent_pid, args->child_pid);
}
"#
}

#[cfg(target_os = "macos")]
async fn execute_macos_with_trace(
    manifest: &ResolvedManifest,
    target: &TargetSpec,
    cwd: &Path,
    cache_root: &Path,
    started: Instant,
    sandbox: SandboxMode,
    output_to_stderr: bool,
) -> Result<(Option<TraceReport>, u64)> {
    let output_path = trace_path(cache_root, target);
    let _ = tokio::fs::remove_file(&output_path).await;
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let output = std::fs::File::create(&output_path)?;
    let errors = output.try_clone()?;
    let mut tracer = Command::new("/usr/bin/fs_usage")
        .args(["-w", "-f", "pathname"])
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(errors))
        .spawn()
        .context("failed to start macOS fs_usage; install Xcode command line tools")?;
    tokio::time::sleep(Duration::from_millis(75)).await;
    if tracer.try_wait()?.is_some() {
        let diagnostic = tokio::fs::read_to_string(&output_path)
            .await
            .unwrap_or_default();
        anyhow::bail!(
            "macOS file tracing requires root privileges: {}",
            diagnostic.trim()
        );
    }
    let mut action =
        configured_command(manifest, target, cwd, cache_root, sandbox, output_to_stderr).await?;
    let status = run_process(
        &mut action,
        target.timeout_seconds,
        target.resources.max_peak_memory_mb,
    )
    .await;
    let _ = tracer.kill().await;
    let _ = tracer.wait().await;
    let process = status?;
    let accesses = parse_trace(&tokio::fs::read_to_string(&output_path).await?, "fs_usage");
    Ok((
        Some(report_from_accesses("fs_usage", started, accesses)),
        process.peak_memory_mb,
    ))
}

#[derive(Default)]
struct ProcessResult {
    peak_memory_mb: u64,
    #[cfg(target_os = "linux")]
    pid: u32,
}

async fn run_process(
    command: &mut Command,
    timeout_seconds: Option<u64>,
    max_peak_memory_mb: Option<u32>,
) -> Result<ProcessResult> {
    configure_process_group(command);
    let mut child = command.spawn().context("failed to start target command")?;
    wait_for_process(&mut child, timeout_seconds, max_peak_memory_mb).await
}

fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.as_std_mut().process_group(0);
    }
    #[cfg(not(unix))]
    let _ = command;
}

async fn wait_for_process(
    child: &mut tokio::process::Child,
    timeout_seconds: Option<u64>,
    max_peak_memory_mb: Option<u32>,
) -> Result<ProcessResult> {
    let pid = child
        .id()
        .context("process exited before it could be monitored")?;
    let started = Instant::now();
    let mut peak_memory_mb = process_memory_mb(pid).await.unwrap_or(0);
    let mut wait = std::pin::pin!(child.wait());
    loop {
        tokio::select! {
            status = &mut wait => {
                let status = status?;
                ensure!(status.success(), "target command exited with {status}");
                return Ok(ProcessResult {
                    peak_memory_mb,
                    #[cfg(target_os = "linux")]
                    pid,
                });
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                let current = process_memory_mb(pid).await.unwrap_or(0);
                peak_memory_mb = peak_memory_mb.max(current);
                if max_peak_memory_mb.is_some_and(|limit| current > u64::from(limit)) {
                    kill_process_group(pid);
                    anyhow::bail!(
                        "target exceeded max peak memory: {current} MiB > {} MiB",
                        max_peak_memory_mb.unwrap()
                    );
                }
                if timeout_seconds.is_some_and(|seconds| started.elapsed().as_secs() >= seconds) {
                    kill_process_group(pid);
                    anyhow::bail!(
                        "target timed out after {}s",
                        timeout_seconds.unwrap()
                    );
                }
            }
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    unsafe {
        let _ = libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(pid: u32) {
    let _ = pid;
}

#[cfg(unix)]
async fn process_memory_mb(process_group: u32) -> Result<u64> {
    let output = Command::new("ps")
        .args(["-axo", "pgid=,rss="])
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "failed to inspect process memory with ps"
    );
    let mut total_kb = 0_u64;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let Some(pgid) = fields.next().and_then(|value| value.parse::<u32>().ok()) else {
            continue;
        };
        let Some(rss) = fields.next().and_then(|value| value.parse::<u64>().ok()) else {
            continue;
        };
        if pgid == process_group {
            total_kb = total_kb.saturating_add(rss);
        }
    }
    Ok(total_kb / 1024)
}

#[cfg(not(unix))]
async fn process_memory_mb(_process_group: u32) -> Result<u64> {
    Ok(0)
}

fn trace_path(cache_root: &Path, target: &TargetSpec) -> PathBuf {
    cache_root
        .join("traces")
        .join(format!("{}.trace", target.name.replace('/', "_")))
}

fn report_from_accesses(backend: &str, started: Instant, accesses: Vec<FileAccess>) -> TraceReport {
    let files = accesses
        .iter()
        .map(|access| access.path.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    TraceReport {
        backend: backend.to_owned(),
        duration_ms: started.elapsed().as_millis() as u64,
        files,
        accesses,
        complete: true,
    }
}

fn parse_trace(trace: &str, backend: &str) -> Vec<FileAccess> {
    let mut accesses: BTreeMap<(String, AccessKind), FileAccess> = BTreeMap::new();
    for line in trace.lines() {
        if let Some((_pid, kind, path)) = parse_bpftrace_line(line) {
            accesses
                .entry((path.clone(), kind))
                .or_insert(FileAccess { path, kind });
            continue;
        }
        let operation = line
            .split_once('(')
            .map(|(prefix, _)| prefix.split_whitespace().last().unwrap_or(prefix))
            .or_else(|| {
                line.split_whitespace()
                    .find(|token| classify_kind(token, line).is_some())
            })
            .unwrap_or("");
        for path in extract_absolute_paths(line) {
            let kind = classify_kind(operation, line).unwrap_or(AccessKind::Read);
            let kinds = if line.contains("O_RDWR") {
                [AccessKind::Read, AccessKind::Write].as_slice()
            } else {
                std::slice::from_ref(&kind)
            };
            for kind in kinds {
                accesses.entry((path.clone(), *kind)).or_insert(FileAccess {
                    path: path.clone(),
                    kind: *kind,
                });
            }
        }
    }
    if backend == "fs_usage" {
        accesses.retain(|_, access| !access.path.starts_with("/dev/"));
    }
    accesses.into_values().collect()
}

fn parse_bpftrace_line(line: &str) -> Option<(u32, AccessKind, String)> {
    let mut fields = line.trim().splitn(4, '|');
    if fields.next()? != "CB" {
        return None;
    }
    let kind = match fields.next()? {
        "R" => AccessKind::Read,
        "W" => AccessKind::Write,
        "M" => AccessKind::Metadata,
        "E" => AccessKind::Enumerate,
        _ => return None,
    };
    let pid = fields.next()?.parse::<u32>().ok()?;
    let path = fields.next()?;
    (!path.is_empty()).then(|| (pid, kind, path.to_owned()))
}

#[cfg(any(target_os = "linux", test))]
fn parse_bpftrace_process_tree(trace: &str, root: u32, cwd: &Path) -> Vec<FileAccess> {
    let mut children = BTreeMap::<u32, Vec<u32>>::new();
    let mut events = Vec::new();
    for line in trace.lines() {
        if let Some(rest) = line.trim().strip_prefix("CBP|") {
            let mut fields = rest.splitn(2, '|');
            if let (Some(parent), Some(child)) = (fields.next(), fields.next()) {
                if let (Ok(parent), Ok(child)) = (parent.parse::<u32>(), child.parse::<u32>()) {
                    children.entry(parent).or_default().push(child);
                }
            }
        } else if let Some((pid, kind, path)) = parse_bpftrace_line(line) {
            events.push((pid, kind, path));
        }
    }
    let mut watched = BTreeSet::from([root]);
    loop {
        let size = watched.len();
        for pid in watched.clone() {
            if let Some(descendants) = children.get(&pid) {
                watched.extend(descendants.iter().copied());
            }
        }
        if watched.len() == size {
            break;
        }
    }
    events
        .into_iter()
        .filter(|(pid, _, _)| watched.contains(pid))
        .map(|(_, kind, path)| {
            let path = Path::new(&path);
            FileAccess {
                path: if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    cwd.join(path)
                }
                .to_string_lossy()
                .replace('\\', "/"),
                kind,
            }
        })
        .collect()
}

fn extract_absolute_paths(line: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for quoted in line.split('"').skip(1).step_by(2) {
        if quoted.starts_with('/') {
            paths.push(quoted.to_owned());
        }
    }
    for token in line.split_whitespace() {
        let cleaned = token
            .trim_matches(['"', '\'', ',', ')', ']', '<', '>'])
            .trim_end_matches(':');
        if cleaned.starts_with('/') {
            paths.push(cleaned.to_owned());
        }
        if let Some(start) = token.rfind("</") {
            let end = token[start + 1..]
                .find('>')
                .map_or(token.len(), |offset| start + 1 + offset);
            let path = &token[start + 1..end];
            if path.starts_with('/') {
                paths.push(path.to_owned());
            }
        }
    }
    paths
}

fn classify_kind(operation: &str, line: &str) -> Option<AccessKind> {
    let operation = operation.to_ascii_lowercase();
    if operation.contains("getdents") || operation.contains("readdir") {
        Some(AccessKind::Enumerate)
    } else if operation.starts_with("open") {
        if line.contains("O_WRONLY") || line.contains("O_RDWR") || line.contains("O_CREAT") {
            Some(AccessKind::Write)
        } else {
            Some(AccessKind::Read)
        }
    } else if operation.starts_with("read") || operation.contains("pread") {
        Some(AccessKind::Read)
    } else if operation.starts_with("write")
        || operation.contains("wrdata")
        || operation.contains("pwrite")
        || operation.contains("rename")
        || operation.contains("unlink")
        || operation.contains("mkdir")
        || operation.contains("rmdir")
        || operation.contains("truncate")
        || operation.contains("chmod")
        || operation.contains("chown")
        || operation.contains("create")
    {
        Some(AccessKind::Write)
    } else if operation.contains("stat")
        || operation.contains("access")
        || operation.contains("readlink")
    {
        Some(AccessKind::Metadata)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_profile(root: &Path, target: &TargetSpec) -> Result<String> {
    let mut profile = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process*)\n\
         (allow signal (target same-sandbox))\n\
         (allow mach*)\n\
         (allow ipc-posix*)\n\
         (allow sysctl-read)\n\
         (allow file-read*)\n\
         (allow file-read-metadata)\n\
         (allow file-ioctl)\n",
    );
    for path in &[
        PathBuf::from("/private/tmp"),
        PathBuf::from("/tmp"),
        std::env::temp_dir(),
    ] {
        writeln_profile(&mut profile, "file-write*", path);
    }
    for output in writable_roots(root, target) {
        writeln_profile(&mut profile, "file-write*", &output);
    }
    profile.push_str("(allow pseudo-tty)\n");
    Ok(profile)
}

fn writeln_profile(profile: &mut String, operation: &str, path: &Path) {
    profile.push_str(&format!(
        "(allow {operation} (subpath \"{}\"))\n",
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    ));
}

fn writable_roots(root: &Path, target: &TargetSpec) -> Vec<PathBuf> {
    if target.outputs.is_empty() {
        return vec![root.to_path_buf()];
    }
    target
        .outputs
        .iter()
        .map(|pattern| static_prefix(pattern))
        .map(|prefix| {
            let file_output = Path::new(&prefix).extension().is_some();
            let absolute = root.join(&prefix);
            if file_output {
                absolute.parent().unwrap_or(root).to_path_buf()
            } else {
                absolute
            }
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn static_prefix(pattern: &str) -> String {
    pattern
        .split(['/', '\\'])
        .take_while(|component| !component.contains(['*', '?', '[']))
        .collect::<Vec<_>>()
        .join(std::path::MAIN_SEPARATOR_STR)
}

#[cfg(target_os = "linux")]
fn command_parts(command: &Command) -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
    (
        command.as_std().get_program().to_os_string(),
        command
            .as_std()
            .get_args()
            .map(std::ffi::OsStr::to_os_string)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{AccessKind, parse_bpftrace_process_tree, parse_trace};

    #[test]
    fn parses_strace_read_write_and_enumeration() {
        let trace = r#"123 openat(AT_FDCWD, "/workspace/src/input.ts", O_RDONLY) = 3</workspace/src/input.ts>
123 write(1</workspace/out/result.js>, "data", 4) = 4
123 getdents64(5</workspace/src>, [], 4096) = 100"#;
        let accesses = parse_trace(trace, "strace");
        assert!(accesses.iter().any(|access| {
            access.path == "/workspace/src/input.ts" && access.kind == AccessKind::Read
        }));
        assert!(accesses.iter().any(|access| {
            access.path == "/workspace/out/result.js" && access.kind == AccessKind::Write
        }));
        assert!(accesses.iter().any(|access| {
            access.path == "/workspace/src" && access.kind == AccessKind::Enumerate
        }));
    }

    #[test]
    fn parses_kernel_ebpf_events() {
        let accesses = parse_trace(
            "CB|R|123|/workspace/src/input.ts\nCB|W|123|/workspace/out/output.js\n",
            "bpftrace",
        );
        assert_eq!(accesses.len(), 2);
        assert!(accesses.iter().any(|access| {
            access.path == "/workspace/src/input.ts" && access.kind == AccessKind::Read
        }));
        assert!(accesses.iter().any(|access| {
            access.path == "/workspace/out/output.js" && access.kind == AccessKind::Write
        }));
    }

    #[test]
    fn filters_kernel_events_to_process_tree() {
        let accesses = parse_bpftrace_process_tree(
            "CBP|100|200\nCBP|200|201\nCB|R|201|/workspace/input.ts\nCB|R|999|/other/noise\n",
            200,
            Path::new("/workspace"),
        );
        assert_eq!(accesses.len(), 1);
        assert_eq!(accesses[0].path, "/workspace/input.ts");
    }
}
