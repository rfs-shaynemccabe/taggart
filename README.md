# Taggart

Status: design workshop, with a first core-engine milestone in `crates/`. Section 15 lists what that engine implements, what it defers, and the conventions it settles that the rest of this document leaves open.

Taggart is shared, governed memory for agentic AI tools, both in-house and bought. It is an MCP server in front of a store that combines three things:

- a **revision history** of typed content nodes, like git;
- a **belief graph** of claims about those nodes, with confidence, provenance, and support;
- a **semantic index** (embeddings) that proposes relationships but never asserts them.

The first and most important use is **agentic coding**. Human+agent pairs (Cursor, Claude Code, Copilot, in-house agents) share what they have established about a codebase, see where they disagree, and find out why.

---

## 1. Principles

1. **History is the source of truth. The graph is a projection.** Revisions and claims are append-only. The relationship graph is derived from them, cached, and can always be rebuilt.
2. **Similarity is not truth.** In a query, vector similarity nominates candidates; a search result is never an answer. In rules, similarity is a statistical fact: empirical evidence with an exact score and model version. Turning statistical facts like this into beliefs with an explicit class and a `why` is the reason the rules engine exists.
3. **The LLM is a probabilistic front-end. Everything after it is deterministic.** LLMs turn messy input into structured claims and generated nodes. Rules, support, retraction, and resolution are database problems.
4. **Every belief can answer "why?"** Every claim has lineage back to evidence and to the mechanism that produced it.
5. **Contradictions are data, not errors.** Conflicting claims coexist. Resolution is a read-time policy.
6. **Human decisions are durable. Agent judgments are provisional.** An agent is only as good as the context it had when it evaluated.
7. **Rules belong to the data source.** Each store declares its own dialect (types and base relations), derivation rules, and authority.
8. **The system is self-hosted.** Dialects, rules, actions, policies, and authority are all claims in the core dialect, so they fall under the same algebra, governance, and history as everything else.
9. **Work is bounded.** Every extractor and connector invocation, and every refresh of a derived node, has a constant-size scope (one subject or one pair, each size-capped) that does not grow with the number of nodes. The engine runs no generative work itself: it reports what is stale, and consumers or installed producers refresh it.

---

## 2. Architecture

```mermaid
flowchart TB
    subgraph episodic [Episodic layer]
        Nodes["Typed nodes + revision DAG (content, lineage)"]
    end
    subgraph index [Index layer - disposable]
        Vec["Embeddings / similarity (model-versioned)"]
        FTS["Full-text index"]
    end
    subgraph generative [Generative functions - LLM, costly, nondeterministic]
        Extract["extract: content to claims"]
        GenFn["integrate / derive: nodes to nodes"]
    end
    subgraph deductive [Deductive layer]
        Claims["Claims: append-only, confidence, provenance"]
        Rules["Rules: deterministic, fixpoint, well-founded support"]
    end
    subgraph projection [Projection]
        Belief["Resolved belief graph (per policy, per as_of)"]
    end
    Nodes --> Vec
    Nodes --> FTS
    Nodes --> Extract
    Vec -->|"candidates only"| GenFn
    Extract --> Claims
    GenFn --> Nodes
    GenFn --> Claims
    Claims --> Rules
    Rules --> Claims
    Rules -->|"rule triggers"| GenFn
    Claims --> Belief
```

---

## 3. Data model

### 3.1 Nodes and revisions (the episodic layer)

- **Node**: a stable identity with a **type**, like a file path.
- **Revision**: an immutable, content-addressed snapshot of a node. Each revision has `parent_hashes[]`, so history is a **DAG**. Parents can be earlier revisions of the same node, or revisions of *other* nodes when the revision came from an integrate or derive step.
- **Refs**: named pointers to sets of node heads, as in git. The DAG is stored from day one. Branching is exposed mostly as **provenance-filtered views**, not as copies (see section 8.5).
- **Time**: every row has transaction time (when the store learned it). Claims can also carry valid time (when it holds in the world). For code, valid time is usually a **commit / branch scope**.

Nodes are **typed**, and each type carries a derivation policy: chunking, embedding model, similarity thresholds, allowed verbs, and merge functions. Examples for a coding store:

- `Symbol`, `File`, `Pattern`: extracted deterministically (tree-sitter / LSP) and anchored to a commit SHA.
- `Decision`, `Convention`: normative content (ADRs, rules).
- `Finding`: agent session outcomes ("tried X, failed because Y", "flaky under parallel runs").
- `Domain`, `ConsumerGroup`: derived structure.

### 3.2 Three kinds of relationship

| Kind | What it is | Properties | Test |
|---|---|---|---|
| **Claim** | A belief about the world: `checkout USES money-lib` | Append-only, confidence, provenance, can be retracted or contested, explainable | Could it be wrong, or be disputed? |
| **Structural edge** | A fact about the system: revision parentage, `part_of` chunks, function inputs, support links | Written once, never uncertain, no belief history | Is it true because of how the system operated? |
| **Similarity** | A measurement: A and B score 0.83 under model v3 | Recomputable from content + model version, disposable, no history | Can it be rebuilt deterministically? |

Similarity reaches knowledge in two ways:

- **In rules, as a statistical fact.** This path is a plug-in, not part of the root kernel. A store that installs `kernel/cluster` gets `extractor:cluster`, which writes `A LIKELY SIMILAR-TO B` for the pairs the index already materializes: the top k per node, which keeps it O(n·k). It writes `?g LIKELY IN ?k` for cluster membership. These claims record the exact score and the model fingerprint, and their confidence is calibrated from the score. The plug-in's relations admit only empirical and its grants are empirical only, so any conclusion built on them is empirical at most (section 12.4, D8).
- **In queries and policies, as a nomination:**

```mermaid
flowchart LR
    Index["Similarity index"] -->|"band + store policy"| Suggested["Suggested claim (#suggested, low conf)"]
    Suggested -->|"rule / corroboration / human review"| Believed["Believed claim"]
    Suggested -->|"triggers"| GenFn["derive / integrate"]
    GenFn --> Believed
```

### 3.3 Claims

- Shape: `subject VERB object` or `subject HAS attribute: value`, plus contexts, tags, confidence, and a comment.
- Claims attach to **node identity**. The revision a claim was extracted from lives in its **provenance**: a source span `@src:<node>@<rev>#L<first>-L<last>`, such as `@src:mod:app:shop/src/billing/ledger.ts@f3a9c01d77e2#L5-L11`, names the file's node, the revision of it the claim rests on, and the lines. When a newer revision re-extracts the same fact, the new claim continues the same belief series instead of forking a new one: `src` is a provenance context, not part of the claim key, so a span that moves changes nothing but itself.
- The **claim key** identifies the fact whose belief changes over time. Current belief is resolved per key.
- **Retraction** is an append at 0% confidence. Negation (`NOT`) is a stronger, separate assertion.
- Relationships are binary. **n-ary relationships are derived nodes** (reification as a node), with binary claims to their members.
- A verb is a **modality applied to a base relation** declared by the store's dialect (section 4). Inverses are views, never extra rows. Every composed verb has exactly one **claim class**. Extraction is limited to the dialect; anything outside it becomes a suggestion.

---

## 4. Dialect and claim algebra

A store's **dialect** is its vocabulary: the node types and **base relations** it recognizes. The dialect is the contract between the store and every agent, extractor, rule, and tool that touches it. Agents from different vendors collaborate because they speak the same dialect.

### 4.1 Base relations

A dialect declares base relations. Each one carries:

- **gloss**: a one-sentence meaning. It is embedded, drives extraction prompts, and maps free-text phrasing ("depends on", "needs") onto the relation.
- **domain / range**: the node types it connects. Rules, extraction output, and actions are type-checked against these.
- **inverse**: a view, never extra rows.
- **admitted modalities**: which of the fixed modalities (section 4.2) the relation can be used with.
- **properties**: transitive, symmetric, functional (at most one object per subject), acyclic, inherits_down (applies to child scopes).
- **scope**: the valid-time axis, for example commit-scoped for code facts or timeless for ownership.
- **asserted by**: which sources may assert each modality (deterministic extractors, LLM extractors, pairs, rules, authority).

### 4.2 Modalities (fixed in the kernel)

A verb is a **modality applied to a base relation**. The modality set is fixed in the kernel. Dialects declare base relations only and cannot add modalities.

| Modality | Class | Example | Meaning |
|---|---|---|---|
| observed (bare verb) | Observed | `checkout CALLS ledger` | In the artifact, at this SHA |
| empirical (`LIKELY`) | Empirical | `checkout LIKELY CALLS ledger @ 90%`, from runtime traces | What happens, on evidence |
| `MUST`, `SHOULD`, `MAY`, `SHOULD-NOT`, `MUST-NOT` | Normative | `checkout MUST-NOT CALLS ledger` | What ought to be |

Surface rules (section 12.4, D2):

- **A bare verb always means observed.** Every other modality is written out, including on dialect and authority declarations, which are normative (`IMPLEMENTS MUST IS Relation`).
- **An indented continuation line inherits the header line's subject and modality.** A line may override the modality, and the language server shows the inherited one.
- **The stored form always records the modality explicitly.** Surface syntax never changes what is stored.
- **Rules match modalities with modality variables**: `?a ?m REQUIRES ?c` matches observed or empirical claims, and the class of the conclusion is computed by chaining (section 4.3).

- **One composed verb, one class.** This keeps resolution mechanical.
- **One base relation, many classes.** Because the base relation is shared, claims in different classes can be compared directly (section 4.3). This is why composition is used instead of separate verbs linked by subsumption.
- **Deontic relations are built in**: `MUST p` implies `MAY p`; `MUST-NOT p` is the same as `NOT MAY p`; `MUST p` together with `MUST-NOT p` is a conflict. Conflicts are detected mechanically.

### 4.3 The claim algebra

The kernel defines two operators over claim classes. Because the modalities are fixed, the algebra is **universal across all stores**. Only the base relations differ between dialects.

**Confrontation**: two claims about the **same base relation and endpoints** meet.

| | Observed | Empirical | Normative |
|---|---|---|---|
| **Observed** | Agreement, or a contradiction to re-verify (usually a scope or SHA mismatch) | **Verification**: the empirical claim is confirmed or refuted; the result is observed | **Compliance verdict** (`SATISFIES` / `VIOLATES`), observed |
| **Empirical** | (see above) | Corroboration or contradiction, empirical (independence partitions apply) | **Likely** compliance or violation, empirical; may raise a challenge against the norm |
| **Normative** | (see above) | (see above) | **Norm conflict**, normative; escalates to authority |

This table is the default, not a fixed axiom. It is contributed by root laws on the `confront` hook (section 4.7): `law/confront` supplies every cell except empirical against empirical, which `law/independence` supplies. A plug-in kernel may add cells, and new outcome kinds, for relations it declares. The most specific cell wins: an exact relation, then a relation it extends or aliases, then the default. Replacing a cell for a relation the plug-in does not own needs an explicit `HAS overrides: law/confront @scope:...`. Every outcome is a write and passes admission like any other, so a new cell can never bypass authority.

**Chaining**: premises about **different facts** combine in a rule. A class has two dimensions: epistemic (observed < empirical) and deontic (yes / no).

1. **Uncertainty propagates.** The epistemic class of a conclusion is the maximum over its premises. An observed conclusion requires all-observed epistemic premises *and* a deterministic rule. A normative premise selects which facts a rule applies to; it does not weaken the conclusion's epistemic class. Rules cannot manufacture certainty.
2. **No "ought" from "is".** A normative conclusion requires at least one normative premise. Rules, and therefore agents, cannot manufacture norms out of facts. Norms enter only through authority.
3. **Verdict verbs consume the norm.** `SATISFIES` and `VIOLATES` take one normative premise and produce a non-deontic conclusion. Its epistemic class comes from the other premises: normative with observed gives an observed verdict (checkable at a SHA, effectively a lint rule); normative with empirical gives an empirical verdict. A verdict keeps a support link to its norm, so retracting the norm retracts the verdict.

Consequences:

- **Rules are class-checked when declared.** A rule whose conclusion class cannot be derived from its premise classes is rejected before it fires.
- **Claims are type-checked on write, by source.** Ill-typed claims from deterministic extractors and rules are rejected. Ill-typed claims from agents and pairs are demoted to suggestions for review.

### 4.4 Example: a coding dialect

Illustrative claim syntax:

```text
dialect/code MUST IS Dialect
  EXTENDS dialect/core

IMPLEMENTS MUST IS Relation
  HAS gloss: "X fulfils the contract defined by interface Y"
  DOMAIN Class, Module
  RANGE Interface, Contract
  INVERSE IMPLEMENTED-BY
  ADMITS observed, MUST
  HAS scope: commit
  ASSERTED-BY extractor:lsp @modality:observed

REQUIRES MUST IS Relation
  HAS gloss: "X cannot function without Y being available"
  DOMAIN Module, Service, Symbol, Capability
  RANGE Capability, Module, Service
  INVERSE REQUIRED-BY
  ADMITS observed, empirical, MUST, MUST-NOT
  HAS scope: commit
  HAS property: transitive

PROVIDES MUST IS Relation
  HAS gloss: "X offers capability Y to other components"
  DOMAIN Module, Service
  RANGE Capability
  INVERSE PROVIDED-BY
  ADMITS observed, empirical
  HAS scope: commit

; OWNS is defined by the root kernel (section 4.7); the dialect only makes its scopes ownable
Service MUST EXTENDS Scope
Path MUST EXTENDS Scope
Domain MUST EXTENDS Scope

DEPENDS-ON MUST IS Relation
  HAS gloss: "X's requirements are satisfied by Y (derived through capabilities)"
  DOMAIN Module, Service, Symbol
  RANGE Module, Service
  INVERSE DEPENDED-ON-BY
  ADMITS observed, empirical, MAY, MUST-NOT
  HAS scope: commit

NEEDS MUST ALIAS REQUIRES
```

How the four relations behave:

- **`IMPLEMENTS`**: an observed claim (from LSP) confronting `MUST IMPLEMENTS` gives an observed verdict. "All payment adapters must implement `IdempotentClient`" becomes a CI-checkable rule.
- **`REQUIRES`**: one relation that can be known statically (observed: imports, DI registration), at runtime (empirical), or as a layering norm (`MUST-NOT REQUIRES`). An empirical requirement with no matching observed one is a **hidden dependency**, which is a useful finding in itself.
- **`PROVIDES`**: pairs with `REQUIRES` to form a satisfaction relation. `?a ?m REQUIRES ?c, ?b ?n PROVIDES ?c => ?a max(?m, ?n) DEPENDS-ON ?b` inherits its class by the chaining rules: satisfaction at the observed level means the code is wired; at the empirical level it means it actually works. A `REQUIRES` with no provider is a health violation; one with several providers is an ambiguity worth surfacing.
- **`OWNS`**: not declared here. It is defined by the root kernel, because the engine's authority gating cannot depend on a vocabulary a store could redefine (section 4.7). The dialect only declares which of its types are scopes that can be owned. `OWNS` is inherently normative, which is why it anchors authority (section 8.6). Chained with an empirical "flaky" claim, the norm only selects who is accountable. The conclusion is empirical (`LIKELY INVESTIGATES`), never a `SHOULD`, and never observed (section 12.4, D6).

### 4.5 Core dialect

Every store extends `dialect/core`: `IS`, `HAS`, `ALIAS`, `SUPERSEDES`, `CONTRADICTS`, `DEFINES`, `SATISFIES`, `VIOLATES`, plus the meta-relations in section 4.7. `PART-OF` is a root-kernel relation, because `OWNS` inherits down it and a store must not be able to redefine that hierarchy. Structural edges (lineage, support, pins) are deliberately **not** relations. They are not beliefs, so they never appear in a dialect.

### 4.6 Self-hosting

A dialect definition is a set of **claims** written with core meta-relations. The same is true of rules, generative-function registrations, actions, authority, and resolution policies. The engine is a small interpreter over one uniform substrate. Claims are the only authoring surface (section 4.8 covers tooling).

What follows from this:

- **Dialect claims are normative.** A relation declaration says how the store must interpret a verb. So:
  - **Dialect changes are authority-gated automatically.** A normative write needs `OWNS` authority over the store scope. No separate mechanism is needed.
  - **Agents cannot invent verbs.** "No ought from is" means no chain of observed or empirical premises can conclude a relation declaration. Agents *propose* verbs, and the proposal is routed to authority like any other normative suggestion.
  - **Dialect evolution is belief evolution.** Declarations have history, `as_of`, provenance, retraction, and `why`. "What did `REQUIRES` mean when this claim was written?" is an ordinary `as_of` query.
- **Confrontation applies to the dialect itself.**
  - Observed against normative: a stored claim using `REQUIRES` with a `Team` subject yields an observed `VIOLATES dialect/code` verdict. Type-checking on write is this confrontation, run eagerly.
  - Empirical against normative: if extractors or pairs repeatedly reach for a relation the dialect lacks, that is empirical evidence of a vocabulary gap. It becomes a challenge to the dialect, routed to its authority.
- **Dialect health checks are ordinary shape rules**: a relation without a gloss, an inverse declared on only one side, a domain type that does not exist, or `OWNS` admitting `observed` are all violations of meta-level `EXPECTS` claims.
- **Evolution never rewrites history.**
  - **Rename** (`RENAMED-TO`): old claims keep their verb, and both names read one belief series.
  - **Split**: for example `REQUIRES` into `REQUIRES-BUILD` and `REQUIRES-RUNTIME`. Old claims stay put and remain visible under the parent. Re-extraction or review re-files them over time.
  - **Deprecate** (`DEPRECATES`): new writes are refused; old claims stay readable.

**Stratification.** Changing vocabulary mid-derivation is the classic self-hosting hazard.

- The dialect stratum is evaluated before the data stratum. Each derivation run pins a **dialect fingerprint** (a hash of the current dialect claims).
- Every claim records the dialect fingerprint it was written and checked under.
- After a dialect change, only claims that use affected relations are re-checked. This is a taint closure over the dialect, using the same machinery as section 8.5.

Cross-store federation (deferred) becomes **dialect translation**: aligning one store's base relations to another's. The shared kernel algebra makes this tractable.

### 4.7 Kernel and bootstrap

Self-hosting needs a fixed point. Something must define `IS`, `Relation`, `DOMAIN`, and `ADMITS` before anything can be declared with them.

- **Kernel contents**:
  - the meta-relations (`IS`, `HAS`, `DOMAIN`, `RANGE`, `INVERSE`, `ADMITS`, `ASSERTED-BY`, `EMITS`, `EXTENDS`, `ALIAS`, `RENAMED-TO`, `DEPRECATES`, `EXPECTS`);
  - the authority vocabulary: `OWNS` (normative only, inherited down the scope hierarchy), `PART-OF` (the hierarchy it walks), `Scope`, and `store`. Every kernel in a store is a scope that belongs to `store`, so ownership of `store` covers all of them unless a more specific `OWNS` overrides it. Genesis and delegation are in section 8.6;
  - the fixed modality set and the reserved `modality` context key;
  - the source kinds, the source properties `deterministic` and `anchor`, and the grant admissibility rule (section 4.9);
  - the implementation-specifier grammar and fingerprint procedure (section 4.9);
  - the claim algebra;
  - the hooks of the write and read paths, and the laws bound to them (below).
- **Membership rule**: a term is in `kernel@1` if and only if the engine core or a root law reads it. `law/closure` checks this on every start and in CI. It flags terms nothing reads (they belong in a dialect or plug-in) and terms read but not declared. On this basis `Group`, `Path`, and `SAME-AS` live in `dialect/core`, and the recipe contract for generative derivation, including the signature grammar, is the `kernel/generative` plug-in (section 5.5).
- **Bootstrap**: the kernel is *described* in itself (for example `DOMAIN DOMAIN relation`, `DOMAIN RANGE type`). Its *behavior* is a set of **laws**, and each law is a pinned artifact, exactly like an extractor: `HAS implementation:` with a fingerprinted specifier, plus `HAS conformance:` naming the tests it must pass. The prose rule on a law is a gloss; the pin is what runs (section 12.4, D11).
- **Engine core**: the only unpinned code. It resolves and checks pins (the specifier grammar and fingerprint procedure), hosts laws as WebAssembly components, dispatches hooks in their declared order, composes verdicts, logs proposals, and talks to the engine ports (section 10). It is the trusted base in the same sense as the genesis claim (section 8.6).
- **Hooks**: declared as claims in `kernel@1`, in pipeline order: `parse`, `key`, `register`, `fire` (a rule firing), `confront`, `admit`, `commit`, `react` (after commit), `replay`, plus `resolve` for the read path (belief ranking and projection). A hook is one of four kinds:
  - *computing*: returns a value, and exactly one law is bound;
  - *verdict*: returns a verdict, and many laws attach and are composed;
  - *table*: laws contribute cells, and the most specific cell wins;
  - *effect*: fires after commit, asynchronously and at least once. **Producers** bind to it, never laws, and its only output is new proposals (section 5.5).

  Plug-in kernels cannot add hooks.
- **Verdicts**: one law evaluation returns exactly one verdict: `pass`, `cap`, `demote`, `hold`, `reject`, or `split`.
  - Severity runs `reject > hold > demote > cap > pass`, and the most severe verdict wins. Every verdict is recorded in the claim's `why`.
  - `split` means the subject is composite under that law. Each part is evaluated again by the same law, and each part must be strictly smaller than the input.
  - A capped write re-enters admission as a new write, so the fallback to `#suggested` comes from a second law, not from the engine.
- **Stability**: `key`, `commit`, and `replay` laws are *frozen*. Changing one re-keys or re-times the store, so it needs a migration. Other laws are *upgradable*: a new pin applies from a revision forward, and each commit records the law fingerprints that admitted it.
- **Overrides**: `L HAS overrides: law/X @scope:S` replaces law X's verdict with L's for inputs inside S. The store owner accepts it by installing the kernel that declares L. A frozen or core law can never be overridden.
- **Self-consistency check**: resolve every law pin, verify its fingerprint, and run its conformance suite against the kernel's self-description, like a stage-two compiler build matching stage one. This runs on every start and in CI; a start may take a pass recorded by the same engine build for the same law, suite and kernel (D11).
- **Root laws by hook** (the full declarations are in `kernel-draft.md`):

  | Hook | Laws |
  |---|---|
  | `parse` | the claim, rule, and signature grammars |
  | `key` (frozen) | `law/claim-key` |
  | `register` | `law/grant-kind`, `law/install`, `law/grant-admissibility`, `law/rule-authority`, `law/type-check-declare`, `law/chain`, `law/expects`, `law/closure` |
  | `fire` | `law/rank`, `law/confidence` |
  | `confront` | `law/confront`, `law/independence` |
  | `admit` | `law/genesis`, `law/admits`, `law/type-check`, `law/acyclic`, `law/normative-write`, `law/delegation`, `law/continuity-norms`, `law/lineage`, `law/review` |
  | `commit` (frozen) | `law/valid-time`, `law/existence` |
  | `react` | none; plug-in producers bind here |
  | `replay` (frozen) | `law/replay` |
  | `resolve` | `law/belief`, `law/projection` |

  Two laws that used to have a declaration-time half and a write-time half are now split into two laws: type-check becomes `law/type-check-declare` and `law/type-check`, and chaining becomes `law/chain` and `law/rank`. Numbers the laws use, such as the review budget, the evidence bar, and the similarity at which two contexts count as one partition, are policy attributes read from claims, so a store tunes them without a new kernel. The specifier grammar and the fingerprint procedure are the engine core, not pinned laws. A law that fails to resolve blocks its hook, so writes are held rather than admitted unchecked.
- **Immutability**: a store may read kernel claims but never write them. Kernel claims belong to a **system principal** whose scope sits above every store. Nobody can redefine `IS` or add a modality locally.
- **Versioning (now)**: the kernel ships with Taggart releases as `kernel@N`, published as a signed bundle of claims under the system principal. Each store declares which kernel it targets.
- **Versioning (long-term)**: a system-level authority scope above all stores, using the same claim mechanics. Because the kernel is already claims under a system principal, a release becomes one decision by that authority, and the move is a configuration change rather than a migration.

### 4.8 Authoring and tooling

Claims-only authoring depends on fast, integrated editor support. Self-hosting makes that cheap, because the language server reads the store's dialect claims instead of having its own model of the language.

