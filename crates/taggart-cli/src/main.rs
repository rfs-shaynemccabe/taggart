//! `taggart [--owner PRINCIPAL] [--no-genesis] [--root DIR] [--registry URL] [--embed] [--refresh-concurrency N] [--prebuilt] [--store FILE [--no-daemon] [--upgrade-kernel]] [--batch] [SCRIPT...]`
//!
//! A REPL over a store. Without `--store`, the store is SQLite in memory,
//! booted in this process. With `--store FILE`, the REPL is a client of the
//! store's daemon, `taggartd`, which it starts if none is running (with the
//! boot flags it was given) and which keeps running for other clients;
//! `--no-daemon` opens the file in this process instead. A new file is
//! created and gets genesis; an existing one is reopened where it was left.
//! Either way the REPL speaks `taggart/1` (`taggart-wire`) to the store.
//! It runs each script in order, then reads commands interactively unless
//! `--batch` is given.
//! Laws are vendored from the registry (the workspace's `target/registry`
//! unless `--registry` names another) into `target/source-cache`, and
//! `file://` specifiers resolve against `--root` (the current directory).
//! Nothing else is kept on disk but the store file and the line history;
//! `:transcript FILE` saves a session as a script that rebuilds it. `--embed` (in a build with
//! the `embed` feature) embeds with bge-small, for recipes' embedding checks
//! and early cutoff. `--refresh-concurrency N` lets each producer run N
//! refreshes at once, each in a process of its own (default 4).
//! `--prebuilt` builds nothing and boots on what an earlier build left
//! under `target/`, as the script tests do.

mod command;
mod input;
mod render;
mod session;

use std::path::PathBuf;
use std::process::ExitCode;

use rustyline::error::ReadlineError;
use rustyline::DefaultEditor;

use session::Session;
use taggart_daemon::Options;

const USAGE: &str = "usage: taggart [--owner PRINCIPAL] [--no-genesis] [--root DIR] [--registry URL] [--embed] \
     [--refresh-concurrency N] [--prebuilt] [--store FILE [--no-daemon] [--upgrade-kernel]] [--batch] [SCRIPT...]";

struct Args {
    options: Options,
    batch: bool,
    in_process: bool,
    scripts: Vec<PathBuf>,
}

fn args() -> Result<Args, String> {
    let base = Session::base_dir();
    let mut a = Args { options: Options::new(base.clone()), batch: false, in_process: false, scripts: Vec::new() };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if a.options.take_flag(&arg, &mut it, &base).map_err(|e| format!("{e}\n{USAGE}"))? {
            continue;
        }
        match arg.as_str() {
            "--batch" => a.batch = true,
            "--no-daemon" => a.in_process = true,
            "-h" | "--help" => return Err(USAGE.into()),
            s if s.starts_with("--") => return Err(format!("unknown flag {s}\n{USAGE}")),
            s => a.scripts.push(PathBuf::from(s)),
        }
    }
    if a.in_process && a.options.store.is_none() {
        return Err(format!("--no-daemon goes with --store\n{USAGE}"));
    }
    Ok(a)
}

fn main() -> ExitCode {
    let args = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let batch = args.batch;
    let notice = |what: &str| {
        if !batch {
            eprintln!("taggart: {what}");
        }
    };
    let mut session = match Session::boot(args.options, args.in_process, &notice) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("taggart: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut failed = 0;
    for script in &args.scripts {
        let (out, f) = session.script(script);
        print!("{out}");
        failed += f;
        if session.quit {
            break;
        }
    }
    if args.batch || session.quit {
        return if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    interactive(&mut session);
    ExitCode::SUCCESS
}

fn interactive(session: &mut Session) {
    let mut rl = match DefaultEditor::new() {
        Ok(rl) => rl,
        Err(e) => {
            eprintln!("taggart: no line editor: {e}");
            return;
        }
    };
    let history = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".taggart_history"));
    if let Some(h) = &history {
        let _ = rl.load_history(h);
    }
    println!("{} is up. :help lists commands.", session.kernel());
    let base = Session::base_dir();
    let mut buffer = String::new();
    loop {
        let prompt = if buffer.is_empty() { session.prompt() } else { ".. ".to_string() };
        match rl.readline(&prompt) {
            Ok(line) => {
                buffer.push_str(&line);
                buffer.push('\n');
                if input::needs_more(&buffer) {
                    continue;
                }
                let text = std::mem::take(&mut buffer);
                if !text.trim().is_empty() {
                    let _ = rl.add_history_entry(text.trim_end());
                }
                match input::split(&text) {
                    Ok(blocks) => {
                        for b in blocks {
                            match session.run(&b, &base) {
                                Ok(out) => print!("{out}"),
                                Err(e) => println!("error: {e}"),
                            }
                        }
                    }
                    Err(e) => println!("error: {e}"),
                }
                if session.quit {
                    break;
                }
            }
            Err(ReadlineError::Interrupted) => buffer.clear(),
            Err(ReadlineError::Eof) => break,
            Err(e) => {
                eprintln!("taggart: {e}");
                break;
            }
        }
    }
    if let Some(h) = &history {
        let _ = rl.save_history(h);
    }
}
