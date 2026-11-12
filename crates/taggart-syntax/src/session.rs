//! REPL scripts (`.tgr`): splitting input into blocks, and the commands.
//!
//! A block is one command or one piece of claim text. An unindented line
//! starts a block and the indented lines under it belong to it, so a claim
//! header and its entries are one write. `:{` ... `:}` takes lines verbatim:
//! right after a command that takes content (`:commit`, `:observe`) they are
//! its content, and anywhere else they are one block of claim text. Blank
//! lines end a block; unindented `;` lines are comments.
//!
//! The REPL and the language server both read scripts through this module,
//! so they agree on what a script says.

use taggart_model::Modality;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The 1-based line the block starts on.
    pub line: usize,
    pub head: String,
    pub body: Vec<String>,
    /// The 1-based line of the head, then of each body line.
    pub lines: Vec<usize>,
    /// Whether the body was given between `:{` and `:}`.
    pub braced: bool,
}

impl Block {
    pub fn text(&self) -> String {
        let mut out = self.head.clone();
        for l in &self.body {
            out.push('\n');
            out.push_str(l);
        }
        out
    }

    pub fn takes_content(&self) -> bool {
        takes_content(&self.head)
    }

    /// Whether the block is a command rather than claim text.
    pub fn is_command(&self) -> bool {
        self.head.trim_start().starts_with(':')
    }
}

/// Whether a command line takes a content block.
pub fn takes_content(head: &str) -> bool {
    matches!(head.split_whitespace().next(), Some(":commit" | ":observe" | ":refresh"))
}

fn indented(line: &str) -> bool {
    line.starts_with(' ') || line.starts_with('\t')
}

/// A problem splitting a script, at a 1-based line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitError {
    pub line: usize,
    pub message: String,
}

pub fn split(text: &str) -> Result<Vec<Block>, String> {
    let (blocks, errors) = scan(text);
    match errors.into_iter().next() {
        Some(e) => Err(format!("line {}: {}", e.line, e.message)),
        None => Ok(blocks),
    }
}

/// [`split`], carrying on past each problem: every block that splits, and
/// every problem.
pub fn scan(text: &str) -> (Vec<Block>, Vec<SplitError>) {
    let mut blocks: Vec<Block> = Vec::new();
    let mut errors = Vec::new();
    // Whether indented lines still continue the last block.
    let mut open = false;
    let mut raw: Option<(usize, Vec<(usize, String)>)> = None;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        let trimmed = line.trim();
        if let Some((start, lines)) = &mut raw {
            if trimmed != ":}" {
                lines.push((n, line.to_string()));
                continue;
            }
            let (start, lines) = (*start, std::mem::take(lines));
            raw = None;
            match blocks.last_mut() {
                Some(b) if open && b.takes_content() && b.body.is_empty() => {
                    b.lines.extend(lines.iter().map(|(n, _)| *n));
                    b.body = lines.into_iter().map(|(_, l)| l).collect();
                    b.braced = true;
                }
                _ => {
                    let mut lines = lines.into_iter().skip_while(|(_, l)| l.trim().is_empty());
                    if let Some((head_line, head)) = lines.next() {
                        let (numbers, body): (Vec<usize>, Vec<String>) = lines.unzip();
                        let mut all = vec![head_line];
                        all.extend(numbers);
                        blocks.push(Block { line: start + 1, head, body, lines: all, braced: true });
                    }
                }
            }
            open = false;
            continue;
        }
        if trimmed.is_empty() || (!indented(line) && trimmed.starts_with(';')) {
            open = false;
            continue;
        }
        if trimmed == ":{" {
            raw = Some((n, Vec::new()));
            continue;
        }
        if trimmed == ":}" {
            errors.push(SplitError { line: n, message: "`:}` without `:{`".into() });
            continue;
        }
        if indented(line) {
            match blocks.last_mut() {
                Some(b) if open => {
                    b.body.push(line.trim_end().to_string());
                    b.lines.push(n);
                }
                _ => errors.push(SplitError { line: n, message: "an indented line with no header above it".into() }),
            }
            continue;
        }
        blocks.push(Block { line: n, head: line.trim_end().to_string(), body: Vec::new(), lines: vec![n], braced: false });
        open = true;
    }
    if let Some((start, _)) = raw {
        errors.push(SplitError { line: start, message: "`:{` is never closed".into() });
    }
    (blocks, errors)
}

