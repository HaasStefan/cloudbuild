# Distributed CI

CloudBuild's CI mode uses gRPC workers and a resource-aware orchestrator. Every agent
checks out the same revision. gRPC carries target metadata and build summaries, while
outputs and fingerprints move through the configured S3, Azure, directory, or command
remote cache.

The orchestrator participates as a worker by default. `--no-local` reserves it for
scheduling only.

## Worker

```sh
cloudbuild worker \
  --workspace "$GITHUB_WORKSPACE" \
  --listen 0.0.0.0:50051 \
  --jobs 16 \
  --memory-budget-mb 32768 \
  --agent-id worker-linux-1
```

Workers report live available CPU slots, active tasks, and available memory. The
orchestrator does not assign more CPU or memory weight than a worker advertises.

## Orchestrator

```sh
cloudbuild orchestrate \
  --manifest cloudbuild.json \
  --worker http://worker-1.internal:50051 \
  --worker http://worker-2.internal:50051 \
  --jobs 16 \
  --memory-budget-mb 32768 \
  --format json
```

For each ready graph level, the orchestrator selects agents from current capacity,
priority, CPU weight, and reserved memory. It runs all assignments concurrently. Agent
capacity is queried again between waves, so machine utilization affects subsequent
placement.

## Authentication

Set the same `CLOUDBUILD_WORKER_TOKEN` for workers and the orchestrator. The value is
sent as gRPC metadata in `x-cloudbuild-token`. Run agents on a trusted private network
or behind TLS termination.

## GitHub Actions

[`examples/github-actions/distributed.yml`](https://github.com/HaasStefan/cloudbuild/blob/master/examples/github-actions/distributed.yml)
shows an orchestrator job and worker matrix for routable self-hosted runners. Expose
the workers at addresses in `CLOUDBUILD_WORKERS` and configure a shared remote cache
in `cloudbuild.json`.

The orchestrator job still performs local builds unless `--no-local` is supplied.
