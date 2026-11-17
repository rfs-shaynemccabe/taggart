# Taggart

Taggart is shared, governed memory about code, for agents and the people working with them. It keeps **claims** about a codebase, such as "this module requires that capability" or "this file is likely similar to that one", and records for each one where it came from, what it rests on, and which laws admitted it. Language servers, rules, an embedding model, LLM producers, agents and people all write to the same store. Any of them can then ask what is known about a file, why a claim holds, and what would change if a source turned out to be wrong.

A store combines three things:

- a **revision history** of content nodes, like git;
- a **belief graph** of claims about those nodes, with confidence, provenance and support;
- a **semantic index** (embeddings) that finds passages by meaning and proposes relationships, but never asserts them.

Everything here is working code: a Rust workspace with an engine, a SQLite store, a daemon, a REPL, an MCP server for Cursor and other agents, extractors for TypeScript/JavaScript, Rust, C# and JSON, a clustering extractor, an LLM producer, a Confluence producer, semantic search over documents, and an editor extension. It is in use on RF-SMART's `rfsmart-core` repository (6,000+ files, about 80,000 extracted claims). [ARCHITECTURE.md](ARCHITECTURE.md) is the design reference: the claim algebra, derivation, governance, the substrate, the decision log, and how the implementation stands against it.

## Contents

