//! `taggart-confluence`: serves `producer:confluence` over `taggart-source/3`
//! on stdin and stdout. It mirrors the pages deliveries ask for, and has no
//! derived nodes to refresh.

use taggart_source_sdk::{serve_stdio, Delivery, Handlers, Output, Producer};

struct Confluence;

impl Producer for Confluence {
    fn deliver(delivery: Delivery, config: Option<&[u8]>) -> Result<Output, String> {
        taggart_confluence_producer::deliver(&delivery, config, |v| std::env::var(v).ok())
    }
}

fn main() -> std::io::Result<()> {
    serve_stdio(Handlers::producer::<Confluence>())
}
