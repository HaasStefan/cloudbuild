#![cfg(unix)]

use std::path::Path;
use std::time::Instant;

use cloudbuild::engine::{BuildEngine, BuildOptions};
use cloudbuild::manifest::BuildManifest;
use tempfile::TempDir;

fn options() -> BuildOptions {
    BuildOptions {
        jobs: 2,
        memory_budget_mb: 0,
        force: false,
        trace: false,
        hermetic: false,
        output_to_stderr: false,
    }
}

async fn write_manifest(root: &Path, cache: serde_json::Value, targets: serde_json::Value) {
    let manifest = serde_json::json!({
        "version": 1,
        "workspace": { "name": "test", "root": "." },
        "cache": cache,
        "targets": targets,
    });
    tokio::fs::write(
        root.join("cloudbuild.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn rebuilds_from_local_cache_and_invalidates_changed_inputs() {
    let workspace = TempDir::new().unwrap();
    tokio::fs::create_dir(workspace.path().join("src"))
        .await
        .unwrap();
    tokio::fs::write(workspace.path().join("src/input.txt"), b"one")
        .await
        .unwrap();
    write_manifest(
        workspace.path(),
        serde_json::json!({"directory": ".cloudbuild/cache"}),
        serde_json::json!([{
            "name": "copy",
            "command": {
                "program": "sh",
                "args": ["-c", "mkdir -p out; cp src/input.txt out/result.txt"]
            },
            "inputs": ["src/input.txt"],
            "outputs": ["out/**"]
        }]),
    )
    .await;
    let manifest = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap();
    let engine = BuildEngine::open(manifest, options()).await.unwrap();

    let first = engine.build(&["copy".to_owned()]).await.unwrap();
    assert_eq!(first.executed, 1);
    tokio::fs::remove_file(workspace.path().join("out/result.txt"))
        .await
        .unwrap();
    tokio::fs::write(workspace.path().join("out/stale.txt"), b"stale")
        .await
        .unwrap();

    let second = engine.build(&["copy".to_owned()]).await.unwrap();
    assert_eq!(second.local_hits, 1);
    assert!(!workspace.path().join("out/stale.txt").exists());
    assert_eq!(
        tokio::fs::read(workspace.path().join("out/result.txt"))
            .await
            .unwrap(),
        b"one"
    );

    tokio::fs::write(workspace.path().join("src/input.txt"), b"two")
        .await
        .unwrap();
    let third = engine.build(&["copy".to_owned()]).await.unwrap();
    assert_eq!(third.executed, 1);
    assert_eq!(third.local_hits, 0);
}

#[tokio::test]
async fn restores_outputs_from_directory_remote_cache() {
    let state = TempDir::new().unwrap();
    let first = state.path().join("first");
    let second = state.path().join("second");
    tokio::fs::create_dir_all(first.join("src")).await.unwrap();
    tokio::fs::create_dir_all(second.join("src")).await.unwrap();
    for workspace in [&first, &second] {
        tokio::fs::write(workspace.join("src/input.txt"), b"shared")
            .await
            .unwrap();
        write_manifest(
            workspace,
            serde_json::json!({
                "directory": ".cloudbuild/cache",
                "remote": {
                    "provider": "directory",
                    "path": state.path().join("remote"),
                    "prefix": "test"
                }
            }),
            serde_json::json!([{
                "name": "copy",
                "command": {
                    "program": "sh",
                    "args": ["-c", "mkdir -p out; cp src/input.txt out/result.txt"]
                },
                "inputs": ["src/input.txt"],
                "outputs": ["out/result.txt"]
            }]),
        )
        .await;
    }
    let first_engine = BuildEngine::open(
        BuildManifest::load(first.join("cloudbuild.json"))
            .await
            .unwrap(),
        options(),
    )
    .await
    .unwrap();
    first_engine.build(&["copy".to_owned()]).await.unwrap();

    let second_engine = BuildEngine::open(
        BuildManifest::load(second.join("cloudbuild.json"))
            .await
            .unwrap(),
        options(),
    )
    .await
    .unwrap();
    let result = second_engine.build(&["copy".to_owned()]).await.unwrap();
    assert_eq!(result.remote_hits, 1);
    assert_eq!(
        tokio::fs::read(second.join("out/result.txt"))
            .await
            .unwrap(),
        b"shared"
    );
}

#[tokio::test]
async fn runs_ready_targets_concurrently() {
    let workspace = TempDir::new().unwrap();
    write_manifest(
        workspace.path(),
        serde_json::json!({"directory": ".cloudbuild/cache"}),
        serde_json::json!([
            {
                "name": "one",
                "command": {"program": "sh", "args": ["-c", "sleep 0.2; echo one > one.txt"]},
                "outputs": ["one.txt"]
            },
            {
                "name": "two",
                "command": {"program": "sh", "args": ["-c", "sleep 0.2; echo two > two.txt"]},
                "outputs": ["two.txt"]
            }
        ]),
    )
    .await;
    let manifest = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap();
    let engine = BuildEngine::open(manifest, options()).await.unwrap();
    let started = Instant::now();
    let summary = engine
        .build(&["one".to_owned(), "two".to_owned()])
        .await
        .unwrap();
    assert_eq!(summary.executed, 2);
    assert!(
        started.elapsed().as_millis() < 390,
        "independent targets did not overlap"
    );
}

#[tokio::test]
async fn resolves_targets_from_custom_resolver() {
    let workspace = TempDir::new().unwrap();
    let resolver = r#"read request
cat <<'JSON'
{"targets":[{"name":"resolved","command":{"program":"echo","args":["ok"]}}]}
JSON
"#;
    tokio::fs::write(workspace.path().join("resolve.sh"), resolver)
        .await
        .unwrap();
    let manifest = serde_json::json!({
        "version": 1,
        "workspace": {"name": "resolver", "root": "."},
        "resolver": {"program": "sh", "args": ["resolve.sh"], "working_directory": "."},
        "targets": [{
            "name": "base",
            "command": {"program": "echo", "args": ["base"]}
        }]
    });
    tokio::fs::write(
        workspace.path().join("cloudbuild.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .await
    .unwrap();
    let loaded = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap();
    assert!(
        loaded
            .manifest
            .targets
            .iter()
            .any(|target| target.name == "resolved")
    );
}

#[tokio::test]
async fn rejects_cycles_and_workspace_escape() {
    let workspace = TempDir::new().unwrap();
    write_manifest(
        workspace.path(),
        serde_json::json!({}),
        serde_json::json!([
            {"name":"a","command":{"program":"echo","args":[]},"dependencies":["b"]},
            {"name":"b","command":{"program":"echo","args":[]},"dependencies":["a"]}
        ]),
    )
    .await;
    let manifest = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap();
    let engine = BuildEngine::open(manifest, options()).await.unwrap();
    assert!(engine.build(&["a".to_owned()]).await.is_err());

    write_manifest(
        workspace.path(),
        serde_json::json!({}),
        serde_json::json!([{
            "name":"escape",
            "command":{"program":"echo","args":[]},
            "inputs":["../secret"]
        }]),
    )
    .await;
    assert!(
        BuildManifest::load(workspace.path().join("cloudbuild.json"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rejects_global_memory_budget_exhaustion() {
    let workspace = TempDir::new().unwrap();
    write_manifest(
        workspace.path(),
        serde_json::json!({}),
        serde_json::json!([{
            "name": "memory",
            "command": {"program": "echo", "args": ["ok"]},
            "resources": {"memory_budget_mb": 8}
        }]),
    )
    .await;
    let manifest = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap();
    let mut build_options = options();
    build_options.memory_budget_mb = 4;
    let engine = BuildEngine::open(manifest, build_options).await.unwrap();
    let error = engine.build(&["memory".to_owned()]).await.unwrap_err();
    assert!(format!("{error:#}").contains("global memory budget"));
}

#[tokio::test]
async fn enforces_action_peak_memory_limit() {
    let workspace = TempDir::new().unwrap();
    write_manifest(
        workspace.path(),
        serde_json::json!({}),
        serde_json::json!([{
            "name": "memory",
            "command": {
                "program": "python3",
                "args": [
                    "-c",
                    "import time; value = bytearray(128 * 1024 * 1024); time.sleep(2)"
                ]
            },
            "resources": {"max_peak_memory_mb": 32}
        }]),
    )
    .await;
    let manifest = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap();
    let engine = BuildEngine::open(manifest, options()).await.unwrap();
    let error = engine.build(&["memory".to_owned()]).await.unwrap_err();
    assert!(format!("{error:#}").contains("max peak memory"));
}

#[tokio::test]
async fn rejects_double_write_output_sets() {
    let workspace = TempDir::new().unwrap();
    write_manifest(
        workspace.path(),
        serde_json::json!({}),
        serde_json::json!([
            {
                "name": "one",
                "command": {"program": "echo", "args": ["one"]},
                "outputs": ["out/**"]
            },
            {
                "name": "two",
                "command": {"program": "echo", "args": ["two"]},
                "outputs": ["out/shared.txt"]
            }
        ]),
    )
    .await;
    let error = BuildManifest::load(workspace.path().join("cloudbuild.json"))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("overlapping output patterns"));
}
