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
  "inputs": [
    "package.json",
    "pnpm-lock.yaml",
    "src/**/*.ts",
    "src/**/*.json",
    "build/**/*.ts",
    "extensions/**/package.json",
    "extensions/**/src/**/*.ts"
  ],
  "outputs": ["out/**", "out-vscode/**", "extensions/**/out/**"],
  "dependencies": [],
  "timeout_seconds": 3600
}
```

Use `--trace` once after onboarding. Then compare undeclared files in the report
with package-specific generated inputs and update globs. Avoid declaring `node_modules`
unless the package manager graph itself is a build input, because hashing the entire
dependency tree overwhelms the scheduler and prevents useful cache reuse.
