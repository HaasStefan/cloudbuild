# Manifest

`cloudbuild.json` is the only built-in definition format. JSON was chosen over
TypeScript to keep evaluation deterministic and avoid hidden code execution in the
build daemon. A resolver can generate the JSON target list using any language.

## Target

```json
{
  "name": "compile",
  "command": { "program": "cargo", "args": ["build"] },
  "priority": 50,
  "resources": {
    "cpu_weight": 2,
    "memory_budget_mb": 2048,
    "max_peak_memory_mb": 4096
  },
  "sandbox": "hermetic",
  "inputs": ["Cargo.toml", "Cargo.lock", "src/**/*.rs"],
  "outputs": ["target/debug/cloudbuild"],
  "dependencies": ["generate"],
  "working_directory": ".",
  "env": { "RUSTFLAGS": "" },
  "pass_env": ["CARGO_HOME"],
  "cacheable": true,
  "trace": false,
  "timeout_seconds": 1200,
  "slow_threshold_ms": 5000
}
```

See [resources and priority](./resources) and [hermetic builds](./hermetic) for
policy details.

Input and output patterns are relative to the workspace root and cannot escape with
`..`. Directories are recursively expanded. Symlinks are hashed by link target.

By default, only a small platform environment set such as `PATH`, `HOME`, and
`SYSTEMROOT` is forwarded. Add names to `pass_env` when a target genuinely consumes
them. Explicit `env` values always participate in the action key.

Targets at the same dependency level run concurrently, bounded by `--jobs`.

## Action key

The BLAKE3 key includes:

- Schema, platform, and architecture
- Command, working directory, explicit environment, and inherited named environment
- Relative path, content digest, length, and executable bit for every input
- Dependency action keys

Outputs are stored as individual BLAKE3-addressed blobs plus a JSON action record.
