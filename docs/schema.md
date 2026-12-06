# JSON schema

CloudBuild publishes a draft 2020-12 schema at
[`/cloudbuild.schema.json`](/cloudbuild.schema.json).

Add it to the top of a manifest for editor validation:

```json
{
  "$schema": "https://haasstefan.github.io/cloudbuild/cloudbuild.schema.json",
  "version": 1
}
```

Runtime deserialization is stricter than schema-only validation and reports unknown
fields, invalid dependencies, path traversal, and unsupported versions.
