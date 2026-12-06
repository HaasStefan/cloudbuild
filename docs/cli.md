# CLI

## `build`

```sh
cloudbuild build [TARGET...] --manifest cloudbuild.json --jobs 8 --trace --force
```

Use `--format json` for machine-readable timing and cache results.

## `graph`

Prints dependency levels in execution order without running commands.

## `resolve`

Runs the configured custom resolver and prints the merged, validated manifest.

## `doctor`

Validates the manifest and reports platform tracing availability.

## `cache`

```sh
cloudbuild cache stats
cloudbuild cache clear
```

## `init`

Creates a starter `cloudbuild.json` and refuses to overwrite an existing file.
