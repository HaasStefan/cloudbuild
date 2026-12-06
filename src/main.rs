use cloudbuild::cli;

#[tokio::main]
async fn main() {
    if let Err(error) = cli::run().await {
        eprintln!("cloudbuild: {error:#}");
        std::process::exit(1);
    }
}