- [How it fits together](#how-it-fits-together)
- [Core ideas](#core-ideas)
- [Getting started](#getting-started)
- [Indexing a codebase](#indexing-a-codebase)
- [Searching documents](#searching-documents)
- [Using it from Cursor (MCP)](#using-it-from-cursor-mcp)
- [The REPL](#the-repl)
- [The daemon](#the-daemon)
- [Writing sources](#writing-sources)
- [Editor support](#editor-support)
- [Configuration](#configuration)
- [Repository layout](#repository-layout)
- [Development](#development)
- [Limits](#limits)
- [Further reading](#further-reading)

## How it fits together

```mermaid
flowchart LR
  subgraph clients[Clients]
    repl[taggart REPL]
    mcp[taggart-mcp]
    ls[taggart-ls]
  end
  subgraph daemon[taggartd: one per store]
    router[router]
    writer[writer actor<br/>engine + operations]
    readers[reader actors<br/>query_only]
  end
  subgraph sources[Sources: pinned artifacts]
    ext[extractors<br/>lsp, lsp-rust, lsp-csharp,<br/>lsp-json, lsp-terraform, cluster]
    prod[producers<br/>inference, confluence]
  end
  laws[laws<br/>wasm components]
  db[(SQLite store<br/>WAL)]

  repl & mcp & ls -- taggart/1<br/>Unix socket --> router
  router -- writes --> writer
  router -- reads --> readers
  writer -- commits --> db
  readers -- snapshots --> db
  writer -- judged by --> laws
  writer -- runs --> ext & prod
```

- **One daemon per store.** `taggartd` holds the store's lock and is its only writer. Clients find it by the store's path, and the REPL and the MCP shim start it when it is not running; it stops when told to or after ten idle minutes.
- **One protocol.** Every client speaks `taggart/1`: JSON lines over the daemon's Unix socket, with typed requests, a capability class per request, and errors that say what to do next.
- **Writer and readers.** The writer thread owns the engine and takes every write in arrival order. Reader threads answer the scans (`find`, `about`, `query`, `taint` and the rest) from their own read-only connections, and a connection always reads its own writes.
- **Operations.** Long work (extraction, jobs, retention, replay) runs as a durable, resumable operation that the writer advances in small slices between requests. An operation can be paused, resumed or cancelled, and one interrupted by a restart carries on from its checkpoint.
- **Laws.** Every judgment (who may write what, whether a node exists, whether a rule is well-formed, how beliefs resolve) is made by a law compiled to a wasm component, pinned by hash, and checked against its golden suite before it is used.
- **Sources** are pinned artifacts too: process binaries or WASI components, verified against their fingerprint before they run.

## Core ideas

These are short versions; each links to the full treatment in ARCHITECTURE.md.

**Claims** read `subject MODALITY RELATION object`, optionally with contexts (`@key:value`), tags (`#suggested`) and a confidence (`@ 80%`):

```
mod:app:shop/src/cart.ts REQUIRES cap:app:shop/src/money.ts#Money @src:mod:app:shop/src/cart.ts@<rev>#L4-L4
mod:app:shop/src/cart.ts LIKELY SIMILAR-TO mod:app:shop/src/order.ts @score:0.91
agent:cursor MUST IS Agent
```

The **modality** says what kind of statement a claim is, and the set is fixed ([section 4](docs/architecture/4-dialect-and-claim-algebra.md)):

| Written | Class | Means |
|---|---|---|
| bare verb (`REQUIRES`) | observed | Found in the artifact by a deterministic extractor |
| `LIKELY` | empirical | Believed on evidence: a trace, a test, a model, a reading of the code |
| `MUST`, `SHOULD`, `MAY`, `SHOULD-NOT`, `MUST-NOT` | normative | What ought to be: rules, decisions, ownership |

**Nodes** are the things claims are about, with stable names such as `mod:<tree>/<path>`, `cap:<tree>/<path>#Name` and `pkg:npm/<name>`. A node must be introduced (`X IS T`) before anything is said about it. Content nodes have **revisions**; `:snapshot` records a directory tree as one revision, and extractors read it ([section 3](docs/architecture/3-data-model.md)).

**Dialects** declare a store's vocabulary as claims: relations, their domains and ranges, the modalities they admit, aliases, and who may assert them. `dialect/code` (`crates/taggart-testkit/fixtures/dialect-code.tg`) is the coding dialect, and it pins the extractors for each language.

**Kernels** are bundles of laws and declarations. The root kernel, `kernel@1` (`crates/taggart-kernel/kernel@1.tg`), boots every store. Plug-in kernels add domains: `kernel/cluster` for similarity clusters, `kernel/generative` for derived nodes that producers refresh, and `kernel/search` for the types whose revisions are indexed for search.

**Rules** derive claims from others, and keep their premises as support. In `dialect/code`, `rule/satisfaction` derives `A DEPENDS-ON B` whenever A requires something that B provides. A derived claim goes away when its premises do ([section 5](docs/architecture/5-derivation.md)).

**Sources** write claims under their own name:

- **extractors** read a revision and report observed claims that cite their evidence;
- **producers** react to commits, and propose empirical claims or refresh derived nodes, such as a summary per file, or record revisions of content they fetch, such as a Confluence page.

**Governance.** Laws decide what each principal may write. A write outside the vocabulary is refused, but an agent's write that it is not entitled to make is usually demoted to `#suggested`, or held for review, so that nothing it learned is lost. Disagreeing sources are confronted, and beliefs are resolved by policy rather than by whoever wrote last ([sections 7 and 8](docs/architecture/7-belief-resolution.md)).

**Why and taint.** `why` shows the support tree behind a claim: the rule, its premises, and the laws that admitted it. `taint` walks forward from a source and lists everything that rests on it.

## Getting started

### Prerequisites

- Rust stable, with the wasm targets: `rustup target add wasm32-unknown-unknown wasm32-wasip2`.
- `npm`, for the TypeScript language server the LSP extractor bundles and for the editor extension.
- The [tree-sitter CLI](https://tree-sitter.github.io/tree-sitter/creating-parsers/1-getting-started.html), which `cargo xtask test` uses to regenerate and test the grammars.
- Network access the first time you build. The build downloads the language servers that `crates/taggart-lsp-extractor/servers/*.lock` pin (about 35 MB) into `target/lsp-servers`, and the bge-small-en-v1.5 embedding model that `crates/taggart-embed/model.lock` pins (about 130 MB) into `target/embed-model`. Both are checked by sha256.
- Optional: `dotnet` 10 or later on the `PATH`, for `extractor:lsp-csharp`. Without it, C# extraction reports a `health:` warning and its tests are skipped.

macOS and Linux only: the daemon serves a Unix socket.

### Build and test

```sh
cargo xtask test            # build the laws and test sources, regenerate the grammars, run every test
cargo xtask test --sqlite   # the same, with the testkit's suite on SQLite instead of in memory
cargo build --release --bins
```

`cargo xtask test` also publishes the law packages into the workspace registry (`target/registry`), which is where the REPL and the daemon get them by default. The release build puts `taggart`, `taggartd`, `taggart-mcp`, `taggart-ls`, and the extractor and producer binaries in `target/release`.

### Packages

The Package workflow (`.github/workflows/package.yml`) builds Taggart for Linux on amd64 and arm64 and publishes it to GitHub Packages as `ghcr.io/rfs-internal/taggart`. The tags are `edge` and `sha-<commit>` from `main`, and `<version>` from a `v<version>` tag. Each image is a package unpacked at `/opt/taggart` on Amazon Linux 2023: the four binaries, the built laws and registry, the extractors with their language servers, the embedding model, and the kernel and dialect texts. The image sets `TAGGART_HOME` to that directory and puts the binaries on `PATH`. A release for a version tag also carries each platform's tarball.

The binaries need glibc 2.34 or later. `extractor:lsp-csharp` also needs `dotnet` on the `PATH`, which the image does not have.

To use the package in another image, copy it out:

```dockerfile
COPY --from=ghcr.io/rfs-internal/taggart:edge /opt/taggart /opt/taggart
ENV TAGGART_HOME=/opt/taggart
```

Or unpack a tarball anywhere and point `TAGGART_HOME` and `--root` at it:

```sh
export TAGGART_HOME=/opt/taggart
$TAGGART_HOME/target/release/taggart-mcp --store /var/lib/taggart/repo.db -- --root $TAGGART_HOME --prebuilt
```

`TAGGART_HOME` must be writable: the daemon compiles the laws into `target/law-cache` and caches extractor output in `target/source-cache` the first time it boots. To build a package locally, run `cargo xtask build-laws`, then the release build, then `npm ci && npm run bundle` in `.github/actions/package` (Node 24). It writes `target/package` and checks that the package boots and extracts from its own directory before it packs it.

The workflow's steps are that local action, `.github/actions/package`: TypeScript in `src/`, built into the committed `dist/index.js`, with vitest tests in `__tests__/`. After changing `src/`, run `npm run all` there and commit `dist/` with it. The Package action workflow fails a pull request whose `dist/` is stale.

### A first session

```sh
cargo run -p taggart-cli -- --store /tmp/demo.db
```

This starts a daemon for `/tmp/demo.db`, bootstraps a new store with `kernel@1` and a genesis record for the owner (`user:owner` unless `--owner` names another), and opens the REPL. A line without a leading `:` is claim text, written as the current source. `:help` lists the commands.

The example sessions in `crates/taggart-cli/examples` are the quickest tour. Each is a script with its expected output beside it:

```sh
cargo run -p taggart-cli -- --root . --batch crates/taggart-cli/examples/basics.tgr
```

From `basics.tgr`, which observes two modules, derives a dependency between them, and shows what an agent may and may not write:

```
> :find mod:a DEPENDS-ON mod:b
%1 mod:a DEPENDS-ON mod:b [1e66a786] 100% from rule/satisfaction
> :why %1
mod:a DEPENDS-ON mod:b [1e66a786]
supports:
  derived via rule/satisfaction
    because mod:a REQUIRES cap:x
    because mod:b PROVIDES cap:x
  ...
> :as agent:eve
writing as agent:eve
> mod:a MUST REQUIRES cap:y
%1 committed mod:a MUST REQUIRES cap:y #suggested [1ed973c9] (demoted #suggested by law/normative-write: agent:eve does not own mod:a or a scope containing it, so it cannot write norms about it)
```

| Script | Shows |
|---|---|
| `basics.tgr` | Claims, rules, `why`, and demotion of an agent's writes |
| `lsp.tgr` | `extractor:lsp` and its siblings on TypeScript, Rust and JSON trees |
| `cluster.tgr` | `extractor:cluster`: similarity edges and clusters from the real model |
| `patterns.tgr` | `:?` pattern queries |
| `views.tgr` | Reading at a branch or `as-of` a log position |
| `sources.tgr` | A real extractor and producer, a WASI re-pin, a tampered pin refused |
| `producer.tgr` | Producers reacting to commits |
| `generative.tgr` | Derived nodes going missing, fresh and stale, then a replay |
| `summaries.tgr` | `dialect/summaries` with `producer:inference` against a mock Inference-Server |
| `confluence.tgr` | `producer:confluence` against a mock relay, then `:search` and `:reindex` (run with `--embed`) |
| `laws.tgr` | The law root, a dependent law, an accepted and a refused upgrade |
| `retention.tgr` | Pins, retention, and degraded nodes |
| `store-1.tgr`, `store-2.tgr` | A store file carried from one session to the next |

## Indexing a codebase

Install the coding dialect (and `kernel/cluster` for similarity), record the tree as a revision, and run the extractors:

```
:install dialect/code crates/taggart-testkit/fixtures/dialect-code.tg
:install kernel/cluster crates/taggart-cluster-laws/kernel-cluster.tg
:sources
:snapshot app:shop /path/to/shop
:extract extractor:lsp app:shop
:extract extractor:cluster app:shop
```

- `:sources` lists each declared extractor and producer, whether its pin verified, and whether it is running.
- `:snapshot` records the tree's canonical pack as the next revision of `app:shop`. Every node the extractors report is named under it: `mod:app:shop/src/cart.ts`.
- `extractor:lsp` handles TypeScript and JavaScript; `extractor:lsp-rust`, `extractor:lsp-csharp`, `extractor:lsp-json` and `extractor:lsp-terraform` handle the others. Each reports modules, classes, interfaces and documents, and what each provides, requires and implements, citing the lines as `@src:`.
- `extractor:cluster` embeds each file and reports `LIKELY SIMILAR-TO` edges with scores, and clusters (`LIKELY IN`). Similarity nominates candidates; it never says two files are related.
- Extracting again after a new snapshot retracts only what the extractor no longer reports. The LSP and cluster extractors cache their work in their state directory, so a rerun redoes only the files that changed.

Then ask:

```
:about mod:app:shop/src/cart.ts
:? mod:app:shop/src/cart.ts DEPENDS-ON ?d
:? ?m REQUIRES cap:app:shop/src/money.ts#Money
:? ?a DEPENDS-ON ?b, ?b DEPENDS-ON ?a
:why %1
:taint extractor:lsp
```

`:?` takes a rule body: patterns joined by commas, sharing `?variables`, with optional `UNLESS` and comparisons. A bare verb matches observed claims only, `LIKELY` matches empirical ones, and a modality variable (`?a ?m REQUIRES ?c`) matches any.

### Long-running work

`:extract`, `:jobs`, `:retain`, `:replay` and `:reindex` start **operations**. The REPL waits for one and prints its result; with a trailing ` &` it prints `started operation N` and returns at once.

```
:extract extractor:lsp app:core &
:ops
:op 7
:pause 7
:resume 7
:cancel 7
```

`:jobs` also runs the extractions that new revisions queued, and retries a failed extraction up to three times, from its checkpoint. A paused extractor is held by backpressure, and after a 30-second grace it is stopped and relaunched later from its checkpoint. Operations survive a daemon restart, and the last 200 finished ones are kept.

On `rfsmart-core` (6,123 files), a cold LSP extraction takes about 5 minutes and writes 58,578 claims, and a cold cluster run about 9 minutes for 20,530 claims; a cluster rerun takes about 30 seconds. Reads stay responsive during both: `about` answers in 14 ms at the median at rest, and in 32–37 ms while an extraction runs.

### Paging

Every listing returns at most 500 rows by default (up to 5,000 with `limit`), and a `next_cursor` pinned to the log position of the first page, so later pages read the same snapshot. The REPL follows cursors to the end; MCP clients pass `cursor` back.

## Searching documents

`kernel/search` (`crates/taggart-kernel/kernel-search.tg`) declares one attribute: a type that `MUST HAS index: embedding` has every revision of its nodes split into chunks and embedded. A dialect turns it on for its document types; `dialect/confluence` does for `Page`.

A node may say otherwise for itself with `MUST HAS index-as:`, which takes the place of what its types declare: `index-as: unindexed` keeps a page in the graph, with everything the store knows about it, but out of search, and `index-as: embedding` indexes a node whose type is not indexed. Writing or retracting it queues the node, so the next `:jobs` drops or embeds it.

```
:install kernel/search crates/taggart-kernel/kernel-search.tg
:search pick order short picks
:search 3 @Page bin replenishment
:reindex
```

- **Indexing.** Recording a revision of an indexed node queues it, and `:jobs` (`run_jobs`) embeds what is queued after its other work. Chunks are about 300 words, split at headings, then paragraphs, then lines, and never inside a fenced code block. Each is embedded with the node's `title` and its heading, so a short section still says what it is about.
- **Context.** A type that also declares `HAS index-context: R` has each chunk embedded under the title of the nearest titled node its node reaches through R. `dialect/confluence` names `CHILD-OF`, and the producer records every page and folder above a page with its title, so a page titled "Design Decisions" under "Receive Order" is embedded as "Receive Order > Design Decisions". Only the nearest title is used: the ones above it ("Tech Documentation", say) are shared by most of the tree, and on RF-SMART's pages adding them made results worse. When a node is embedded, the nodes under it are checked again and re-embedded if their context changed.
- **The head only.** A node's new revision replaces its chunks; a revision that has not changed is not embedded again. `:reindex` re-embeds every indexed node at its head, for a node typed after its revisions were recorded or a change of model, and drops what the index still holds of a node that is no longer indexed.
- **`:search [K] [@Type...] TEXT`** returns the best chunk of each of the K (default 10, at most 100) nodes nearest the text, with its score, title and heading. `@Type` keeps only nodes of those types. It is a reader request, so searching does not wait on the writer. The MCP tool is `search`.
- **The model.** Search needs the daemon to embed, which takes `--embed` in a build with `--features embed` (bge-small-en-v1.5; queries get its retrieval prefix). `TAGGARTD_EMBEDDER=hash` swaps in a word-hashing embedder for tests. The index key names the model, so chunks from another model are never compared.

A search hit nominates a passage; like a similarity edge, it says nothing about what the passage claims.

### Confluence pages

`producer:confluence` (`crates/taggart-confluence-producer`, with `dialect-confluence.tg` beside it) fetches pages through the AI Platform MCP-Gateway's Atlassian connection and records each as a revision of `page:confluence/<space>/<id>`, a `Page`, with its title, url, version, the pages it links to (`LINKS-TO`), and the pages and folders above it with their titles (`CHILD-OF`), as claims cited at that revision.

```
:install dialect/confluence crates/taggart-confluence-producer/dialect-confluence.tg
page:confluence/NetSuite/237699182 MUST IS Page
producer:confluence MUST TRACKS page:confluence/NetSuite/237699182
:jobs
space:confluence/NetSuite MUST IS Space
producer:confluence MUST SYNCS space:confluence/NetSuite
:jobs
```

`TRACKS` fetches one page; `SYNCS` re-fetches every page the producer tracks in that space, and a page still at a version the store has is the same revision, which the store does not record or embed again. The relay URL, the Atlassian cloud id and the site come from the producer's `HAS config:`, and the relay needs the user JWT of a member of the connection (`TAGGART_CONFLUENCE_TOKEN_FILE`). [`cookbooks/confluence-taggart`](cookbooks/confluence-taggart/README.md) is an rfs-ai-runner cookbook that has an agent find the pages about one function and then tracks them this way.

## Using it from Cursor (MCP)

`taggart-mcp` is an MCP server on stdio for one store. It is a client of the store's daemon, and starts `taggartd` from beside its own binary (or `$TAGGARTD`) when none is running. Build both with `cargo build --release -p taggart-mcp -p taggart-cli`, then add it to `.cursor/mcp.json`:

```json
{ "mcpServers": { "taggart": { "command": "/path/to/taggart/target/release/taggart-mcp", "args": ["--store", "/path/store.db"] } } }
```

```
taggart-mcp --store FILE [--principal P] [--tier read|write|govern] [-- TAGGARTD_FLAGS...]
```

- **Principal and tier.** A session connects as `P` (default `agent:cursor`) at a tier (default `write`), both fixed for the session. Its tools are the `taggart/1` operations of its tier and below; a call above the tier is refused as `forbidden`. Operator and test operations (installs, genesis, retention, replay) are not offered; the store's operator runs them from the REPL.
- **Declare the agent.** The store's owner declares the shim's principal, `agent:cursor MUST IS Agent`, so the dialect's grants to agents cover it. Until then its writes are demoted to `#suggested`, and the outcome says which declaration is missing.
- **The guide.** The `help` tool (and the resource `taggart://guide`) returns a guide for agents: claims and modalities, node names, how to find the store's dialect, recipes for reading and writing, and what to trust. Its source is `crates/taggart-mcp/src/guide.md`.
- **Waiting.** `extract` and `run_jobs` start operations. The shim waits up to 25 seconds (`$TAGGART_MCP_WAIT_MS`), sending `notifications/progress` when the call carries a progress token, and answers the result. Past that it answers the operation's state, and the `wait` tool waits again. `operations`, `operation`, `pause`, `resume` and `cancel` are tools too.
- **Results** carry the reply, the view it was answered in (with the log head), notes, and `next` hints. An error carries `taggart/1`'s code, message, hint and candidates.
- **Resources.** `taggart://node/{node}` is what the store says about a node, and `taggart://claim/{id}` is why a claim holds.

stdout carries only JSON-RPC; the shim logs to stderr. If the daemon goes away, a read or an `extract` is retried on a new connection, and any other write is not: the error names the read that shows whether it landed.

## The REPL

`taggart` (`crates/taggart-cli`) is a REPL over a store. With `--store FILE` it connects to that store's daemon, starting one if none is running; without it, it boots a store in memory, in process.

```
taggart [--owner PRINCIPAL] [--no-genesis] [--root DIR] [--registry URL] [--embed]
        [--refresh-concurrency N] [--prebuilt] [--store FILE [--no-daemon] [--upgrade-kernel]]
        [--batch] [SCRIPT...]
```

| Flag | Effect |
|---|---|
| `--store FILE` | Keep the store in a file, served by its daemon. A new file is bootstrapped with genesis; an existing one is reopened where it was left. Several sessions can share one store. |
| `--no-daemon` | Open the file in process instead; fails if a daemon holds it. |
| `--upgrade-kernel` | Upgrade an existing store to the kernel this build ships. |
| `--owner`, `--no-genesis` | Who the genesis record names (default `user:owner`), or write no genesis. |
| `--root DIR` | What `file://` specifiers resolve against (default: the current directory). |
| `--registry URL` | Where law and source packages come from (default `target/registry`; a store's own `store HAS registry:` wins). |
| `--embed` | In a build with `--features embed`, give search and recipes' embedding checks the bge-small model. |
| `--refresh-concurrency N` | Refreshes each process producer runs at once (default 4). |
| `--prebuilt` | Build nothing, and boot on what an earlier build left under `target/`. |
| `--batch` | Run the scripts and exit, instead of reading commands afterwards. |

The boot flags apply when the REPL starts the daemon; a daemon already running keeps its own, and the REPL notes the difference.

Scripts run in order, each block echoed as `> ` lines before its output. A line without a leading `:` is claim text. In a script, a header and its indented lines are one write; interactively, `:{` ... `:}` makes a multi-line block. `;` starts a comment. Installed files and claim text are stamped with the built fingerprints, so placeholders such as `{{kernel-laws}}` and `{{claim-text-process}}` work as they do in the fixtures. `:transcript FILE` saves the inputs that succeeded as a script that rebuilds the session. History is kept in `~/.taggart_history`.

Listings number their rows, and `%N` names row N of the last one. A claim reference can also be a hex prefix of its id (at least four digits) or the text of a live claim.

| Group | Commands |
|---|---|
| Session | `:help`, `:quit`, `:as SOURCE`, `:source FILE`, `:transcript FILE`, `:reset`, `:daemon`, `:shutdown` |
| Writes | claim text, `:retract REF`, `:install LABEL FILE`, `:genesis PRINCIPAL` |
| Reads | `:find S R O`, `:get S MOD R O`, `:about NODE`, `:why REF`, `:rules`, `:laws`, `:warnings`, `:held`, `:blocked`, `:review QUEUE`, `:closure`, `:taint SOURCE[@sha256:FP]`, `:degraded`, `:calls` |
| Queries | `:? PATTERN`, `:search [K] [@Type...] TEXT` |
| Views | `:view head`, `:view branch NAME`, `:view as-of SEQ`, `:mark NAME` |
| Artifacts | `:commit NODE`, `:snapshot NODE DIR`, `:extract EXTRACTOR NODE`, `:observe NODE`, `:extractor NAME`, `:emit EXTRACTOR NODE`, `:ref NAME NODE@REV...`, `:log [N]` |
| Sources | `:sources`, `:attach PRODUCER HEX [=> TEMPLATE]`, `:detach PRODUCER`, `:deliveries PRODUCER` |
| Laws | `:root`, `:root proof LABEL`, `:resolve PKG#EXPORT RANGE` |
| Operations | `:ops`, `:op ID`, `:pause ID`, `:resume ID`, `:cancel ID`, and a trailing ` &` on `:extract`, `:jobs`, `:retain`, `:replay` or `:reindex` |
| Time and jobs | `:tick N`, `:jobs`, `:reindex`, `:settle SESSION SCOPE` |
| Retention | `:retain`, `:replay` |
| Derived nodes | `:fresh NODE`, `:stale`, `:refresh NODE BASIS` |

Some of these need a word:

- **`:find` and `:get`** read through the belief and projection laws. `:find`, like `:about`, also shows `#suggested` claims; `:?` and rules skip them.
- **`:observe NODE`** commits the block that follows as the next revision, then extracts it with the default extractor (`extractor:text`, which reads claim text). **`:emit`** is a stand-in that runs nothing: it commits the block as what the extractor would have reported.
- **`:replay`** rebuilds the store from the log alone and reports any claim whose stored form or support differs. **`:retain`** keeps what live claims rest on and evicts the rest of the content, keeping its hash.
- **`:daemon`** shows the daemon serving the session: its version, process, store, kernel, law root, head, the tier and principal it granted, and its boot options.
- **`:reset`** deletes the store file and starts afresh; a daemon refuses it while other sessions are connected.

## The daemon

```
taggartd --store FILE [--owner PRINCIPAL] [--no-genesis] [--root DIR] [--registry URL] [--embed]
         [--refresh-concurrency N] [--prebuilt] [--upgrade-kernel] [--idle-timeout SECS]
```

You rarely start it by hand: the REPL and the MCP shim start it when they need it, and the language server uses one if it is running. Its socket and lock live in the runtime directory (`$TAGGART_RUNTIME_DIR`, else `taggart-$UID` under `$XDG_RUNTIME_DIR` or `$TMPDIR`), named by the store's canonical path, so every client of one store finds the same daemon. It stops on `:shutdown`, on SIGTERM, SIGINT or SIGHUP, or after `$TAGGARTD_IDLE_TIMEOUT` seconds with no connections (default 600; `0` means never).

At boot it opens the store where it was left, brings its sources in line with what the store declares, and resumes any operation that was running. A stale socket from a killed daemon is detected and replaced. [Section 10.2](docs/architecture/10-substrate.md#102-taggartd-and-taggart1) describes the lifecycle, the actors and the protocol in full.

## Writing sources

A source is a pinned artifact that the store declares, with the relations it may assert:

```
extractor:text MUST IS Extractor
  HAS implementation: `file://target/sources/claim-text-process@sha256:…`
  HAS anchor: artifact
  EMITS IS, REQUIRES, PROVIDES, IMPLEMENTS
REQUIRES MUST ASSERTED-BY extractor:text @modality:observed
```

The runner resolves the pin (`file://`, `git+file://`, `git+https://`, or a registry), verifies the fingerprint, and runs it as one of two kinds:

- a **process** speaking `taggart-source/3`, JSON lines over stdin and stdout;
- a **WASI component** under wasmtime, with fuel and memory limits.

`crates/taggart-source-sdk` is the contract for authors in Rust: the request and response types, a JSON-lines server for process sources, and the WASI exports. `taggart-source/3` lets an extractor report in batches with a checkpoint (`Emitter::in_batches`), so a long run can be paused, stopped and resumed where it left off; `taggart-source/2` sources still run.

A process source gets `$TAGGART_SOURCE_STATE`, a directory belonging to its artifact's fingerprint, for caches it keeps between runs. Process sources are not sandboxed: they inherit the environment, since a producer owns its credentials.

`crates/taggart-test-sources` has the smallest examples (`claim-text`, `batch-text`, `echo`). `crates/taggart-lsp-extractor`, `crates/taggart-cluster-extractor`, `crates/taggart-inference-producer` and `crates/taggart-confluence-producer` are the real ones. [Section 15.1](docs/architecture/15-status.md#151-what-is-built) describes each in detail.

## Editor support

`editors/vscode` is a VS Code and Cursor extension for claim files (`.tg`), REPL sessions (`.tgr`) and law suites (`.suite`). It highlights with TextMate grammars generated from the pest grammars, and runs `taggart-ls`, a language server that knows the dialect. It gives:

- diagnostics, including verbs and modalities the dialect does not declare, with fixes;
- semantic tokens by claim class;
- hover, go to definition (into the kernel and the store's dialect), completion, symbols and inlay hints.

When a store's daemon is reachable, the server reads its dialect at the `read` tier, and checks each claim block against the store's laws. Otherwise it works from the workspace and the kernel.

```sh
cargo xtask vscode    # builds taggart-ls in release and packages editors/vscode/taggart.vsix
```

Settings: `taggart.server.path`, `taggart.store`, `taggart.trace.server`. See [section 10.3](docs/architecture/10-substrate.md#103-editor-support).

## Configuration

| Variable | Used by | Effect |
|---|---|---|
| `TAGGART_HOME` | `taggartd`, build tooling | The directory whose `target/` holds the built laws, sources, and caches (default: the checkout the binaries were built in). Set it to an unpacked [package](#packages) |
| `TAGGART_EMBED_MODEL_DIR` | `taggartd --embed`, build tooling | The embedding model's cache (default `target/embed-model` under the workspace) |
| `TAGGART_RUNTIME_DIR` | all clients, `taggartd` | Where daemon sockets and locks live |
| `TAGGARTD` | REPL, `taggart-mcp` | The `taggartd` binary to start (default: beside the client) |
| `TAGGARTD_TIMEOUT` | `taggart-mcp` | Seconds to wait for a daemon it starts (default 60) |
| `TAGGARTD_IDLE_TIMEOUT` | `taggartd` | Idle seconds before exit (default 600; `0` never) |
| `TAGGARTD_READERS` | `taggartd` | Reader threads (default: cores, up to 4) |
| `TAGGARTD_PAUSE_GRACE_MS` | `taggartd` | How long a paused extractor is held before it is stopped (default 30000) |
| `TAGGARTD_RETRY_BACKOFF_MS` | `taggartd` | Backoff before retrying a failed extraction in `run_jobs` (default 250) |
| `TAGGART_MCP_WAIT_MS` | `taggart-mcp` | How long a tool call waits on an operation (default 25000) |
| `TAGGART_REGISTRY`, `TAGGART_REGISTRY_TOKEN`, `TAGGART_REGISTRY_TOKEN_FILE`, `TAGGART_REGISTRY_TOKEN_HOSTS` | runner | Package registry, its bearer token (or a file read per request), and the hosts the token goes to (comma-separated, subdomains included; every host when unset) |
| `TAGGART_INFERENCE_URL`, `TAGGART_INFERENCE_TOKEN`, `TAGGART_INFERENCE_TOKEN_FILE`, `TAGGART_INFERENCE_LOG` | `producer:inference` | Inference-Server endpoint, token (or a file read per request), and a JSON-lines call log |
| `TAGGART_CONFLUENCE_RELAY`, `TAGGART_CONFLUENCE_CLOUD_ID` | `producer:confluence` | Override the relay URL and Atlassian cloud id in the producer's config |
| `TAGGART_CONFLUENCE_TOKEN`, `TAGGART_CONFLUENCE_TOKEN_FILE`, `TAGGART_CONFLUENCE_LOG` | `producer:confluence` | A member's user JWT for the relay (or a file read per request), and a JSON-lines fetch log |
| `TAGGARTD_EMBEDDER` | `taggartd` | `hash` embeds with the word-hashing test embedder instead of the model |
| `TAGGART_SOURCE_STATE` | set for process sources | The source's state directory |
| `TAGGART_BLESS` | tests | `1` rewrites golden outputs |

## Repository layout

| Crate | What it is |
|---|---|
| `taggart-model` | Core types, canonical encoding, claim-key digests (host and wasm) |
| `taggart-syntax` | Claim, rule, session and suite grammars (pest), lowering, canonical printing |
| `taggart-ports` | The seven storage ports, the in-memory backend, and the conformance suite |
| `taggart-sqlite` | The SQLite backend, with sqlite-vec for vectors |
| `taggart-engine` | Bootstrap, the hook pipeline, the rule evaluator, confrontation, resolution |
| `taggart-host` | The wasmtime host for law packages |
| `taggart-law-sdk` | Guest bindings for writing laws |
| `taggart-kernel-laws` | The root laws of `kernel@1`, as one wasm component |
| `taggart-kernel` | The shipped root kernel, `kernel@1.tg`, and the `kernel/search` plug-in |
| `taggart-cluster-laws`, `taggart-generative-laws` | The `kernel/cluster` and `kernel/generative` plug-in kernels |
| `taggart-test-laws` | Laws that exercise the host |
| `taggart-lawbuild` | Builds and digests law packages and test sources, and publishes them to a registry |
| `taggart-runner` | Resolves, verifies, caches and runs pinned sources and laws |
| `taggart-source-sdk` | The source contract for Rust authors |
| `taggart-wire` | The `taggart/1` protocol and its blocking client |
| `taggart-bus` | The daemon's internal actor sockets |
| `taggart-daemon` | `taggartd`: the store's writer, readers, router and operations |
| `taggart-cli` | The `taggart` REPL and the `taggartd` binary |
| `taggart-mcp` | The MCP server |
| `taggart-ls` | The language server |
| `taggart-lsp-extractor` | `extractor:lsp`, `lsp-rust`, `lsp-csharp`, `lsp-json`, `lsp-terraform` |
| `taggart-cluster-extractor` | `extractor:cluster` |
| `taggart-embed` | bge-small-en-v1.5 embeddings on candle |
| `taggart-inference-producer` | `producer:inference`, through the AI Platform Inference-Server |
| `taggart-confluence-producer` | `producer:confluence` and `dialect/confluence`, through the MCP-Gateway's Atlassian relay |
| `taggart-test-sources` | `claim-text`, `batch-text` and `echo`, as processes and WASI components |
| `taggart-testkit` | Fixtures, dialects, sample trees, and end-to-end scenarios |

Beside the crates:

- `wit/` holds the law and source interfaces.
- `tree-sitter-taggart*` are generated grammars.
- `editors/vscode` is the extension.
- `cookbooks/` holds rfs-ai-runner cookbooks that feed a store.
- `xtask` is the build driver.

## Development

| Command | Does |
|---|---|
| `cargo xtask test [--sqlite]` | Everything: laws, sources, grammars, grammar snapshots, the full test suite |
| `cargo xtask build-laws` | Build and publish the law packages and test sources |
| `cargo xtask gen-tree-sitter [--no-test]` | Regenerate the tree-sitter grammars from pest |
| `cargo xtask gen-textmate [--check]` | Regenerate the TextMate grammars |
| `cargo xtask vscode` | Package the editor extension |
| `cargo xtask bless` | Rewrite the syntax corpus trees, language-server token goldens and grammar snapshots |

The REPL's example scripts are checked against their `.out` files. `TAGGART_BLESS=1 cargo test -p taggart-cli` rewrites them. Fingerprints appear in the `.out` files as their placeholders, other digests as `{{hash}}`, and the workspace path as `<root>`.

Changing a law crate changes its component's digest, and with it the pins in `kernel@1.tg` and the stores that pinned it. Changing `kernel@1.tg` itself changes the kernel's hash, and existing stores then need `--upgrade-kernel`.

## Limits

These are not built yet ([section 15.4](docs/architecture/15-status.md#154-not-built) has the detail):

- **Sandboxing.** Process sources run unconfined and inherit the environment.
- **.NET.** C# extraction uses the host's .NET rather than a pinned one.
- **Signatures.** Packages and law roots are trusted by fingerprint, without publisher signatures or a protocol for comparing roots between stores.
- **MCP.** It speaks stdio only, with no HTTP transport or tokens, and the MCP tools sketched in [section 9](docs/architecture/9-mcp-surface.md) that the engine has no call for are missing.
- **Storage.** There is no Postgres backend. Search is by embedding only, with no keyword or full-text index beside it.
- **Platforms.** The daemon does not run on Windows, and does not serve a store to another machine.

## Further reading

- [ARCHITECTURE.md](ARCHITECTURE.md): the design, the decision log (D1–D15), and the status of the implementation.
- [infrastructure.md](infrastructure.md): a design thread on running Taggart as shared infrastructure.
- [authoring-and-repair.md](authoring-and-repair.md): a design thread on authoring dialects and repairing stores.
- [visualization.md](visualization.md): a design thread on visualizing a store.
- `crates/taggart-mcp/src/guide.md`: the guide agents get from the `help` tool.
