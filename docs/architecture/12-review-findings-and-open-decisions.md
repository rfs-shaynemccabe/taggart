# 12. Review findings and open decisions

On 2026-09-23 the design went through three independent reviews:

- an **adversarial review**, checking the principles against the design;
- a **kernel draft**, which tried to write `kernel@1`, `dialect/core`, and `dialect/code@1` from this doc (saved as `kernel-draft.md` together with its review log, and since removed from the tree);
- a **substrate and architecture review**, which asked whether SQLite is still the right store.

The findings below are open until a decision is recorded here. IDs such as `M1` and `I3` refer to the review log in `kernel-draft.md`.

## 12.1 Cross-cutting themes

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

## 12.2 Per-review summary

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

## 12.3 Decisions needed before the vertical slice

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

## 12.4 Decision log

### D1. Identity and claim keys (decided)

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

### D2. Bare verbs and normative declarations (decided)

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

### D3. Claim references (decided)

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

### D4. The authority root (decided)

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

### D5. Anchors (decided)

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

### D6. The rule language (decided)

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

### D7. Replay of generative output (decided)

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

### D8. Similarity (decided)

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

### D9. Abuse controls (decided)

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

### D10. Substrate staging (decided)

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

### D11. Laws are pinned artifacts (decided)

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

### D12. Implementation hosting (decided)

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
- An artifact comes in one of two kinds, named by its `taggart.json`: a **process** that speaks the JSON-lines protocol `taggart-source/3` on stdin and stdout (bytes, such as a revision's content, as base64 strings; while a call runs, the process may write `{"progress": text}` lines, each of which starts the call's timeout again), or a **WASI** component implementing `wit/source.wit` (the `extractor-package`, `batched-extractor-package` or `producer-package` world). The host's `init` offers `taggart-source/2` with `upgrade: "taggart-source/3"`, and a source answers the protocol it speaks. Under `/3`, `extract` takes `resume` (a checkpoint, or null) beside the revision, and the extractor may write `{"batch": {claims, revisions, checkpoint}}` lines before it answers with the rest: the daemon commits each batch as it comes (retracting nothing until the run finishes), keeps the pending run and its checkpoint in the store, and on a relaunch after a pause, a crash or a restart sends the last committed checkpoint as `resume`, so the extractor skips what it sent. A batched WASI component imports `emitter.emit-batch` for the same. An extractor that declares `HAS context: inputs` also gets `context`, the revisions its input was produced from (a segment's whole tree), beside the revision; any other gets none, as before. A `/2` source, and a `/3` source talking to a `/2` host, answer in one piece. `taggart-source-sdk`'s `Emitter` sends batches from `Extractor::extract_batched`, and buffers them into one answer under `/2`, run under wasmtime with fuel and memory limits and no network. Both serve extractors and producers; `taggart-source-sdk` gives an author either from the same code.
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

### D13. Generative derivation is refresh, not execution (decided)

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

### D14. Closing the root kernel's open questions (decided)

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

### D15. Law dependencies (decided)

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
