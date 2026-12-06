fn main() {
    let protoc = protoc_bin_vendored::protoc_bin_path().expect("bundled protoc is unavailable");
    unsafe {
        std::env::set_var("PROTOC", protoc);
    }
    tonic_build::configure()
        .build_client(true)
        .build_server(true)
        .compile_protos(&["proto/cloudbuild.proto"], &["proto"])
        .expect("failed to compile CloudBuild gRPC service");
}
