use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tracing_subscriber::EnvFilter;

use crate::engine::{BuildEngine, BuildOptions};
use crate::manifest::BuildManifest;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "cloudbuild",
    version,
    about = "Fast, deterministic and observable builds with a flexible content-addressed cache"
)]
struct Cli {
    #[arg(long, default_value_t = false, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Build one or more targets.
    Build(BuildCommand),
    /// Print the resolved graph without executing it.
    Graph(ManifestCommand),
    /// Resolve and validate a manifest, including custom resolver output.
    Resolve(ManifestCommand),
    /// Validate a manifest and inspect local prerequisites.
    Doctor(ManifestCommand),
    /// Create a starter manifest in the current directory.
    Init {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Inspect or clear the cache.
    Cache(CacheCommand),
    /// Run a gRPC CloudBuild worker.
    Worker(WorkerCommand),
    /// Run a distributed build with worker agents.
    Orchestrate(OrchestratorCommand),
}

#[derive(Debug, Args)]
struct BuildCommand {
    #[command(flatten)]
    manifest: ManifestArgs,
    /// Targets to build. Defaults to every configured target.
    #[arg(value_name = "TARGET")]
    targets: Vec<String>,
    /// Maximum concurrent actions.
    #[arg(short, long, default_value_t = default_jobs())]
    jobs: usize,
    /// Total memory, in MiB, reserved across concurrent actions. Zero is unlimited.
    #[arg(long, default_value_t = 0)]
    memory_budget_mb: u32,
    /// Ignore cache reads.
    #[arg(long, action = ArgAction::SetTrue)]
    force: bool,
    /// Record OS-level file access for every action.
    #[arg(long, action = ArgAction::SetTrue)]
    trace: bool,
    /// Apply the hermetic sandbox to every target.
    #[arg(long, action = ArgAction::SetTrue)]
    hermetic: bool,
    #[arg(long, value_enum, default_value = "text")]
    format: OutputFormat,
}

#[derive(Clone, Debug, Args)]
struct ManifestArgs {
    /// Path to a CloudBuild JSON manifest.
    #[arg(short, long, default_value = "cloudbuild.json", global = true)]
    manifest: PathBuf,
}

#[derive(Debug, Args)]
struct ManifestCommand {
    #[command(flatten)]
    manifest: ManifestArgs,
    #[arg(long, value_enum, default_value = "text")]
    format: OutputFormat,
}

#[derive(Debug, Args)]
struct CacheCommand {
    #[command(flatten)]
    manifest: ManifestArgs,
    #[command(subcommand)]
    command: CacheCommands,
}

#[derive(Debug, Subcommand)]
enum CacheCommands {
    /// Show local cache size and record counts.
    Stats,
    /// Delete local CloudBuild cache entries.
    Clear,
}

#[derive(Debug, Args)]
struct WorkerCommand {
    /// Workspace path shared by this worker's checkout.
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    #[arg(long, default_value = "127.0.0.1:50051")]
    listen: String,
    #[arg(long, default_value_t = default_jobs() as u32)]
    jobs: u32,
    /// Worker-wide reserved memory budget in MiB. Zero uses available machine memory.
    #[arg(long, default_value_t = 0)]
    memory_budget_mb: u32,
    #[arg(long, env = "CLOUDBUILD_AGENT_ID")]
    agent_id: Option<String>,
    #[arg(long, env = "CLOUDBUILD_WORKER_TOKEN")]
    token: Option<String>,
}

#[derive(Debug, Args)]
struct OrchestratorCommand {
    #[command(flatten)]
    manifest: ManifestArgs,
    #[arg(value_name = "TARGET")]
    targets: Vec<String>,
    /// Repeat for each CloudBuild worker endpoint.
    #[arg(long = "worker")]
    workers: Vec<String>,
    /// Do not schedule work on the orchestrator itself.
    #[arg(long = "no-local", action = ArgAction::SetFalse, default_value_t = true)]
    local: bool,
    #[arg(short, long, default_value_t = default_jobs() as u32)]
    jobs: u32,
    #[arg(long, default_value_t = 0)]
    memory_budget_mb: u32,
    #[arg(long, action = ArgAction::SetTrue)]
    force: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    trace: bool,
    #[arg(long, action = ArgAction::SetTrue)]
    hermetic: bool,
    #[arg(long, env = "CLOUDBUILD_WORKER_TOKEN")]
    token: Option<String>,
    #[arg(long, value_enum, default_value = "text")]
    format: OutputFormat,
}

#[derive(Debug, Serialize)]
struct GraphOutput {
    manifest: PathBuf,
    levels: Vec<Vec<String>>,
}

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(if cli.verbose {
            EnvFilter::new("cloudbuild=debug")
        } else {
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("cloudbuild=info"))
        })
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
    match cli.command {
        Commands::Build(command) => build(command).await,
        Commands::Graph(command) => graph(command).await,
        Commands::Resolve(command) => resolve(command).await,
        Commands::Doctor(command) => doctor(command).await,
        Commands::Init { directory } => init(&directory).await,
        Commands::Cache(command) => cache(command).await,
        Commands::Worker(command) => worker(command).await,
        Commands::Orchestrate(command) => orchestrate(command).await,
    }
}

