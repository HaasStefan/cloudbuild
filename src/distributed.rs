use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};
use futures::stream::{FuturesUnordered, StreamExt};
use sysinfo::System;
use tonic::metadata::MetadataValue;
use tonic::transport::{Channel, Server};
use tonic::{Request, Response, Status};

use crate::engine::{BuildEngine, BuildOptions, BuildSummary};
use crate::graph::BuildGraph;
use crate::manifest::{BuildManifest, ResolvedManifest, TargetSpec};

pub mod proto {
    tonic::include_proto!("cloudbuild.v1");
}

use proto::worker_client::WorkerClient;
use proto::worker_server::{Worker, WorkerServer};
use proto::{CapacityRequest, CapacityResponse, ExecuteRequest, ExecuteResponse};

#[derive(Clone, Debug)]
pub struct WorkerOptions {
    pub workspace_root: PathBuf,
    pub listen: SocketAddr,
    pub jobs: u32,
    pub memory_budget_mb: u32,
    pub agent_id: String,
    pub auth_token: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OrchestratorOptions {
    pub manifest: PathBuf,
    pub targets: Vec<String>,
    pub workers: Vec<String>,
    pub include_orchestrator: bool,
    pub jobs: u32,
    pub memory_budget_mb: u32,
    pub auth_token: Option<String>,
    pub force: bool,
    pub trace: bool,
    pub hermetic: bool,
}

pub async fn run_worker(options: WorkerOptions) -> Result<()> {
    let worker = WorkerService::new(options.clone());
    let service = WorkerServer::with_interceptor(worker, move |request: Request<()>| {
        authenticate(request, options.auth_token.as_deref())
    });
    tracing::info!(
        agent = %options.agent_id,
        listen = %options.listen,
        jobs = options.jobs,
        "CloudBuild worker listening"
    );
    Server::builder()
        .add_service(service)
        .serve(options.listen)
        .await?;
    Ok(())
}

pub async fn orchestrate(options: OrchestratorOptions) -> Result<BuildSummary> {
    let manifest = BuildManifest::load(&options.manifest).await?;
    let requested = if options.targets.is_empty() {
        manifest
            .manifest
            .targets
            .iter()
            .map(|target| target.name.clone())
            .collect()
    } else {
        options.targets.clone()
    };
    let graph = BuildGraph::for_targets(&manifest, &requested)?;
    let manifest_name = relative_manifest_path(&manifest)?;
    let mut agents = connect_agents(&options.workers, options.auth_token.as_deref()).await?;
    if options.include_orchestrator {
        agents.insert(
            0,
            AgentHandle::Local {
                manifest: Box::new(manifest.clone()),
                capacity: AgentCapacity {
                    available_cpu_slots: options.jobs,
                    available_memory_mb: if options.memory_budget_mb == 0 {
                        available_machine_memory_mb()
                    } else {
                        u64::from(options.memory_budget_mb)
                    },
                    active_tasks: 0,
                },
            },
        );
    }
    ensure!(
        !agents.is_empty(),
        "no worker agents were supplied or connected"
    );

    let started = std::time::Instant::now();
    let mut combined = BuildSummary::default();
    for level in graph.levels() {
        let mut remaining = level.clone();
        remaining.sort_by(|left, right| {
            manifest
                .target(right)
                .expect("graph target exists")
                .priority
                .cmp(&manifest.target(left).expect("graph target exists").priority)
                .then_with(|| left.cmp(right))
        });
        while !remaining.is_empty() {
            let capacities = capacities(&agents, options.auth_token.as_deref()).await?;
            let mut used_cpu = BTreeMap::<usize, u32>::new();
            let mut used_memory = BTreeMap::<usize, u64>::new();
            let mut assignments = Vec::new();
            let mut waiting = Vec::new();
            for target_name in remaining {
                let target = manifest.target(&target_name)?;
                let selected = choose_agent(
                    target,
                    &capacities,
                    &used_cpu,
                    &used_memory,
                    options.memory_budget_mb,
                );
                if let Some(index) = selected {
                    *used_cpu.entry(index).or_default() += target.resources.cpu_weight;
                    *used_memory.entry(index).or_default() +=
                        u64::from(target.resources.memory_budget_mb);
                    assignments.push((index, target.clone()));
                } else {
                    waiting.push(target_name);
                }
            }
            ensure!(
                !assignments.is_empty(),
                "no connected agent has enough resources for the remaining targets"
            );
            let mut tasks = FuturesUnordered::new();
            for (index, target) in assignments {
                let agent = agents[index].clone();
                let manifest_name = manifest_name.clone();
                let options = options.clone();
                tasks.push(async move {
                    execute_on_agent(agent, &target, &manifest_name, &options).await
                });
            }
            while let Some(result) = tasks.next().await {
                merge_summary(&mut combined, result?);
            }
            remaining = waiting;
        }
    }
    combined.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(combined)
}

fn merge_summary(into: &mut BuildSummary, summary: BuildSummary) {
    into.actions += summary.actions;
    into.executed += summary.executed;
    into.local_hits += summary.local_hits;
    into.remote_hits += summary.remote_hits;
    into.peak_memory_mb = into.peak_memory_mb.max(summary.peak_memory_mb);
    into.details.extend(summary.details);
}

async fn connect_agents(
    endpoints: &[String],
    auth_token: Option<&str>,
) -> Result<Vec<AgentHandle>> {
    let mut agents = Vec::new();
    for endpoint in endpoints {
        let channel = Channel::from_shared(endpoint.clone())
            .with_context(|| format!("invalid worker endpoint {endpoint}"))?
            .connect()
            .await
            .with_context(|| format!("failed to connect to worker {endpoint}"))?;
        capacity(&channel, auth_token).await?;
        agents.push(AgentHandle::Remote {
            endpoint: endpoint.clone(),
            channel,
        });
    }

    Ok(agents)
}

fn available_machine_memory_mb() -> u64 {
    let mut system = System::new();
    system.refresh_memory();
    system.available_memory() / (1024 * 1024)
}

#[derive(Clone, Debug)]
struct AgentCapacity {
    available_cpu_slots: u32,
    available_memory_mb: u64,
    active_tasks: u32,
}

#[derive(Clone)]
enum AgentHandle {
    Local {
        manifest: Box<ResolvedManifest>,
        capacity: AgentCapacity,
    },
    Remote {
        endpoint: String,
        channel: Channel,
    },
}

async fn capacities(
    agents: &[AgentHandle],
    auth_token: Option<&str>,
) -> Result<Vec<AgentCapacity>> {
    let mut result = Vec::with_capacity(agents.len());
    for agent in agents {
        result.push(match agent {
            AgentHandle::Local { capacity, .. } => capacity.clone(),
            AgentHandle::Remote { channel, .. } => capacity(channel, auth_token).await?,
        });
    }
    Ok(result)
}

fn choose_agent(
    target: &TargetSpec,
    capacities: &[AgentCapacity],
    used_cpu: &BTreeMap<usize, u32>,
    used_memory: &BTreeMap<usize, u64>,
    global_memory_mb: u32,
) -> Option<usize> {
    capacities
        .iter()
        .enumerate()
        .filter(|(index, capacity)| {
            let remaining_cpu = capacity
                .available_cpu_slots
                .saturating_sub(used_cpu.get(index).copied().unwrap_or(0));
            let remaining_memory = capacity
                .available_memory_mb
                .saturating_sub(used_memory.get(index).copied().unwrap_or(0));
            remaining_cpu >= target.resources.cpu_weight
                && remaining_memory >= u64::from(target.resources.memory_budget_mb)
                && (global_memory_mb == 0
                    || u64::from(global_memory_mb) >= u64::from(target.resources.memory_budget_mb))
        })
        .min_by_key(|(_, capacity)| {
            (
                capacity.active_tasks,
                std::cmp::Reverse(capacity.available_cpu_slots),
            )
        })
        .map(|(index, _)| index)
}

async fn execute_on_agent(
    agent: AgentHandle,
    target: &TargetSpec,
    manifest_path: &str,
    options: &OrchestratorOptions,
) -> Result<BuildSummary> {
    match agent {
        AgentHandle::Local { manifest, .. } => {
            let engine = BuildEngine::open(
                *manifest,
                BuildOptions {
                    jobs: target.resources.cpu_weight.max(1) as usize,
                    memory_budget_mb: options.memory_budget_mb,
                    force: options.force,
                    trace: options.trace,
                    hermetic: options.hermetic,
                    output_to_stderr: false,
                },
            )
            .await?;
            let mut summary = engine.build(&[target.name.clone()]).await?;
            for detail in &mut summary.details {
                detail.agent = "orchestrator".to_owned();
            }
            Ok(summary)
        }
        AgentHandle::Remote {
            endpoint, channel, ..
        } => {
            let mut client = WorkerClient::new(channel);
            let mut request = Request::new(ExecuteRequest {
                manifest_path: manifest_path.to_owned(),
                targets: vec![target.name.clone()],
                jobs: target.resources.cpu_weight.max(1),
                memory_budget_mb: options.memory_budget_mb,
                force: options.force,
                trace: options.trace,
                hermetic: options.hermetic,
                request_id: format!("{}-{}", target.name, uuid::Uuid::new_v4()),
            });
            apply_token(&mut request, options.auth_token.as_deref())?;
            let response = client
                .execute(request)
                .await
                .with_context(|| format!("worker {endpoint} failed {}", target.name))?
                .into_inner();
            let mut summary: BuildSummary = serde_json::from_str(&response.build_summary_json)
                .context("worker returned invalid build summary")?;
            for detail in &mut summary.details {
                detail.agent = response.agent_id.clone();
            }
            Ok(summary)
        }
    }
}

async fn capacity(channel: &Channel, auth_token: Option<&str>) -> Result<AgentCapacity> {
    let mut client = WorkerClient::new(channel.clone());
    let mut request = Request::new(CapacityRequest {});
    apply_token(&mut request, auth_token)?;
    let response = client.capacity(request).await?.into_inner();
    Ok(AgentCapacity {
        available_cpu_slots: response.available_cpu_slots,
        available_memory_mb: response.available_memory_mb,
        active_tasks: response.active_tasks,
    })
}

fn relative_manifest_path(manifest: &ResolvedManifest) -> Result<String> {
    Ok(manifest
        .path
        .strip_prefix(&manifest.root)
        .context("manifest must be inside the workspace root")?
        .to_string_lossy()
        .replace('\\', "/"))
}

#[allow(clippy::result_large_err)]
fn authenticate(
    request: Request<()>,
    expected: Option<&str>,
) -> std::result::Result<Request<()>, Status> {
    let Some(expected) = expected else {
        return Ok(request);
    };
    let Some(actual) = request.metadata().get("x-cloudbuild-token") else {
        return Err(Status::unauthenticated("missing worker token"));
    };
    if actual != expected {
        return Err(Status::permission_denied("invalid worker token"));
    }
    Ok(request)
}

fn apply_token<T>(request: &mut Request<T>, token: Option<&str>) -> Result<()> {
    if let Some(token) = token {
        let token: MetadataValue<_> = token
            .parse()
            .context("worker token is not valid metadata")?;
        request.metadata_mut().insert("x-cloudbuild-token", token);
    }
    Ok(())
}

struct WorkerService {
    workspace_root: PathBuf,
    jobs: u32,
    memory_budget_mb: u32,
    agent_id: String,
    active_tasks: AtomicU32,
    active_cpu: AtomicU32,
    active_memory_mb: AtomicU64,
}

impl WorkerService {
    fn new(options: WorkerOptions) -> Self {
        Self {
            workspace_root: options.workspace_root,
            jobs: options.jobs,
            memory_budget_mb: options.memory_budget_mb,
            agent_id: options.agent_id,
            active_tasks: AtomicU32::new(0),
            active_cpu: AtomicU32::new(0),
            active_memory_mb: AtomicU64::new(0),
        }
    }
}

#[tonic::async_trait]
impl Worker for WorkerService {
    async fn capacity(
        &self,
        _request: Request<CapacityRequest>,
    ) -> std::result::Result<Response<CapacityResponse>, Status> {
        let mut system = System::new();
        system.refresh_memory();
        let machine_memory_mb = system.available_memory() / (1024 * 1024);
        let memory_mb = if self.memory_budget_mb == 0 {
            machine_memory_mb
        } else {
            u64::from(self.memory_budget_mb).min(machine_memory_mb)
        };
        let active_cpu = self.active_cpu.load(Ordering::Relaxed);
        let active_memory_mb = self.active_memory_mb.load(Ordering::Relaxed);
        Ok(Response::new(CapacityResponse {
            agent_id: self.agent_id.clone(),
            cpu_slots: self.jobs,
            available_cpu_slots: self.jobs.saturating_sub(active_cpu),
            memory_mb,
            available_memory_mb: memory_mb.saturating_sub(active_memory_mb),
            active_tasks: self.active_tasks.load(Ordering::Relaxed),
        }))
    }

