# Performance

CloudBuild is optimized around cheap metadata, BLAKE3 hashing, and parallel topological
execution.

For useful results:

1. Keep input globs narrow. Hashing `node_modules` is usually slower than rerunning
   a fast tool.
2. Keep dependent outputs in separate targets so independent work stays parallel.
3. Select `--jobs` from measured wall time. The default is the processor parallelism.
4. Store large remote caches near build runners.
5. Keep cache directories on the same volume for fast local restoration.
6. Trace only while onboarding or debugging cache correctness.

The release profile enables thin link-time optimization and one code generation unit.
Measure a cold command, an unchanged cache hit, and an input-changing run separately:

```sh
/usr/bin/time cloudbuild build --force compile
/usr/bin/time cloudbuild build compile
```

File hashing and existing-output verification use bounded concurrent I/O. The
bounded queue is capped at 64 files, avoiding an open file descriptor spike while
parallelizing large monorepos.

Run a force build with `--format json` to separate command execution, action lookup,
and restoration in machine-readable summaries. Target stdout is redirected to stderr
in JSON mode, so scripts can parse standard output without build-log contamination.

## Distributed placement

The scheduler queries worker capacity before every ready-level wave. Use machine
metrics and per-target `cpu_weight`/`memory_budget_mb` to avoid overcommitting a worker.
Run with `--format json` and compare `actions`, `executed`, `local_hits`,
`remote_hits`, and `peak_memory_mb` across agent fleets.
