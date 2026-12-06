# Manifest

`cloudbuild.json` is the only built-in definition format. JSON was chosen over
TypeScript to keep evaluation deterministic and avoid hidden code execution in the
build daemon. A resolver can generate the JSON target list using any language.

Source inputs are not declared. A cacheable target is traced by default, and runtime
file and environment observations become its dynamic dependency set.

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
  "untracked_paths": ["!.cloudbuild/**", "!target/diagnostics/**"],
  "untracked_outputs": ["!target/diagnostics/**"],
  "dependencies": ["generate"],
  "working_directory": ".",
  "env": { "RUSTFLAGS": "" },
  "untracked_env": ["CI", "GITHUB_*"],
  "cacheable": true,
  "trace": true,
  "timeout_seconds": 1200,
  "slow_threshold_ms": 5000
}
```

See [resources and priority](./resources) and [hermetic builds](./hermetic) for
policy details.

`outputs` is optional. When omitted, traced workspace writes are captured
automatically. Explicit output roots are a compatibility/performance hint, not a
requirement to enumerate every generated file.

The process inherits its environment. `untracked_env` opts volatile values out of the
weak fingerprint, while explicit `env` values override inherited values.

Targets at the same dependency level run concurrently, bounded by `--jobs`.

Positive `inputs` are rejected for traced targets. `inputs` entries beginning with
`!` remain accepted as legacy opt-out syntax. Prefer `untracked_paths`.

## Two-phase fingerprint

The weak BLAKE3 fingerprint includes:

- Schema, platform, and architecture
- Command, working directory, inherited environment after exclusions, and explicit
  environment overrides
- Output scopes and observation exclusions
- Dependency action keys

That weak key maps to prior pathsets. Each pathset is revalidated against current file
contents, probes, and directory membership to produce a strong fingerprint. Outputs
are stored as individual BLAKE3-addressed blobs plus a JSON action record.
