# Quick start

Build CloudBuild:

```sh
cargo build --release
cargo install --path .
```

Create a manifest:

```sh
cloudbuild init
```

Declare source globs, output globs, dependencies, and a command:

```json
{
  "version": 1,
  "workspace": { "name": "web", "root": "." },
  "targets": [
    {
      "name": "bundle",
      "command": { "program": "pnpm", "args": ["build"] },
      "inputs": ["src/**/*.ts", "package.json", "pnpm-lock.yaml"],
      "outputs": ["dist/**"],
      "dependencies": []
    }
  ]
}
```

Run and inspect the build:

```sh
cloudbuild build
cloudbuild graph
cloudbuild cache stats
```

The second build restores `dist` from the content-addressed cache without rerunning
the command when inputs, environment, command, and dependencies are unchanged.
