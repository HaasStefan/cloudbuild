# Remote cache

CloudBuild always has a local action index and blob store. Remote cache writes are
content-addressed and deduplicate identical outputs.

## Automatic validation

Lookup uses two phases:

1. Hash command, environment policy, exclusions, and dependency identities into a weak
   fingerprint.
2. Fetch prior pathsets under that weak key.
3. Revalidate file contents, absent/existing probes, and directory membership for each
   pathset.
4. Use the resulting strong fingerprint to fetch the action record and output blobs.

Changing a dynamically read header, adding a file to an enumerated directory, or
creating a previously absent config file changes the strong fingerprint without any
manifest edit. Returning to a prior filesystem state can reuse that prior record.

## Amazon S3

```json
{
  "cache": {
    "remote": {
      "provider": "s3",
      "bucket": "engineering-build-cache",
      "prefix": "cloudbuild",
      "region": "eu-central-1"
    }
  }
}
```

Credentials use the normal AWS environment and workload identity chain. Custom S3
endpoints such as MinIO can set `endpoint` and `allow_http`.

## Azure Blob Storage

```json
{
  "cache": {
    "remote": {
      "provider": "azure",
      "account": "engineeringcache",
      "container": "cloudbuild",
      "prefix": "main",
      "endpoint": null,
      "allow_http": false
    }
  }
}
```

CloudBuild uses the Azure environment credential chain, access key, bearer token,
or service principal when configured by the runtime environment.

## Directory

This is useful for mounted network storage and deterministic local testing:

```json
{
  "cache": {
    "remote": {
      "provider": "directory",
      "path": "../shared-cache",
      "prefix": "project"
    }
  }
}
```

## Any other provider

The command provider accepts `get <key>` and `put <key>`. `get` writes object bytes
to standard output and exits `44` for a miss. `put` reads bytes from standard input.
Its arguments are prepended to `get` or `put`, so credentials and provider logic can
stay outside the manifest.

```json
{
  "cache": {
    "remote": {
      "provider": "command",
      "program": "build-cache-adapter",
      "args": ["--account", "internal"],
      "prefix": "cloudbuild"
    }
  }
}
```

## Safety

The local cache validates blob digests during restoration. Remote action records are
only accepted after referenced blobs have been restored and verified. Credentials
should come from the environment or workload identity, not checked-in JSON.
