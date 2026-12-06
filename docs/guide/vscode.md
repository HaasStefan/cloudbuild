# VS Code setup

The VS Code integration intentionally delegates to the repository's existing
scripts. CloudBuild owns input discovery, dependency ordering, action caching,
tracing, and remote storage.

A minimal fork configuration compiles extensions and the main source in one target:

```json
{
  "name": "compile",
  "command": { "program": "corepack", "args": ["pnpm", "run", "compile"] },
  "priority": 100,
  "resources": {
    "cpu_weight": 4,
    "memory_budget_mb": 8192,
    "max_peak_memory_mb": 16384
  },
  "untracked_paths": [
    "!.cloudbuild/**",
    "!node_modules/.cache/**",
    "!**/*.log",
    "!**/*.tsbuildinfo"
  ],
  "untracked_outputs": ["!**/*.log", "!**/*.tsbuildinfo"],
  "untracked_env": ["GITHUB_*", "CI", "PWD", "OLDPWD", "SHLVL", "_"],
  "dependencies": [],
  "trace": true,
  "timeout_seconds": 3600
}
```

The first compile observes `node_modules`, package files, source, generated build
configuration, absence probes, and enumerations automatically. Subsequent compiles
revalidate that pathset. Add exclusions only for deliberate volatile state; do not
list the source tree.