    async fn execute(
        &self,
        request: Request<ExecuteRequest>,
    ) -> std::result::Result<Response<ExecuteResponse>, Status> {
        let request = request.into_inner();
        let manifest_path = crate::manifest::resolve_inside_root(
            &self.workspace_root,
            Path::new(&request.manifest_path),
            "worker manifest path",
        )
        .map_err(|error| Status::invalid_argument(format!("{error:#}")))?;
        if request.targets.is_empty() {
            return Err(Status::invalid_argument("worker request has no targets"));
        }
        self.active_tasks.fetch_add(1, Ordering::AcqRel);
        self.active_cpu.fetch_add(request.jobs, Ordering::AcqRel);
        self.active_memory_mb
            .fetch_add(u64::from(request.memory_budget_mb), Ordering::AcqRel);
        let worker_jobs = request.jobs.max(1);
        let worker_memory = request.memory_budget_mb;
        let worker_force = request.force;
        let worker_trace = request.trace;
        let worker_hermetic = request.hermetic;
        let worker_targets = request.targets.clone();
        let result = tokio::task::spawn_blocking(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async move {
                    let manifest = BuildManifest::load(manifest_path).await?;
                    let engine = BuildEngine::open(
                        manifest,
                        BuildOptions {
                            jobs: worker_jobs as usize,
                            memory_budget_mb: worker_memory,
                            force: worker_force,
                            trace: worker_trace,
                            hermetic: worker_hermetic,
                            output_to_stderr: false,
                        },
                    )
                    .await?;
                    engine.build(&worker_targets).await
                })
        })
        .await
        .map_err(|error| Status::internal(format!("worker task panicked: {error}")))?;
        self.active_tasks.fetch_sub(1, Ordering::AcqRel);
        self.active_cpu.fetch_sub(request.jobs, Ordering::AcqRel);
        self.active_memory_mb
            .fetch_sub(u64::from(request.memory_budget_mb), Ordering::AcqRel);
        let summary = result.map_err(|error| Status::internal(format!("{error:#}")))?;
        Ok(Response::new(ExecuteResponse {
            agent_id: self.agent_id.clone(),
            request_id: request.request_id,
            build_summary_json: serde_json::to_string(&summary)
                .map_err(|error| Status::internal(format!("{error:#}")))?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::proto::worker_client::WorkerClient;
    use super::proto::worker_server::WorkerServer;
    use super::proto::{CapacityRequest, ExecuteRequest};
    use super::{WorkerOptions, WorkerService};
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::Request;

    #[tokio::test]
    async fn grpc_worker_reports_capacity_and_executes() {
        let workspace = tempfile::tempdir().unwrap();
        let manifest = serde_json::json!({
            "version": 1,
            "workspace": {"name": "rpc", "root": "."},
            "cache": {"directory": ".cloudbuild/cache"},
            "targets": [{
                "name": "rpc",
                "command": {"program": "sh", "args": ["-c", "mkdir -p out; echo rpc > out/rpc.txt"]},
                "outputs": ["out/rpc.txt"],
                "trace": false,
                "cacheable": true
            }]
        });
        tokio::fs::write(
            workspace.path().join("cloudbuild.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let incoming = TcpListenerStream::new(listener);
        let service = WorkerService::new(WorkerOptions {
            workspace_root: tokio::fs::canonicalize(workspace.path()).await.unwrap(),
            listen: address,
            jobs: 2,
            memory_budget_mb: 1024,
            agent_id: "rpc-test".to_owned(),
            auth_token: None,
        });
        let server = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(WorkerServer::new(service))
                .serve_with_incoming(incoming),
        );
        let mut client = WorkerClient::connect(format!("http://{address}"))
            .await
            .unwrap();
        let capacity = client
            .capacity(Request::new(CapacityRequest {}))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(capacity.agent_id, "rpc-test");
        assert_eq!(capacity.available_cpu_slots, 2);
        let response = client
            .execute(Request::new(ExecuteRequest {
                manifest_path: "cloudbuild.json".to_owned(),
                targets: vec!["rpc".to_owned()],
                jobs: 1,
                memory_budget_mb: 0,
                force: false,
                trace: false,
                hermetic: false,
                request_id: "rpc-test-request".to_owned(),
            }))
            .await
            .unwrap()
            .into_inner();
        let summary: crate::engine::BuildSummary =
            serde_json::from_str(&response.build_summary_json).unwrap();
        assert_eq!(summary.actions, 1);
        assert_eq!(summary.executed, 1);
        server.abort();
    }
}
