# Hermetic builds

Hermetic execution is a build contract, not only a cache optimization. Configure a
target with:

```json
{
  "sandbox": "hermetic",
  "resources": {
    "cpu_weight": 2,
    "memory_budget_mb": 2048,
    "max_peak_memory_mb": 4096
  }
}
```

Or force hermetic mode for every action:

```sh
cloudbuild build --hermetic
```

## Sandbox modes

| Mode | Execution | Policy |
| --- | --- | --- |
| `none` | Normal host process | No filesystem trace |
| `observe` | Normal host process with tracing | Reports violations |
| `hermetic` | Sandboxed process with tracing | Fails on violations |

On macOS, hermetic actions run through `sandbox-exec`. The profile denies network
access and writes outside declared output roots or the temporary directory. On Linux,
CloudBuild uses `bwrap` with a read-only root, process isolation, and writable output
mounts. Windows currently reports hermetic isolation as unavailable instead of
silently claiming it enforced.

The tracer records reads, writes, metadata probes, and directory enumeration across
child processes.

## Automatically observed dependencies

Source and tool inputs are not declared. Workspace and external reads, metadata
probes, absent probes, and directory enumerations become a pathset. On cache lookup,
the engine revalidates that pathset and all file or directory state it represents.
Users opt out only where required with `untracked_paths`, negating `!` globs, or
`untracked_env`.

## Double writes

CloudBuild rejects overlapping output sets during manifest validation. At runtime it
also records every traced output write. If another action writes the same workspace
path, the build fails with both target names. A hermetic action cannot write a
outside the workspace. When `outputs` is omitted, traced writes inside the workspace
are captured automatically. Explicit output roots narrow the writable sandbox for
legacy tools.

Temporary files outside the workspace are allowed for tools that need them, but they
never become cache inputs.

## macOS tracing privileges

macOS `fs_usage` requires root privileges. CloudBuild starts it without elevation,
reports the capability failure, and never bypasses the restriction or silently
pretends tracing was complete. A privileged CI worker or an explicitly elevated
terminal can run `cloudbuild build --hermetic`.