/// Whether interactive input so far is unfinished: inside `:{`, or a
/// command that takes content whose content has not ended with `:}` or a
/// blank line.
pub fn needs_more(buffer: &str) -> bool {
    let mut depth = false;
    for l in buffer.lines() {
        match l.trim() {
            ":{" if !depth => depth = true,
            ":}" if depth => depth = false,
            _ => {}
        }
    }
    if depth {
        return true;
    }
    let last = buffer.lines().last().unwrap_or("");
    if last.trim() == ":}" || last.trim().is_empty() {
        return false;
    }
    match split(buffer).ok().and_then(|b| b.last().cloned()) {
        Some(b) => b.takes_content(),
        None => false,
    }
}

/// Lines with their common leading indentation removed.
pub fn dedent(lines: &[String]) -> String {
    let margin =
        lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let body: Vec<&str> = lines.iter().map(|l| if l.len() >= margin { &l[margin..] } else { l.trim_start() }).collect();
    body.join("\n")
}

// ---------------------------------------------------------------- commands

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewArg {
    Head,
    Branch(String),
    /// A log sequence number, or a name given to one with `:mark`.
    AsOf(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Quit,
    As(String),
    Source(String),
    Transcript(String),
    Reset,
    Daemon,
    Shutdown,
    Write(String),
    Retract(String),
    Install { label: String, file: String },
    Genesis(String),
    Find { subject: String, relation: String, object: String },
    Get { subject: String, modality: Modality, relation: String, object: String },
    About(String),
    Why(String),
    Query(String),
    Rules,
    Laws,
    Warnings,
    Held,
    Blocked,
    Review(String),
    Closure,
    Taint(String),
    Degraded,
    Calls,
    View(ViewArg),
    Mark(String),
    Commit { node: String, content: String },
    Snapshot { node: String, dir: String },
    Extract { extractor: String, node: String },
    Emit { extractor: String, node: String },
    Observe { node: String, content: String },
    Extractor(String),
    Sources,
    /// `:root`, or `:root proof LABEL`.
    Root(Option<String>),
    Resolve { package: String, export: String, range: String },
    Ref { name: String, heads: Vec<(String, String)> },
    Log(Option<usize>),
    Retain,
    Replay,
    Tick(u64),
    Jobs,
    Settle { session: String, scope: String },
    Attach { producer: String, fingerprint: String, template: Option<String> },
    Detach(String),
    Deliveries(String),
    Fresh(String),
    Stale,
    Refresh { node: String, basis: String, content: String },
    Search { k: Option<usize>, types: Vec<String>, text: String },
    Reindex,
    Ops,
    Op(u64),
    Pause(u64),
    Resume(u64),
    Cancel(u64),
    /// An operation's command with a trailing `&`: started, not waited on.
    Background(Box<Command>),
}

/// Every command, its usage, and what it does, for `:help`.
pub const HELP: &[(&str, &str)] = &[
    ("CLAIM TEXT", "write claims as the current source (a header and its indented lines are one write)"),
    (":{ ... :}", "a multi-line block: claim text, or the content of :commit and :observe"),
    (":help", "this list"),
    (":quit", "leave"),
    (":as SOURCE", "write as SOURCE from now on"),
    (":source FILE", "run a script"),
    (":transcript FILE", "save the inputs that succeeded since boot or :reset, as a script"),
    (":reset", "start again from a fresh store"),
    (":daemon", "the store's daemon: its version, store, kernel, law root, head, and how it was booted"),
    (":shutdown", "stop the store's daemon, and leave"),
    (":retract REF", "retract a claim as the current source"),
    (":install LABEL FILE", "install a kernel file, stamping {{package}} pins"),
    (":genesis PRINCIPAL", "write PRINCIPAL MUST OWNS store (after --no-genesis)"),
    (":find S R O", "visible claims on a triple, through law/belief and law/projection"),
    (":get S MOD R O", "the visible claim on a triple at a modality (observed, LIKELY, MUST, ...)"),
    (":about NODE", "live claims with NODE as subject or object"),
    (":why REF", "a claim's supports, verdicts, explanation, and the laws that admitted it"),
    (":? PATTERN", "a rule body, matched the way rules match (live, not negated, not #suggested; head only)"),
    (":rules", "active rules"),
    (":laws", "declared laws and whether they resolved"),
    (":warnings", "declaration and health warnings"),
    (":held", "held writes"),
    (":blocked", "writes waiting on an unresolved law"),
    (":review QUEUE", "held writes in a review queue"),
    (":closure", "what law/closure flagged at bootstrap"),
    (":taint SOURCE[@sha256:FP]", "the live claims a source (or one artifact of it) asserts, and everything resting on them"),
    (":degraded", "nodes only their pins keep alive"),
    (":calls", "generic call heads that fired"),
    (":view head | branch NAME | as-of SEQ", "the view :find, :get, :about and :why read in"),
    (":mark NAME", "name the current log position, for :view as-of NAME"),
    (":commit NODE", "record the next revision (r1, r2, ...) with the content block that follows"),
    (":snapshot NODE DIR", "record the next revision of NODE as DIR's source tree: its canonical pack, which extractor:lsp reads"),
    (":extract EXTRACTOR NODE", "run EXTRACTOR's pinned artifact over NODE's head revision and commit what it reports"),
    (":emit EXTRACTOR NODE", "a stand-in: read NODE's head content as claim text and commit it as EXTRACTOR, attesting its pinned fingerprint"),
    (":observe NODE", ":commit, then :extract with the default extractor"),
    (":extractor NAME", "set the default extractor (extractor:text)"),
    (":sources", "declared extractors and producers: the pin, the verified fingerprint or why it is disabled, and whether it runs"),
    (":root [proof LABEL]", "the law root: its hash, leaves and chain length; or one law's inclusion proof"),
    (":resolve PKG#EXPORT RANGE", "the exact pin for the highest registry version in RANGE (that every dependent still accepts)"),
    (":ref NAME NODE@REV...", "move a branch ref"),
    (":log [N]", "the last N log records (20)"),
    (":retain", "sweep revision content: what was kept and evicted"),
    (":replay", "rebuild the store from its log and check it matches"),
    (":tick N", "advance the job clock"),
    (":jobs", "run due jobs: producer deliveries and their proposals"),
    (":settle SESSION SCOPE", "write SESSION SETTLED SCOPE at the scope's head"),
    (":attach PRODUCER HEX [=> TEMPLATE]", "attach an echoing producer as the artifact HEX; TEMPLATE claims use {subject} {relation} {object} {source} {seq}"),
    (":detach PRODUCER", "detach a producer"),
    (":deliveries PRODUCER", "pending deliveries"),
    (":fresh NODE", "a derived node's freshness, and the refresh contract the current source is offered"),
    (":stale", "derived nodes that are stale or missing, and whether a refresh is offered"),
    (":refresh NODE BASIS", "refresh NODE at BASIS (- for the one it advertises) as the current source, with the content block that follows"),
    (":search [K] [@TYPE ...] TEXT", "the K (10) nodes whose indexed text (kernel/search) is nearest TEXT, each with its best chunk; only nodes of the @TYPEs, when given"),
    (":reindex", "embed every node of an indexed type again from its head (kernel/search); needs --embed"),
    ("COMMAND &", ":extract, :jobs, :retain, :replay and :reindex are operations: with a trailing &, start one and go on without waiting"),
    (":ops", "operations: running, paused, and those that finished lately"),
    (":op ID", "an operation: its status, progress, and its answer once it finished"),
    (":pause ID", "pause an operation; an extractor kept waiting too long is stopped, and :resume continues from its last batch"),
    (":resume ID", "resume a paused operation"),
    (":cancel ID", "cancel an operation; what its finished batches committed stays"),
];

/// A command's usage and what it does, by its name (`:find`); `:q` is `:quit`.
pub fn help(name: &str) -> Option<(&'static str, &'static str)> {
    let name = if name == ":q" { ":quit" } else { name };
    HELP.iter().find(|(u, _)| u.split_whitespace().next() == Some(name)).copied()
}

/// The command names, `:help` through `:refresh`.
pub fn command_names() -> impl Iterator<Item = &'static str> {
    HELP.iter().filter_map(|(u, _)| u.split_whitespace().next()).filter(|w| w.starts_with(':') && *w != ":{")
}

