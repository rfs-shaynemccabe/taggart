# 13. Open questions

- **First vertical slice for agentic coding**: the smallest end-to-end loop that proves the idea.
- **The Postgres schema**: the ports, the conformance suite, and the SQLite schema are built (`taggart-ports`, `taggart-sqlite`, section 10.1). The Postgres schema behind them is not designed yet.
- **The org-store threshold**: which measured limits (write throughput, store size, number of concurrent overlays) trigger the move from SQLite to Postgres.
- **Recipe calibration**: verification thresholds (the gain a derive refresh must show), epsilon values for cutoff, default level, fan-out, and input-token caps, and the default reduction-tree branching factor. See section 5.5.
- **Producer delivery**: back-pressure when a producer falls behind, whether deliveries coalesce (only the latest basis per node), and how the SDK acknowledges them. See section 5.5.
- **Taggart-aware refresher agent** (deferred by D13): an agent that refreshes stale nodes through MCP, for example an Inference-Server agent. It is out of scope for the core; producers cover unattended freshness.
- **Reduction-tree maintenance**: when to rebalance a fold's tree, and how to rebuild interior nodes after a function upgrade without re-running every leaf.
- **Claim surface syntax**: how generative triggers and cluster / similarity predicates are expressed in rules; how evidence expectations are declared per relation.
- **Kernel contents**: filling in `HAS reads:` on every root law so `law/closure` can check membership; writing the per-hook WIT records and each root law's golden-case conformance suite (D14 decides their form).
- **Plug-in hooks** (deferred by D11): whether a plug-in kernel may ever add a hook, given that a new hook changes the write pipeline for every kernel in the store.
- **Tooling**: the tree-sitter grammar and language server, which are prerequisites for claims-only authoring. The language server is expected to share the Rust parser crate (D12).
- **Extractor contract and runner**: the SDK interface for extractors and producers, the sandboxing and resource limits for running resolved artifacts, the registry and credential configuration for private packages and git remotes, and the canonical pack format for non-npm artifacts.
- **Extractor deployment**: extractors run out of process, launched by `taggartd` (D12). Still open: whether an org store runs them locally or as a remote pool, and how the queue is shared across hosts.
- **Embeddings**: local models versus hosted; the cost of rebuilding the projection.
- **Cross-store rules** (deferred): federation between stores, for example linking a code Symbol to a spec Requirement.
- **Calibration bootstrap**: initial reliability priors for new sources.
- **Retention and compaction**: how long unpinned history and projections are kept.
