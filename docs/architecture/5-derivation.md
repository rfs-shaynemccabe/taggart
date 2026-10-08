# 5. Derivation

There are two kinds of derivation. They are stratified, so they alternate without looping.

## 5.1 Deductive rules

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

## 5.2 Generative derivation: integrate and derive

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

## 5.3 Store-defined rules drive derivation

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

## 5.4 The post-processing pipeline (per new revision)

1. A revision arrives, and its content digest changes.
2. Extraction re-runs for that revision. Claims carry a source span pointing at the revision. Because the extractor's source stamp is stable across re-runs, re-extracted facts continue their existing belief series.
3. Claims the new revision no longer supports are retracted at 0%.
4. Rules re-fire incrementally, support is recomputed, and retractions cascade. Derivation dependencies are updated.
5. The index updates, and derived nodes whose basis changed are marked **stale**.
6. The materialized belief graph refreshes for the claim keys that changed.

Extraction is queued, not run inline: recording a revision queues each extractor whose `HAS input:` it matches, other than the one that wrote it, on the store's job queue, so a reopen keeps what is queued (`law/extraction`, a core law). `run_jobs` (`:jobs`) runs them oldest first, each after the extractors it names with `HAS after:`, through the daemon's runner, as one operation (section 10.2). A queued revision that is no longer its node's head is skipped (the newer one is queued), as is one its extractor already ran on. Where an extractor fails on a revision, those that run after it are skipped there with one `health:` warning naming them, so `extractor:cluster` waits on the LSP extractors instead of proposing claims about modules that do not exist yet. `:extract` still runs one by hand.

Refresh contracts are offered only against **settled** revisions, so agents do not refresh against work in flight. A revision settles automatically (on a commit, a merge to main, or after a quiet period), or when an end user or agent requests it through `settle` (section 5.5). A session can `hold` a scope to defer settlement during a multi-step refactor.

## 5.5 Recipes, staleness, and refresh

Recipes are a plug-in capability: the `Recipe` type, the contract attributes below, the signature grammar, and the recipe and refresh laws live in `kernel/generative`, not the root kernel (section 4.7). The root kernel only knows that a non-deterministic write has no lineage and that recorded revisions are never re-run on replay.

The core rule: **a refresh never reads all pairs, never recurses without a bound, is never needed unless something its recipe reads has changed, and never has a basis that grows with the number of nodes.** Taggart spends nothing on generation. Its costs are extraction, rules, embeddings, and the index.

### The bounded-refresh norm

> A refresh MUST have a constant-size basis: a fixed arity (one subject, or one pair, or at most k children of a reduction-tree node), with each input bounded in size. The basis is part of the refresh contract Taggart advertises, and admission rejects a refresh whose basis differs from it.

- **Fixed arity**: `A -> C` or `A, B -> C`. There are no set-valued inputs. The signature grammar in `kernel/generative` rejects `set<...>` types and arity above 2, so a non-conforming recipe is refused at registration.
- **Bounded input size**: each input is offered through the recipe's declared `reads` projection, capped in tokens. Large documents are offered as a chunk or summary tier, never whole.
- **Declared basis**: a refresh names the input revision hashes it read. A producer may read more for its own purposes, but only the declared basis is recorded, and only the basis decides freshness. This keeps staleness precise and memoization honest.
- **Scope**: the norm applies to refreshes, extractors, and connectors (extractors and connectors run once per revision or per external record, with large inputs chunked). Deductive rules are exempt: they are deterministic, run inside the engine, are incremental through joins and watermarks, and turn claim changes into dependency and staleness updates.

### Where the blowup comes from

1. **Pairwise candidates, O(n^2)**: a binary recipe applied across n nodes of compatible types.
2. **Recursion, another factor of n**: outputs are nodes, so they become inputs. Derived-of-derived builds an unbounded tower.
3. **Staleness cascades**: each revision stales the outputs it feeds, which stale their own outputs. Agent sessions can produce many revisions a minute.
4. **Multipliers**: per-team policy views, expensive verification, and unbounded fan-out per node.

Taggart no longer pays for any of these directly, but a store full of stale structure is useless, and refresh demand lands on agents. The controls keep the amount of derived structure, and the work to keep it fresh, linear.

### Controls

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

### Staleness on the read path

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

### The contract, as claims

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

### Plug-in producers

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
