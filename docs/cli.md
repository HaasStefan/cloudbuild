# CLI

## `build`

```sh
cloudbuild build [TARGET...] --manifest cloudbuild.json --jobs 8 \
  --memory-budget-mb 32768 --trace --hermetic --force
```

Use `--format json` for machine-readable timing, cache, and observed peak-memory
results.

`--trace` records an observation without enforcing missing dependencies.
`--hermetic` also applies the platform sandbox and turns observations into errors.

## `graph`

Prints dependency levels in execution order without running commands.

## `resolve`

Runs the configured custom resolver and prints the merged, validated manifest.

## `doctor`

Validates the manifest and reports platform tracing availability.

## `cache`

```sh
cloudbuild cache stats
cloudbuild cache clear
```

## `init`

Creates a starter `cloudbuild.json` and refuses to overwrite an existing file.

## `worker`

Starts the gRPC worker agent:

```sh
cloudbuild worker --workspace . --listen 0.0.0.0:50051 --jobs 16
```

## `orchestrate`

Schedules ready targets across worker capacity and executes work on the orchestrator:

```sh
cloudbuild orchestrate --worker http://worker.internal:50051 --format json
```

Use `--no-local` when the orchestrator should delegate all execution.
