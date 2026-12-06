---
layout: home
hero:
  name: CloudBuild
  text: A fast build engine written in Rust
  tagline: Deterministic actions, flexible object storage, and file tracing from Linux to macOS.
  image:
    src: /cloudbuild-logo.png
    alt: CloudBuild cloud and connected build nodes logo
  actions:
    - theme: brand
      text: Get started
      link: /guide/quick-start
    - theme: alt
      text: Architecture
      link: /architecture
features:
  - title: Parallel and incremental
    details: CloudBuild schedules independent actions concurrently and keys them with BLAKE3 input digests.
  - title: Cache anywhere
    details: Keep blobs locally or use S3, Azure Blob Storage, a mounted directory, or a custom command provider.
  - title: File tracing
    details: Kernel-observe reads, probes, enumerations, and writes, then turn them into validated cache pathsets.
  - title: Hermetic and resource aware
    details: Enforce sandbox boundaries, reject competing writes, and budget CPU, priority, reserved memory, and peak memory per action.
---
