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

Declare command, dependency order, and observation opt-outs:

```json
{
  "version": 1,
  "workspace": { "name": "web", "root": "." },
  "targets": [
    {
      "name": "bundle",
      "command": { "program": "pnpm", "args": ["build"] },
      "untracked_paths": ["!.cloudbuild/**", "!node_modules/.cache/**"],
      "untracked_outputs": ["!**/*.log"],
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

Do not list ordinary source inputs. The first execution traces all reads, probes, and
directory enumerations. A later build finds prior pathsets under the command's weak
fingerprint, revalidates each observation, and computes the strong cache fingerprint.