- **Grammar (kernel-level)**: one tree-sitter grammar for claim syntax (subject, modality + verb, object, contexts, tags, confidence, comment). The kernel fixes the syntax and modalities, so the grammar does not change when a dialect does. It powers highlighting in VS Code / Cursor and other tree-sitter editors.
- **Language server (dialect-driven)**: a thin layer over the Taggart engine, using the same parser and checks.
  - **Completion**: verbs from the active dialect, filtered by the subject's type (domain), then the object's type (range).
  - **Hover**: the relation's gloss, admitted modalities, class, and who may assert it.
  - **Go-to-definition**: from a verb to its relation-declaration claim.
  - **Diagnostics**: the observed-against-normative confrontation, run live (ill-typed domain or range, a modality the relation does not admit, an unknown verb with the nearest-gloss suggestion).
  - **Semantic tokens coloured by claim class**: observed, empirical, and normative verbs are visually distinct.
- **Dialect files get the same support**, driven by the kernel's meta-relations.

### 4.9 Sources, extractors, and grants

`ADMITS` on a relation says which modalities the relation *can* be used with. `ASSERTED-BY` says which sources *may* write it in each modality. The kernel checks every grant against the source's properties.

#### Grants

A grant is a claim on a relation:

```text
IMPLEMENTS MUST ASSERTED-BY extractor:lsp @modality:observed
REQUIRES MUST ASSERTED-BY pair, agent @modality:empirical
```

- The object is a **source**: an entity of a kernel-defined source kind (below).
- `@modality:<value>` is a context qualifier that limits the grant to one modality. `modality` is a kernel-reserved context key, and its values are the fixed kernel modalities.
- Grants are **normative**. Writing one needs the store's authority (the `OWNS` holder of the `store` scope). Agents can propose grants but cannot write them.

#### Source kinds and properties (kernel)

- **Kinds**: `Human`, `Agent`, `Pair`, `Extractor`, `Connector`, `Producer`, `Rule`, `SystemPrincipal`. A `Producer` is plug-in code that reacts to committed writes and proposes new ones, with its own inference and credentials (section 5.5). Generative output is written by whichever agent, pair, or producer refreshes a node. There is no separate authority kind: authority is whoever holds `OWNS` on a scope (section 8.6).
- **`deterministic`**: whether the same input always produces the same claims.
- **`anchor`**: what the source reads.
  - `artifact`: a revision or SHA, and nothing else;
  - `runtime`: runtime evidence such as traces, logs, or metrics;
  - `derived`: rules and the engine's own checks, which read other claims;
  - `none`: humans, agents, and anything else.

**Admissibility rule.** A grant with `@modality:observed` is valid only if the source is `deterministic: true` **and** `anchor: artifact`. Determinism alone is not enough. A trace connector can be perfectly deterministic, but it measures runtime behavior, not the artifact, so it qualifies only for empirical. LLM-backed extractors are never deterministic, so they can never be granted observed. A rule (`anchor: derived`) qualifies when it is deterministic, and its conclusion is observed only when every premise is.

**Lineage rule.** The grant says a source *may* write observed claims. Each individual claim is observed only if its anchor has **lineage to the genesis claim**: a chain back to genesis made only of authority acts (anything backed by `OWNS`, such as trusted refs, grants, source registration, and acceptance) and deterministic transformations (extractors, rules, engine checks). The chain breaks at any non-deterministic source that no authority vouched for, such as an agent write, a generative refresh, or a pair's edit. A claim whose anchor lacks lineage is capped at empirical. This is a chain of trust, like X.509; section 12.4 (D5) has the details.

#### Source registration (store)

The store registers concrete sources as ordinary claims. Registration is normative, so it needs authority.

```text
extractor:lsp MUST IS Extractor
  HAS implementation: `git+https://github.com/rfsmart/taggart-lsp-extractor.git#4f1e2c9@sha256:9f2c...`
  HAS deterministic: true
  HAS anchor: artifact
  HAS input: File #lang:typescript
  EMITS IMPLEMENTS, CALLS, IMPORTS

extractor:openapi MUST IS Extractor
  HAS implementation: `@rfsmart/taggart-extractor-openapi@1.2.0@sha256:ab12...`
  HAS deterministic: true
  HAS anchor: artifact
  HAS input: File #glob:**/openapi.yaml
  EMITS PROVIDES

connector:datadog-traces MUST IS Connector
  HAS implementation: `@rfsmart/taggart-connector-datadog@0.4.0@sha256:c3d9...`
  HAS deterministic: true
  HAS anchor: runtime
  EMITS LIKELY CALLS
```

The object of `EMITS` is a composed verb, so a bare `EMITS CALLS` declares observed output, and `EMITS LIKELY CALLS` declares empirical output.

Executable code is never stored as claims. Only its identity (the implementation specifier) lives in the store.

#### Implementation specifiers

`HAS implementation:` follows **package.json dependency semantics**, with a required `@<algorithm>:<digest>` fingerprint on the end. One claim therefore holds both the specifier (the package.json part) and the integrity hash (the lockfile part). Because claims are append-only, the claim history is the lockfile, and upgrading means appending a new claim. For a source, the most recently asserted `HAS implementation:` is the one that runs, whichever install wrote it, and likewise for `HAS config:`.

| Form | Example | Notes |
|---|---|---|
| Package | `@rfsmart/taggart-extractor-openapi@1.2.0@sha256:...` | Resolved against the store's registry (`store HAS registry: ...`, which needs authority) |
| Remote (git) | `git+https://github.com/org/repo.git#<commit>@sha256:...` | `git+https` or `git+ssh`. The ref should be a commit SHA; the fingerprint catches drift on moving refs either way |
| Local | `file://./extractors/openapi@sha256:...` | Relative to the store root; mainly for development |

**Parsing.**

- The value is quoted in backticks, because `@` already means a context or a confidence in claim syntax, and scoped package names start with `@`.
- The fingerprint is split off at the **last** `@<algorithm>:`. The algorithm prefix makes this unambiguous even with scoped names.
- `sha256:` is the default algorithm. Others (for example `sha512:` or npm-style integrity strings) are accepted, so the hash algorithm can change later.

**Fingerprint procedure** (the same for all three forms):

1. **Resolve** the specifier: fetch and unpack the package tarball (its `package/` directory), read the local directory, or, for git, clone the repository bare and read the pinned commit's tree straight from git's objects, so no checkout setting (line endings, filters) can change the bytes.
2. **Pack** it into the canonical artifact: a ustar archive of the regular files, sorted by path, with mtime, uid and gid zeroed and each mode normalized to `0644`, or `0755` when the file is executable. `.git` is left out. A symlink or a submodule is refused rather than followed.
3. **Hash** the packed artifact and compare the result with the fingerprint.

The runner (`crates/taggart-runner`) caches resolved artifacts **by fingerprint**. Two stores that register the same fingerprint share one cached artifact, however the specifier was spelled. An artifact is staged, hashed, and only then moved into the cache, so a mismatch leaves nothing behind. Its `taggart.json` names what it runs: a `process` command (the JSON-lines protocol `taggart-source/2`) or a `wasi` component (`wit/source.wit`), for an extractor or a producer.

**Rules.**

- **Fingerprints are mandatory for any source that writes**, whatever its kind. Reproducibility is what makes an observed grant meaningful, and exact artifact identity makes taint closure and calibration precise.
- **Exact versions or commits only.** A semver range alongside a fingerprint contradicts itself, so ranges are rejected when a source is registered.
- **A mismatch disables the source.** If the resolved artifact does not match its fingerprint, the source does not run, a health violation is raised, and nothing is written.
- **`file://` without a fingerprint is allowed only in dry-run mode** (counterfactual, writes nothing). During development the hash changes on every edit.
- **Version is derived, not declared.** For package and git forms, the version or commit comes from the specifier. Every emitted claim's provenance records the source name, the resolved version or commit, and the fingerprint. The source name is stable, so belief series continue across upgrades; the fingerprint gives taint closure an exact target (for example "everything written by `extractor:openapi@sha256:ab12...`"). Each write of an extractor run records `<version>@sha256:<fingerprint>` (`sha256:<fingerprint>` for `file://`) as the tool in its write context, not in the claim, so the claim's key does not change; `why` and `about` show it by source, and `taint {source}` (`:taint SOURCE[@sha256:FP]`) lists the live claims a source, or one artifact of it, asserts and everything that rests on them.

#### Adding a new ETL (end-user flow)

1. **Implement the extractor contract** (an engine SDK interface).
   - Input: revisions of matching node types, or external records for a connector. An extractor declares what it runs on with `HAS input:`: `Tree` (a source tree, as `:snapshot` records it), `File` (any other revision), or a type, each narrowed by `#glob:<node-glob>`; and with `HAS after:` the extractors that run first on the same revision.
   - Output: claims in the store's dialect only, each with a source span (`@src:rev#L10-L42`, or a trace ID).
   - Idempotent by input digest: unchanged inputs are skipped.
   - Declares its emitted relations and its `deterministic` and `anchor` properties.
   - **Bounded invocation** (section 5.5): invoked once per revision or per external record, with large inputs chunked. It is pure, does not read the store beyond its input, and does not write directly; the engine commits what it returns.
2. **Publish** it as a package, a git commit, or (during development) a local directory.
3. **Extend the dialect** if needed. New relations go through `propose_relation` and are routed to authority.
4. **Register the source and request grants**, with a fingerprinted implementation specifier. The kernel checks admissibility when the grant is written. For example, `CALLS ASSERTED-BY connector:datadog-traces @modality:observed` is rejected because the connector is `anchor: runtime`.
5. **Dry-run** in a counterfactual view. Review the claims it would add, the **confrontations** it would trigger (new observed claims verifying or refuting existing empirical ones), shape violations, and how many existing claims would change. The authority approves from this review.
6. **Operate.** The source joins the per-revision pipeline (section 5.4).
   - **Upgrade**: append a new `HAS implementation:` claim, dry-run it against the previous fingerprint, and get approval.
   - **Bug found**: taint closure over the bad fingerprint, a counterfactual view that excludes it, then retract or re-run.
   - **Calibration**: the source's refutation rate per relation and modality feeds resolution policies like any other source's.

---

## 5. Derivation

There are two kinds of derivation. They are stratified, so they alternate without looping.

### 5.1 Deductive rules

Rules are cheap and deterministic, and their results are persisted.

- Form: `premises => conclusion`, forward-chained to a fixpoint. Rules are stored in the store as data, identified by a digest of their normalized text.
- **Lineage**: a derived claim has `BECAUSE` edges to the specific premise rows that fired it and a `VIA` edge to the rule.
- **Confidence**: `rule_conf * product(premise_conf)` (noisy-AND). When several paths reach the same conclusion, the strongest wins (max, not a sum).
- **Well-founded support**: support is recomputed on every firing. When a premise is retracted, everything that depends on it is retracted too, and mutually supporting cycles cannot keep each other alive.
- **Incremental**: rules re-fire only when rows newer than their watermark could change what they match.
- **Stratified by type**: the graph of which types each rule reads and produces must be acyclic unless the store declares a depth limit.
- **Class-checked**: when a rule is declared, the chaining rules (section 4.3) must be able to derive its conclusion class from its premise classes. Otherwise it is rejected.
- **Type-checked**: each relation position accepts the union of its declared types, and a value fits if its type extends at least one of them. A variable must fit every position it appears in. A rule is rejected if no type can.
- **Negation**: `UNLESS` is stratified. Over a closed-world relation it can support an observed conclusion. Over an open-world relation it caps the conclusion at empirical ("no evidence found", not "proven absent").
- **Node-creating heads**: `Finding(?a, ?b)` creates a node for this rule, keyed by the rule's label, the type, and the arguments. `ConsumerGroup[?p]` names a shared accumulator, keyed by the type and the arguments only.
- **Authority and provenance**: a rule runs under the authority of the kernel that executes it. Registering it acts as the grant for its head relations. Section 12.4 (D6) has the details.

### 5.2 Generative derivation: integrate and derive

Generative outputs are LLM-written, costly, and nondeterministic. **Taggart never produces them.** It knows which derived nodes exist, what each should be built from, and when each is stale, and it tells readers. A consuming agent that needs a fresher node refreshes it, and Taggart admits the refresh against the node's contract (section 12.4, D13).

Merges are not git merges. They are typed transformations of their inputs into a new datatype, and they follow entropy-aware rules:

- **integrate** targets joint information `H(A,B)`: a higher-fidelity result that keeps everything in both inputs and stores the shared part once. Example: summary + document -> document with abstract. It usually **supersedes** its inputs.
- **derive** targets mutual information `I(A;B)`: a smaller, lower-resolution node holding only what the inputs share. Its embedding sits close to both inputs, which anchors a strong relationship between dense documents. It **never supersedes** its inputs, and it is effectively a **reified edge**.
- **analyze** reports what its inputs show as claims, not as a new datatype. Its output is a `Findings` revision of claim text, and each claim in it is proposed as a **finding** under the producer's own identity and grants. Its recipe names a system prompt, pinned by content hash, that teaches the claim syntax and the relations the producer may write. Findings are empirical at most, anchored to the refresh revision, and closed-world per output node: the next refresh of the node retracts the findings it no longer reports. A node's own findings are left out of its basis, and out of what its next refresh is told the store already holds. Otherwise they would stale the node, and the next refresh, seeing them as known, would report nothing and retract them.

Properties:

- **Types form a fidelity lattice.** integrate moves up (a join), derive moves down (a meet). Recipes for integrate aim at commutativity, associativity, and idempotence, for example by sorting inputs by content hash, so results converge regardless of the order agents refresh in.
- **Recipes are data.** A **recipe** is a pinned, content-hashed spec: the instructions, the output type and schema, the signature, what it reads, and how an output is verified. Every refreshed revision records the recipe hash, its basis (the input revision hashes it read), and its producer, like a Nix derivation. Replay reads recorded revisions and never re-runs anything.
- **Loose fulfillment.** Any producer granted for the output type may refresh: an agent in a session, a pair, or a scheduled job. The producer is provenance, not identity. Verification gates each refresh and calibration (section 8.5) weights producers over time.
- **Self-verification.**
  - derive: is the output's embedding closer to each input than the inputs are to each other? Taggart runs this check on admission.
  - integrate: can each input be reconstructed from the output? This needs a model, so Taggart cannot run it. On pinned nodes it is advertised as **verification due**, and a consumer that performs it writes the result as an empirical claim about the revision.
  - analyze: each finding is admitted like any other write, through grants, existence and type checks, and the empirical cap. A finding that fails is rejected or demoted to `#suggested` on its own; the refresh stands. The prompt only lowers the rejection rate. Source text can try to steer the model, so a producer's grants should stay narrow.
- **Guards**: level caps, fan-out caps, bounded bases, and early cutoff keep derived structure linear in the number of base nodes (section 5.5).

### 5.3 Store-defined rules drive derivation

Derivation follows rules declared by the data source. Rules are claims too (section 4.6). A rule head that names a recipe **declares a derivation dependency**: the node derives from these inputs by this recipe. Nothing runs when it fires. Illustrative example for a coding store:

```text
; deductive: capability-level dependencies
; ?m and ?n range over observed and empirical; the head's class is computed by chaining
rule/capability-deps MUST HAS rule: `?a ?m REQUIRES ?c, ?b ?n PROVIDES ?c => ?a max(?m, ?n) DEPENDS-ON ?b`

; each consumer edge is one member of the pattern's group node
rule/pattern-consumers MUST HAS rule: `?s ?m USES ?p, ?p IS Pattern => integrate(recipe/consumer-group, ConsumerGroup[?p], ?s)`
  HAS output: ConsumerGroup

; extractor:cluster (kernel/cluster) writes cluster membership as empirical facts; each member folds into the domain node
rule/domain-identification MUST HAS rule: `?k LIKELY IS Cluster, ?g LIKELY IN ?k, ?k LIKELY HAS cohesion: ?c, ?c > 0.7 => integrate(recipe/domain, Domain[?k], ?g)`
  HAS output: Domain
  HAS pins: inputs
```

- **One node per pattern, one member per consumer edge.** `ConsumerGroup[?p]` is the shared node keyed by the pattern. A new consumer makes one path of the node's reduction tree stale (section 5.5), never the whole group, and never O(consumers^2) pairwise nodes.
- **Cluster detection is not generative.** Finding clusters is an unbounded computation, so a deterministic extractor (`extractor:cluster`, from the `kernel/cluster` plug-in) does it over the index and writes the result as empirical facts: `?k LIKELY IS Cluster`, `?g LIKELY IN ?k`, and `?k LIKELY HAS cohesion: 0.83`. A cluster fact qualifies only when it can be rebuilt from the content and the model, with no runtime observation and no generative producer. A cluster's id is minted and kept by Jaccard continuity (D1). Generative refreshes only name and summarize a cluster, by folding its members in.

Accumulator nodes are written `Type[key]` (D6, section 12.4). Cluster predicates are ordinary empirical premises (D8), so `Domain[?k]` is bound to a specific cluster.

### 5.4 The post-processing pipeline (per new revision)

1. A revision arrives, and its content digest changes.
2. Extraction re-runs for that revision. Claims carry a source span pointing at the revision. Because the extractor's source stamp is stable across re-runs, re-extracted facts continue their existing belief series.
3. Claims the new revision no longer supports are retracted at 0%.
4. Rules re-fire incrementally, support is recomputed, and retractions cascade. Derivation dependencies are updated.
5. The index updates, and derived nodes whose basis changed are marked **stale**.
6. The materialized belief graph refreshes for the claim keys that changed.

Extraction is queued, not run inline: recording a revision queues each extractor whose `HAS input:` it matches, other than the one that wrote it, on the store's job queue, so a reopen keeps what is queued (`law/extraction`, a core law). `run_jobs` (`:jobs`) runs them oldest first, each after the extractors it names with `HAS after:`, through the daemon's runner, as one operation (section 10.2). A queued revision that is no longer its node's head is skipped (the newer one is queued), as is one its extractor already ran on. Where an extractor fails on a revision, those that run after it are skipped there with one `health:` warning naming them, so `extractor:cluster` waits on the LSP extractors instead of proposing claims about modules that do not exist yet. `:extract` still runs one by hand.

Refresh contracts are offered only against **settled** revisions, so agents do not refresh against work in flight. A revision settles automatically (on a commit, a merge to main, or after a quiet period), or when an end user or agent requests it through `settle` (section 5.5). A session can `hold` a scope to defer settlement during a multi-step refactor.

### 5.5 Recipes, staleness, and refresh

Recipes are a plug-in capability: the `Recipe` type, the contract attributes below, the signature grammar, and the recipe and refresh laws live in `kernel/generative`, not the root kernel (section 4.7). The root kernel only knows that a non-deterministic write has no lineage and that recorded revisions are never re-run on replay.

The core rule: **a refresh never reads all pairs, never recurses without a bound, is never needed unless something its recipe reads has changed, and never has a basis that grows with the number of nodes.** Taggart spends nothing on generation. Its costs are extraction, rules, embeddings, and the index.

#### The bounded-refresh norm

> A refresh MUST have a constant-size basis: a fixed arity (one subject, or one pair, or at most k children of a reduction-tree node), with each input bounded in size. The basis is part of the refresh contract Taggart advertises, and admission rejects a refresh whose basis differs from it.

- **Fixed arity**: `A -> C` or `A, B -> C`. There are no set-valued inputs. The signature grammar in `kernel/generative` rejects `set<...>` types and arity above 2, so a non-conforming recipe is refused at registration.
- **Bounded input size**: each input is offered through the recipe's declared `reads` projection, capped in tokens. Large documents are offered as a chunk or summary tier, never whole.
- **Declared basis**: a refresh names the input revision hashes it read. A producer may read more for its own purposes, but only the declared basis is recorded, and only the basis decides freshness. This keeps staleness precise and memoization honest.
- **Scope**: the norm applies to refreshes, extractors, and connectors (extractors and connectors run once per revision or per external record, with large inputs chunked). Deductive rules are exempt: they are deterministic, run inside the engine, are incremental through joins and watermarks, and turn claim changes into dependency and staleness updates.

#### Where the blowup comes from

1. **Pairwise candidates, O(n^2)**: a binary recipe applied across n nodes of compatible types.
2. **Recursion, another factor of n**: outputs are nodes, so they become inputs. Derived-of-derived builds an unbounded tower.
3. **Staleness cascades**: each revision stales the outputs it feeds, which stale their own outputs. Agent sessions can produce many revisions a minute.
4. **Multipliers**: per-team policy views, expensive verification, and unbounded fan-out per node.

Taggart no longer pays for any of these directly, but a store full of stale structure is useless, and refresh demand lands on agents. The controls keep the amount of derived structure, and the work to keep it fresh, linear.

#### Controls

**1. Selection can be wide. Bases are bounded.**

- A derivation dependency comes from a **rule match** or a **kNN candidate** (top-k per node from approximate nearest-neighbour search, O(n k)).
- **Trigger breadth is not limited.** A rule match may select as widely as `select * from source`. The bound is on each node's basis, not on selection: each match is one member of one node, so a wide selection yields many small refresh contracts, never one large one.
- **Wide matches are tracked lazily** as cursors (the rule, its watermark, and a position), not as millions of pre-materialized dependency rows.
- **Cross products get a lint warning.** Selecting pairs from two wide selections with no join key is almost always a mistake, so the language server and rule declaration flag it.
- **Fold into the hub, never enumerate pairs.** Group-level results are a **fold of binary `integrate` steps into an accumulator node** keyed by the hub (for example `ConsumerGroup[?p]`). **Pairwise derive between two peers needs a justification**, such as a genuine bridge between two dense documents.

**Folds use reduction trees.** An LLM folding one member at a time into a linear summary drifts, and joins cannot be undone when a member is removed. So folds keep a **reduction tree with fixed branching k**:

- Leaves are members. Interior nodes are partial results, each with its own revision and basis. Each interior refresh merges at most k children, so it stays within the bounded-refresh norm.
- Adding or removing a member stales only the path from that leaf to the root: **O(log_k m) refreshes** for a group of m members, and each is advertised separately.
- The tree has the same shape as RAPTOR's summary trees, so the interior nodes also improve retrieval.
- **A fold's accumulator must be one of two kinds**: (a) a collection of references to its members, which it does not read while building; or (b) a bounded aggregate that holds only the state from the previous step, like a sum. Something like an average over raw members, which needs every prior member, is not allowed.

**2. Recursion is bounded by levels and fan-out.**

- **Level**: an output's level is one more than the highest level among its inputs. Each recipe declares the levels it accepts, and the store declares a maximum level L. A fold's level, and the level of every interior node in its tree, is one more than the highest member level. Adding members never raises it.
- **Fan-out cap b**: a node can be an input to at most b outputs per recipe, selected by score.
- Together these bound derived nodes at **n * b * L, linear in n**.
- **Derive must pay for itself**: a derive refresh is admitted only if verification shows a measurable gain (the bridge makes its inputs closer than they already were).

**3. Staleness uses early cutoff and declared reads**, following incremental build systems (Salsa, Shake, Bazel).

- **A node is fresh at a basis**: `hash(recipe hash, the parts of each input revision the recipe reads)`. If that hash is unchanged, the node stays fresh.
- **The recipe declares what it reads** (`reads`), for example only the abstract and the `USES` claims. Edits to anything else do not stale the node. This is the biggest lever against churn.
- **Stop propagating when nothing changed**: if a refreshed output hashes the same as before, or its embedding moved less than epsilon, nodes downstream stay fresh.
- **Recompute only what a write touched**: each commit, recorded revision, and opened or closed claim marks the nodes it touches. After it, the engine recomputes the basis of each touched derived node and of each derived node that reads one, and keeps every other node's basis as it was. A change to the derivation structure (a `DERIVES-FROM` claim, a normative claim, a law, a prompt, or the embedder) recomputes every node.
- **Settlement**:
  - **Automatic**: on a commit, a merge to main, or after a quiet period.
  - **Requested**: an end user or agent calls `settle(scope)` when it needs refresh contracts on current heads now, for example before a review or a handoff.
  - **Hold**: `hold(scope)` defers settlement for a scope during a multi-step change. It is scoped to the requesting session and lapses when the session ends or the hold expires.
  - **Recorded** as a claim (`session/<id> SETTLED <scope> @rev:<head>`) with the requester's provenance, so "what was current when this was derived?" is answerable.

**4. The multipliers are removed.**

- **Outputs do not depend on policy.** Recipes read only the episodic layer and universally resolved observed claims, or declare that they read under the org policy. Team policies filter outputs; they never re-derive them.
- **Verification is tiered.** The embedding check runs on every refresh, in Taggart. The reconstruction check for integrate runs only when a consumer performs it, and it is advertised as due on pinned nodes.
- **Demand-driven by construction.** A node is refreshed only when a consumer decides it needs it. Nodes nobody reads stay stale, which costs nothing. Keeping pinned nodes fresh without an interactive reader is an open question (section 13).

