# Architecture

```text
cloudbuild.json
      |
      v
Manifest validation -> optional custom resolver -> target DAG
                                                     |
                                                     v
                                              parallel scheduler
                                                     |
                                      +--------------+--------------+
                                      v                             v
                         weak pathset lookup               process runner
                                      |                             |
                         local/remote candidates        priority/resource policy
                                      |              sandbox + kernel tracer
                    strong fingerprint revalidation                 |
                                      |               typed observation set
                                      +--------- automatic output capture <+
                                                     |
                                                     v
                                      action record + BLAKE3 blobs
```

The engine is a library plus a thin CLI. The scheduler only begins a target when all
dependency action keys exist. Lookup first selects historical pathsets by weak
fingerprint, then hashes the current contents, probes, and directory membership for
each pathset. Only a matching strong record can materialize outputs.

Remote storage uses a provider-neutral adapter. S3 and Azure are built on the Rust
`object_store` crate, directory storage uses the same interface, and command storage
supports private systems without requiring a new engine release.

Linux uses eBPF syscall tracepoints and filters events to the launched process tree.
An explicit environment flag enables the legacy ptrace backend. macOS samples kernel
filesystem activity through `fs_usage`. Each report classifies reads, writes,
metadata probes, and directory enumeration. Observed inputs automatically become
strong-fingerprint assertions.

Distributed mode adds a gRPC control plane. Workers expose live capacity and execute
complete target closures from identical checkouts. The orchestrator queries capacity
for each scheduling wave and also submits work to itself.
