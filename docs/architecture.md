# Architecture

```text
cloudbuild.json
      |
      v
Manifest validation -> optional custom resolver -> target DAG
                                                     |
                                                     v
                                              parallel scheduler
                                                     |
                                      +--------------+--------------+
                                      v                             v
                         cache lookup and exact restore      process runner
                                      |                             |
                           local -> remote miss        priority/resource policy
                                      |              sandbox + typed OS tracer
                                      +---------- output capture <------------+
                                                     |
                                                     v
                                      action record + BLAKE3 blobs
```

The engine is a library plus a thin CLI. The scheduler only begins a target when all
dependency action keys exist. A cache hit still validates and materializes every
referenced output before that target is considered complete.

Remote storage uses a provider-neutral adapter. S3 and Azure are built on the Rust
`object_store` crate, directory storage uses the same interface, and command storage
supports private systems without requiring a new engine release.

Tracing is isolated from action execution. Linux wraps the command in `strace`.
macOS samples the full system during the action with `fs_usage` and filters events
to the workspace. Each report classifies reads, writes, metadata probes, and
directory enumeration. Hermetic mode rejects missing inputs, undeclared writes, and
runtime double writes.
