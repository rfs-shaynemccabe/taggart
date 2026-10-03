//! `taggart-mcp`: an MCP server on stdio for one store, over its daemon.
//! stdout carries only JSON-RPC; everything else goes to stderr.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use taggart_mcp::{Daemon, Server};
use taggart_wire::Class;

const USAGE: &str = "usage: taggart-mcp --store FILE [--principal P] [--tier read|write|govern] [-- TAGGARTD_FLAGS...]
  --principal  who this session's calls are made as (default agent:cursor)
  --tier       the most it may do (default write)
  -- ...       flags for taggartd, when taggart-mcp starts it";

struct Args {
    store: PathBuf,
    principal: String,
    tier: Class,
    flags: Vec<OsString>,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Args, String> {
    let mut store = None;
    let mut principal = "agent:cursor".to_string();
    let mut tier = Class::Write;
    let mut flags = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.to_str() {
            Some("--store") => store = Some(PathBuf::from(value("--store")?)),
            Some("--principal") => principal = value("--principal")?.into_string().map_err(|_| "--principal is not UTF-8")?,
            Some("--tier") => {
                tier = match value("--tier")?.to_str() {
                    Some("read") => Class::Read,
                    Some("write") => Class::Write,
                    Some("govern") => Class::Govern,
                    Some(t @ ("operator" | "test")) => {
                        return Err(format!("the {t} tier is not offered over MCP: the store's operator works from the taggart REPL"))
                    }
                    _ => return Err("--tier is read, write or govern".into()),
                }
            }
            Some("--") => {
                flags.extend(args);
                break;
            }
            Some("-h" | "--help") => return Err(String::new()),
            _ => return Err(format!("unexpected argument {}", arg.to_string_lossy())),
        }
    }
    let store = store.ok_or("--store is required")?;
    let store = if store.is_absolute() {
        store
    } else {
        std::env::current_dir().map_err(|e| e.to_string())?.join(store)
    };
    Ok(Args { store, principal, tier, flags })
}

fn main() -> ExitCode {
    let args = match parse(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("taggart-mcp: {e}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let daemon = match Daemon::new(args.store, &args.principal, args.tier, args.flags) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("taggart-mcp: {e}");
            return ExitCode::FAILURE;
        }
    };
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    match Server::new(daemon).run(stdin, stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taggart-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}
