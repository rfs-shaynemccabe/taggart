# 11. Prior art

- **CAVE** ([github.com/mirek/cave](https://github.com/mirek/cave)): append-only claims, claim keys, retraction at 0%, `BECAUSE` / `VIA` lineage, rules stored as data, in-band verb declarations (`IS verb`, `REVERSE`, `RENAMED-TO`), vocabulary fingerprints for derivation, noisy-AND confidence, well-founded support, watermark incrementality, alias suggestions, source-reliability resolution, governed actions, automations, shape expectations, a tree-sitter grammar with VS Code support, MCP. **We borrow concepts only; there is no compatibility goal.**
- **Lemmalog** ([pwning.systems post](https://pwning.systems/posts/llm-memory-program-analysis/)): Datalog as maintained agent state, retraction with multi-derivation support, provenance ("why"), validity intervals, an entity reconciliation pass, hybrid retrieval, and the split between deductive state and episodic memory.
- **Graphiti / Zep**: a bitemporal knowledge graph for agent memory, with MCP.
- **Datomic / XTDB**: as-of semantics and bitemporality.
- **Dolt**: git semantics on a SQL database.
- **CodeQL**: code as a Datalog database.
- **Rete / differential dataflow**: incremental rule evaluation.
- **RAPTOR**: recursive summarization trees for retrieval.
- **Deontic logic**: the obligation / permission / prohibition relations behind the normative modalities.
- **Metacircular evaluators and compiler bootstrapping**: the self-hosted kernel and its self-consistency check.

What Taggart adds relative to these: typed content nodes with a revision DAG; generative integrate and derive as typed, curried, versioned, self-verifying functions; pin-based retention of expensive generated structure; embedding drift as a signal; **composed verbs (modality applied to a base relation) with a universal claim algebra** (confrontation, chaining, class-checked rules, no "ought" from "is"); a self-hosted dialect whose governance falls out of that algebra; and governance built for human+agent pairs (pair provenance, context fingerprints, independence partitions, layered resolution, authority as claims in the store's dialect).