**5. Refresh is a governed write.**

- **Compare-and-set on the basis.** The first refresh to commit makes the node fresh at that basis. A second refresh for the same basis is rejected as already fresh, so concurrent agents waste at most one generation.
- **Grants.** Writing `REFRESHES` for an output type needs a grant (`kernel/generative`). A store can restrict who may refresh which types, for example only pairs for `Domain`.
- **Abuse controls.** Refreshes count against the per-principal rate caps (D9). A refresh that fails verification is rejected and still counts. Calibration down-weights producers whose refreshes are later contradicted.

#### Staleness on the read path

Every read of a recipe-backed node returns its freshness from the `resolve` hook (`law/freshness`):

```text
ConsumerGroup[pattern:idempotent-client]
  state: stale                              ; fresh | stale | missing
  since: rev 8f3a                           ; member sym:…#RetryClient~a91 added
  refresh:
    recipe: recipe/consumer-group@sha256:…  ; spec, output schema, verification
    mode: integrate (fold, branching 2)
    basis: [ConsumerGroup@r12, sym:…#RetryClient@a91]
    verification-due: false
```

A consuming agent uses the node as is, or refreshes it. It calls `refresh(node, basis, content)` with the recipe's output, and the write passes admission like any other: basis compare-and-set, grant, schema, embedding verification, and D9 rate caps. The new revision records the recipe hash, the basis, and the producer.

#### The contract, as claims

A recipe is a node of type `Recipe`. It is not a source: it runs nowhere. The producer of each refresh is the source, and because refreshes are non-deterministic and agent-written, they are **empirical at most** by the ordinary lineage rule.

```text
recipe/consumer-group MUST IS Recipe
  HAS spec: `blob:sha256:…`             ; the instructions a producer follows
  HAS output: ConsumerGroup             ; the output schema comes from the type
  HAS mode: integrate
  HAS signature: `ConsumerGroup, Symbol -> ConsumerGroup`
  HAS branching: 2
  HAS reads: `group.summary, symbol.signature, symbol.claims(USES)`
  HAS input-cap: 2k tokens
  HAS level: 0 -> 1
  HAS fanout: 3
  HAS verify: embedding
  HAS cutoff: `output-hash, embedding-epsilon 0.02`

recipe/domain MUST IS Recipe
  HAS spec: `blob:sha256:…`
  HAS output: Domain
  HAS mode: integrate
  HAS signature: `Domain, ConsumerGroup -> Domain`
  HAS branching: 2
  HAS reads: `domain.summary, group.summary`
  HAS input-cap: 2k tokens
  HAS level: 1 -> 2
  HAS fanout: 1
  HAS verify: embedding, reconstruction-on-pin
```

Contract fields:

- **spec, output**: what a producer is asked to do, and the type (and so the schema) it must return.
- **mode**: `integrate`, `derive`, or `analyze`.
- **signature**: arity 1 or 2, with no set-valued inputs. It is type-checked against the fidelity lattice: integrate must move up, derive must move down. An accumulator signature (`Acc, Member -> Acc`) marks a fold. An analyze recipe's output type extends `Findings`.
- **prompt**: for analyze, required: the `Prompt` node whose text, pinned as `file://PATH@sha256:HEX`, is sent verbatim first with every contract. Its hash is part of the recipe hash, so editing the prompt stales what it built.
- **branching**: the reduction-tree branching factor k for folds.
- **reads, input-cap**: which parts of each input the recipe uses, and the per-input token cap. They define the basis and keep it constant-size.
- **level, fanout**: the recursion bounds.
- **verify, cutoff**: whether a refresh is admitted, and when staleness stops propagating.
- **Currying**: a partially applied recipe binds the first input of a two-input recipe that is not a fold, and declares nothing else, so it takes its mode, spec, reads, input-cap and prompt from the base and never widens scope (`law/recipe-contract` refuses one that re-declares them, binds a node of the wrong type, or curries a one-input, fold, or curried recipe). A rule calls it with one input fewer:

  ```text
  recipe/summarize-for-billing MUST IS Recipe
    HAS curries: recipe/summarize-in-domain
    HAS binds: domain:billing
  ```

  Its hash is `hash(base recipe hash, bound node)`, and the bound node is the first input of every basis and contract, read like any input at its settled revision (its effective one, if derived), so a new revision of it stales everything the curried recipe derived.

#### Plug-in producers

A store can install code that generates. A **producer** is a source a plug-in kernel ships: pinned like an extractor, bound to the `react` hook, and triggered by committed writes. Summarizers, classifiers, and taggers are producers. The engine and the rules spec still generate nothing; they see only the producer's identity, triggers, and grants.

```text
producer:summarizer MUST IS Producer
  HAS implementation: `@acme/taggart-summarizer@1.2.0@sha256:…`
  HAS config: `blob:sha256:…`          ; opaque to Taggart; handed to the process unread
  HAS hook: react
  HAS matches: `became stale: recipe/consumer-group, recipe/domain`

REFRESHES MUST ASSERTED-BY producer:summarizer @modality:empirical
```

- **Triggers**: `matches` selects committed writes (for example new `Symbol` revisions, or claims using a relation) and staleness events, which fire when a commit makes a recipe-backed node stale. Delivery is asynchronous and at least once, in commit order per node.
- **It owns its inference.** Model choice, endpoints, and credentials come from the environment the deployment gives the process, and from its opaque `config`. None of it appears in claims, rules, or the log. Taggart does not know or check which model ran.
- **It writes only through admission.** Its output is proposals under its own identity, limited by the grants the store owner accepted at install. A refresh passes `law/refresh` (basis compare-and-set, schema, embedding check) like a consumer's. Every write has no lineage, so it is empirical at most.
- **It is bounded.** The basis compare-and-set makes a repeated delivery a no-op, level and fan-out bound recursion through its own writes, D9's rate caps apply to it as a principal, and its work is attributed to its kernel's author (D6).
- **It refreshes in parallel and commits in order.** A producer declares how many refreshes it runs at once (`concurrency`) and how many events it takes at a time (`batch_size`, by default its concurrency). The engine leases one partition of `became stale` events, builds contracts for those alone, and hands the partition over. The producer hands each result back in the order it was given, whatever order they finish in, so results commit in dispatch order. If the log moved while the partition ran and a node no longer advertises the basis its contract named, its result is dropped without being proposed; the node's newer event arrives in a later partition. Three failures in a row end the pass, counted across partitions. A process producer runs each refresh of a partition in a process of its own, started when first needed and kept for the next partition.
- **Failure is soft.** A missing or failing producer blocks nothing. Nodes stay stale, and interactive consumers can still refresh them. Contrast a missing law, which blocks the writes it matches (D11).
- **It is recorded, never replayed.** Each revision records the producer's fingerprint and the basis. Replay reads the revision; it never re-runs the producer (D7).

---

## 6. Projection, pinning, and retention

- **Generated output is recorded as revisions.** Each refresh is a new revision of its node, recorded with the recipe hash, the basis (input revision hashes), and the producer. Replay reads the recorded revisions and never re-runs anything (section 12.4, D7).
- **Retention follows dependency.** A generated revision is kept while any claim, retention pin, or other output depends on it. A revision nothing depends on is pure cache. It may be evicted, keeping only its hash and basis, and a later refresh records a new revision.
- **Pinned derived nodes** get the time axis. When their inputs change they go stale, and each refresh is recorded as a **new revision**. For example, you can ask how the Payments domain evolved over a quarter.
- **A retention pin is a claim, and pinning is support.** Pinning is a `PINS` claim from a principal to a derived node. At commit it becomes a support link, the way existence claims do (section 12.4, D14). Retention is well-founded: whatever is not reachable from base facts, axioms, or live pin claims is collected. Derivation only points toward inputs, so the pin graph is a DAG. (A revision pin, `@rev:`, is a different thing: it fixes a claim reference to one revision; see D3.)
- **Pin authority**:
  - **Human pin**: `MUST PINS`, an axiom. It is normative, so it carries no confidence. It is durable, never collected automatically, and removed only by a human retracting it. If its inputs dissolve, the node is flagged as *degraded* and shown to the person who pinned it.
  - **Agent pin**: `LIKELY PINS` with a confidence, effectively a lease. It is renewed by **stability** (refreshes keep producing the same identity), **corroboration** (an independent agent reaches the same pin; see section 8.5), or **promotion**, which is a human writing `MUST PINS`. It sits in the 30-70% review band until one of those happens.
  - **Rule / stability pin**: a rule's `PINS` conclusion, the weakest level, purely mechanical.
- **Agent pins record their context**: `evaluated_as_of`, the revisions the agent read, and the agent's context fingerprint. When the graph drifts from that state past a threshold, the pin is flagged for re-evaluation. This also answers the audit question "what did the agent know when it decided this?"
- **Identity continuity**: a refreshed pinned node keeps its identity when its membership overlap stays above a threshold (Jaccard). The history can then record continue, split, merge, and dissolve events.

---

## 7. Belief resolution

- The **claim log** is the time series. The **belief graph** is a projection: resolve current belief per claim key, apply a confidence floor, and materialize the result.
- `as_of(T)` runs the same resolution over rows up to T.
- A resolution policy ranks contested claims by source reliability, confidence, recency, and explicit precedence.
- Projections are cached per `(policy_version, claim_key)`. Most keys resolve the same way under every policy.
- **Contested claims are never silently resolved.** A reader gets the resolved belief plus a `contested` flag, the crux if one is known, and the other side's claim. Agents act confidently only on uncontested ground.

---

## 8. Governance and conflict resolution

The motivating case: human + AI pair A disagrees with pair B and with human C. How do we disentangle the disagreement, and how do we partition bad priors?

### 8.1 Four steps to disentangle

```mermaid
flowchart TB
    Conflict["Contested claim key"] --> Scope["1. Scope: same branch / SHA / env?"]
    Scope -->|"different scopes"| Dissolved["Both true in their scope"]
    Scope -->|"same scope"| Classify["2. Classify by the verb's modality"]
    Classify --> Observed["Observed"]
    Classify --> Empirical["Empirical"]
    Classify --> Normative["Normative"]
    Observed --> Verify["Re-extract at SHA - deterministic winner"]
    Empirical --> Crux["3. Diff support trees - find divergent premise"]
    Crux --> Evidence["Evidence at the crux: test, repro, trace"]
    Normative --> Authority["4. Authority rule - decision claim"]
```

1. **Scope first.** Many coding conflicts are claims about different commits. Scoping claims to a branch and SHA dissolves them.
2. **Classify.** The verb's modality fixes its claim class, which selects the resolution mechanism. When the competing claims have different classes on the same base relation, the confrontation table (section 4.3) applies directly. For example, an observed claim settles an empirical one.
3. **Find the crux.** Compare the support (`BECAUSE`) trees of the competing conclusions and locate the premise where they diverge. Resolve at that premise, which is often observed-class and can be verified.
4. **Authority** handles normative claims. The ruling is itself a decision claim. The losing side is marked *overruled*, not deleted, and the ruling can be reversed.

### 8.2 Claim classes map to resolution layers

| Class | Example | Layer | Resolved by |
|---|---|---|---|
| Observed | `checkout CALLS ledger` | Universal (scoped by commit) | Verification against the repo |
| Empirical | "flaky under parallel runs" | Per team | The team's policy (trusted sources, reliability, confidence floors) |
| Normative | `checkout MUST-NOT CALLS ledger` | Organization-wide | The authority rule |

Rules where the layers meet:

- **A claim crossing layers is re-resolved under the target layer's policy.** Evidence that a team trusts must also hold up under the org policy before an org-level decision can rest on it. This is the main barrier that stops one team's bad prior from leaking into shared truth.
- **Empirical evidence against a normative decision becomes a challenge**, routed to the decision's authority. It never silently coexists with the decision.
- **Refuted evidence flags decisions but never retracts them.** When a decision's support collapses, it goes back to its authority for review.
- **Agents may propose normative claims but never decide them.**

### 8.3 Pair provenance

Every claim written by a pair records:

- **actor**: the agent and its model;
- **principal**: the human;
- **mode**: `human-authored`, `agent-proposed-human-accepted`, or `agent-autonomous`.

A human accepting an agent's claim is weaker evidence than a human writing it. Without this distinction, AI claims borrow human credibility.

### 8.4 Context fingerprints

Every agent write carries a fingerprint: hashes of the rules files and instructions in effect (`AGENTS.md`, `.cursor/rules`, and so on), the model, the tool, and `evaluated_as_of`.

### 8.5 Partitioning bad priors

A bad prior is a wrong premise that spreads. In coding tools it typically comes from a wrong rules file, stale context, a model-specific hallucination pattern, or a human misconception.

- **Taint closure**: every claim made under a suspect fingerprint or source, plus everything that depends on those claims. This is the exact blast radius.
- **Counterfactual views**: evaluate the belief graph with a source excluded, recomputing support without writing anything, and see what would change before retracting. Branches are views of this kind (provenance filters), not copies.
- **Independence partitions**: corroboration counts only across sources whose priors don't overlap. Two agents that read the same wrong rules file are one source, not two. This fixes the case where noisy-AND's independence assumption fails, and it stops a pair from reinforcing its own claims. Corroboration counts at most once per accountable human principal, and contexts whose content is near-identical count as one partition even when their hashes differ (section 12.4, D9).
- **Calibration**: track each source's record per `(source, claim class, domain)`, meaning how often its claims were later refuted or overruled. These numbers feed resolution policies instead of a fixed "humans beat AI" rule.

### 8.6 Authority as claims in the dialect

Authority is not a separate configuration block. It is **claims in the store**: `OWNS` claims over a scope hierarchy, plus an escalation policy declared as claims. `OWNS` itself is defined by the root kernel. A CODEOWNERS connector can emit `OWNS` claims under delegation (below) without changing anything else.

```text
group:payments-leads MUST OWNS path:services/payments/**
group:payments-leads MUST OWNS domain:Payments
group:platform-leads MUST OWNS path:libs/shared/**
group:architecture MUST OWNS store

authority/escalation MUST IS policy
  HAS chain: `scope-owner, parent-scope-owner, group:architecture`
  HAS peer-conflict: lowest-common-scope
  HAS unresolved-for: 5d
  HAS blast-radius: 50
```

- **Peer conflicts** escalate to the `OWNS` holder of the lowest common scope, a lowest-common-ancestor lookup in the scope tree. `OWNS` is `inherits_down`, so ownership of a path covers its children unless something more specific overrides it.
- **Escalation triggers are measurable**: time unresolved, and blast radius (the size of the taint closure).
- **Authority is time-scoped**: a decision is checked against whoever had authority at the time it was made (`as_of`). A reorganization flags old decisions for review but does not invalidate them.
- **Meta-authority** is the `OWNS` holder of the `store` scope. It governs changes to authority claims, the escalation policy, and every kernel in the store (section 4.6). The root kernel sits above it under the system principal (section 4.7).
- **Genesis**: when a store is created (`taggart init --owner group:architecture`), the system principal writes a signed `group:architecture MUST OWNS store` as the store's first claim. It is recorded with the root kernel version. It is the only claim in the store that no `OWNS` claim authorizes, and after it is written it changes only through ordinary `OWNS store` authority.
- **The root is a trusted origin, not a constrained one.** Like a certificate authority, the owner of `store` can issue any authority claim. Trust comes from having one known origin and a transparent record: every authority change is an append-only claim with provenance, so `why` and `as_of` can always answer who could do what, and when.
- **Delegation**: a connector may write `MUST OWNS` only when it acts for an owner (`connector:codeowners MUST HAS acts-for: group:architecture`), and then only:
  - within scopes the delegator owns, and strictly below them, never on `store` or on a kernel;
  - from the default branch, or from a protected branch the store declares;
  - never as a grant, a policy, or a further delegation.

  Editing CODEOWNERS on a feature branch changes nothing. A merged edit can only move ownership around inside the delegator's own territory. When the delegator's ownership is retracted, the delegated claims lose their support.

---

## 9. MCP surface (sketch)

- **Read**: `search` (semantic + keyword, optional `as_of`, `policy`), `get_node` (optional `@rev`), `neighbors`, `traverse`, `why` (lineage tree).
- **Temporal**: `history(node)`, `diff(node, revA, revB)`, `graph_diff(t1, t2)`, `drift(node)`.
- **Write**: **governed actions**. Each store declares actions with preconditions, exposed as `act_<name>` tools. Bought and third-party agents get only a declared vocabulary of writes. In-house agents may get broader append access.
  - Every write returns a **proposal id**. Usually it has already committed. If a law it needs is unavailable, it stays pending and `proposal_status(id)` reports what it is blocked on (section 12.4, D11).
- **Schemas from the dialect**: tool and action schemas are generated from the dialect claims. Every agent sees the same base relations, types, and admitted modalities.
- **Dialect**: `dialect(store)`, `describe(relation)`, `propose_relation` (routed to authority as a normative suggestion).
- **Governance**: `pin`, `unpin`, `promote`, `challenge`, `contested(scope)`, `crux(claim_key)`, `counterfactual(exclude_source)`, `review_queue`.
- **Settlement**: `settle(scope)` requests settlement now; `hold(scope)` defers automatic settlement for the session; `settlement_status(scope)` reports what is settled and held (section 5.5).
- **Refresh**: every read of a derived node includes its freshness and, when stale, its refresh contract. `stale(scope)` lists stale nodes; `refresh(node, basis, content)` submits a refresh (section 5.5, D13).
- **Resources**: URIs such as `taggart://node/{id}@{rev}` and `taggart://claim/{key}`, plus change subscriptions.
- **Session tracking**: the server records which revisions and claims each session read. This feeds `evaluated_as_of` and context fingerprints automatically.
- **Over `taggart/1`** (section 10.2): each tool is one protocol operation, and the shim is a client like the REPL.
  - **Tiers.** A session's tools are the operations in the capability classes of the tier it said hello with: `read`, `write`, `govern`, `test`, or `operator`. The principal is fixed at hello, so an agent's session cannot write as anyone else, and a call above the tier is `forbidden`, not missing.
  - **Stable tools.** A tool list may change during a session (calling one tool can offer others), but only by adding tools or narrowing their arguments. A tool once listed stays callable; in the wrong state it returns an error that says which operation to call first, never "unknown tool".
  - **`next` hints.** Outcomes and errors say what to do next: a held write names its review queue, a blocked one names the law it waits on and says that polling will not help, a stale refresh says to recompute from the new basis, and an ambiguous reference lists its candidates.
  - The tools above that the engine does not have yet (`search`, `neighbors`, `history`, `pin`, `challenge`, `proposal_status`, and the rest) join the protocol, each with a class, when their engine calls exist.
- **What is built** (`taggart-mcp`, section 15.1): a stdio server for one store.
  - **Tools.** Each read, write and govern operation of taggart/1 is a tool of the same name, with the operation's parameters as its input schema; a session lists those up to its tier (`write` by default). Operator and test operations are not offered: the store's operator runs them from the REPL. A call above the tier is a `forbidden` tool error, and the tool list does not change during a session.
  - **Results.** A tool result carries the reply, the view it answered in (with the log head), its notes, and whether it was replayed. An error is a tool error with taggart/1's code, message, hint and candidates.
  - **Resources.** `taggart://node/{node}` reads the claims about a node (`about`), and `taggart://claim/{claim}` why a claim holds (`why`), by its id or a hex prefix.
  - **Still to come:** the tools the engine lacks, governed `act_*` actions, session tracking, change subscriptions, and HTTP transport with tokens.

---

## 10. Substrate

**The engine is the evaluator; storage sits behind ports** (section 12.4, D10).

- The engine is an in-memory incremental evaluator over a durable, commit-ordered log. The database holds the log and a cache. It does not evaluate rules.
- The engine core is small: pin resolution, hook dispatch, verdict composition, and the ports. Every law it runs is a pinned artifact loaded like an extractor (section 4.7).
- **Implementation** (section 12.4, D12): the engine is written in Rust and runs as **`taggartd`**, one daemon per store on a machine and that store's single writer. Its clients speak `taggart/1` (section 10.2).

  ```text
  Cursor window ─ stdio ─> taggart-mcp (shim) ─┐
  Cursor window ─ stdio ─> taggart-mcp (shim) ─┼─ local socket ─> taggartd (Rust)
  Language server ─────────────────────────────┤                   ├─ engine core and evaluator
  Extractors, connectors, producers ──────────┤                   ├─ wasmtime law host
  Agents that refresh (through MCP) ───────────┘                   ├─ ports: SQLite / Postgres
                                                                   └─ single writer per store
  ```

  - Laws, including root laws, run as WebAssembly components inside `taggartd`.
  - Extractors, connectors, and producers run in their own processes, in any language, through the SDK. `taggartd` verifies and launches the pinned artifact, and they only submit proposals. Producers bring their own inference and credentials (section 5.5).
  - Bindings (napi-rs for Node, later PyO3) give SDKs a typed client and a read-only in-process parser. They never write to a store.
- Storage is reached only through seven **engine ports**: `LogPort`, `FactPort`, `ProjectionPort`, `IndexPort`, `QueuePort`, `BlobPort`, and `StatePort`. A **conformance suite** tests every backend against the requirements listed for each port in D10.
- **Staging**: ports and the conformance suite come first. Then SQLite, which serves the vertical slice, team pilots, and every local overlay permanently. Then Postgres with pgvector, which serves the org store.
- **Partitioning**: one org code store, with `repo` as a scope key. The engine loads a working set by scope, so memory is bounded by active scopes, not by the size of the org.
- **Local overlays** (a developer machine or an agent sandbox) pull the scopes they need read-only. They push only claims whose anchors are revisions with lineage. Working-tree revisions never leave the overlay.

### 10.1 SQLite backend

`crates/taggart-sqlite` implements the seven ports on one SQLite file in WAL mode, with `synchronous=NORMAL` and foreign keys on. A store has one writer. The engine is single-threaded, so every port shares one connection.

