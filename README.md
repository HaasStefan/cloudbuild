# CloudBuild

CloudBuild is a cross-platform build engine written in Rust. It combines deterministic
JSON manifests, parallel dependency scheduling, content-addressed action caching,
provider-neutral remote storage, custom resolvers, automatic kernel-level observation,
and a two-phase cache.

CloudBuild is an original implementation inspired by incremental build principles. It
does not depend on BuildXL, DScript, DSC files, or a proprietary resolver.

## Why CloudBuild

- **Automatic incremental builds**: Kernel-observed pathsets and weak/strong BLAKE3
  fingerprints. Static source input lists are not required.
- **Flexible remote cache**: AWS S3, Azure Blob Storage, a directory, or a command
  adapter.
- **Kernel observed**: Linux eBPF tracepoints or macOS `fs_usage` record reads, probes,
  directory enumerations, and writes.
- **Portable**: Rust CLI and provider configuration that does not assume Windows.
- **Hermetic**: `sandbox: "hermetic"` restricts writes and rejects competing outputs.
- **Resource aware**: Per-action CPU weights, memory reservations, peak-memory limits,
  priorities, and a global memory budget.
- **Distributed CI**: gRPC workers report live CPU/RAM capacity while the orchestrator
  delegates and builds tasks itself.
- **Predictable configuration**: Versioned JSON is easy to validate, generate, review,
  and consume from any language.
- **Extensible resolution**: One documented JSON stdin/stdout protocol for custom
  repository-specific resolvers.

## Install

```sh
cargo install --path .
```

## Quick start

```json
{
  "version": 1,
  "workspace": { "name": "example", "root": "." },
  "cache": {
    "directory": ".cloudbuild/cache",
    "read": true,
    "write": true
  },
  "targets": [
    {
      "name": "build",
      "command": {
        "program": "sh",
        "args": ["-c", "mkdir -p out && cp src/input.txt out/result.txt"]
      },
      "untracked_paths": ["!.cloudbuild/**"],
      "dependencies": []
    }
  ]
}
```

```sh
cloudbuild build
cloudbuild build --format json
cloudbuild graph
cloudbuild cache stats
```

For a correctness-focused run:

```sh
cloudbuild build --hermetic
cloudbuild build --trace
```

Hermetic mode requires the platform tracing backend. On macOS, `fs_usage` requires
root privileges. CloudBuild never requests elevation itself.

See the [documentation](docs/index.md) for resolver, cache, tracing, and performance
guidance.

## Status

CloudBuild is suitable for local and CI experimentation. Cacheable targets trace by
default and require bpftrace with CAP_BPF on Linux or elevated `fs_usage` on macOS.
Cache credentials come from normal AWS and Azure environment chains, not manifest
files.
