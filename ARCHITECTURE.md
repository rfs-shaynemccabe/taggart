# Taggart architecture

This is Taggart's design reference, one file per section under [docs/architecture](docs/architecture): its principles, data model, dialect and claim algebra, derivation, governance, substrate, the decision log (section 12.4), and the state of the implementation against it (section 15). [README.md](README.md) says what Taggart is and how to use it.

Section and decision numbers are stable. Code comments, the laws' interfaces and the design threads (`authoring-and-repair.md`, `infrastructure.md`, `visualization.md`) cite them, some still as "README 8.4" or "README D12" from before this document was split out of the README: those mean this document.

Taggart is shared, governed memory for agentic AI tools, both in-house and bought. It is an MCP server in front of a store that combines three things:

- a **revision history** of typed content nodes, like git;
- a **belief graph** of claims about those nodes, with confidence, provenance, and support;
- a **semantic index** (embeddings) that proposes relationships but never asserts them.

The first and most important use is **agentic coding**. Human+agent pairs (Cursor, Claude Code, Copilot, in-house agents) share what they have established about a codebase, see where they disagree, and find out why.

## Sections

1. [Principles](docs/architecture/1-principles.md)
2. [Architecture](docs/architecture/2-architecture.md)
3. [Data model](docs/architecture/3-data-model.md)
   - [3.1 Nodes and revisions (the episodic layer)](docs/architecture/3-data-model.md#31-nodes-and-revisions-the-episodic-layer)
   - [3.2 Three kinds of relationship](docs/architecture/3-data-model.md#32-three-kinds-of-relationship)
   - [3.3 Claims](docs/architecture/3-data-model.md#33-claims)
4. [Dialect and claim algebra](docs/architecture/4-dialect-and-claim-algebra.md)
   - [4.1 Base relations](docs/architecture/4-dialect-and-claim-algebra.md#41-base-relations)
   - [4.2 Modalities (fixed in the kernel)](docs/architecture/4-dialect-and-claim-algebra.md#42-modalities-fixed-in-the-kernel)
   - [4.3 The claim algebra](docs/architecture/4-dialect-and-claim-algebra.md#43-the-claim-algebra)
   - [4.4 Example: a coding dialect](docs/architecture/4-dialect-and-claim-algebra.md#44-example-a-coding-dialect)
   - [4.5 Core dialect](docs/architecture/4-dialect-and-claim-algebra.md#45-core-dialect)
   - [4.6 Self-hosting](docs/architecture/4-dialect-and-claim-algebra.md#46-self-hosting)
   - [4.7 Kernel and bootstrap](docs/architecture/4-dialect-and-claim-algebra.md#47-kernel-and-bootstrap)
   - [4.8 Authoring and tooling](docs/architecture/4-dialect-and-claim-algebra.md#48-authoring-and-tooling)
   - [4.9 Sources, extractors, and grants](docs/architecture/4-dialect-and-claim-algebra.md#49-sources-extractors-and-grants)
5. [Derivation](docs/architecture/5-derivation.md)
   - [5.1 Deductive rules](docs/architecture/5-derivation.md#51-deductive-rules)
   - [5.2 Generative derivation: integrate and derive](docs/architecture/5-derivation.md#52-generative-derivation-integrate-and-derive)
   - [5.3 Store-defined rules drive derivation](docs/architecture/5-derivation.md#53-store-defined-rules-drive-derivation)
   - [5.4 The post-processing pipeline (per new revision)](docs/architecture/5-derivation.md#54-the-post-processing-pipeline-per-new-revision)
   - [5.5 Recipes, staleness, and refresh](docs/architecture/5-derivation.md#55-recipes-staleness-and-refresh)
6. [Projection, pinning, and retention](docs/architecture/6-projection-pinning-and-retention.md)
7. [Belief resolution](docs/architecture/7-belief-resolution.md)
8. [Governance and conflict resolution](docs/architecture/8-governance-and-conflict-resolution.md)
   - [8.1 Four steps to disentangle](docs/architecture/8-governance-and-conflict-resolution.md#81-four-steps-to-disentangle)
   - [8.2 Claim classes map to resolution layers](docs/architecture/8-governance-and-conflict-resolution.md#82-claim-classes-map-to-resolution-layers)
   - [8.3 Pair provenance](docs/architecture/8-governance-and-conflict-resolution.md#83-pair-provenance)
   - [8.4 Context fingerprints](docs/architecture/8-governance-and-conflict-resolution.md#84-context-fingerprints)
   - [8.5 Partitioning bad priors](docs/architecture/8-governance-and-conflict-resolution.md#85-partitioning-bad-priors)
   - [8.6 Authority as claims in the dialect](docs/architecture/8-governance-and-conflict-resolution.md#86-authority-as-claims-in-the-dialect)
9. [MCP surface (sketch)](docs/architecture/9-mcp-surface.md)
10. [Substrate](docs/architecture/10-substrate.md)
   - [10.1 SQLite backend](docs/architecture/10-substrate.md#101-sqlite-backend)
   - [10.2 taggartd and taggart/1](docs/architecture/10-substrate.md#102-taggartd-and-taggart1)
   - [10.3 Editor support](docs/architecture/10-substrate.md#103-editor-support)
11. [Prior art](docs/architecture/11-prior-art.md)
12. [Review findings and open decisions](docs/architecture/12-review-findings-and-open-decisions.md)
   - [12.1 Cross-cutting themes](docs/architecture/12-review-findings-and-open-decisions.md#121-cross-cutting-themes)
   - [12.2 Per-review summary](docs/architecture/12-review-findings-and-open-decisions.md#122-per-review-summary)
   - [12.3 Decisions needed before the vertical slice](docs/architecture/12-review-findings-and-open-decisions.md#123-decisions-needed-before-the-vertical-slice)
   - [12.4 Decision log](docs/architecture/12-review-findings-and-open-decisions.md#124-decision-log)
13. [Open questions](docs/architecture/13-open-questions.md)
14. [Glossary](docs/architecture/14-glossary.md)
15. [Status](docs/architecture/15-status.md)
   - [15.1 What is built](docs/architecture/15-status.md#151-what-is-built)
   - [15.2 Conventions for dialect authors](docs/architecture/15-status.md#152-conventions-for-dialect-authors)
   - [15.3 Identifiers and outcome shapes](docs/architecture/15-status.md#153-identifiers-and-outcome-shapes)
   - [15.4 Not built](docs/architecture/15-status.md#154-not-built)
   - [15.5 The REPL](docs/architecture/15-status.md#155-the-repl)