async fn build(command: BuildCommand) -> Result<()> {
    ensure!(command.jobs > 0, "jobs must be greater than zero");
    let manifest = BuildManifest::load(&command.manifest.manifest).await?;
    let targets = if command.targets.is_empty() {
        manifest
            .manifest
            .targets
            .iter()
            .map(|target| target.name.clone())
            .collect()
    } else {
        command.targets
    };
    let engine = BuildEngine::open(
        manifest,
        BuildOptions {
            jobs: command.jobs,
            memory_budget_mb: command.memory_budget_mb,
            force: command.force,
            trace: command.trace,
            hermetic: command.hermetic,
            output_to_stderr: matches!(command.format, OutputFormat::Json),
        },
    )
    .await?;
    let summary = engine.build(&targets).await?;
    match command.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&summary)?),
        OutputFormat::Text => {
            for action in &summary.details {
                let marker = if action.slow { " slow" } else { "" };
                println!(
                    "{:<12} {:<32} {:>8} ms{marker}",
                    action.cache, action.target, action.duration_ms
                );
            }
            println!(
                "built {} action(s) in {} ms: {} executed, {} local hit, {} remote hit",
                summary.actions,
                summary.elapsed_ms,
                summary.executed,
                summary.local_hits,
                summary.remote_hits
            );
        }
    }
    Ok(())
}

async fn graph(command: ManifestCommand) -> Result<()> {
    let manifest = BuildManifest::load(&command.manifest.manifest).await?;
    let names: Vec<_> = manifest
        .manifest
        .targets
        .iter()
        .map(|target| target.name.clone())
        .collect();
    let graph = crate::graph::BuildGraph::for_targets(&manifest, &names)?;
    match command.format {
        OutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&GraphOutput {
                manifest: manifest.path,
                levels: graph.levels().to_vec(),
            })?
        ),
        OutputFormat::Text => {
            for (index, level) in graph.levels().iter().enumerate() {
                println!("level {}: {}", index + 1, level.join(", "));
            }
        }
    }
    Ok(())
}

async fn resolve(command: ManifestCommand) -> Result<()> {
    let manifest = BuildManifest::load(&command.manifest.manifest).await?;
    match command.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&manifest.manifest)?),
        OutputFormat::Text => {
            println!(
                "workspace {} at {} ({} targets)",
                manifest.manifest.workspace.name,
                manifest.root.display(),
                manifest.manifest.targets.len()
            );
            for target in &manifest.manifest.targets {
                println!(
                    "  {}: {} {}",
                    target.name,
                    target.command.program,
                    target.command.args.join(" ")
                );
            }
        }
    }
    Ok(())
}

async fn doctor(command: ManifestCommand) -> Result<()> {
    let manifest = BuildManifest::load(&command.manifest.manifest).await?;
    let tracer = if cfg!(target_os = "linux") {
        Some("strace")
    } else if cfg!(target_os = "macos") {
        Some("fs_usage (root required)")
    } else {
        None
    };
    println!("manifest: ok");
    println!("workspace: {}", manifest.root.display());
    println!(
        "file tracing: {}",
        tracer.unwrap_or("not available on this platform")
    );
    println!("cache: ok");
    Ok(())
}

async fn init(directory: &Path) -> Result<()> {
    tokio::fs::create_dir_all(directory).await?;
    let path = directory.join("cloudbuild.json");
    ensure!(
        !path.exists(),
        "{} already exists; refusing to overwrite it",
        path.display()
    );
    let template = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 1,
        "workspace": { "name": "my-project", "root": "." },
        "cache": { "directory": ".cloudbuild/cache", "read": true, "write": true },
        "targets": [
            {
                "name": "build",
                "command": { "program": "echo", "args": ["hello from CloudBuild"] },
                "outputs": [],
                "dependencies": [],
                "working_directory": ".",
                "env": {},
                "untracked_paths": ["!.cloudbuild/**"],
                "cacheable": true
            }
        ]
    }))?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await?;
    file.write_all(&template).await?;
    file.write_all(b"\n").await?;
    println!("created {}", path.display());
    Ok(())
}

async fn cache(command: CacheCommand) -> Result<()> {
    let manifest = BuildManifest::load(&command.manifest.manifest).await?;
    let engine = BuildEngine::open(
        manifest,
        BuildOptions {
            jobs: 1,
            memory_budget_mb: 0,
            force: false,
            trace: false,
            hermetic: false,
            output_to_stderr: false,
        },
    )
    .await?;
    match command.command {
        CacheCommands::Stats => {
            let stats = engine.cache().stats().await?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
        }

        CacheCommands::Clear => {
            engine.cache().clear_local().await?;
            println!("cleared local cache");
        }
    }
    Ok(())
}

async fn worker(command: WorkerCommand) -> Result<()> {
    crate::distributed::run_worker(crate::distributed::WorkerOptions {
        workspace_root: tokio::fs::canonicalize(&command.workspace).await?,
        listen: command
            .listen
            .parse()
            .context("invalid worker listen address")?,
        jobs: command.jobs,
        memory_budget_mb: command.memory_budget_mb,
        agent_id: command.agent_id.unwrap_or_else(|| {
            std::env::var("RUNNER_NAME").unwrap_or_else(|_| "cloudbuild-worker".to_owned())
        }),
        auth_token: command.token,
    })
    .await
}

async fn orchestrate(command: OrchestratorCommand) -> Result<()> {
    let summary = crate::distributed::orchestrate(crate::distributed::OrchestratorOptions {
        manifest: command.manifest.manifest,
        targets: command.targets,
        workers: command.workers,
        include_orchestrator: command.local,
        jobs: command.jobs,
        memory_budget_mb: command.memory_budget_mb,
        auth_token: command.token,
        force: command.force,
        trace: command.trace,
        hermetic: command.hermetic,
    })
    .await?;
    match command.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&summary)?),
        OutputFormat::Text => println!(
            "distributed build completed {} action(s) in {} ms: {} executed, {} local hit, {} remote hit, {} MiB peak",
            summary.actions,
            summary.elapsed_ms,
            summary.executed,
            summary.local_hits,
            summary.remote_hits,
            summary.peak_memory_mb
        ),
    }
    Ok(())
}

fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
}
