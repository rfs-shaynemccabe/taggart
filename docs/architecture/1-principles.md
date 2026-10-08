# 1. Principles

1. **History is the source of truth. The graph is a projection.** Revisions and claims are append-only. The relationship graph is derived from them, cached, and can always be rebuilt.
2. **Similarity is not truth.** In a query, vector similarity nominates candidates; a search result is never an answer. In rules, similarity is a statistical fact: empirical evidence with an exact score and model version. Turning statistical facts like this into beliefs with an explicit class and a `why` is the reason the rules engine exists.
3. **The LLM is a probabilistic front-end. Everything after it is deterministic.** LLMs turn messy input into structured claims and generated nodes. Rules, support, retraction, and resolution are database problems.
4. **Every belief can answer "why?"** Every claim has lineage back to evidence and to the mechanism that produced it.
5. **Contradictions are data, not errors.** Conflicting claims coexist. Resolution is a read-time policy.
6. **Human decisions are durable. Agent judgments are provisional.** An agent is only as good as the context it had when it evaluated.
7. **Rules belong to the data source.** Each store declares its own dialect (types and base relations), derivation rules, and authority.
8. **The system is self-hosted.** Dialects, rules, actions, policies, and authority are all claims in the core dialect, so they fall under the same algebra, governance, and history as everything else.
9. **Work is bounded.** Every extractor and connector invocation, and every refresh of a derived node, has a constant-size scope (one subject or one pair, each size-capped) that does not grow with the number of nodes. The engine runs no generative work itself: it reports what is stale, and consumers or installed producers refresh it.
