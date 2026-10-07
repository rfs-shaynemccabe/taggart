//! `taggart-inference`: serves `producer:inference` over `taggart-source/2`
//! on stdin and stdout. It refreshes what became stale and ignores
//! deliveries.

use taggart_source_sdk::{serve_stdio, Delivery, Handlers, Output, Producer, RefreshContract};

struct Inference;

impl Producer for Inference {
    fn deliver(_: Delivery, _: Option<&[u8]>) -> Result<Output, String> {
        Ok(Output::default())
    }

    fn stale(contract: RefreshContract, config: Option<&[u8]>) -> Result<Output, String> {
        taggart_inference_producer::refresh(&contract, config, |v| std::env::var(v).ok())
    }
}

fn main() -> std::io::Result<()> {
    serve_stdio(Handlers::producer::<Inference>())
}
