//! `taggartd --store FILE [boot flags] [--idle-timeout SECS]`: the store's
//! daemon (`taggart_daemon::run`), built beside `taggart` so the REPL can
//! start it.

fn main() -> std::process::ExitCode {
    taggart_daemon::run()
}
