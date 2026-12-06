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
| Other | Unsupported | Build normally without `--trace` |

On macOS, elevated tracing may be invoked through an approved terminal elevation
setup. CloudBuild itself never silently requests or escalates privileges.

Each miss creates a JSON report under `.cloudbuild/cache/traces` or the configured
cache directory. The report contains the backend, observed absolute paths, and
workspace files that were not declared as inputs. Undeclared observations are
warnings so developers can first audit tool behavior in a repository where generated
and ephemeral files are common.

File tracing has overhead. Keep normal builds untraced, use tracing while onboarding
a target, then declare the true inputs.
