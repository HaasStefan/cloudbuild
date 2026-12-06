# Custom resolvers

CloudBuild has one resolver boundary. Configure it with a command that reads a request
from standard input and emits a `ResolverOutput` object on standard output:

```json
{
  "resolver": {
    "program": "node",
    "args": ["tools/cloudbuild-resolver.mjs"],
    "working_directory": ".",
    "env": { "NODE_ENV": "production" }
  }
}
```

Request:

```json
{
  "schema": 1,
  "workspace": "workspace-name",
  "root": "/absolute/workspace",
  "manifest": "/absolute/workspace/cloudbuild.json"
}
```

Response:

```json
{
  "targets": [
    {
      "name": "generated",
      "command": { "program": "tool", "args": ["build"] },
      "inputs": ["tool.json"],
      "outputs": ["generated/**"],
      "dependencies": []
    }
  ]
}
```

Resolver output is merged with `targets` from the manifest, then validated as one
graph. A resolver can be written in TypeScript, JavaScript, Python, Rust, or another
language, but it remains an explicit process boundary rather than executable
manifest configuration.

Run `cloudbuild resolve --format json` to inspect the final graph.
