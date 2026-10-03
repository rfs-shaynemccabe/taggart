fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "--version") {
        println!("taggart-ls {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let (connection, io) = lsp_server::Connection::stdio();
    taggart_ls::serve(connection)?;
    io.join()?;
    Ok(())
}
