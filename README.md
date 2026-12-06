# CloudBuild

CloudBuild is a cross-platform build engine written in Rust. It combines deterministic
JSON manifests, parallel dependency scheduling, content-addressed action caching,
provider-neutral remote storage, custom resolvers, and opt-in operating system file
tracing.

CloudBuild is an original implementation inspired by incremental build principles. It
does not depend on BuildXL, DScript, DSC files, or a proprietary resolver.

## Why CloudBuild

- **Fast incremental builds**: BLAKE3 action keys and content-addressed output blobs.
- **Flexible remote cache**: AWS S3, Azure Blob Storage, a directory, or a command
  adapter.
- **Observable**: Linux `strace` and macOS `fs_usage` reports show observed file access.
- **Portable**: Rust CLI and provider configuration that does not assume Windows.
- **Hermetic**: `sandbox: "hermetic"` restricts writes, traces typed file operations,
  rejects missing dependencies, and rejects double writes.
- **Resource aware**: Per-action CPU weights, memory reservations, peak-memory limits,
  priorities, and a global memory budget.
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
      "inputs": ["src/input.txt"],
      "outputs": ["out/result.txt"],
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

CloudBuild is suitable for local and CI experimentation. File tracing is opt-in and
requires `strace` on Linux or elevated `fs_usage` access on macOS. Cache credentials
come from normal AWS and Azure environment chains, not manifest files.
