use taggart_source_sdk::{serve_stdio, Handlers};
use taggart_test_sources::BatchText;

fn main() -> std::io::Result<()> {
    serve_stdio(Handlers::extractor::<BatchText>())
}
