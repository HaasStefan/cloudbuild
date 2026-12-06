# File tracing

Run a build with:

```sh
cloudbuild build --trace
```

Tracing is also enabled per target with `"trace": true`.

## Backends

| Platform | Backend | Requirement |
| --- | --- | --- |
| Linux | `strace` | Install the `strace` package |
| macOS | `fs_usage` | Root privileges |
| Windows | Provider adapter required | Build normally without `--trace` |

On macOS, elevated tracing may be invoked through an approved terminal elevation
setup. CloudBuild itself never silently requests or escalates privileges.

Each miss creates a JSON report under `.cloudbuild/cache/traces` or the configured
cache directory. The report contains the backend, observed absolute paths, access
kind (`read`, `write`, `metadata`, or `enumerate`), undeclared workspace inputs, and
unauthorized workspace writes. In observe mode these are warnings. In hermetic mode
they fail the action.

File tracing has overhead. Keep normal builds untraced, use tracing while onboarding
a target, then declare the true inputs.