fn usage(word: &str) -> String {
    let usage = help(word).map(|(u, _)| u).unwrap_or(word);
    format!("usage: {usage}")
}

/// Splits on whitespace, keeping `"..."` and `` `...` `` literals whole.
pub fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in text.chars() {
        match quote {
            Some(q) => {
                cur.push(ch);
                if ch == q {
                    quote = None;
                }
            }
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => {
                if ch == '"' || ch == '`' {
                    quote = Some(ch);
                }
                cur.push(ch);
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn modality(word: &str) -> Result<Modality, String> {
    match word {
        "-" => Ok(Modality::Observed),
        w => Modality::from_name(w)
            .or_else(|| Modality::from_keyword(w))
            .ok_or_else(|| format!("`{w}` is not a modality: observed, LIKELY, MUST, SHOULD, MAY, SHOULD-NOT, MUST-NOT")),
    }
}

pub fn parse(block: &Block) -> Result<Command, String> {
    let head = block.head.trim();
    let Some(rest) = head.strip_prefix(':') else {
        return Ok(Command::Write(block.text()));
    };
    let (word, args_text) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    let word = format!(":{word}");
    if word == ":?" {
        let mut pattern = args_text.to_string();
        for l in &block.body {
            pattern.push(' ');
            pattern.push_str(l.trim());
        }
        return match pattern.trim() {
            "" => Err(usage(":?")),
            p => Ok(Command::Query(p.to_string())),
        };
    }
    if !block.body.is_empty() && !block.takes_content() {
        return Err(format!("{word} takes no content block"));
    }
    let mut args = words(args_text);
    if args.last().is_some_and(|w| w == "&") {
        args.pop();
        let rest = args.join(" ");
        let inner = parse(&Block { head: format!("{word} {rest}"), ..block.clone() })?;
        return match inner {
            Command::Extract { .. } | Command::Jobs | Command::Retain | Command::Replay | Command::Reindex => Ok(Command::Background(Box::new(inner))),
            _ => Err(format!("{word} is not an operation; only :extract, :jobs, :retain, :replay and :reindex run in the background")),
        };
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let bad = || Err(usage(&word));
    let content = || dedent(&block.body);
    let cmd = match (word.as_str(), a.as_slice()) {
        (":help", []) => Command::Help,
        (":quit" | ":q", []) => Command::Quit,
        (":as", [s]) => Command::As(s.to_string()),
        (":source", [f]) => Command::Source(f.to_string()),
        (":transcript", [f]) => Command::Transcript(f.to_string()),
        (":reset", []) => Command::Reset,
        (":daemon", []) => Command::Daemon,
        (":shutdown", []) => Command::Shutdown,
        (":retract", _) if !a.is_empty() => Command::Retract(args_text.to_string()),
        (":install", [label, file]) => Command::Install { label: label.to_string(), file: file.to_string() },
        (":genesis", [p]) => Command::Genesis(p.to_string()),
        (":find", [s, r, o]) => Command::Find { subject: s.to_string(), relation: r.to_string(), object: o.to_string() },
        (":get", [s, m, r, o]) => Command::Get {
            subject: s.to_string(),
            modality: modality(m)?,
            relation: r.to_string(),
            object: o.to_string(),
        },
        (":about", [n]) => Command::About(n.to_string()),
        (":why", _) if !a.is_empty() => Command::Why(args_text.to_string()),
        (":rules", []) => Command::Rules,
        (":laws", []) => Command::Laws,
        (":warnings", []) => Command::Warnings,
        (":held", []) => Command::Held,
        (":blocked", []) => Command::Blocked,
        (":review", [q]) => Command::Review(q.to_string()),
        (":closure", []) => Command::Closure,
        (":taint", [source]) => Command::Taint(source.to_string()),
        (":degraded", []) => Command::Degraded,
        (":calls", []) => Command::Calls,
        (":view", ["head"]) => Command::View(ViewArg::Head),
        (":view", ["branch", name]) => Command::View(ViewArg::Branch(name.to_string())),
        (":view", ["as-of", at]) => Command::View(ViewArg::AsOf(at.to_string())),
        (":mark", [name]) => Command::Mark(name.to_string()),
        (":commit", [node]) => Command::Commit { node: node.to_string(), content: content() },
        (":snapshot", [node, dir]) => Command::Snapshot { node: node.to_string(), dir: dir.to_string() },
        (":extract", [e, node]) => Command::Extract { extractor: e.to_string(), node: node.to_string() },
        (":emit", [e, node]) => Command::Emit { extractor: e.to_string(), node: node.to_string() },
        (":observe", [node]) => Command::Observe { node: node.to_string(), content: content() },
        (":extractor", [e]) => Command::Extractor(e.to_string()),
        (":sources", []) => Command::Sources,
        (":root", []) => Command::Root(None),
        (":root", ["proof", label]) => Command::Root(Some(label.to_string())),
        (":resolve", [target, range @ ..]) if !range.is_empty() => match target.split_once('#') {
            Some((package, export)) if !package.is_empty() && !export.is_empty() => {
                Command::Resolve { package: package.to_string(), export: export.to_string(), range: range.join(" ") }
            }
            _ => return bad(),
        },
        (":ref", [name, heads @ ..]) if !heads.is_empty() => {
            let heads = heads
                .iter()
                .map(|h| match h.rsplit_once('@') {
                    Some((node, rev)) if !node.is_empty() && !rev.is_empty() => Ok((node.to_string(), rev.to_string())),
                    _ => Err(format!("`{h}` is not NODE@REV")),
                })
                .collect::<Result<_, _>>()?;
            Command::Ref { name: name.to_string(), heads }
        }
        (":log", []) => Command::Log(None),
        (":log", [n]) => Command::Log(Some(n.parse().map_err(|_| usage(&word))?)),
        (":retain", []) => Command::Retain,
        (":replay", []) => Command::Replay,
        (":tick", [n]) => Command::Tick(n.parse().map_err(|_| usage(&word))?),
        (":jobs", []) => Command::Jobs,
        (":settle", [session, scope]) => Command::Settle { session: session.to_string(), scope: scope.to_string() },
        (":attach", _) => {
            let (lead, template) = match args_text.split_once("=>") {
                Some((l, t)) => (l, Some(t.trim().to_string()).filter(|t| !t.is_empty())),
                None => (args_text, None),
            };
            match words(lead).as_slice() {
                [p, hex] => Command::Attach { producer: p.clone(), fingerprint: hex.clone(), template },
                _ => return bad(),
            }
        }
        (":detach", [p]) => Command::Detach(p.to_string()),
        (":deliveries", [p]) => Command::Deliveries(p.to_string()),
        (":fresh", [n]) => Command::Fresh(n.to_string()),
        (":stale", []) => Command::Stale,
        (":refresh", [node, basis]) => Command::Refresh { node: node.to_string(), basis: basis.to_string(), content: content() },
        (":search", _) => {
            let mut rest = a.as_slice();
            let k = match rest.first().and_then(|w| w.parse::<usize>().ok()) {
                Some(k) if rest.len() > 1 => {
                    rest = &rest[1..];
                    Some(k)
                }
                _ => None,
            };
            let types: Vec<String> = rest.iter().take_while(|w| w.starts_with('@') && w.len() > 1).map(|w| w[1..].to_string()).collect();
            let text = rest[types.len()..].join(" ");
            if text.is_empty() {
                return bad();
            }
            Command::Search { k, types, text }
        }
        (":reindex", []) => Command::Reindex,
        (":ops", []) => Command::Ops,
        (":op" | ":pause" | ":resume" | ":cancel", [id]) => {
            let id = id.parse().map_err(|_| format!("`{id}` is not an operation id; :ops lists them"))?;
            match word.as_str() {
                ":op" => Command::Op(id),
                ":pause" => Command::Pause(id),
                ":resume" => Command::Resume(id),
                _ => Command::Cancel(id),
            }
        }
        (w, _) if help(w).is_some() => return bad(),
        (w, _) => return Err(format!("unknown command `{w}`; try :help")),
    };
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heads(text: &str) -> Vec<String> {
        split(text).unwrap().into_iter().map(|b| b.head).collect()
    }

    fn one(text: &str) -> Result<Command, String> {
        let blocks = split(text).unwrap();
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        parse(&blocks[0])
    }

    #[test]
    fn a_header_and_its_indented_lines_are_one_block() {
        let blocks = split("mod:a MUST IS Module\n  HAS gloss: \"a\"\n  REQUIRES cap:x\nmod:b IS Module\n").unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text(), "mod:a MUST IS Module\n  HAS gloss: \"a\"\n  REQUIRES cap:x");
        assert_eq!(blocks[0].lines, vec![1, 2, 3]);
        assert_eq!(blocks[1].line, 4);
    }

    #[test]
    fn blank_lines_and_comments_separate_blocks() {
        assert_eq!(heads("; a comment\n:find a B c\n\nmod:a IS Module\n"), vec![":find a B c", "mod:a IS Module"]);
        assert!(split("mod:a IS Module\n\n  REQUIRES cap:x\n").is_err(), "a blank line closes the block");
    }

    #[test]
    fn braces_give_a_content_command_its_content() {
        let blocks = split(":commit mod:a\n:{\nmod:a IS Module\n\nmod:a REQUIRES cap:x\n:}\n:jobs\n").unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].body, vec!["mod:a IS Module", "", "mod:a REQUIRES cap:x"]);
        assert_eq!(blocks[0].lines, vec![1, 3, 4, 5]);
        assert!(blocks[0].braced);
        assert_eq!(blocks[1].head, ":jobs");
    }

    #[test]
    fn braces_elsewhere_are_one_block_of_claim_text() {
        let blocks = split(":jobs\n:{\nmod:a IS Module\nmod:a REQUIRES cap:x\n:}\n").unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].text(), "mod:a IS Module\nmod:a REQUIRES cap:x");
        assert_eq!(blocks[1].line, 3);
        assert_eq!(blocks[1].lines, vec![3, 4]);
    }

    #[test]
    fn indented_content_is_dedented() {
        let blocks = split(":observe mod:a\n  mod:a IS Module\n    HAS gloss: \"x\"\n").unwrap();
        assert_eq!(dedent(&blocks[0].body), "mod:a IS Module\n  HAS gloss: \"x\"");
    }

    #[test]
    fn unbalanced_braces_are_errors() {
        assert!(split(":{\nmod:a IS Module\n").unwrap_err().contains("never closed"));
        assert!(split(":}\n").is_err());
        assert!(split("  REQUIRES cap:x\n").is_err());
    }

    #[test]
    fn a_scan_carries_on_past_each_problem() {
        let (blocks, errors) = scan("  REQUIRES cap:x\n:jobs\n:}\nmod:a IS Module\n");
        assert_eq!(blocks.iter().map(|b| b.head.as_str()).collect::<Vec<_>>(), [":jobs", "mod:a IS Module"]);
        assert_eq!(errors.iter().map(|e| e.line).collect::<Vec<_>>(), [1, 3]);
    }

    #[test]
    fn interactive_input_waits_for_content_and_closing_braces() {
        assert!(!needs_more("mod:a IS Module\n"));
        assert!(!needs_more(":jobs\n"));
        assert!(needs_more(":commit mod:a\n"));
        assert!(needs_more(":commit mod:a\n  mod:a IS Module\n"));
        assert!(!needs_more(":commit mod:a\n  mod:a IS Module\n\n"));
        assert!(needs_more(":{\nmod:a IS Module\n"));
        assert!(!needs_more(":commit mod:a\n:{\nmod:a IS Module\n:}\n"));
    }

    #[test]
    fn claim_text_is_a_write_of_the_whole_block() {
        assert_eq!(
            one("mod:a MUST IS Module\n  REQUIRES cap:x"),
            Ok(Command::Write("mod:a MUST IS Module\n  REQUIRES cap:x".into()))
        );
    }

    #[test]
    fn reads_take_their_arguments() {
        assert_eq!(
            one(":find mod:a REQUIRES cap:x"),
            Ok(Command::Find { subject: "mod:a".into(), relation: "REQUIRES".into(), object: "cap:x".into() })
        );
        assert_eq!(
            one(":get mod:a LIKELY REQUIRES cap:x"),
            Ok(Command::Get {
                subject: "mod:a".into(),
                modality: Modality::Empirical,
                relation: "REQUIRES".into(),
                object: "cap:x".into()
            })
        );
        assert_eq!(one(":get mod:a observed IS Module").map(|_| ()), Ok(()));
        assert!(one(":get mod:a PROBABLY IS Module").unwrap_err().contains("not a modality"));
        assert_eq!(
            one(":find mod:a HAS \"a b\"").map(|c| matches!(c, Command::Find { object, .. } if object == "\"a b\"")),
            Ok(true)
        );
    }

    #[test]
    fn a_search_takes_a_count_types_and_the_rest_as_text() {
        assert_eq!(one(":search pick order"), Ok(Command::Search { k: None, types: vec![], text: "pick order".into() }));
        assert_eq!(
            one(":search 3 @Page @Note short picks"),
            Ok(Command::Search { k: Some(3), types: vec!["Page".into(), "Note".into()], text: "short picks".into() })
        );
        assert_eq!(one(":search 42"), Ok(Command::Search { k: None, types: vec![], text: "42".into() }), "a lone number is the text");
        assert!(one(":search @Page").unwrap_err().starts_with("usage: :search"));
        assert_eq!(one(":reindex &"), Ok(Command::Background(Box::new(Command::Reindex))));
    }

    #[test]
    fn a_pattern_is_the_rest_of_the_block() {
        assert_eq!(
            one(":? ?a REQUIRES ?c,\n  ?b PROVIDES ?c"),
            Ok(Command::Query("?a REQUIRES ?c, ?b PROVIDES ?c".into()))
        );
        assert!(one(":?").is_err());
    }

    #[test]
    fn content_commands_take_the_block_that_follows() {
        assert_eq!(
            one(":commit mod:a\n  mod:a IS Module\n  mod:a REQUIRES cap:x"),
            Ok(Command::Commit { node: "mod:a".into(), content: "mod:a IS Module\nmod:a REQUIRES cap:x".into() })
        );
        assert!(one(":jobs\n  extra").unwrap_err().contains("no content"));
        assert_eq!(one(":snapshot app:shop ts/shop"), Ok(Command::Snapshot { node: "app:shop".into(), dir: "ts/shop".into() }));
        assert_eq!(one(":snapshot app:shop"), Err("usage: :snapshot NODE DIR".into()));
        assert_eq!(
            one(":refresh Summary[mod:a] ab12\n  {\"summary\": \"tax\"}"),
            Ok(Command::Refresh { node: "Summary[mod:a]".into(), basis: "ab12".into(), content: "{\"summary\": \"tax\"}".into() })
        );
    }

    #[test]
    fn views_refs_and_producers() {
        assert_eq!(one(":view branch main"), Ok(Command::View(ViewArg::Branch("main".into()))));
        assert_eq!(one(":view as-of before"), Ok(Command::View(ViewArg::AsOf("before".into()))));
        assert_eq!(
            one(":ref main doc:a@r1 pkg@2@r3"),
            Ok(Command::Ref {
                name: "main".into(),
                heads: vec![("doc:a".into(), "r1".into()), ("pkg@2".into(), "r3".into())]
            })
        );
        assert!(one(":ref main doc:a").is_err());
        assert_eq!(one(":root proof law/exists"), Ok(Command::Root(Some("law/exists".into()))));
        assert_eq!(
            one(":resolve @rfsmart/taggart-test-laws#law/test-base >=1.0.0, <2"),
            Ok(Command::Resolve {
                package: "@rfsmart/taggart-test-laws".into(),
                export: "law/test-base".into(),
                range: ">=1.0.0, <2".into()
            })
        );
        assert_eq!(one(":resolve @rfsmart/taggart-test-laws >=1"), Err("usage: :resolve PKG#EXPORT RANGE".into()));
        assert_eq!(
            one(":attach producer:echo ab12 => {subject} LIKELY REQUIRES {object}"),
            Ok(Command::Attach {
                producer: "producer:echo".into(),
                fingerprint: "ab12".into(),
                template: Some("{subject} LIKELY REQUIRES {object}".into())
            })
        );
        assert_eq!(
            one(":attach producer:echo ab12"),
            Ok(Command::Attach { producer: "producer:echo".into(), fingerprint: "ab12".into(), template: None })
        );
    }

    #[test]
    fn references_keep_their_text() {
        assert_eq!(one(":why %2"), Ok(Command::Why("%2".into())));
        assert_eq!(one(":retract mod:a REQUIRES cap:x"), Ok(Command::Retract("mod:a REQUIRES cap:x".into())));
    }

    #[test]
    fn bad_input_names_the_usage() {
        assert_eq!(one(":find mod:a"), Err("usage: :find S R O".into()));
        assert_eq!(one(":tick soon"), Err("usage: :tick N".into()));
        assert!(one(":frobnicate").unwrap_err().contains("unknown command"));
    }

    #[test]
    fn every_command_in_help_has_a_name() {
        let names: Vec<&str> = command_names().collect();
        assert!(names.contains(&":find") && names.contains(&":refresh") && names.contains(&":?"));
        assert!(!names.contains(&":{"));
        assert_eq!(help(":q").map(|(u, _)| u), Some(":quit"));
    }
}