- **Schema** (`crates/taggart-sqlite/schema.sql`, `user_version` 1). Records are stored as codec-encoded blobs, and only the fields queries need get columns of their own.
  - `meta` records the schema's and sqlite-vec's versions. `ids` interns claim ids, so every other table refers to a claim by an integer.
  - **Log:** `log` (seq, kind, proposal, record), with a unique partial index that allows one genesis record. `revisions`, `revision_parents`, and `revision_inputs` (indexed by the revision read, for retention), `heads`, and `ref_moves` and `ref_heads` (a ref's heads at any seq).
  - **Facts:** `claims` holds each claim's key (subject, relation, modality, object, label) as columns beside the latest claim. `claims_subject` is the (node, relation) index. `assertions` is the belief series. `supports` and `support_premises` are indexed by claim, by the rule or law that made them, and by premise.
  - **Projection:** `intervals` (liveness per claim) and `continuity`.
  - **Queue:** `jobs` and `cursors`. Jobs leased when the store closed are released when it opens.
  - **Blobs:** `blobs` and `blob_pins`. An evicted blob keeps its row, hash, and size, with the bytes set to NULL.
  - **Index:** `index_models`, `index_keys`, and `index_scan`, with one vec0 table per model (below).
  - **State:** `engine_state (tbl, key, value)`, the engine's working state that is not history (D10).
  - Dialects, rules, laws, policies, and authority are ordinary claims (section 4.6), with no tables of their own.
- **Transactions.** A transaction is always open. `Backend::sync` commits it and opens the next. The engine syncs when its outermost settle returns, and at the other public calls that write (`advance_clock`, `set_ref`, `retain`, `put_prompt`, `evict_artifact`). A write, its verdicts, what it held or blocked, and what it derived therefore become durable together. Closing the store commits. A crash loses only what was written since the last sync.
- **The read cache.** The log, blobs, queue, and state ports read SQL directly. Facts and the projection read through an access-epoch cache:
  - every read or write through them advances an epoch;
  - a cached entry records the epoch it was last touched, and each touch goes on a last-accessed queue;
  - an entry no read or write has touched within `SqliteOptions::cache_window` epochs is dropped, so memory follows the working set rather than the store.

  Writes go through to SQL and update any cached entry; with one writer, the cache is never stale. Scans (`claims()`, `live()`) skip the cache. What is cached: claims, belief series, supports by claim and by premise, the claims about a node, with a relation, or with a label, liveness intervals, and revisions.
- **Measured.** On `crates/taggart-testkit/tests/bench.rs`'s 400-module tree (`TAGGART_BENCH_BACKEND=sqlite`), the engine spends about 40 ms of its own per refresh in a SQLite file, against 26 ms in memory. The extra time goes to writing and committing, not to reads. The window hardly matters from 4,096 accesses up to 1,048,576; at 512 a refresh costs nearly three times as much. The default, 65,536, is as fast as the largest window and holds about 2,600 entries at the end of the run rather than 12,000.
- **Vectors.** sqlite-vec is compiled in and registered as an auto-extension. Each model gets a vec0 table of its dimension with cosine distance (`index_vec_<id>`), searched with `MATCH ?1 AND k = ?2`, with similarity 1 − distance. A vector of another width goes to `index_scan` and is found by a scan. Both sit behind a `VectorEngine` seam, and `index_models.engine` records which serves a model, so a quantized or approximate engine can take a model over later.
- **Reopening.** `Engine::open` reopens a store where its last sync left it (D10).
- Not built: full-text search (FTS5), and replication for local overlays.

### 10.2 taggartd and taggart/1

`taggartd` (`crates/taggart-daemon`) serves one store to any number of clients over `taggart/1`. The protocol's types, framing, and blocking client are in `crates/taggart-wire`, which depends on `taggart-model` and serde alone, so a client never links the engine or wasmtime. The REPL is a client of it (section 15.5), and the MCP shim will be another.

- **Envelope.** One UTF-8 JSON object per `\n`-terminated line, at most 64 MiB.
  - A request is `{"id": 7, "op": "find", "params": {...}}`.
  - A success is `{"id": 7, "result": {"type": "claims", "value": {...}}, "view": {"branch", "as_of", "head"}, "notes": [{"kind": "warning", "text": "..."}]}`. `view` is on every read's success, and `"replayed": true` when it answers a request key already seen.
  - `params` may be left out, or be `{}`, for an operation that takes none or only optional ones. A parameter the operation does not take is a `bad_request` naming it, never ignored.
  - A failure is `{"id": 7, "error": {"code", "message", "hint", "retryable", "candidates"}}`. The code is one of `protocol`, `bad_request`, `not_found`, `ambiguous`, `forbidden`, `stale`, `refused`, `engine`, or `busy`.
  - A line that does not parse is answered with `id` 0, as in `taggart-source/2`. Lines without an `id` are kept for later server-to-client events.
- **Handshake.** A connection's first request is `hello {protocol, client, principal, tier}`. The reply, `welcome`, gives the daemon's version and process id, the tier granted (never above the one asked for), the principal, the store, the kernel, the law root, the head, and the options the daemon was booted with. Another protocol gets a `protocol` error and the connection is closed.
- **Operations and their classes.** Each operation is one engine call. `Request::class()` gives its class, from the lowest: `read`, `write`, `govern`, `test`, `operator`. A connection may call its tier's class and those below it; above that it gets `forbidden`.
  - **Session:** `hello`; `set_principal`, `shutdown`, and `reset` are `operator`. `reset` is refused as `busy` while another connection is open.
  - **Writes** (`write`): `write {claims, stamp, request_key}`, `retract {id | claim, expect, stamp, request_key}`, `refresh {node, basis, content, request_key}`, `put_chunk {content}`, `record_revision {node, rev, content, stamp}` (without `rev`, the next `rN`), `extract {extractor, node}`, and `pause {id}`, `resume {id}` and `cancel {id}` for operations.
  - **Governance** (`govern`): `settle {session, scope}`, `run_jobs`.
  - **Testing** (`test`): `emit`, `attach_echo`, `detach`.
  - **Operator** (`operator`): `install {label, text, stamp}` (the result lists the laws that could not be vendored), `genesis`, `tick`, `set_ref`, `retain`, `replay`.
  - **Reads** (`read`): `find`, `get`, `about`, `why`, `query`, `lookup`; `rules`, `laws`, `warnings`, `held`, `blocked`, `review_queue`, `closure`, `taint {source}`, `degraded`, `calls`; `sources`, `root {label}`, `resolve_pin`, `log {tail, page}`; `deliveries`, `freshness` (with the caller's refresh contract), `stale`; `head`; `operations {page}` and `operation {id}`; and `check {text, principal, stamp}`, which parses claim text and answers, per claim and with its span, the outcome writing it as `principal` (by default the connection's) would get, without writing, holding, or logging anything.
  - Files stay with the client: `install` takes the file's text, and a directory snapshot is sent as its canonical pack. `file://` specifiers resolve against the daemon's `--root`.
- **Model-facing rules.** The protocol is shaped so that a model calling it through MCP fails loudly rather than acting on something that is no longer true. The REPL follows the same rules and does its conveniences on its own side.
  - *No hidden state changes a result.* A connection holds only its principal and tier, and every read's response carries the view it answered in, with the head. `find`, `get`, `about`, and `lookup` take a `view` (`branch`, `as_of`); the other reads read the head, as their `view` in the response says, and a `view` sent to one is refused with a hint naming the reads that take one.
  - *The principal is bound, not passed.* It is fixed at `hello`; changing it is `set_principal`, an operator operation.
  - *References are exact.* Writes and retractions take full 64-hex claim ids. `lookup` and `why` take a `ClaimRef`: an id, a prefix of at least four hex digits, or claim text, which names a claim live in the view. More than one match is `ambiguous`, with the candidates' ids and text; nothing is chosen for the caller.
  - *A retraction can say what it expects.* `retract {id, expect}` compares the stored claim's subject, modality, relation, and object with `expect`, and retracts nothing if they differ. `retract {claim}` retracts by content, as a write at 0% (section 15.2); if no live claim matches its subject, modality, relation, object, and key contexts, it is `not_found` and nothing is written. An agent should retract by `id` with `expect`.
  - *Claims can be structures.* A `ClaimInput` is claim text or `{subject, modality, relation, object, context}`, which needs no indentation inside a JSON string. A parse error gives its line and column and the claim syntax. A relation the dialect does not declare gets a "did you mean" hint when one it declares is close.
  - *Stamping is opt-in.* `{{...}}` placeholders are replaced with built fingerprints only when a request sets `stamp`, which the REPL does and an agent's shim does not.
  - *Outcomes say what happened.* Each has a `status` (`committed`, `committed_with_changes`, `held`, `blocked`, or `refused`), the non-passing verdicts it was `judged` by, the `changes` those made (caps and demotions), `hints`, and `next`: the operations worth calling and why.
  - *Refresh is compare-and-swap.* `refresh` requires the `basis` its content was computed from. If the node's basis has moved (`freshness`), it is `stale`, and the hint says to recompute rather than resubmit.
  - *Writes can be idempotent.* A write with a `request_key` is answered once. The daemon keeps the last 1,024 such responses, by principal and key, and a resend by the same principal gets the first response again, marked `replayed`, whether on the same connection or after reconnecting. The map does not survive a restart.
  - *Reads are bounded.* Listings take `page {limit, cursor}` and return `{items, total, next_cursor}`: 500 items when no limit is given, at most 5,000. A cursor is opaque (`v2.` and base64url JSON naming the operation, the head the first page read, and a key), and a cursor sent to another operation is a `bad_request`. Reads with an index under them (`find`, `about`, `log`, `stale`, and the listings) continue after the last key served, so a write between pages neither repeats nor skips an item; `find`, `about` and `stale` read only as far as the page, so their `total` counts what was served and whether there is more, and `complete: false` says so. `query` and `taint` keep their scan (up to 16 scans, for 10 minutes) and read later pages from it; a scan that is gone is computed again while the head has not moved, and is `stale` once it has. `taint` walks only as far as each page needs.
  - *Long work is an operation.* `extract`, `run_jobs`, `retain` and `replay` answer `started {id, kind, status, progress, ...}` at once. The daemon runs operations a slice (about 50 ms) at a time between requests, committing after each with the operation's row, so reads are not held up behind them, and an operation that was running when the daemon stopped carries on when it boots. `operation {id}` answers its status (`running`, `paused`, `done`, `failed`, `cancelled`), its progress, the notes it raised, and once it finished its `result` (the reply the request used to give) or `error`; `operations` lists them newest first, keeping the last 200 that finished. Asking for an extraction, a jobs run or a retention sweep already running answers that operation. Its starter, or an operator, may `pause`, `resume` or `cancel` it. An extractor runs on a thread of its own and hands its batches over a bounded channel (`taggart-source/3`, section 12.4), so a paused extraction keeps its extractor waiting; one paused for longer than `$TAGGARTD_PAUSE_GRACE_MS` (30 s) is stopped, and `resume` relaunches it from its last committed batch. Nothing an extraction would retract is retracted until its run finishes. A queued extraction that fails in `run_jobs` is tried again from its checkpoint up to 3 times, with a backoff from `$TAGGARTD_RETRY_BACKOFF_MS` (250 ms), before its `health:` warning. A replay reads a snapshot on a thread of its own. The REPL (section 15.5) and the MCP shim (section 15.1) wait on an operation for you.
  - *Types refuse likely guesses.* `as_of` is a log sequence number, so a date is a `bad_request` whose hint says to read `head` or `log`. `Content` is `{text}` or `{base64}`, so text never needs encoding, or `{chunks}` for content larger than a frame: the sha256s `put_chunk` answered with, in order. A connection holds the chunks it put, up to 1 GiB, until content naming them is recorded or it closes; `:snapshot` sends any tree over 8 MiB that way.
  - *Notes are kinded.* A success carries the notes its request raised: `warning` (from its proposals), `health` (from `Sources::sync` after it), and `echo` (deliveries to an echoing producer). Requests run one at a time, so a request's notes are its own; an operation keeps the notes its slices raised, and `operation` answers them with its result.
- **Paths.** The socket is `sha256(canonical store path)[..16].sock` in `$TAGGART_RUNTIME_DIR`, else in `taggart-$UID/` (mode 0700) under `$XDG_RUNTIME_DIR`, `$TMPDIR`, or `/tmp`; hashing keeps it under macOS's 104-byte limit. The socket is mode 0600. The lock is `<store>.lock`, and the daemon's log is `<store>.taggartd.log`.
- **Locking.** A daemon takes an exclusive lock on `<store>.lock` before it opens the store, and only then binds the socket, replacing a stale one. A second `taggartd` for the store exits with status 3, and `taggart --store FILE --no-daemon` fails to boot while a daemon holds it. The lock goes with the process, so a killed daemon's store can be reopened at once.
- **Lifecycle.** A client that finds nobody listening starts `taggartd` detached, in its own process group, with its boot flags and its log, and connects with backoff for up to `$TAGGARTD_TIMEOUT` seconds (60 by default; a first boot may build the law packages). It finds `taggartd` beside itself, or at `$TAGGARTD`. When two clients start one at once, the daemon that loses the lock exits and both reach the winner. A daemon already running keeps its own boot options; the REPL notes when they differ from its flags. The daemon stops on `shutdown`, on SIGTERM, SIGINT, or SIGHUP, or when no client has been connected for `--idle-timeout` seconds (`$TAGGARTD_IDLE_TIMEOUT`, else 600; 0 never); it commits the store and removes its socket. Killed outright, it loses only what was written since the last sync (section 10.1), and leaves a stale socket the next daemon replaces.
- **Serving.** The engine is not `Send`, so the thread that booted it answers every request, in arrival order; an acceptor thread and one reader thread per connection hand it what they read. `taggartd --store FILE [boot flags] [--idle-timeout SECS]` runs one by hand.

### 10.3 Editor support

`editors/vscode` is a VS Code / Cursor extension for claim files (`.tg`), REPL sessions (`.tgr`), and law suites (`.suite`). It highlights with TextMate grammars and runs `taggart-ls` (`crates/taggart-ls`), a language server on `lsp-server`, for everything that needs the dialect. The syntax has one source, the pest grammars in `taggart-syntax`: `cargo xtask gen-textmate` generates `source.taggart` and `source.taggart.rule` from them, and the session and suite grammars take their commands, step keywords, and flags from `taggart_syntax::session` and `suite::STEP_KEYWORDS` and `suite::FLAGS` (an engine test checks those against what the suite runner reads). A suite's claim bodies are embedded claim text.

- **What the server knows.** A document is parsed with recovery, so one bad line does not hide the rest, and is analysed against a dialect index: the kernel, every `.tg` in the workspace (skipping `target`, `node_modules`, and dot directories), and, when a store's daemon is reachable, the store's dialect. A session's scope follows its `:install LABEL FILE` lines, and a suite's its `given` fixtures.
- **Features.**
  - Diagnostics: parse errors in claims, rule and query patterns, session commands, and suite steps, where they are; a verb the dialect does not declare, with a "did you mean" quick fix; a deprecated or renamed verb, struck through, with a fix to its replacement; a modality the relation does not admit; a subject outside the relation's domain, or an object outside its range or not a type in scope; a bare claim on the line after a normative claim about the same subject, which reads as observed and was probably meant to be indented; and a `$label` that names no claim.
  - Semantic tokens that carry the claim's class (`observed`, `empirical`, `normative`) and whether a verb is inherited, above the TextMate scopes.
  - Hover on a relation, attribute, node, or modality; go to definition, including into the kernel and the store's dialect, which open as read-only `taggart:` documents when the workspace does not have them.
  - Completion of commands, step keywords, labels, modalities, and verbs and objects filtered by the subject's type and the relation's range; document symbols, folding, and inlay hints.
- **Offline and against a daemon.** With no daemon, the index is the workspace and the kernel. Otherwise the server connects to the store's `taggartd` read-only, at the `read` tier as `agent:taggart-ls`: the store is `taggart.store` if set, else the one a running daemon in the runtime directory (section 10.2) serves from under a workspace folder. It never starts a daemon. It reads the declared relations, attributes, types, aliases, renames, and deprecations as of the head into `taggart:/store.tg`, polls the head every two seconds, and reads them again when it moves. A session, and a `.tg` file that declares no vocabulary, has each claim block sent to `check`: a claim the laws would refuse, hold, or block is a warning naming the law and why, and one they would cap or demote is noted with the change. In a session the principal follows `:as`. When the daemon goes away the server falls back to the offline index, and tries again every 30 seconds. The status bar says which it is using.
- **Settings.** `taggart.server.path` (by default the server bundled in the extension, else `target/release` or `target/debug` in the workspace, else `taggart-ls` on the `PATH`), `taggart.store`, and `taggart.trace.server`. Commands: *Taggart: Restart Language Server* and *Taggart: Open the Kernel*.
- **Building and testing.** `cargo xtask vscode` regenerates the grammars, builds the server in release, bundles it, and packages `editors/vscode/taggart.vsix` (it needs `npm`). `cargo xtask test` checks the generated grammars are up to date and, once `npm ci` has run in `editors/vscode`, runs the grammar snapshots of `test/fixtures`. `taggart-ls`'s tests analyse every `.tg`, `.tgr`, and `.suite` in the repository and expect no diagnostics outside the corpus of deliberate mistakes, drive the server in memory, compare semantic tokens against goldens, and run it against a real `taggartd`. `cargo xtask bless` rewrites the token goldens and the grammar snapshots.

---

## 11. Prior art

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

---

## 12. Review findings and open decisions

On 2026-09-23 the design went through three independent reviews:

- an **adversarial review**, checking the principles against the design;
- a **kernel draft**, which tried to write `kernel@1`, `dialect/core`, and `dialect/code@1` from this doc (saved as [kernel-draft.md](kernel-draft.md) together with its review log);
- a **substrate and architecture review**, which asked whether SQLite is still the right store.

The findings below are open until a decision is recorded here. IDs such as `M1` and `I3` refer to the review log in `kernel-draft.md`.

### 12.1 Cross-cutting themes

Most findings from the three reviews fall under eight themes:

1. **Identity and claim keys** (M1, M7, M8, M17, G4, G5). The doc never defines a claim key. Without modality in the key, `CALLS` and `MUST-NOT CALLS` on the same endpoints overwrite each other, and a norm conflict disappears as a "newer belief". Several other questions are also unanswered:
   - How node identity survives a rename or move.
   - How `@sha` validity works on a DAG. A retraction on a feature branch currently reads as a retraction on `main`.
   - Whether absence means anything. Under an open world, an extractor that stops emitting a claim never retracts it.
2. **The authority root** (I1, I2, I7, S4). The kernel gates normative writes on `OWNS`, but `OWNS` lives in a store dialect, is written bare (observed) in every example, and can be granted to `connector:codeowners`. That lets anyone who can edit CODEOWNERS capture authority. The doc also defines no genesis for the first `OWNS store`, and no separation of duties: the owner of `store` can grant itself anything.
3. **Class laundering** (I6, I15). `anchor: artifact` is satisfied by any revision, including revisions the system generated. So an observed claim can rest on content an agent wrote. Rules have no anchor at all, so deterministic conclusions can never be observed. Static absence is allowed to "refute" runtime evidence.
4. **Holes in the algebra** (M3, M9, M10, M11, I3, I10, I11, I12):
   - claims cannot reference other claims, although verdicts need that;
   - quantified norms ("every adapter MUST ...") cannot be expressed without breaking "no ought from is";
   - every fold step climbs a level;
   - `DEPENDS-ON ALIAS REQUIRES` makes a rule read its own output;
   - accumulator keys and cluster predicates are unbound.
5. **Generative projection cannot be replayed.** Function outputs are non-deterministic. Unless each output is stored as a revision and treated as input on replay, "the graph is a projection, rebuildable from history" is false for everything above level 0.
6. **Similarity leaks into decisions.** `cohesion > 0.7` in `rule/domain-identification`, kNN triggers, and embedding-based `verify` all let the similarity index shape claims. Principle 2 says similarity only nominates.
7. **Abuse vectors:**
   - denial of service on human attention, through review queues and challenges;
   - sybil corroboration, by changing a context fingerprint so one prior counts as several independent sources;
   - poisoning the similarity index so that it nominates chosen candidates;
   - settlement requests used to force spend.
8. **Staging and partitioning the substrate.** Treat SQLite as the first backend, not the only one (section 12.3).

### 12.2 Per-review summary

- **Adversarial review.**
  - Strengths: the claim/edge/index split; retraction as data; pair provenance; bounded invocations; self-hosted governance.
  - Gaps: themes 2, 3, 5, 6, and 7 above; the principles promise replay and "similarity is not truth" before the design enforces them.
- **Kernel draft.** The dialect cannot be written as the doc stands. It needs:
  - a claim key;
  - a spelling for the empirical modality;
  - claim references;
  - subtyping;
  - attribute declarations;
  - a rule language (typed variables, negation, Skolem and accumulator heads).

  The drafter made 11 explicit guesses (G1–G11) to get it written, and found 17 inconsistencies in this doc (I1–I17).
- **Substrate review.**
  - The engine should be an in-memory incremental evaluator over a durable, commit-ordered log. The database is the log and a cache, not the evaluator.
  - SQLite remains right for the vertical slice, for local working-tree overlays, and for team pilots.
  - An org-wide store should target Postgres with pgvector.
  - To keep that move cheap, put the storage abstraction at the engine's ports, not at SQL. The ports are `LogPort`, `FactPort`, `ProjectionPort`, `IndexPort`, `QueuePort`, and `BlobPort`, each with a conformance suite.
  - A store is a governance boundary. That means one org code store with `repo` as a scope key, not one store per repo.
  - Working-tree revisions stay local and are never pushed to the shared store.

### 12.3 Decisions needed before the vertical slice

Taken roughly in dependency order:

- **D1. Identity and claim keys**: the key formula, node identity across rename and move, valid time on the DAG, and closed-world absence per relation. *Decided (section 12.4).*
- **D2. Bare-verb meaning and normative declarations**: how dialect claims become MUST, and the spelling for the empirical modality. *Decided (section 12.4).*
- **D3. Claim references**: syntax and storage for claims about claims (verdicts, decisions, challenges). *Decided (section 12.4).*
- **D4. The authority root**: where `OWNS` lives, the genesis claim, separation of duties, and what delegated connectors may write. *Decided (section 12.4).*
- **D5. Anchors**: separate artifacts humans authored from artifacts the system generated, and add a `derived` anchor for rules. *Decided (section 12.4): anchors need lineage to the genesis claim.*
- **D6. The rule language**: modality in patterns, stratified negation, node-creating heads, norm schemas, and fold level accounting. *Decided (section 12.4); cluster predicates moved to D8.*
- **D7. Replay of generative output**: function outputs are stored as revisions and consumed as inputs on replay. *Decided (section 12.4).*
- **D8. Similarity boundaries**: which predicates may touch the index, and what they may produce. *Decided (section 12.4): similarity is an empirical fact in rules.*
- **D9. Abuse controls**: per-principal caps on challenges and settlement, independence that holds when fingerprints change, and integrity of the index. *Decided (section 12.4).*
- **D10. Substrate staging**: engine ports and the conformance suite first, then the SQLite backend, then Postgres for the org store. *Decided (section 12.4).*
- **D11. Laws as pinned artifacts**: every law is a fingerprinted artifact bound to a hook, with a conformance suite; the engine core only resolves pins, dispatches hooks, and composes verdicts. *Decided (section 12.4).*
- **D12. Implementation hosting**: a Rust daemon (`taggartd`) as each store's single writer, WebAssembly for every law, and extractors out of process. *Decided (section 12.4).*
- **D13. Generative derivation is refresh**: the engine runs no generative work; derived nodes report staleness and a refresh contract on read, and any granted consumer or installed plug-in producer refreshes them. Producers own their inference and credentials. *Decided (section 12.4).*
- **D14. The root kernel's open questions**: confidence on norms, `**` scopes, what a pin is, fidelity, and the law interface and conformance suites. *Decided (section 12.4).*

### 12.4 Decision log

#### D1. Identity and claim keys (decided)

**Decided: modality stays distinct in the claim key.**

- Every modality forms its own key: `MUST-NOT p`, `MAY p`, `SHOULD-NOT p`, and `CALLS p` are four separate belief series.
- `MUST-NOT` is **not** normalized to `NOT MAY`. Conflicts between normative claims are found by confrontation, using `CONFLICTS-WITH` between modalities.
- An authority's prohibition therefore never quietly replaces a team's permission as the "newer" entry in one series. The two meet as a norm conflict and escalate.
- Deontic equivalence (`MUST-NOT` = `NOT MAY`) is applied as a rule at read time, not by normalizing keys.

**Decided: the id scheme depends on where a node comes from.**

| Node origin | Examples | Id | Continuity |
|---|---|---|---|
| Located in an artifact | File, Symbol, Test | Locator plus birth revision | `CONTINUES-AS` claims from rename detection |
| Output of a rule or function | Finding, ConsumerGroup | Hash of the rule or function digest and the key node ids | Follows the key nodes' continuity |
| Unstable cluster | Domain | Minted when first seen | Jaccard match on membership (section 6) |
| Editorial concept | Service, Capability, Team, Person, Decision | A name someone chooses, plus `ALIAS` | An explicit rename by an authority |

**Decided: ids never collide.** A discarded name still exists; it refers to content at past revisions.

- A **locator** (`sym:services/checkout/src/checkout.ts#Checkout`) is an **address**, not an id. It resolves to the incarnation that is live at a given revision, in the same way a git path resolves to a blob at a commit.
- An **id** is the locator plus the **birth revision** of that incarnation: `sym:…#Checkout~<birth-rev>`.
  - At revision R with parent P, a locator that was live at P keeps the id it had at P.
  - Otherwise, the incarnation is born at R.
  - This depends only on the artifact and the parent's bindings, both of which follow ancestry. Extraction therefore stays deterministic, and it does not depend on the order in which revisions are processed.
- **Deleting and reusing a name:** `foo` deleted at R1 and re-added at R2 is two ids. Claims about the first incarnation still refer to it at the revisions where it existed. A true revert (identical content hash) may emit `CONTINUES-AS` from the old incarnation to the new one.
- **The same path added on two branches** yields two incarnations. At the merge revision, a new incarnation is born, with `CONTINUES-AS` from both parents.
- **How ids are written:**
  - Writers and readers normally use the bare locator, which resolves at the view's revision.
  - An explicit historical reference is `sym:…#foo@rev:<hash>`: the incarnation live at that revision.
  - Storing the full id is an engine concern.
- **Cross-source naming** is resolved with node-level identity claims such as `trace-svc:checkout-api SAME-AS svc:checkout`. These come from connector mapping configuration or are proposed for review.

**Decided: continuity copies claims.**

- `A CONTINUES-AS B @rev:R` is a claim with a confidence.
  - It is observed when a deterministic detector over artifacts produces it (for example, git rename detection with a fixed threshold, or the LSP's symbol identity).
  - It is empirical when it comes from similarity or an LLM.
- `engine:continuity` is a deterministic rule with `anchor: derived`. It copies each open-world claim about A onto B as a new claim:
  - The copy is supported by the original claim and by the continuity claim, and it is valid from R onward in descendants of R.
  - Its class follows chaining: the maximum of the two classes.
  - Its confidence is `conf(original) x conf(continuity)`.
- **Extractor claims are not copied.** The extractor re-emits them on B, and closed-world absence retracts them on A.
- **Undoing a wrong match:** retracting the continuity claim removes every copy through the usual support cascade.
- **Copying is incremental.** The copy rule joins "claim about A" with "A CONTINUES-AS B" wherever both are visible. So a claim made about A on `main` after a branch renamed A is copied when that branch merges, and valid from the merge revision.
- **After the copy, the two ids diverge.** Later claims about A are not mirrored onto B unless the copy rule matches them again. That is correct, because A refers to past content.
- **Norms and pins:**
  - A copied normative claim keeps its original author as provenance. It is admitted only if B lies in a scope the original author OWNS. Otherwise it is demoted to `#suggested` and routed to the owner of B's scope.
  - A copied human pin stays durable only when the continuity claim is observed. Under empirical continuity it becomes a lease until a human confirms it.
- **Splits** (`A CONTINUES-AS B, C`) copy to both targets at reduced confidence. **Merges** (`A, B CONTINUES-AS C`) copy both sets of claims, and they meet on C through confrontation.

**Decided: valid time follows ancestry on the revision DAG.**

- A claim asserted at revision A and retracted at revision B is visible at revision V when V descends from A and does not descend from B.
- `@sha` is a set of assertion and retraction points. It is not part of the claim key.
- A retraction on a feature branch does not affect `main` until the branch merges.
- Revisions store generation numbers, so ancestry checks are cheap.

**Decided: closed-world absence applies to extractors only.**

- An extractor run is authoritative for the relations it `EMITS`, over its declared input scope at that revision. Claims it no longer emits are retracted at that revision.
- Connectors are open-world: an unseen claim loses confidence over time rather than being retracted.
- Agents and pairs are always open-world.
- A static absence therefore never refutes a runtime claim (I15).

**Decided: existence is literal support.**

- Every claim about X, as subject or as object, is supported by X's existence claim.
- When X's existence is retracted at revision R, a retraction cascade hides all of those claims at descendants of R. This covers open-world annotations, norms, and pins alike.
- Views at revisions before R, and `as_of` queries, still show them. A deleted name keeps referring to its past content.
- Because ids never collide, a reintroduced name starts clean. A true revert restores claims only through `CONTINUES-AS` and the copy rule.
- Accepted trade-off: a live subject that still points at a deleted node, a norm about a deleted node, and a pin on deleted content all disappear from current views rather than raising a finding. Surfacing them, if it is wanted later, is a separate rule over the retraction log. It is not part of existence semantics.

**Decided: how existence is defined for each node origin.**

| Node origin | Existence claim | Retracted when |
|---|---|---|
| Located in an artifact | The extractor's `X IS <Type>` at that revision | Closed-world absence at the revision where the extractor stops emitting it |
| Output of a rule or function | The rule firing that produced it | Its support is lost (well-founded support) |
| Unstable cluster | Membership above the Jaccard continuity threshold | Continuity breaks |
| Editorial concept | Declaration by an authority | An authority explicitly retires it (`DEPRECATES` or a retirement claim) |

#### D2. Bare verbs and normative declarations (decided)

**Decided: a bare verb always means observed. Every other modality is written out.**

- One rule, with no hidden meaning: `checkout CALLS ledger` is an observed claim in every file, tool, and rule.
- The stored form always records the modality explicitly, so the surface form never changes what is stored.
- Dialect and authority declarations are normative (section 4.6), so they must be spelled with a normative modality: `group:payments-leads MUST OWNS path:services/payments/**`. This resolves I1 (bare `OWNS` examples) and M4 (how declarations become normative).
- A bare claim from a writer that is not granted the observed modality is **rejected with an error**, not demoted. In practice this means every source other than an artifact-anchored deterministic extractor. Agents and pairs mostly write through generated MCP tools, which take the modality as a parameter.
- No relation declares a default modality. The kernel draft's guess G1 (`default-modality`, `declarative-modality`) is dropped.

**Decided: the empirical modality is spelled `LIKELY`.**

- `checkout LIKELY CALLS ledger @ 90%`.
- It covers runtime evidence, LLM inference, and a pair's judgement, and it reads in line with the other modal keywords. `SEEN` (the kernel draft's G2) is dropped because it suggests direct observation, which invites confusion with the observed modality.
- Grants and `EMITS` use the same spelling: `connector:datadog-traces EMITS LIKELY CALLS`.

**Decided: an indented continuation line inherits the header line's subject and modality.**

- `IMPLEMENTS MUST IS Relation` followed by an indented `DOMAIN Class, Module` means `IMPLEMENTS MUST DOMAIN Class, Module`.
- A line may override the inherited modality, for example `LIKELY HAS …` inside a MUST block.
- The language server shows the inherited modality as an inline hint. Copying an indented line out of its block changes its meaning, and the language server warns when an unindented bare line follows a normative block.

**Decided: rules match modalities with modality variables.**

- In a rule, a bare premise matches observed claims only, `LIKELY` matches empirical claims only, and an explicit normative keyword matches that modality only.
- A modality variable matches a range of modalities. `?a ?m REQUIRES ?c` matches observed or empirical claims. A variable on a normative premise (`?g ?n OWNS ?p`) ranges over the normative modalities the relation admits.
- A variable shared by several premises means they must have the same modality, as in ordinary Datalog. A rule that accepts different classes uses distinct variables.
- The head states its modality from the premise variables. `=> ?a max(?m, ?n) DEPENDS-ON ?b` takes the higher epistemic class. `law/chain` checks it when the rule is declared, so a head that claims more certainty than its premises allow is rejected.
- The examples in sections 4.4, 4.9, 5.3, 5.5, and 8.6 now use these rules. `kernel-draft.md` predates D1 and D2, and its surface conventions (G1–G5) are superseded where they conflict.

#### D3. Claim references (decided)

**Decided: a reference points at a claim key, with an optional revision pin.**

- A claim key names a **belief series**: every assertion, update, and retraction of one claim. A reference means the series, so a verdict stays attached when an authority re-asserts a norm or changes its confidence.
- A pin, `@rev:<hash>`, means the belief as it stood at that revision.
- Either way, the engine records the exact assertion rows it relied on in its support links (`BECAUSE`), so retraction cascades stay precise.

**Decided: claim keys are nodes.** D1's rules apply to them:

- **Id**: computed from the normalized key, like any rule or function output. This is the claim's **canonical id**. When the claim's subject or object gets a new id through continuity, the claim node follows, and the copy rule carries claims about it forward.
- **Existence**: the claim node exists at revision V while its series has a live assertion at V (visible, not retracted to 0%). Because existence is literal support, retracting a norm hides its verdicts at later revisions.
- **Overruling is not retraction.** An overruled claim's author has not withdrawn it, so the claim node still exists, and resolution ranks it below the decision.
- **Nesting** needs no depth limit. A verdict can be challenged and the challenge overruled. Well-founded support handles cycles.

**Decided: every reference uses the `$` sigil.**

| Form | Example | Meaning |
|---|---|---|
| Inline key | `$(svc:checkout MUST-NOT CALLS svc:ledger)` | The claim key, written out |
| Label | `$no-ledger-calls` | A named claim in the current kernel |
| Canonical id | `$sha256:<digest>` | The computed id of a claim key |
| Pinned | `$no-ledger-calls@rev:ab12`, `$(…)@rev:ab12` | The belief as it stood at that revision |

- Anything written with `$` is by reference, and nothing else uses the sigil. `#` stays for tags, `?` for rule variables, and `@` for contexts. `claim:(…)` from the kernel draft is dropped.
- Only the parts of a key may appear inside `$(…)`, meaning the modality and the contexts that form part of the key. `@sha`, confidence, and provenance cannot, because they are not part of a key.
- Example: `svc:checkout VIOLATES $no-ledger-calls @sha:ab12cd`.

**Decided: a label is declared as a prefix on its claim.**

```text
$no-ledger-calls: svc:checkout MUST-NOT CALLS svc:ledger
decision:adr-0042 MUST DECIDES $no-ledger-calls
```

**Decided: any compiled unit of claims is a kernel, and labels are scoped to it.**

- For execution, **any compiled unit of claims is a kernel**: a dialect, a rule set, an authority file, or a set of subject definitions. `kernel@N` is the **root kernel**. Every store builds on it, and it is shipped under the system principal (section 4.7).
- **A label exists only inside the kernel that defines its claim.** Labels are unique within that kernel, and once bound to a key they are never rebound to another key.
- **Another kernel references the claim by canonical id.** To name it locally, it binds its own label to the canonical id: `$ledger-norm: $sha256:<digest>@rev:ab12`.
- **The engine records each canonical id used from outside as a dependency of the referencing kernel**, much as `HAS implementation:` pins an artifact. Cross-kernel coupling is explicit and auditable.
- **`@kernel` is part of the claim key.** The same endpoints, verb, and modality asserted in two kernels are two belief series. The canonical id includes the kernel, so a `$sha256:` reference names one kernel's series and not the other's.

**Decided: cross-kernel dependencies are always pinned.**

- Every canonical-id reference into another kernel carries a revision pin, and it resolves to the belief as it stood at that revision.
- Later assertions, updates, or retractions in the defining kernel do not affect the referencing kernel until someone **bumps the pin**. Bumping is a normative change to the referencing kernel, so it needs that kernel's authority.
- Proposed, not yet decided: the engine reports pins that lag behind the defining kernel's head, in the way an outdated-dependency check does. The report does not change any belief.
- Within one kernel, references may be pinned or unpinned.

**Consequences for the rest of the design:**

- Section 4.7's "kernel" becomes the **root kernel**. Dialects, rule sets, and authority files are kernels that depend on it and on each other.
- `EXTENDS` between kernels is not pinned. `dialect/core EXTENDS kernel@1` means the current head of that kernel. A new root-kernel release changes what an extending dialect means on the next load. Claim references across kernels stay pinned (above). `EXTENDS` is the exception.
- `DECIDES`, `OVERRULES`, `CHALLENGES`, `ABOUT`, `SATISFIES`, and `VIOLATES` all take claim references as objects. The kernel draft's `VIOLATES dialect/code` (I12) becomes a verdict against the specific declaration claim that was violated.

#### D4. The authority root (decided)

**Decided: `OWNS`, `Scope`, and `store` live in the root kernel.**

- The engine gates every normative write on `OWNS`, so `OWNS` cannot be defined by a kernel a store could change. It joins `IS` and `DOMAIN` as vocabulary no store can redefine.
- Every kernel in a store (dialects, rule sets, authority files) is a scope that belongs to `store`. Ownership of `store` covers all of them unless a more specific `OWNS` overrides it.
- Dialects declare which of their types are scopes that can be owned (`Service MUST EXTENDS Scope`), and they no longer declare `OWNS` (section 4.4). This resolves I2.

**Decided: each store starts from a genesis claim signed by the system principal.**

- `taggart init --owner <principal>` makes the system principal write `<principal> MUST OWNS store` as the store's first claim. It is signed and recorded with the root kernel version.
- It is the only claim in the store that no `OWNS` claim authorizes. After it is written, it changes only through ordinary `OWNS store` authority.

**Decided: the root is a trusted origin, with no separation of duties at the root.**

- As with a certificate authority, the root will always be a weak point. The goal is one trusted, known origin, not a constrained one. The owner of `store` can issue any authority claim, including grants to itself.
- Accountability comes from transparency, as with Certificate Transparency: every authority change is an append-only claim with provenance, and `why` and `as_of` can always show who could do what, and when.
- Below the root, scope already limits authority. Grants, policies, and kernel changes need `OWNS store`, so a subordinate owner can act only inside its own scopes.
- Proposals to require co-signatures or forbid self-dealing are dropped.

**Decided: delegated connectors are bounded.**

- A connector writes `MUST OWNS` only when it acts for an owner (`HAS acts-for:`). It may write it only within scopes the delegator owns and strictly below them, never on `store` or on a kernel.
- It reads only the default branch, or a protected branch the store declares. Editing CODEOWNERS on a feature branch changes nothing.
- It never writes grants, policies, or further delegations.
- The delegated claims are supported by the delegator's ownership. When that ownership is retracted, they are retracted too.
- This resolves I7 and the CODEOWNERS capture risk. The `Authority` source kind and `authority:meta` (S4) are dropped. Meta-authority is simply the `OWNS store` holder.

#### D5. Anchors (decided)

**Decided: an anchor supports observed claims only if it has lineage to the genesis claim.**

- The grant rule from section 4.9 still applies: only a deterministic, artifact-anchored source (or a deterministic rule) may be granted observed. Lineage adds a check on each claim: is the anchor this claim rests on trustworthy?
- Lineage is a chain from the anchor back to genesis, as in X.509, where a certificate is trusted because its chain reaches the root.
- Lineage is ordinary support. Retracting any link in the chain, such as a trusted ref, a grant, or an owner's authority, retracts or demotes the observed claims above it through the usual cascade.

```mermaid
flowchart LR
  genesis["Genesis: arch MUST OWNS store"] --> trust["arch: repo main is a trusted ref"]
  trust --> ingest["connector:git ingests main at ab12"]
  ingest --> rev["revision ab12"]
  rev --> lsp["extractor:lsp, deterministic"]
  lsp --> obs["checkout CALLS ledger: observed"]
  fn["fn/summary, LLM"] --> genrev["generated revision"]
  genrev --> lsp2["extractor:lsp"]
  lsp2 --> capped["capped at empirical: chain broken at fn/summary"]
```

**Decided: the chain passes only through authority acts and deterministic transformations.**

- **Authority acts** are claims backed by `OWNS`: trusted refs (`repo:checkout MUST HAS trusted-ref: main`), grants, source registration, delegation, and acceptance.
- **Deterministic transformations** are extractors, rules, and the engine's own checks.
- The chain breaks at any non-deterministic source that no authority vouched for: agent writes, generative refreshes, and pairs' edits.
- **History that predates Taggart** gets lineage through a trusted ref. Each commit ingested from it passes through the connector that ingested it, which is a registered, granted source.
- **Rules** have `anchor: derived`. Their lineage is the lineage of their premises plus the rule's own registration. A deterministic rule whose premises are all observed may therefore conclude observed (fixes I6).
- **Generated content cannot launder certainty.** A deterministic extractor reading a generated revision is still deterministic, but it is not reading trusted input, so its claims are capped at empirical. This closes the class-laundering gap (theme 3).

**Decided: approval by an authoritative approver restores lineage for agent-authored content.**

- A merge into a trusted ref counts as an authority act when an approver who is **authoritative for the merge** approves it. That means the approver owns the merge target, the trusted ref or a scope containing it, at merge time. The approver does not have to own every changed path individually.
- A **review connector**, delegated in the same bounded way as CODEOWNERS, records the approval as `person:alice MUST ACCEPTS $rev:ab12`. It does so only for merges into trusted refs, and only when the approver was authoritative for that merge at merge time.
- The merged revision's lineage then runs from genesis to the approver's ownership, to the acceptance, to the revision. If that ownership is later retracted, the observed claims built on the revision are demoted through the cascade.
- Pair provenance still records who authored the content and who vouched for it (section 8.3).

**Decided: a claim whose anchor lacks lineage is capped at empirical.**

- The claim is written as `LIKELY`, with the reason for the missing lineage recorded. An observed grant implies the source may also write that relation as empirical.
- If the relation does not admit empirical (for example `IMPLEMENTS`, which admits observed and MUST only), the claim is kept as `#suggested`.
- Claims from local working trees and unmerged branches are therefore empirical until a merge restores lineage, which fits the substrate review's recommendation that working-tree revisions stay local (section 12.2).

#### D6. The rule language (decided)

**Decided: quantified norms are written on types and scopes, and inherited.**

```text
PaymentAdapter MUST IMPLEMENTS iface:IdempotentClient
path:web/** MUST-NOT REQUIRES path:db/**
```

- Whether a claim about a type is about the type itself or a norm for its instances is decided by the verb, the way a TypeScript clause is either in type position or value position. Each operand is a variable (`?s VERB ?t`) that must fit that position's domain or range, including subtypes. If the verb's domain includes `type`, the claim is about the type (`EXTENDS`, `HAS fidelity:`). If the subject is a type but the domain is not `type`, the claim is a norm inherited by instances (`PaymentAdapter MUST IMPLEMENTS iface:IdempotentClient`).
- A positive norm inherits on the subject only. A negative norm (`MUST-NOT`, `SHOULD-NOT`) inherits on both ends, so `path:web/** MUST-NOT REQUIRES path:db/**` meets `svc:checkout REQUIRES svc:ledger` when checkout is under `web/**` and ledger is under `db/**`.
- A norm on a type applies to every instance, through `IS` and subtyping. A norm on a scope applies to every part, through `PART-OF`. This is the same `inherits_down` mechanism that `OWNS` uses.
- Applying a norm to an instance is inheritance, not derivation, so "no ought from is" still holds. Rules cannot conclude norms.
- A normative premise may select who a conclusion is about. It does not set the conclusion's epistemic rank. The head's modality does. `MUST OWNS` plus a `LIKELY` premise yields `LIKELY INVESTIGATES`, not `SHOULD INVESTIGATES`, because `SHOULD` is epistemic rank 0 and cannot sit on an empirical premise.
- A more specific norm overrides a broader one. The owner of the narrower scope may write the exception.
- Confrontation happens per instance, so each adapter gets its own verdict.
- This resolves M11. The kernel draft's `HAS normative-premise: self` rules are dropped.

**Decided: `UNLESS` is stratified and depends on the world assumption.**

- A rule may not negate a relation it helps derive. This is checked at declaration.
- Over a relation that is closed-world at the view (an extractor's `EMITS` within its input scope, or engine relations such as `IN` and `SETTLED`), `UNLESS` can support an observed conclusion.
- Over an open-world relation, it caps the conclusion at empirical: "no evidence found", not "proven absent".
- Example: `?a LIKELY REQUIRES ?b UNLESS ?a REQUIRES ?b => Finding(?a, ?b) …` is valid, because the negated observed `REQUIRES` comes from a closed-world extractor.

**Decided: heads that create nodes use two visible forms.**

- `Finding(?a, ?b)` is a **per-rule node**: its id is keyed by the rule's label (for example `$rule/hidden-dependency`), the type, and the arguments. Two rules that raise findings about the same pair produce two findings.
- `ConsumerGroup[?p]` is a **shared accumulator**: its id is keyed by the type and the arguments only, so every rule and function that folds into it reaches the same node.
- Ids use the rule's label, not the digest of its text. Editing a rule does not change the ids of what it created. The digest is recorded in provenance.
- This replaces `group(?p)`, `domain(cluster)`, `finding(…)`, and `acc(Type, key:)` (M9).

**Decided: folds need no special level rule.**

- A fold's accumulator must be either a collection of references it never reads while building, or a bounded aggregate that holds only the previous step's state and never re-reads earlier members.
- Under either condition, combining partial results equals aggregating all members at once. That is what makes reduction trees valid, and it means the fold is semantically the aggregate of its members.
- Its level, and the level of every interior tree node, is therefore one more than the highest member level. Adding members never raises it (I10).
- The condition is part of the fold contract (section 5.5). A fold function whose `reads` includes anything beyond its accumulator's bounded state and the new member is rejected at registration.

**Decided: each relation position accepts a union of types.**

- A position's declared types form a union: `DOMAIN Class, Module` means Class or Module.
- A value fits if its type extends at least one member of the union. Types can therefore narrow (subtypes fit automatically) and broaden (add a type to the union).
- A variable must fit every position it appears in. A rule is rejected at declaration if no type can. For example, in `rule/pattern-consumers`, `?s` must be a Symbol, because the function's signature requires one (I11).

**Decided: a rule runs under the authority of the kernel that executes it.**

- Registering a rule in a kernel acts as the grant for its head relations. No separate `ASSERTED-BY` is needed. The engine checks at declaration that each head relation admits the head modality and passes the class and type checks (M10).
- **Provenance of work the runtime spawns:**
  - When a kernel's rule caused the work (for example, the derivation dependencies `rule/pattern-consumers` declares), the provenance is that **kernel's author**. Accountability and taint closure stay with the kernel that asked for the work. A refresh itself belongs to the consumer that wrote it (D13).
  - When no kernel asked for it (the engine's own checks: `engine:confront`, `engine:typecheck`, `engine:continuity`, `engine:settlement`), the provenance is the **runtime**. Their executing kernel is the root kernel.

**Decided: the smaller items.**

- `HAS confidence:` on a rule supplies `rule_conf` in the noisy-AND. It defaults to 100% for deterministic rules.
- `DEPENDS-ON` is its own relation, not an alias for `REQUIRES`, so the capability rule no longer reads its own output (I3).
- Cluster predicates (`cohesion > 0.7`), the unbound `cluster` key, and kNN triggers move to D8.

#### D7. Replay of generative output (decided)

**Decided: generated output is recorded, and replay never re-runs anything.**

- Each refresh of a derived node is a new, content-addressed **revision of that node**. It is recorded with the recipe hash, the input revision hashes it read (its basis), and its producer, like a Nix derivation (D13).
- Nodes that functions produce have computed ids (`ConsumerGroup[?p]`, `Domain[?k]`), so a new fold step, a changed recipe, or a different producer yields another revision of the same node, not a new node.
- The log, including generated revisions, is the truth. Replay reads the recorded revisions. Taggart never regenerates. A consumer may refresh a stale node, and that records a new revision.
- Generated revisions have no lineage (D5), so claims extracted from them are empirical at most. Replay can never create certainty.

**Decided: retention follows dependency.**

- A generated revision is kept while any claim, pin, or other output depends on it.
- A revision nothing depends on is pure cache. It may be evicted, keeping only its hash and basis, so staleness can still be computed. A later refresh records a new revision.
- Replay is therefore exact for everything anything relies on, and storage grows with what is used rather than with what was speculatively computed.
- Section 6 is updated to match. This closes theme 5 (projection that cannot be replayed).

#### D8. Similarity (decided)

**Decided: "similarity only nominates" applies to queries. In rules, similarity is a statistical fact.**

- A vector search result is a nomination, never an answer.
- In rules, a similarity score is a measured, statistical fact. Turning facts like this into beliefs with an explicit class, provenance, and `why` is the reason the rules engine exists. Principle 2 is reworded to say this.

**Decided: similarity facts are empirical, and clustering is a plug-in kernel.**

- Clustering is a capability, not a root-kernel feature. `kernel/cluster` is an ordinary kernel that extends `kernel@1` and declares `Cluster`, `SIMILAR-TO`, `IN`/`CONTAINS`, `cohesion`, and `extractor:cluster`. The root kernel has no similarity law and no built-in cluster engine. This dog-foods pluggability: if clustering can be written with the mechanisms any plug-in has, so can the next capability.
- `extractor:cluster` writes `A LIKELY SIMILAR-TO B` only for the pairs the index already materializes: the top k per node, which keeps it O(n·k), never all pairs.
- Cluster existence and membership are empirical: `?k LIKELY IS Cluster`, `?g LIKELY IN ?k`, and `?k LIKELY HAS cohesion: <score>`. They qualify only when the measurement can be rebuilt from the content and the model, with no runtime observation and no generative producer. A cluster's id is minted and kept by Jaccard continuity (D1).
- Each claim records the exact score and the embedding model's fingerprint as attributes. Its confidence is calibrated from the score (per model and domain, section 8.5); it is not the raw cosine.
- The relations admit only empirical, and the plug-in's grants are empirical only. Any rule may use these as premises, and by ordinary chaining every conclusion built on them is empirical at most.
- The embedding model is part of the extractor's implementation fingerprint. Changing it is a new implementation, and its first rebuild retracts the old model's claims by the closed-world rule every extractor follows.
- The plug-in checks its own limits with a law, `law/cluster-writes`, on the existing `admit` hook (D11). It rejects an `IS` whose object is not `Cluster`, a `CONTINUES-AS` that is not between clusters, and any `SIMILAR-TO` or `IN` that names a revision without lineage (D9). The law only narrows, so it needs no override.

**Consequences:**

- `rule/domain-identification` is an ordinary rule with a bound cluster: `?k LIKELY IS Cluster, ?g LIKELY IN ?k, ?k LIKELY HAS cohesion: ?c, ?c > 0.7 => integrate(recipe/domain, Domain[?k], ?g)` (section 5.3).
- kNN triggers are rules over `LIKELY SIMILAR-TO`.
- Embedding-based `verify` and Jaccard continuity remain engine checks over projection. They decide whether a generated output is kept, or whether a cluster keeps its id, and they create no beliefs.
- A generated `Domain` is empirical. It becomes authoritative only through claims written about it, such as an owner's `MUST OWNS domain:Payments` or a human pin.
- This closes theme 6. Index poisoning (theme 7) is handled in D9.

#### D9. Abuse controls (decided)

**Decided: human attention is protected by review budgets and an evidence bar.**

- Every review item (a `#suggested` claim, a challenge, a demoted normative proposal) counts against the review budget of the **accountable human principal**: the principal of the pair or agent that raised it.
- Each scope has a daily quota. Items beyond it are **held**, not dropped, and ranked by blast radius and confidence.
- A challenge reaches an authority only when it clears an **evidence bar**: empirical confidence above the review band, and corroboration from at least two independent partitions. Below the bar it waits in the challenger's own queue.
- Claim keys already deduplicate: many agents raising the same challenge write into one belief series.

**Decided: independence is counted per principal, and near-identical contexts merge.**

- Corroboration counts at most once per accountable human principal, however many agents or sessions that principal runs.
- Two contexts count as one partition when their content is near-identical, not only when their fingerprint hashes match. Trivially edited rules files are one prior.
- Different model families still add independence, but only within the one-per-principal cap.
- Calibration (section 8.5) keeps down-weighting sources whose claims are later refuted.

**Decided: rule-facing similarity facts require lineage.**

- `extractor:cluster` writes `LIKELY SIMILAR-TO` and `LIKELY IN` claims only between revisions that have lineage to genesis (D5), meaning trusted refs and accepted merges. The plug-in's `law/cluster-writes` enforces this at admission.
- Content without lineage (agent drafts, branches that have not merged, generated revisions) stays searchable in queries, where it only nominates. It never becomes a fact rules can use.
- Poisoning the rule-facing index therefore requires an approved merge into a trusted ref, and that has an accountable approver.

**Decided: forced work is bounded by rate caps only.**

- The per-principal rate caps on `settle` and `refresh` (section 5.5) are the controls. Refreshes that fail verification still count. No per-requester charging or ownership gate is added.
- Taggart spends nothing on generation (D13). The model cost of a refresh is the refreshing consumer's. Staleness caused by rules is attributed to the kernel's author (D6).
- Known limit: within those caps, one requester can flood the admission queue, and other writes then wait. If this shows up in practice, per-requester quotas are the natural next control.

#### D10. Substrate staging (decided)

**Decided: storage sits behind engine ports, with a conformance suite.**

The engine is an in-memory incremental evaluator over a durable, commit-ordered log. Every backend implements these seven ports and must pass the conformance suite for each requirement:

| Port | Holds | Requirements from D1–D9 |
|---|---|---|
| `LogPort` | The append-only, commit-ordered log of revisions and claims | Generation numbers and fast ancestry checks: is V a descendant of A but not of B (D1). The signed genesis claim (D4). Proposals, verdicts, blocks, and releases, so a write is durable at intake (D11). |
| `FactPort` | Claims by key, support links, belief series | Canonical ids for claim keys (D3). Existence and lineage carried as support, with retraction cascades (D1, D5). Pinned references across kernels (D3). |
| `ProjectionPort` | Views at a revision or branch head | A cached mapping from each old id to its current id through continuity, per branch head (D1). Liveness intervals. |
| `IndexPort` | Vectors, keyed by model version | Queries over all content. Facts that rules can use are computed only for revisions with lineage (D8, D9). |
| `QueuePort` | Durable jobs and cursors | Extractor runs, `react` deliveries to producers, cursors for wide rules and staleness propagation (section 5.5), and retry jobs that re-resolve a missing law (D11). |
| `BlobPort` | Revision contents and law artifacts | Eviction by dependency, keeping only the hash and basis (D7). Law artifacts are keyed by fingerprint and never evicted while a commit depends on them (D11). |
| `StatePort` | The engine's working state that is not history | Tables of keyed values, written as the engine changes them and read back when a store reopens (below). |

**Decided: a store reopens where it was last synced.** A backend that is durable (`Backend::DURABLE`) keeps one transaction open, and `Backend::sync` commits it. The engine syncs when its outermost settle returns and at the other public calls that write, so a write and everything it caused become durable together, and a crash loses only what came after the last sync. `Engine::open(stores, …)` bootstraps an empty store, and reopens any other:

1. It checks that the kernel's label and the sha256 of its text are the ones the store was bootstrapped from.
2. It reads the law roots from the log's `Laws` records and verifies them.
3. It activates: hooks, laws from pinned blobs (no network), confront cells, and producer bindings.
4. It compiles every stored `HAS rule:` declaration, oldest first, and activates again.
5. It restores the working state from `StatePort`: firings, derivation depths, source runs (rebuilding which run emitted each claim), confront outcomes and continuity copies (including those never admitted), writes held or blocked, recorded calls, review and refresh rate counts, the logical clock, and the next proposal id.
6. It seeds kernel/generative's last view of each derived node with a full pass that queues nothing, since the durable queue already holds the `became stale` events that were due. An embedder attached before the next pass seeds it again.

Reopening writes nothing to the log unless the laws changed. `crates/taggart-testkit/tests/reopen.rs` runs each scenario three ways: kept open, closed midway, and crashed midway. Each time the reopened store matches the one that closed, and the rest of the scenario writes the same log.

**Decided: a store moves to another root kernel only when asked.** `Engine::open` refuses a kernel whose label or text differs from the one the store runs (`EngineError::KernelChanged`). Rebuilding a law package changes the text, since the text carries package fingerprints and suite hashes. `Engine::open_upgrading` (`taggartd` or `taggart` with `--upgrade-kernel`) upgrades the store instead:

1. The new kernel's laws must load as they would at bootstrap: each resolves, passes its suite, and meets its requirements, checked against the store's own law roots. Its key law must key the old kernel's claims as the store holds them.
2. The store resumes under the old kernel.
3. The new kernel's claims are committed as axioms, and the old kernel's claims it no longer makes are retracted for the old kernel. Each is a logged commit with its effect, so replay reproduces the upgrade.
4. Under a new label every kernel claim is re-keyed, since `@kernel` forms keys. The supports and rule firings that rested on an old claim move to the same claim under the new label, so nothing that depended on it closes.
5. The laws the new kernel adds or re-pins activate, and a new law root is recorded. Each admit law among them re-judges what was committed before it, and marks what it would now refuse `#suggested`.
6. The store records the new kernel as the one it runs.

The upgrade becomes durable only once it is complete. If a step fails, nothing it wrote is kept and the store still runs the old kernel. `crates/taggart-testkit/tests/kernel_upgrade.rs` covers a changed text, a new label, a new admit law, and a kernel whose law does not load.

**Decided: backends are staged.** Ports and the conformance suite come first. Then SQLite, which serves the vertical slice, team pilots, and every local overlay permanently. Then Postgres with pgvector, which serves the org store once pilots outgrow a single writer on one machine.

**Decided: one org code store, with `repo` as a scope key.**

- A store is a governance boundary: one genesis claim, one root of authority, one budget.
- Relations across repos are ordinary claims, and authority is per scope through `OWNS repo:…`.
- The engine loads a working set by scope, so memory is bounded by active scopes, not by the size of the org.
- Rules across stores stay deferred without blocking anything.

**Decided: local overlays pull read-only, and push only claims whose anchors have lineage.**

- **Down**: an overlay replicates the scopes it needs from the org store, read-only.
- **Up**: it pushes claims whose anchor is a revision with lineage (for example "this merged function is flaky"). A push is an ordinary write under the developer's principal, through the org store's grants, budgets, and D9 controls.
- **Never up**: working-tree revisions, and claims anchored on them. They reach the org store only when the code merges and is re-extracted from the trusted ref.

#### D11. Laws are pinned artifacts (decided)

Raised after D1–D10: the kernel's laws were prose that the engine was assumed to implement, so the self-consistency check could not actually compare anything.

**Decided: a law is pinned like an extractor.**

- Every law has `HAS implementation:` with a fingerprinted specifier and `HAS conformance:` naming its tests. Its prose is a gloss, and the pin is what runs.
- The specifier grammar gains an optional `#export`, so one package can hold many laws. The fingerprint covers the whole package.
- The only unpinned code is the engine core: pin resolution, hook dispatch, verdict composition, and the ports.
- A law that can't run blocks only the writes its `matches` selector covers, and they are never admitted unchecked (see below).

**Decided: writes are durable at intake, and a missing law blocks rather than decides.**

- **Every write is a proposal first.** It is appended to the log before admission, and the caller gets a proposal id. Normally proposal, verdict, and commit happen in one step.
- **A missing law produces no verdict.** A law "can't run" when it fails to resolve, fails its fingerprint, or fails conformance. The core then marks each proposal the law matches as `blocked` on that law and fingerprint. This is separate from `hold`, which stays a verdict that laws such as `law/review` return.
- **Scope of a block.** A law declares `HAS matches:` for the writes it applies to. A plug-in law defaults to writes by its kernel's sources or using its kernel's relations. A law with no selector blocks its whole hook.
- **Recovery.** A `QueuePort` job retries with backoff. It will accept the exact fingerprint from any source: the registry, a mirror, a peer store, or an owner upload. Only the fingerprint matters, so the source doesn't need to be trusted. On success the artifact is written to the `BlobPort`, and a `release` record is logged.
- **Re-admission.** Released proposals are admitted again in full, against the current head rather than their original base revision, and in intake order. A later proposal on the same claim key waits behind a blocked one; other keys proceed.
- **Other exits.** With `MUST OWNS store`, the owner can repin the law, uninstall its kernel (recorded in each proposal's `why`), or reject the blocked proposals. No timeout admits or drops anything.
- **Prevention.** `law/install` fetches the artifact, verifies it, runs conformance, and stores it at registration; any failure rejects the install. Root laws ship inside the `kernel@N` bundle. Commits depend on the fingerprints that admitted them, so those artifacts are retained. Overlays copy artifacts with the scopes they pull. A block therefore needs blob loss or an incomplete overlay copy.
- **Frozen laws.** A missing `key`, `commit`, or `replay` law makes the store read-only until the bundle is restored.

**Decided: laws bind to hooks, which are declared as claims in `kernel@1`.**

- The hooks, in pipeline order, are `parse`, `key`, `register`, `fire`, `confront`, `admit`, `commit`, and `replay`. D13 adds `react`, an effect hook after commit that only producers bind to. The read path has one more, `resolve`, so belief ranking and projection are laws too, not unstated engine behavior.
- `register` runs once per declaration, and `admit` runs on every write. Laws with a half at each point are split in two: type-check becomes `law/type-check-declare` and `law/type-check`, and chaining becomes `law/chain` and `law/rank`.
- There are three kinds of hook, and D13 adds a fourth:
  - *Computing* hooks return a value made of named parts, with exactly one law per part.
  - *Verdict* hooks let many laws attach, running in stratum order.
  - *Table* hooks let laws contribute cells.
  - *Effect* hooks (D13) take producers, not laws, and emit proposals after commit.
- Plug-in kernels cannot add hooks (for now).

**Decided: one law evaluation returns exactly one verdict.**

- The verdicts are `pass`, `cap`, `demote`, `hold`, `reject`, and `split`. The most severe verdict wins, and every verdict is recorded in the claim's `why`.
- If a law would need to fan out, its subject is composite. It then returns `split`, and each part is evaluated again by the same law. Each part must be strictly smaller than the input, or the result is `reject`.
- A capped write re-enters admission as a new write. The lineage-then-`#suggested` fallback is therefore two laws, `law/lineage` and then `law/admits`, not engine behavior.

**Decided: laws that shape keys are frozen; the others apply forward.**

- `key`, `commit`, and `replay` laws are frozen, and changing one needs a store migration.
- A new pin on an upgradable law applies from a revision forward. Each commit records the fingerprints of the laws that admitted it, and replay reads recorded verdicts rather than re-running laws.
- An optional re-admission sweep writes `#suggested` claims or retractions for past writes that would now fail. It never rewrites history.

**Decided: plug-in kernels can ship laws with full power, gated by install.**

- Registering a law outside `kernel@1` requires the installer to hold `MUST OWNS store` (`law/install`).
- A plug-in law may replace another law's verdict only through an explicit `HAS overrides: law/X @scope:S`, which the store owner accepts at install. Frozen and core laws can never be overridden.
- This follows D4's trusted-origin reasoning: the store owner is already the root of authority.

**Decided: confrontation is an extensible table.**

- The root cells are defaults: `law/confront` supplies every cell except empirical against empirical, which `law/independence` supplies.
- A kernel adds cells, and new outcome kinds, for relations it declares. The most specific cell wins, and any other cell needs an override.
- Every outcome is a write and passes admission.

**Consequences:**

- Policy numbers move out of law text into policy attributes (`review-budget`, `evidence-partitions`, `partition-merge-similarity`), so a store tunes them without a new kernel.
- `kernel/cluster` enforces its own limits with `law/cluster-writes` on `admit`. That closes the question of grants that narrow by object type or input.
- The self-consistency check becomes real: resolve each pin, verify its fingerprint, and run its conformance suite.

**Decided: `kernel@1` holds exactly what the core or a root law reads.**

- `law/closure` enforces this. It flags terms nothing reads and terms read but not declared.
- Moved out on this basis: `Group`, `Path`, and `SAME-AS` go to `dialect/core`. The generative-function contract becomes the `kernel/generative` plug-in, as clustering did in D8.
- `law/replay` now speaks of any non-deterministic source, not functions. The rule grammar has a generic call form in heads that `kernel/generative` gives meaning to.
- A plug-in may bind a new *part* on an existing computing hook (for example `grammar/signature` on `parse`). It still may not add a hook.

**Decided: the read path is a hook too.**

- `resolve` is a computing hook with two parts: `law/belief` ranks a belief series by the read's policy, and `law/projection` applies view filters, `#contested`, and `#suggested` visibility.
- The rule-firing hook is renamed `fire`, because `derive` is already a generative mode.

**Decided: conformance suites are test code in the law's package,** built as a WebAssembly test component that the host links against the law under test.

**Decided: a suite's pass is recorded, and trusted only by the same build.**

- **The key.** A pass is keyed by everything it depends on:
  - the engine build: a digest of the engine, model, syntax, ports and host sources, the WIT, `Cargo.lock`, the compiler, the profile and the target;
  - the host's wasmtime compatibility;
  - the law's package and whole definition, its fuel and reads among them;
  - the suite;
  - the root kernel text each case boots from.
- **Where it lives.** The engine records the pass beside the compiled-code cache, as `<cache>/conformance/<key>`. It takes a recorded pass as the check, trusting it as it trusts the compiled code beside it.
- **Only passes.** A failing suite runs, and reports its case, every time.
- **Minted first.** `cargo xtask test` first runs every root law's suite on an empty cache and records the passes in `target/law-cache`, so the tests after it boot from them.
- **Local only.** Recorded passes come only from this machine's cache, never from a shared or remote one.

**Decided: a law that fails deterministically on an input rejects that write.** A trap, fuel exhaustion, or a query outside its declared `HAS reads:` gives the same result on every retry. The write is rejected with the law named in `why`. Only a law that can't be loaded at all blocks proposals.

**Decided (with the runner): laws resolve through the runner, and the store commits to its law set.**

- A law pin keeps its meaning: the sha256 of the component bytes. `LawResolver::vendor` fetches each pinned package from the registry, checks the component against the pin and each suite the package ships against its digest, and caches both by fingerprint. The engine reads only that cache, so it never waits on the network; a pin that is not vendored is not available, and blocks the writes it matches until it is.
- **The law root.** Each active law is a leaf `{label, fingerprint, conformance, abi, supersedes, requires}`, sorted by label; the root is their RFC 6962 merkle root. Including lineage and requirements means the root commits to what the laws depend on, not just what they are.
- **Recorded.** The store logs a `Laws {root, prev, leaves}` record at bootstrap and whenever the active set changes, each linked to the one before, so the log says which laws judged every stretch of it.
- **Cited.** The genesis claim carries `@kernel-root:<root>` (`law/root`, core). A genesis that cites no root, or another one, is rejected with the leaves that differ when the store knows the cited root. A store rebooted against a recorded root (`Engine::bootstrap_expecting`) refuses to boot if its kernel's laws differ, naming each law.
- **Checked.** Replay recomputes every `Laws` record from its leaves, checks the chain, and compares each with the root the store held, reporting `law root differs at law/X: fingerprint A -> B`. `Root::proof` gives one law's inclusion proof, which `root::verify` checks without the other leaves.

#### D12. Implementation hosting (decided)

**Decided: the engine is Rust, run as a daemon that is each store's single writer.**

- D10 requires a single writer per store. Cursor starts one stdio MCP server per window and per agent, so an engine embedded in each MCP process would mean several writers.
- `taggartd` owns a store on a machine. It runs evaluation, admission, commit, the law host, and the ports. The first client that needs the store starts it.
- **Decided: clients speak `taggart/1`** (section 10.2), JSON lines over the store's Unix socket, typed by `taggart-wire`. Every operation has a capability class, and a connection's principal and tier are fixed when it says hello. The REPL is a client like any other: everything it can do is a protocol operation, and what it keeps for itself (its view, marks, numbered rows, and transcript) never crosses the wire.
- The shim is the `taggart-mcp` binary, installed beside `taggartd`. It adapts MCP stdio to the daemon's local socket, mapping its tools one to one onto `taggart/1` operations and offering only those in the tier it asked for. It starts the store's daemon when nobody is listening, and it holds no state of its own.
- One static binary also serves local overlays (D10): developers and agent sandboxes need no Node runtime to hold a store.
- Bindings (napi-rs for Node, later PyO3 for Python) give SDKs a typed client and, where useful, a read-only in-process parser and type-checker, for example for live diagnostics. They never write to a store.

**Decided: every law is WebAssembly, root laws included.**

- `wasmtime`, the reference runtime for WebAssembly components, is written in Rust. Fuel metering, restricting imports, and caching compiled code are all native to it.
- Running a native build of a root law would mean the pin was not what runs. Compiled code is cached by fingerprint and runtime version, so the speed cost is small.
- The host interface is in `kernel-draft.md` (`grammar/host`): the input in canonical form, a `query` import limited to declared shapes, no clock, network, filesystem, or randomness, fuel per evaluation, and the recorded read set.
- Specifiers are unchanged. npm and git remain the channels; packages contain `.wasm`.

**Decided: extractors, connectors, and producers run out of process.**

- They need I/O (files, LSP servers, external APIs, model endpoints), which laws must never have.
- `taggartd` verifies the pinned artifact and launches exactly that. It runs in any language through the SDK and only submits proposals, which pass admission like any write.
- An artifact comes in one of two kinds, named by its `taggart.json`: a **process** that speaks the JSON-lines protocol `taggart-source/3` on stdin and stdout (bytes, such as a revision's content, as base64 strings; while a call runs, the process may write `{"progress": text}` lines, each of which starts the call's timeout again), or a **WASI** component implementing `wit/source.wit` (the `extractor-package`, `batched-extractor-package` or `producer-package` world). The host's `init` offers `taggart-source/2` with `upgrade: "taggart-source/3"`, and a source answers the protocol it speaks. Under `/3`, `extract` takes `resume` (a checkpoint, or null) beside the revision, and the extractor may write `{"batch": {claims, revisions, checkpoint}}` lines before it answers with the rest: the daemon commits each batch as it comes (retracting nothing until the run finishes), keeps the pending run and its checkpoint in the store, and on a relaunch after a pause, a crash or a restart sends the last committed checkpoint as `resume`, so the extractor skips what it sent. A batched WASI component imports `emitter.emit-batch` for the same. A `/2` source, and a `/3` source talking to a `/2` host, answer in one piece. `taggart-source-sdk`'s `Emitter` sends batches from `Extractor::extract_batched`, and buffers them into one answer under `/2`, run under wasmtime with fuel and memory limits and no network. Both serve extractors and producers; `taggart-source-sdk` gives an author either from the same code.
- The engine runs no generative work. Consumers refresh stale derived nodes through MCP, and installed producers through the SDK (D13).

**Consequences:**

- The trust split is structural: laws decide and cannot touch the world; producers touch the world but only through admission.
- A rough crate layout:
  - `taggart-syntax`: parser, canonical form, keys; shared with the language server as the tree-sitter grammar's reference.
  - `taggart-engine`: evaluator, dispatch, verdicts, proposals.
  - `taggart-host`: wasmtime.
  - `taggart-ports`, with `-sqlite` and `-postgres` backends.
  - `taggart-wire` (`taggart/1`: requests, responses, framing, and the client), `taggart-daemon` (`taggartd`), `taggart-mcp`, `taggart-ls` (the editors' language server, section 10.3).
  - `taggart-law-sdk`: laws in Rust, compiled to WebAssembly.
  - `taggart-node`: the Node client and bindings.
- The vertical slice builds the daemon from the start, because a second Cursor window is already a second writer.
- **Decided: a process source is not sandboxed, except from the taggart workspace.** It may read files, run language servers, and reach the network with its own credentials, which is what the process kind is for. It must not read or write the store, the artifact cache, or the rest of the workspace directly: it sees only what the runner sends it and returns what it finds, the way `extractor:lsp` unpacks each revision into a scratch directory outside the workspace. The intended enforcement is a chroot-like confinement of the process; it is not built. Resource limits beyond the call timeout are still open (section 13, extractor contract).

#### D13. Generative derivation is refresh, not execution (decided)

Raised while designing generative workers: is there any case where Taggart itself must regenerate an artifact rather than have one provided? No. Replay never re-runs (D7), an evicted non-deterministic output cannot be reproduced anyway, and upgrades apply forward (D11). What Taggart must own is the demand side: knowing what is stale, keeping each refresh's basis bounded, and admitting results against the node's contract.

**Decided: the engine runs no generative work.**

- A rule head that names a recipe declares a derivation dependency. Firing it marks the node stale when the basis changes. The engine invokes, queues, and budgets nothing for it.
- There is no generative worker pool, provider contract, or per-function budget in the engine. Taggart's costs are extraction, rules, embeddings, and the index.

**Decided: a function becomes a recipe.**

- A recipe is a pinned, content-hashed spec: instructions, output type (and so schema), signature, reads, input cap, level, fan-out, verification, and cutoff. It is a node, not a source, and it runs nowhere.
- Every refreshed revision records the recipe hash, its basis, and its producer.

**Decided: loose fulfillment, advertised on read.**

- Every read of a derived node reports freshness (`fresh`, `stale`, `missing`) through the `resolve` hook, and a stale node carries its refresh contract: the recipe, mode, and exact basis to read.
- There are no work orders. A consuming agent decides whether a stale node is good enough, or refreshes it.
- Anything granted `REFRESHES` for the output type may fulfil: an agent, a pair, or an installed producer. The producer is provenance, not identity. Verification gates the write and calibration weights producers.

**Decided: a refresh is a governed write.**

- The basis must match the advertised contract (bounded arity and size, fold shape). The output must fit the schema and pass the embedding check.
- **Compare-and-set on the basis**: the first refresh to commit wins; a second for the same basis is rejected as already fresh.
- Refreshes count against D9's per-principal rate caps, including ones that fail verification. They are empirical at most, by the ordinary lineage rule.

**Decided: the reconstruction check is refreshable.** It needs a model, so Taggart cannot run it. On pinned `integrate` nodes it is advertised as **verification due**, and a consumer that performs it writes the result as an empirical claim about the revision. The embedding check stays in Taggart.

**Decided: plug-ins may generate, through producers.** A store configures its own summarizers, classifiers, and similar code as it needs (section 5.5).

- A `Producer` is a source shipped by a plug-in kernel and pinned like an extractor. `taggartd` verifies and launches it out of process (D12).
- It binds to `react`, a new `kernel@1` hook of a new kind, *effect*. The hook fires after commit, asynchronously and at least once, for committed writes and staleness events its `matches` selects. Only producers bind to it, and its only output is proposals. Plug-ins still cannot add hooks.
- It may write anything its install-time grants allow, empirical at most, and each write passes admission like any other.
- **It owns its inference and authentication.** Model, endpoints, and credentials come from its deployment environment and an opaque `config` blob. Taggart and the rules spec never see them.
- A missing or failing producer blocks nothing; nodes stay stale.

**Deferred: a Taggart-aware refresher agent.** An agent that browses stale nodes and refreshes them, for example an Inference-Server agent template using Taggart's MCP through `mcpProviders`, is out of scope for the core. It waits for a generative use case we are implementing (section 13). Stores that need unattended freshness install a producer.

**Consequences:**

- Section 5.5 keeps its structural controls (bounded bases, reduction trees, levels, fan-out, declared reads, early cutoff, settlement) and drops the invocation queue, worker pool, and budgets.
- The AI Platform needs no Taggart-specific provider. Any agent that can use Taggart's MCP can refresh, and a producer can call the AI Platform with its own credentials.
- Settlement now decides when refresh contracts are offered, not when work is scheduled.

#### D14. Closing the root kernel's open questions (decided)

Raised while listing what the full root kernel still needs: five questions from `kernel-draft.md` were left open (M12, M14, I13, M15, N10/N12), and two of them block root laws.

**Decided: norms carry no confidence (M12).**

- A normative claim is 100% or retracted at 0%. A normative write with any other confidence is rejected.
- Each thing a confidence might have meant already has a home: the strength of an obligation is its modality (`MUST`, `SHOULD`, `MAY`); priority between conflicting norms is the more specific `OWNS` scope; doubt about a norm is an empirical challenge against it (D9).
- A verdict's confidence comes from the fact side only.
- Exception: a `#suggested` norm keeps the proposer's confidence, which only ranks the review queue. It is not a belief, so the number never reaches a verdict.

**Decided: `**` names a subtree scope (M14).**

- `path:services/payments/**` is surface syntax for the scope node of the directory `services/payments/`. `**` is allowed only as the final segment; there are no mid-pattern wildcards.
- Path extractors emit the hierarchy: each file and directory is `PART-OF` its parent directory. `inherits_down` walks `PART-OF`, and the most specific scope is the deepest one. This is the same tree that `OWNS` inheritance and lowest-common-owner escalation (section 8.6) already assume.
- A norm with a scope endpoint applies where the other endpoint's node is `PART-OF` that scope, directly or transitively: the subject only for a positive norm, both ends for a negative one (D6). Checking it is an ancestor walk on each end.
- Arbitrary patterns, such as CODEOWNERS globs, are expanded by their importer into subtree scopes at extraction time, under the importer's bounded scope. The kernel has no pattern matching.

**Decided: a retention pin is a claim, and its support edge is derived (I13).**

- Pinning is always a claim: `PINS`, from a principal to a derived node. At commit, `law/existence` turns a live pin claim into a support edge, the same way it turns existence claims into support. Retention is reachability from live pin claims. The edge stays structural (section 3.2); the act of pinning has history, a `why`, and authority checks.
- A human pin is `MUST PINS`: normative, so 100% by M12, durable, and removed only by retraction.
- An agent pin is `LIKELY PINS` with a confidence, which is the lease. Promotion is a human writing `MUST PINS`.
- A rule pin is a rule's `PINS` conclusion, supported like any derivation.

**Decided: two words for two kinds of pin.** A **retention pin** keeps a derived node alive (section 6). A **revision pin** (`@rev:`) fixes a claim reference to the belief at one revision (D3).

**Decided: fidelity stays an integer rank (M15).** Integers are a total order, which is already a lattice: join is max, meet is min. The signature check is `integrate` at or above the maximum of its inputs and `derive` at or below the minimum. Unrelated types are comparable, which is accepted for now. Fidelity belongs to `kernel/generative`, so this does not block the root kernel.

**Decided: laws have a typed WIT interface per hook kind (N10, N12).**

- Each hook kind's input and output are WIT records, not opaque bytes, so a law can be written in any language that builds components. The WIT package version is the law ABI, and a law's pin names the version it was built against.
- Queries become a typed import interface, one function per shape. `HAS reads:` still limits which shapes a law may call.
- The `effect` hook kind has no WIT. Producers run out of process (D13).

**Decided: a conformance suite is golden cases written in claim text (N10, N12).**

- A case is a small store fixture (the claims that exist), a hook input (for `admit`, the proposed write), and the expected verdict or value.
- A suite is a content-addressed blob named by `HAS conformance:`. The host runs it at install and on every start, with a query provider over the fixture claims. A law that fails its suite is treated as unresolved: the proposals it matches are blocked (D11).
- Cases are deterministic and readable, and do not depend on the language a law is written in.

**Consequences:**

- `law/normative-write` and norm inheritance can be built on `PART-OF` alone. `law/install` and `law/closure` can be built once the WIT interface and the suite format exist. `law/closure` still needs every root law to declare `HAS reads:`.
- `kernel@1` gains `PINS`, and `law/existence` gains the pin clause.
- Section 6 uses "retention pin" throughout.

#### D15. Law dependencies (decided)

Raised with the runner: a dependent law needs to say "`law/base` 2.0 or later", but a pin is a hash, and hashes have no order.

**Decided: pins stay exact; what a law needs of another is a requirement, checked against the pinned set** the way a manifest's ranges are checked against its lockfile. A law declares each with `HAS requires:` and a backticked value in one of three forms:

- `law/a passes sha256:<suite>` is **compatibility**: the pinned `law/a` must pass suite S, which the dependent ships. It is what a semver major version promises, checked by running it rather than trusted.
- `law/a since sha256:<fp>` is **ordering**: `law/a` must be `fp` or supersede it, through its declared `HAS supersedes:` fingerprints or because this store's law roots held `fp` for it before. It is the hash-native `>=`, like a git commit containing another.
- `law/a version <range>` is a **hint**: the pin's version must satisfy the semver range. It is the cheapest check, and only as good as the publisher.

**Decided: requirements are checked whenever the pinned set changes** (`law/requires`, core):

- at bootstrap, for the root laws: an unmet requirement is `EngineError::Requirement` and the kernel does not boot;
- at install, as part of vendoring, so `law/install` rejects with the reason;
- when a law is upgraded, against every law that requires something of it. An upgrade that would break a dependent is refused, naming the dependent and the requirement, and the old pin stays active.

**Decided: ranges live only in resolution.** `LawResolver::resolve(package, export, range)` picks the highest registry version in range and returns the exact pin to write; `resolve_where` also skips versions a check refuses, such as `Engine::check_upgrade` for a law that would break a dependent. No range is ever stored in a pin.

---

## 13. Open questions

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

---

## 14. Glossary

- **Store**: a governance boundary with one genesis claim, one root of authority, and one budget, holding its kernels, claims, and revisions. Backed by SQLite or Postgres through the engine ports. For code, there is one org store with `repo` as a scope key.
- **Engine port**: one of the six storage interfaces the engine uses (log, facts, projection, index, queue, blobs). Every backend must pass the conformance suite for all six.
- **Local overlay**: a local SQLite store that pulls scopes from the org store read-only and pushes only claims anchored on revisions with lineage.
- **Dialect**: a store's vocabulary (node types and base relations), expressed as claims in the core dialect.
- **Base relation**: a dialect-declared relation (for example `REQUIRES`) with gloss, domain / range, inverse, admitted modalities, properties, scope, and who may assert it.
- **Modality**: the fixed kernel set (observed, empirical, `MUST` / `SHOULD` / `MAY` / `SHOULD-NOT` / `MUST-NOT`). Applied to a base relation, it forms a verb with exactly one claim class.
- **Confrontation**: combining two claims on the same base relation and endpoints (verification, compliance verdicts, corroboration, norm conflicts).
- **Chaining**: combining premises about different facts in a rule. Uncertainty propagates, and there is no "ought" from "is".
- **Verdict verb**: `SATISFIES` / `VIOLATES`. It consumes a norm and yields an observed or empirical conclusion.
- **Kernel**: any compiled unit of claims (a dialect, a rule set, an authority file), treated as one unit for execution. Labels are scoped to their kernel, and references into another kernel are pinned dependencies.
- **Root kernel**: the self-described meta-relations, modalities, hooks, and laws, shipped as `kernel@N` under a system principal.
- **Plug-in kernel**: a kernel that adds a capability using only what any kernel can declare: types, relations, sources, grants, and laws on existing hooks. `kernel/cluster` is the reference example.
- **Law**: a pinned, fingerprinted artifact bound to one hook, with a conformance suite. Its prose rule is a gloss.
- **Hook**: a point in the write pipeline, declared in `kernel@1`. It is computing, verdict, table, or effect.
- **Producer**: plug-in code bound to the `react` hook. It runs out of process with its own inference and credentials, and turns committed writes or staleness into proposals, empirical at most.
- **Verdict**: what one law evaluation returns: `pass`, `cap`, `demote`, `hold`, `reject`, or `split`.
- **Engine core**: the only unpinned code: pin resolution, law hosting, hook dispatch, verdict composition, proposals, and the ports.
- **taggartd**: the Rust daemon that owns a store on a machine and is its single writer. MCP shims, the language server, and SDKs connect to it over a local socket.
- **Claim reference**: a `$`-prefixed pointer to a claim key: an inline key `$(…)`, a label `$name`, or a canonical id `$sha256:…`, optionally pinned with `@rev:`.
- **Dialect fingerprint**: a hash of the dialect claims a claim was written and checked under.
- **Source**: an entity of a kernel source kind (`Extractor`, `Connector`, `Agent`, and so on) with `deterministic` and `anchor` properties. It is registered by the store.
- **Grant**: `<relation> ASSERTED-BY <source> @modality:<m>`. A normative, authority-gated permission, checked by the kernel's admissibility rule.
- **Implementation specifier**: a package.json-style reference (package, `git+` URL, or `file://`) plus a required `@<algorithm>:<digest>` fingerprint.
- **Node / Revision**: a stable typed identity / an immutable, content-addressed snapshot in a DAG.
- **Claim**: an append-only belief with confidence, provenance, and support.
- **Claim key**: the identity of the fact whose belief evolves over time.
- **Structural edge**: a system fact (lineage, support, part_of). It has no belief semantics.
- **Similarity index**: disposable, model-versioned measurement. In queries it produces candidates only. In rules, the `kernel/cluster` plug-in exposes it as empirical `SIMILAR-TO` and cluster `IN` claims.
- **Rule**: a deterministic `premises => conclusion`, stored as data.
- **Recipe**: a pinned, content-hashed spec for a derived node: an LLM-written `integrate` (join, higher fidelity) or `derive` (meet, lower resolution), with its output type, signature, reads, and verification. Declared in the `kernel/generative` plug-in. Taggart never runs it.
- **Refresh**: a consumer's or producer's write of a new revision of a stale derived node, naming the basis it read. It is admitted against the recipe's contract and is empirical at most.
- **Stale**: a derived node whose basis no longer matches its inputs' current revisions. Reads report it with a refresh contract.
- **Level / fan-out**: the recursion bounds on generative output. Together they keep derived nodes linear in the number of base nodes.
- **Basis / early cutoff**: `hash(recipe hash, the parts of each input revision the recipe reads)`. When a refresh reproduces the same output (or moves its embedding less than epsilon), staleness stops propagating.
- **Bounded invocation**: an extractor or connector run, or a refresh, with constant-size scope (arity 1 or 2, size-capped inputs). A refresh declares the basis it read.
- **Fold / reduction tree**: a group-level result built from binary `integrate` steps into a hub-keyed accumulator, arranged as a tree with branching k. A membership change stales O(log_k m) nodes.
- **Proposal log**: the durable log every write enters before admission, and that the single writer commits from (D11).
- **Settlement**: the point at which revisions become the basis of refresh contracts. It happens automatically (commit, merge, quiet period) or on request (`settle`), can be deferred per session (`hold`), and is recorded as a claim.
- **Projection**: the resolved belief graph, unpinned derived nodes, and indexes. All of it can be rebuilt.
- **Retention pin**: a `PINS` claim that supports a derived node and gives it a history. Human pins (`MUST PINS`) are axioms; agent pins (`LIKELY PINS`) are leases.
- **Revision pin**: `@rev:` on a claim reference, fixing it to the belief as it stood at that revision (D3).
- **Context fingerprint**: the rules, instructions, model, tool, and `as_of` behind an agent's write.
- **Taint closure**: everything downstream of a suspect source or fingerprint.
- **Independence partition**: groups of sources with shared priors. Corroboration counts only across groups.
- **Claim class**: observed / empirical / normative, fixed by the verb's modality. It selects the resolution mechanism and layer.
- **Authority**: `OWNS` claims over a scope hierarchy plus an escalation policy, both claims in the store. `OWNS` is defined by the root kernel.
- **Genesis claim**: the store's first claim, `X MUST OWNS store`, written and signed by the system principal at store creation.
- **Delegation**: a connector acting for an owner (`acts-for`), limited to `MUST OWNS` strictly below the delegator's scopes and read from protected branches.
- **Lineage (anchor)**: a chain from a claim's anchor back to the genesis claim, made only of authority acts and deterministic transformations. Only an anchor with lineage supports an observed claim.
- **Trusted ref**: a branch an owner declares trustworthy (`MUST HAS trusted-ref: main`). Revisions ingested from it inherit lineage.

---

## 15. Status

The Rust workspace in `crates/` implements the root kernel against two backends: in memory, and SQLite (section 10.1). The kernel ships as `crates/taggart-kernel/kernel@1.tg`. Every judgment in it is made by a root law compiled to a wasm component and checked against its golden-case suite before it is used, by running it or by a recorded pass of the same build (D11); `law/closure` passes on the bundle. `cargo xtask test` builds the laws and publishes them to the workspace registry (`target/registry`), builds the test sources for both kinds (it needs `rustup target add wasm32-wasip2`) and `extractor:lsp` and its siblings (it needs `npm`, which installs TypeScript's language server from the extractor's lockfile, and downloads the rust-analyzer release and the csharp-ls package that `crates/taggart-lsp-extractor/servers/*.lock` pin by sha256, about 35 MB, into `target/lsp-servers`), regenerates the tree-sitter grammars, and runs the suite. `cargo xtask test --sqlite` runs the testkit's suite with every harness on SQLite instead of in memory. `extractor:cluster`, and the REPL's `--embed`, use the bge-small-en-v1.5 embedding model that `crates/taggart-embed/model.lock` pins by sha256. The build downloads it once, about 130 MB, into `target/embed-model`, so the first `cargo xtask test` needs the network.

### 15.1 What is built

- **Bootstrap and installs.** The root kernel boots from text, with genesis (D4). Kernels install through `grammar/claim` and `law/install`, which requires the store owner, a vendored artifact, and a passing suite, and accepts overrides only inside a scope and never on a frozen or core law. `law/expects` runs `EXPECTS` shape checks, `law/closure` checks kernel membership, and upgradable laws take new pins from a revision forward.
- **The pipeline.** Parse, key, register, admit, commit, confront, react, replay, and resolve hooks run the laws bound to them, verdict laws in stratum order. Laws see typed WIT records per hook and a typed query interface limited to their `HAS reads:`. A law whose artifact is missing blocks only the writes it would judge, and releases them in intake order once the artifact arrives. A law that runs out of fuel rejects the write it was judging. Each commit records the fingerprints of the laws that admitted it.
- **Admission.** Grants and grant kinds, `law/grant-admissibility` (only a deterministic source anchored on artifacts or derived evidence observes), type checks, existence (D1), lineage with `ACCEPTS` (D5), `law/fingerprint` for extractors, delegation through `acts-for` (D4), normative writes by who owns the scope, and `law/acyclic`.
- **Rules.** `law/chain` checks stratified negation, recursion, and the declaration-time class checks (section 4.3); `law/rank` caps a firing by the class and normative strength of its premises. Rules forward-chain with support-based liveness: deletion and rederivation, `UNLESS`, node-creating heads, claim references in heads, and rule confidence.
- **Authority.** Relation properties, subtree scopes for `**`, norm inheritance down `PART-OF` (`inherits_down`), `INVERSE` views, and the `ancestors` and `owners` queries.
- **Revisions.** Refs in the log, `law/valid-time` visibility by descent, and reads at a branch or `as_of` a revision.
- **Judgement across sources.** Confrontation (section 4.3) with its cells, challenges, and the refute limit; `law/independence` partitions sources by principal and write context, so empirical claims corroborate or contradict; `law/review` holds review items beyond a principal's budget; `CONTINUES-AS` with `engine:continuity` and `law/continuity-norms`; and `engine:settlement`. Reads go through `law/belief` and `law/projection`, parameterized by `policy/default-resolution`.
- **The runner (D12).** `taggart-runner` resolves `file://`, `git+file://`, `git+https://` and registry specifiers into a fingerprint cache, and runs extractors and producers of both kinds: a process speaking `taggart-source/3` (or `/2`) over stdin and stdout (started on first use, stopped when a call goes 120 s, 300 s for a producer, without answering or saying how far it has got, restarted once after a crash), or a WASI component under wasmtime with fuel and memory limits. `Sources::sync` keeps the running set in line with what the store declares: a new or changed pin is resolved and verified, a producer is attached as exactly the artifact it pins, and a pin that does not verify disables its source with a `health:` warning. Extractors run when asked (`Sources::extract`), and on each new revision their `HAS input:` matches when jobs run (section 5.4). A process source gets `TAGGART_SOURCE_STATE`, a directory in the cache that belongs to its artifact's fingerprint, to keep what it learns between runs. `taggart-source-sdk` is the contract for authors.
- **`extractor:lsp` and its siblings (`crates/taggart-lsp-extractor`).** Four real process sources, one per language server, each with its own pin and its own closed world per tree. One binary, `taggart-lsp --language ts|rust|csharp|json SERVER...`, drives the server, and each artifact bundles the server it drives, so the pin covers both:
  - `extractor:lsp` reads TypeScript and JavaScript (`.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs`) through TypeScript's native `tsc --lsp --stdio`, installed by npm from a committed lockfile. CommonJS uses are followed through `module.exports`. A class's public methods and getters are capabilities of its module, `cap:<file>#Class.member`, each at its own lines and required where tsc follows a use of it; so are those of the classes an AMD factory or a closure declares, and of a constructor function given methods through `Class.prototype.name = function` or, in its body, `this.name = function` (or through an alias of `this`, `var self = this; self.name = () => ...`, as a Knockout view model writes them). A member is offered whenever its class is, though tsc gives a prototype member no definition. A tree is read in programs, each one compilation, so that a script's globals (a script neither imports nor exports, as SuiteScript 1.0 and browser pages write them) are seen only by the scripts that run beside it. Each file is owned by the first program to read it: each `tsconfig.json` or `jsconfig.json` project (of the files it is the nearest config of and includes, as tsc reads `files`, `include`, `exclude`, `extends` and `allowJs`), read in place; the tree's modules, together; an SDF project's File Cabinet scripts; each Karma run (the `karma.conf.js` and each script it requires, a template's `${...}` standing for any name, that lists files to load in `files: [...]`, a `filesToLoad.push(...)` or a `const filesToLoad = [...]`, as strings or `pattern`s, minus what it excludes); and the remaining scripts, one program for each top-level directory. Every program but a project is a copy of its files under the scratch tree's `.taggart/ts/<n>/` beside a generated `tsconfig.json` that lists them, and nothing is opened, since opening every file of a large tree costs tsc time quadratic in their number. A program reads files it does not own where its own need them (the modules program every module, a Karma run the production scripts its page loads): who uses a declaration is found in each program that reads it, what a file uses only in the program that owns it, so a mock on a test page is not what the production script beside it uses. A file that declares a name itself, at its top level or as a function in a closure it publishes, uses its own, not another file's. A global that several scripts of a page (a Karma run, or the remaining scripts) declare, as each view's `var viewModel`, is the window's: `cap:<tree>/window#<name> IS Capability`, which each declaration's capability `IMPLEMENTS` and each file that uses the global `REQUIRES`. In an SDF project, a script uses another's globals only when one of the project's script records loads both (a 1.0 script and its libraries), or when no record names it. The server is sent at most 32 requests at a time, since tsc answers thousands sent together slowly or stops; a request it does not answer is named in the error. A symbol tsc lists but defines only outside the tree, as `String` in `String.prototype.pad = ...` or a property descriptor's `value`, declares nothing. AMD modules, as RequireJS and NetSuite SuiteScript 2.x write them, are read by the extractor itself, since tsc resolves no `define([...], factory)`: each dependency id in `define`, the CommonJS wrapper, `require([...])`, or `require.sync([...])` resolves through `N/...` (to `pkg:netsuite/N/...`, except on a Karma page, whose paths may stand mocks in for it), the `@NAmdConfig` file's `paths` or else the `require.config({ paths, baseUrl })` of the Karma run that owns the module (`/base/` being Karma's base), a relative path, or the File Cabinet root (an SDF project's, `<folder>/FileCabinet` for the `defaultProjectFolder` of `suitecloud.config.js`, `src` by default), and becomes an explicit `REQUIRES` of `cap:<file>#default`, which each defining module `PROVIDES`, or of a `pkg:` node when no file of the tree is named (`pkg:amd/<id>`). `require.sync` is the synchronous load RF-SMART's `Util.extendRequire` adds to a module-local `require`, and the loader's own ids, `require`, `exports` and `module`, are skipped. A RESTlet that an SDF record deploys and that reads `.module` and `.command` off what it is sent dispatches: a page or script that posts `{ module: '../Functions/pick', command: 'collect' }` (its module a literal, or a name the file binds to one, its command a literal) calls the method of that name on the module the path names from the RESTlet's folder, so it `REQUIRES` `cap:<module>#<Class>.<command>`, or the module's `cap:<module>#default` when no class there declares the command. Each SDF object record (an XML file under `<folder>/Objects`) is `doc:<record> IS Document`, which `PROVIDES cap:<record>#<scriptid>`; a file with a string literal that is the record's id, or the id of an object inside it that no other record holds (a custom field, a deployment), compared without case, `REQUIRES` it, and a script record `REQUIRES` the factory value of each AMD module it names as a script file. So a repository depends on the custom record types it stores, and code that schedules a script by id on the record and, through it, on the script.
  - `extractor:lsp-rust` reads Rust through the rust-analyzer release `servers/rust-analyzer.lock` pins per platform. It never loads the Cargo workspace, which would run `cargo metadata`, build scripts and proc macros: it writes a `rust-project.json` from the tree's `Cargo.toml` files (each library and binary root, the path dependencies between them, no sysroot) and turns build scripts and proc macros off. Structs and enums are classes, traits interfaces, and an `impl Trait for Type` block implements the trait for `Type`.
  - `extractor:lsp-csharp` reads C# through the csharp-ls package `servers/csharp-ls.lock` pins, run on the host's `dotnet` (section 15.4 says how a tree becomes compilations). Classes, structs and records are classes, interfaces interfaces.
  - `extractor:lsp-json` reads `.json` and `.jsonc` (not lockfiles) through `taggart-json-ls`, a server of our own over a JSONC parser that keeps spans, which lists the key tree and links `$schema`, `extends` and `references[].path` to files of the tree. It reports `doc:<tree>/<path> IS Document`, a `package.json`'s `pkg:npm/<name>` as a `Package` it `PROVIDES` and each dependency as one it `REQUIRES`, and `doc LINKS-TO doc` for each link.

  A revision's content is a source tree as a canonical pack. The extractor unpacks it into a scratch directory outside the workspace, opens each file its language reads, waits for the server to load the tree where it says when (`experimental/serverStatus`, `$/progress`), and asks for document symbols, for references to each declaration, and for implementations of each interface. It reports `mod:<tree>/<path> IS Module`, `class:<tree>/<path>#<Name> IS Class`, `interface:<tree>/<path>#<Name> IS Interface`, `IMPLEMENTS`, and a `cap:<tree>/<path>#<Name>` capability for each export (a declaration the language marks exported, or one another file uses), which its module `PROVIDES` and each module that uses it `REQUIRES`. Names keep the file's extension and are qualified by the tree's node (`mod:app:shop/src/billing/ledger.ts`), so two trees never share a module, nor do `a.ts` and `a.js`. Uses resolve through re-exports to the declaring module, so dialect/code's `rule/satisfaction` derives module `DEPENDS-ON` from them. Each claim cites its evidence as `@src:<file node>@<file rev>#L<a>-L<b>` (section 3.3): a declaration's lines, a use's first line, an implementation's declaration or `impl` block. Each file is also recorded as a revision of its node, named by its content, that reads the tree revision, so a recipe that reads a module's content goes stale only when that file changes.
- **`kernel/cluster` (`crates/taggart-cluster-laws`, D8).** A plug-in kernel with `law/cluster-writes`. `extractor:cluster` (`crates/taggart-cluster-extractor`) reads the same source tree as `extractor:lsp`, under the same module names, and embeds each file, its path and text cut at the model's token limit, with the model bundled in its artifact, so the model is part of the fingerprint. It caches each vector in its state directory by the model's hash and the text, so a run embeds only the files that changed, and embeds on every core, each vector single-threaded. It keeps mutual top-k neighbour edges and groups them deterministically: the top k come from every pair below 2,000 files, and from a deterministic HNSW graph (fixed seed, insertion in path order, ties by index) from there. On a 6,123-file tree, a first run takes about 10 minutes, nearly all of it embedding; run again it takes 29 s and writes the same 20,530 claims. It reports `mod:A LIKELY SIMILAR-TO mod:B @score:S`, `cluster:<tree>/<medoid path> LIKELY IS Cluster`, `LIKELY HAS cohesion:`, and `LIKELY IN`, all empirical. `law/cluster-writes` lets it type nodes only as clusters, and lets `CONTINUES-AS` join only clusters. `engine:continuity` keeps a cluster's identity across rebuilds: it writes `K1 CONTINUES-AS K2` when their members overlap by Jaccard 0.5 or more.
- **`kernel/generative` (`crates/taggart-generative-laws`, D13, sections 5.2 and 5.5).** Recipes in three modes, `integrate`, `derive`, and `analyze`, with `grammar/signature`, `law/recipe-contract`, `law/freshness`, and `law/refresh`. A rule head that calls a mode, as `integrate(recipe/domain, Domain[?k], Summary[?g])`, writes `DERIVES-FROM`, and nothing runs. The engine computes each derived node's basis from what its recipe reads, and after each write recomputes only the nodes the write touched and the nodes that read them (section 5.5). `crates/taggart-testkit/tests/bench.rs` measures it: on a 400-module tree the engine spends about 1 ms of its own per refresh (2 ms on SQLite), and as much for the last 100 module refreshes as for the first 100, which the bench asserts; with 2.5 s model calls, running eight refreshes at once refreshes a 40-module tree in 36 s rather than 232 s. `law/freshness` reports the node fresh, stale, or missing on every read, and each producer whose `matches` names the recipe gets a `became stale` event. Folds are reduction trees with branching k, whose interior nodes `Out/t:<digits>` are refreshed like any other node. Levels, fan-out, and early cutoff bound the work: early cutoff applies when the output hash is unchanged or the embedding moved less than epsilon. `law/refresh` admits a refresh once per basis, at the advertised basis, within the rate cap, when its content matches the output type's schema and passes the embedding check. An `analyze` recipe names a `Prompt`. `prompt/taggart-claims` (`prompts/taggart-claims.md`, pinned by sha256) teaches the claim syntax. The refresh's claims are admitted as findings, closed-world per output node.
- **`producer:inference` (`crates/taggart-inference-producer`).** A process producer that refreshes through the AI Platform Inference-Server's `POST /v1/prompt`, as the `ObjectGenerator` agent. Each `became stale` event is one prompt with:
  - the recipe's pinned prompt;
  - for analyze, the relations the producer may write;
  - the spec and the answer's schema;
  - the inputs, cut at the input cap.

  The URL is `HAS config:`'s `url`, else `$TAGGART_INFERENCE_URL`. The bearer token is `$TAGGART_INFERENCE_TOKEN`, else the contents of the file `$TAGGART_INFERENCE_TOKEN_FILE`, read per request so a long run can rotate it. The answer's schema goes in `outputConfig`, with every object closed (`"additionalProperties": false`), as Bedrock's structured output requires. `"structuredOutput": false` in the config leaves `outputConfig` out, for an agent whose model has no structured output. `$TAGGART_INFERENCE_LOG` gets one JSON line per call with timing, tokens, and findings kept and dropped. A failed refresh stays queued with backoff, and three failures in a row end the producer's pass. It runs four refreshes at once by default, each in a process of its own (`Limits::producer_concurrency`, the REPL's `--refresh-concurrency`). `crates/taggart-testkit/fixtures/dialect-summaries.tg` is a worked dialect: a summary per file, a domain per cohesive cluster folded from its members' summaries, and findings per file. It runs against a mock server in the tests.
- **Law resolution, the law root, and dependencies (D11, D15).** `LawResolver::vendor` fetches each law pin's package from the registry, checks the component against the pin and every suite against its digest, and caches both; the engine reads laws only from that cache (`ResolvedSource`), so an unvendored pin blocks the writes it would judge. The active laws form a merkle root, logged as a `Laws` record at bootstrap and on each change, cited by genesis as `@kernel-root`, and re-checked by replay. `HAS requires:` is checked at bootstrap, at install, and when a law it names is upgraded. A suite's pass is recorded beside the compiled-code cache, keyed by the engine build, the host, and the law, suite and kernel it ran. A later process of the same build boots without running the suite again (D11).
- **Storage (D10, section 10.1).** The seven ports, with a conformance suite both backends pass. Claims are found by subject, by node object, by relation, and by node and relation together (as subject, as object, or on one triple), so a node that is the subject of many claims on one relation, as a producer is of its `REFRESHES`, costs nothing to the reads about its other relations. `taggart-sqlite` keeps a store in one SQLite file, with an access-epoch read cache and sqlite-vec for vectors, and `Engine::open` reopens it where its last sync left it.
- **`taggartd` and `taggart/1` (D12, section 10.2).** `taggart-daemon` serves a store file to any number of clients over its Unix socket, as the store's one writer, holding its lock. Clients start it when it is not running, and it stops when told to or when idle. `taggart-wire` is the protocol: typed requests, each with a capability class, typed responses, framing, a blocking client, and `connect_or_spawn`. The REPL is a client of it, through the socket or, with no store file, a `Local` transport in process that still encodes and decodes every message. Its tests cover the example scripts through a daemon, clients sharing and racing to start one, lock refusal, a killed daemon's stale socket, idle exit, and how the protocol answers a model's likely mistakes (`crates/taggart-daemon/tests/misuse.rs`).
- **`taggart-mcp` (`crates/taggart-mcp`, section 9).** An MCP server on stdio (protocol versions 2025-06-18, 2025-03-26, and 2024-11-05) for one store, as a client of its daemon. `taggart-mcp --store FILE [--principal P] [--tier read|write|govern] [-- TAGGARTD_FLAGS...]` connects as `P` (default `agent:cursor`) at the tier (default `write`) when the first call needs the daemon, starting `taggartd` beside it (or `$TAGGARTD`) with the flags after `--` if nobody is listening. Each read, write and govern operation is a tool whose input schema is its parameters, decoded exactly as taggart/1 decodes them, so a model's mistakes get taggart/1's hints; `stamp` is refused, since a stamp is the REPL's. One tool is the shim's own: `help`, listed first at every tier, returns a guide to Taggart for agents (`crates/taggart-mcp/src/guide.md`: claims and modalities, node names, finding the store's dialect, recipes for reading and writing, outcomes, and what to trust) without calling the daemon, and the guide is also the resource `taggart://guide`. If the daemon goes away, a read or an `extract` is sent again over a new connection, and any other write is not: the error names the read that shows whether it landed. An `extract` replies with a summary (counts by status and by committed relation, and in full only the outcomes that did not commit as written, and the retractions) rather than every outcome. `extract` and `run_jobs` start operations: the shim waits on one for up to `$TAGGART_MCP_WAIT_MS` (25 s), sending `notifications/progress` when the call carries a `progressToken`, and answers its result as before; past that, it answers `operation` with a note to call `wait`, the shim's other tool of its own, which waits again. `operations`, `operation`, `pause`, `resume` and `cancel` are tools as well. stdout carries only JSON-RPC, and the shim logs to stderr. In Cursor, `.cursor/mcp.json`:

  ```json
  { "mcpServers": { "taggart": { "command": "taggart-mcp", "args": ["--store", "/path/store.db"] } } }
  ```

  The store's owner declares the shim's principal, `agent:cursor MUST IS Agent`, so the dialect's grants to `Agent` cover it. Until then, `law/admits` demotes its writes to `#suggested` (and says which declaration is missing), and rules ignore them.
- **Retention, replay, and producers (D14, D7, N14).** A live `PINS` claim keeps a node alive on its own, and `degraded()` lists nodes only their pins hold. `retain()` keeps each node's head, what live claims rest on, and what kept produced revisions read, and evicts the rest of the content while keeping its hash and log record. `replay()` rebuilds the store from the log alone and runs no law but `law/replay`, which requires a non-deterministic producer's revision to record the fingerprint it ran and the revisions it read. Producers bind to the `react` effect hook and receive matching commits at least once, in commit order, through the queue; their output is proposals under their own name.

### 15.2 Conventions for dialect authors

These are the rules a dialect has to follow today. Where the rest of this document is silent or loose, this section is the spec for the milestone.

- **File order.** An installed kernel's claims are admitted one at a time, in file order. Declare each type, relation, attribute, and node before any claim that uses it. Rules start firing and new laws load once the whole install has settled; grants and the depth limit apply from the next claim on.
- **Type names are capitalized.** Every type in `kernel@1` is: `Type`, `Relation`, `Attribute`, `Source`, `Human`, `Agent`, `Extractor`, `Producer`, `Rule`, `Law`, `Hook`, `Claim`, `Finding`, `Scope`, `Modality`, and the rest. Examples elsewhere in this document that write `IS relation` mean `IS Relation`.
- **A node must exist before anything is said about it** (D1, enforced by `law/exists`). X exists while a live `IS` claim has X as its subject: an extractor's observed `X IS T`, or an authority's `X MUST IS T`. The type T must exist too. An `ALIAS` declaration brings its alias relation into existence. A claim reference exists while its claim is live. Every claim about X, as subject or as object, is supported by X's existence claim, so retracting that claim takes the others with it. Attribute values and literals are not nodes.
- **Bare claims need a grant for the observed modality** (D2). Without one, a bare claim is rejected with an error, whoever wrote it. A modal claim without a grant is rejected from a deterministic source and demoted to `#suggested` from anyone else.
- **Grants to a source type cover declared members only.** `REQUIRES MUST ASSERTED-BY Agent @modality:empirical` covers `agent:bob` only once the store holds `agent:bob MUST IS Agent`.
- **Aliases key as their target.** `NEEDS MUST ALIAS REQUIRES` makes `mod:a LIKELY NEEDS cap:x` the same claim as `mod:a LIKELY REQUIRES cap:x`. Grants, types, and cells are looked up on the canonical relation.
- **Retraction is a write at 0%** (section 3.3): `mod:a MUST-NOT PROVIDES cap:x @ 0%`. It matches by claim key, and the key includes contexts. Claims installed as part of a kernel carry `@kernel:<label>`, so a retraction of one of them must be written in the same kernel.
- **Recursive rules need a depth limit** (section 5.1). `law/chain` rejects a rule whose head relations feed back into its own premises, directly or through other rules, unless the store declares `store MUST HAS rule-depth: N` first. The evaluator then stops drawing a conclusion whose derivation chain would be deeper than N, and records a warning.
- **Rules that call a recipe** (kernel/generative) come after the recipe, since `law/recipe-contract` rejects a call to an undeclared one. They write an `IS` head for the derived node before the call, as `Summary[?m] LIKELY IS FileSummary, derive(recipe/file-summary, Summary[?m], ?m)`. A fold whose members are themselves derived feeds `IS` back into its own premises, so it needs `store MUST HAS rule-depth: N`.
- **Kernels extend kernels.** `EXTENDS` takes a `Type` or a `Kernel` on both sides, so `dialect/services MUST IS Dialect` can be followed by `EXTENDS kernel@1`.
- **Normative premises select; they do not weaken** (amends section 4.3). A rule premise such as `?p MUST-NOT ACCESSES ?x` restricts which facts the rule applies to. The conclusion's epistemic class comes from its observed and empirical premises only.

### 15.3 Identifiers and outcome shapes

- **Node-creating heads.** `Finding(?a, ?c)` in rule `rule/hidden-dependency` creates the node `Finding(rule/hidden-dependency:mod:a,cap:y)`. `Cluster[?c]` creates the shared node `Cluster[cap:x]`. Write an `IS` head before any other head about the new node, so the node exists when those heads are admitted.
- **Claim references.** A stored claim reference is `$sha256:<claim id>`. A rule head may write `$(?a LIKELY REQUIRES ?c)`; the engine keys the pattern under the rule's bindings and substitutes the id of that claim. For example: `?a LIKELY REQUIRES ?c UNLESS ?a REQUIRES ?c => Flag(?a, ?c) LIKELY IS Finding, Flag(?a, ?c) LIKELY ABOUT $(?a LIKELY REQUIRES ?c)`.
- **Confrontation outcomes** are claims written by `law/confront`, supported by a derivation from the norm or hypothesis they judge:
  - a norm met by a fact: `<subject> SATISFIES $sha256:<norm>` or `<subject> VIOLATES $sha256:<norm>`, at the fact's class;
  - a hypothesis met by an observation: `<subject> CONFIRMS $sha256:<hypothesis>` or `<subject> REFUTES $sha256:<hypothesis>`, observed;
  - opposed norms: `$sha256:<a> CONFLICTS-WITH $sha256:<b>`, written once per pair.

  An observed absence from a closed-world run refutes a guess but never runtime evidence (the refute limit), and violates only obligations: a `MAY` norm is not violated by disuse.
- **Empirical agreement and disagreement** are written by `law/independence`: `<source> LIKELY CORROBORATES $sha256:<claim>` or `<source> LIKELY CONTRADICTS $sha256:<claim>`, once for each independent partition other than the one that leads.

### 15.4 Not built

- Confining process sources away from the taggart workspace (D12: they are otherwise unsandboxed and inherit the environment, since a producer owns its credentials), resource limits for processes beyond the call timeout, and delivery back-pressure and coalescing.
- A pinned .NET for `extractor:lsp-csharp`. The pin covers csharp-ls, but the SDK and runtime it runs on are the host's: `dotnet` 10 or later must be on `PATH`, and without it extraction fails with a `health:` warning that says so (its end-to-end tests skip). The host SDK only evaluates projects and runs Roslyn; nothing is built, run, or restored from the network, and nothing is claimed about what the tree targets. A tree becomes compilations by these rules, and each C# claim records the one it was read in as `@project:<path of the .csproj>` or `@project:catch-all` (a provenance context dialect/code declares):
  - every `.csproj` outside `bin/` and `obj/` is SDK-style when its `<Project>` names an `Sdk`, and is loaded as it is; otherwise it is legacy (.NET Framework-era, Unity-generated, Xamarin) and is not loaded, since evaluating it needs build targets the host SDK lacks;
  - a `.sln` is ignored, and projects are found by walking the tree;
  - a `.cs` file belongs to the SDK-style project whose directory is the deepest above it, outside `bin/` and `obj/`, which approximates the default compile glob (a project that sets `EnableDefaultCompileItems` false is misread);
  - every other file is compiled in one catch-all project the extractor writes to `.taggart/catch-all.csproj` in the scratch tree: it lists them explicitly, references every SDK-style project (not the reverse), targets the host's newest framework with `LangVersion latest`, and defines no preprocessor symbols. It alone is restored, from an empty package source, so offline.

  What this costs: stray files form one compilation, so two of them declaring the same type (platform variants, copies from different assemblies) are duplicates, and a use may be credited to the wrong one; declarations and uses inside `#if` blocks of stray files are inactive and not reported; packages and framework-only assemblies are unresolved, which loses implementations reached only through an external base type; and code using syntax newer than the host's compiler does not parse.
- Publisher signatures on packages and roots, and a protocol for comparing law roots between stores. Trust rests on the fingerprints; `Root::diff` and inclusion proofs exist, but nothing exchanges them yet.
- MCP over HTTP, and the tokens that would authenticate a remote session; `taggart-mcp` speaks stdio only, as whichever principal it is started with. The section 9 tools the engine has no call for yet come with those calls.
- The Postgres backend (D10), and full-text search in the SQLite backend (section 10.1).
- `taggartd` on Windows (it serves a Unix socket), and serving a store to another machine.

### 15.5 The REPL

`taggart` (`crates/taggart-cli`) is a REPL over a SQLite store, in memory unless `--store FILE` names a file. It is a `taggart/1` client (section 10.2): with `--store FILE` it connects to the store's `taggartd`, starting one if none is running, and otherwise it boots the store in process. Booting, it builds and publishes the law packages, builds the test sources, vendors `kernel@1`'s laws from the registry, boots it from that cache, and writes genesis for the owner, citing the law root. It runs from the workspace with the `wasm32-unknown-unknown` and `wasm32-wasip2` targets installed, like the tests. The artifact cache is `target/source-cache`, and the line history is `~/.taggart_history`. `:transcript FILE` saves the inputs that succeeded as a script, and running that script rebuilds the session.

```
cargo run -p taggart-cli -- [--owner user:owner] [--no-genesis] [--root DIR] [--registry URL] [--embed] [--refresh-concurrency N] [--prebuilt] [--store FILE [--no-daemon]] [--batch] [SCRIPT...]
```

`--embed`, in a build with `--features embed`, gives recipes' embedding checks and early cutoff the bge-small model. Without it, the embedding check is skipped, and early cutoff compares output hashes only. `--refresh-concurrency N` lets each process producer run N refreshes at once, each in a process of its own (default 4). `--prebuilt` builds nothing and boots on what an earlier build left under `target/`, as the script tests do.

`--store FILE` keeps the store in a file, served by its daemon. A new file is bootstrapped and gets genesis. An existing one is reopened where it was left, with no second genesis, so a later session carries on from an earlier one (`store-1.tgr`, then `store-2.tgr`), whether the daemon stayed up between them or not. Several sessions can use one store at once, each seeing what the others write. The boot flags apply when the REPL starts the daemon; a daemon already running keeps its own, and the REPL notes the difference. `--no-daemon` opens the file in process instead, and fails if a daemon holds it. `:daemon` shows the daemon serving the session (its version, process, store, kernel, law root, head, the tier and principal it granted, and its boot options), and `:shutdown` stops it and ends the session. `:reset` deletes the file and starts a new store in it; a daemon refuses it while other sessions are connected. The source written as, the view, marks, and the transcript belong to the session and start afresh.

`--root` is what `file://` specifiers resolve against (the current directory by default), and `--registry` is where law and source packages come from (the workspace's `target/registry` by default; a store's own `store HAS registry:` wins). After every command, `Sources::sync` brings the running sources in line with the store, so a health warning for a pin that does not verify appears right after the install that declared it.

Scripts run in order, each block echoed as `> ` lines before its output; then the REPL reads commands, unless `--batch` is given. A line without a leading `:` is claim text, written as the current source. In a script, a header and its indented lines are one write; interactively, `:{` ... `:}` makes a multi-line block. `:commit` and `:observe` take the indented block or `:{` block that follows as the revision's content. `;` starts a comment. Installed files, claim text, and revision content are stamped with the built fingerprints, so `{{kernel-laws}}`, `{{test-laws}}`, `{{test-laws@1.1.0}}`, `{{suite:base-compat}}`, and source pins such as `{{claim-text-process}}` and `{{echo-wasi}}` work as they do in the fixtures. `:install` vendors the laws a file pins before installing it.

- **Session:** `:help`, `:quit`, `:as SOURCE`, `:source FILE`, `:transcript FILE`, `:reset`, `:daemon`, `:shutdown`.
- **Writes:** claim text, `:retract REF`, `:install LABEL FILE` (relative to the script), `:genesis PRINCIPAL`.
- **Reads:** `:find S R O` and `:get S MOD R O` go through `law/belief` and `law/projection` (`:find`, like `:about`, also shows `#suggested` claims, tagged as such); `:about NODE`; `:why REF`; `:rules`, `:laws`, `:warnings`, `:held`, `:blocked`, `:review QUEUE`, `:closure`, `:taint SOURCE[@sha256:FP]`, `:degraded`, `:calls`.
- **Pattern queries:** `:? PATTERN` takes a rule body, with `UNLESS` and comparisons and no heads, and matches it the way rules match: live claims that are not negated and not `#suggested`, at the head, with aliases read as their canonical relation (`Engine::query`). Each row lists the bindings and the claims the premises matched.
- **Views:** `:view head`, `:view branch NAME`, `:view as-of SEQ`; `:mark NAME` names the current log position for `as-of`.
- **Artifacts:** `:commit NODE` records r1, r2, ... in turn. `:snapshot NODE DIR` records the next revision as a directory's source tree (its canonical pack), which `extractor:lsp` reads. `:extract EXTRACTOR NODE` runs the extractor's pinned artifact over the head revision and commits what it reports. `:observe NODE` commits, then extracts with the default extractor (`:extractor NAME`, initially `extractor:text`, which `examples/sources/text.tg` declares on the `claim-text` artifact). `:emit EXTRACTOR NODE` is a stand-in that runs nothing: it reads the head content as the claims the extractor emits and commits them attesting the fingerprint the extractor pins. `:ref NAME NODE@REV...` moves a branch ref, and `:log [N]` shows the last log records.
- **Sources:** `:sources` lists each declared extractor and producer with its specifier, then its verified fingerprint and kind (`process` or `wasi`) and whether it is running, or why it is disabled.
- **Laws:** `:root` prints the law root, its leaves, and how many roots the chain holds; `:root proof LABEL` prints one law's inclusion proof and checks it. `:resolve PKG#EXPORT RANGE` prints the exact pin for the highest registry version in range, skipping any a declared law pinning that export could not take without breaking a dependent.
- **Operations:** `:extract`, `:jobs`, `:retain` and `:replay` start operations and wait for them, printing what they print when they finish; with a trailing ` &` (`:jobs &`), they print `started operation N ...` and go on. `:ops` lists operations, `:op ID` shows one (its progress, notes, and a line on its answer), and `:pause ID`, `:resume ID` and `:cancel ID` control it. Listings follow `next_cursor` to the last page.
- **Retention and replay:** `:retain` prints what it kept and evicted. `:replay` rebuilds the store from the log and reports anything `law/replay` finds unreplayable and any claim whose stored form, assertion series, supports, or live intervals differ (`Replayed::mismatches`).
- **Time and jobs:** `:tick N`, `:jobs`, `:settle SESSION SCOPE`. `:jobs` also runs the extractions new revisions queued, and delivers `became stale` events to the producers that match them.
- **Derived nodes:** `:fresh NODE` prints a derived node's freshness and the refresh contract the current source is offered: the recipe, the mode, the basis, the inputs as the recipe reads them, and whether verification is due. `:stale` lists the derived nodes that are stale or missing, and whether a refresh is offered for each. `:refresh NODE BASIS` writes the content block that follows as a refresh by the current source; `-` stands for the basis the node advertises. `generative.tgr` walks a file summary through missing, fresh, and stale, and then replays the store. `cluster.tgr` clusters a small tree with the real model and shows that cluster claims are never observed. `summaries.tgr` runs `dialect/summaries` with `producer:inference` against a mock Inference-Server.
- **Producers:** a declared producer whose pin verifies is attached by `Sources::sync` and runs out of process (`sources.tgr`). `:attach PRODUCER HEX [=> TEMPLATE]` is an in-process stand-in: it attaches an echoing producer as the artifact `HEX`, and the engine refuses it unless that is the artifact the producer pins. Each delivery is printed after the command that ran it. With a template such as `{subject} LIKELY REQUIRES {object}` (also `{relation}`, `{source}`, `{seq}`), it proposes those claims under its name. `:detach PRODUCER`, `:deliveries PRODUCER`.

Listings number their rows, and `%N` names row N of the last one; a reference can also be a claim-id prefix or the text of a live claim, and one that matches several claims is an error listing them. `crates/taggart-cli/examples/*.tgr` are sample sessions, checked against their `.out` files (`TAGGART_BLESS=1 cargo test -p taggart-cli` rewrites them), run with `--root` at the workspace; fingerprints are compared as their placeholders, other digests such as the law root as `{{hash}}`, and the workspace path as `<root>`. `sources.tgr` runs a real extractor, re-pins it to its WASI build, has a tampered pin refused, and runs a real producer; `lsp.tgr` loads `extractor:lsp` and its siblings from the pins dialect/code gives them, snapshots a small TypeScript project and follows a derived module dependency back to what the language server found and the lines it cited, then reads a two-crate Cargo workspace through rust-analyzer and a monorepo's manifests and configs through `extractor:lsp-json` (C# stays out, since it needs the host's .NET); `laws.tgr` shows the law root, a dependent law, an accepted and a refused upgrade, and `:resolve`. From `basics.tgr`:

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
