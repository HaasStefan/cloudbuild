# File tracing

Run a build with:

```sh
cloudbuild build --trace
```

Tracing is enabled by default for cacheable targets. `"trace": false` is an explicit
unsafe opt-out for tools that cannot be observed and should not be used for
correctness-sensitive caching.

## Backends

| Platform | Backend | Requirement |
| --- | --- | --- |
| Linux | `bpftrace` | CAP_BPF or root |
| macOS | `fs_usage` | Root privileges |
| Windows | Provider adapter required | Build normally without `--trace` |

On macOS, elevated tracing may be invoked through an approved terminal elevation
setup. CloudBuild itself never silently requests or escalates privileges.

Linux accepts `CLOUDBUILD_ALLOW_PTRACE=1` only as an explicit legacy fallback. Normal
builds do not silently downgrade from kernel eBPF tracing to ptrace.

Each miss creates a JSON report under `.cloudbuild/cache/traces` or the configured
cache directory. The report contains the backend, observed absolute paths, access
kind (`read`, `write`, `metadata`, or `enumerate`), and process-tree association.
Reads are converted into pathset assertions for file content, existence, or directory
membership; writes identify automatically captured outputs.

Tracing overhead is correctness cost, not an onboarding-only mode. Use
`untracked_paths` and `untracked_outputs` for deliberate opt-outs instead of disabling
the tracer.
