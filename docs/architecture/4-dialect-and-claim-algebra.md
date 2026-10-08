# 4. Dialect and claim algebra

A store's **dialect** is its vocabulary: the node types and **base relations** it recognizes. The dialect is the contract between the store and every agent, extractor, rule, and tool that touches it. Agents from different vendors collaborate because they speak the same dialect.

## 4.1 Base relations

A dialect declares base relations. Each one carries:

- **gloss**: a one-sentence meaning. It is embedded, drives extraction prompts, and maps free-text phrasing ("depends on", "needs") onto the relation.
- **domain / range**: the node types it connects. Rules, extraction output, and actions are type-checked against these.
- **inverse**: a view, never extra rows.
- **admitted modalities**: which of the fixed modalities (section 4.2) the relation can be used with.
- **properties**: transitive, symmetric, functional (at most one object per subject), acyclic, inherits_down (applies to child scopes).
- **scope**: the valid-time axis, for example commit-scoped for code facts or timeless for ownership.
- **asserted by**: which sources may assert each modality (deterministic extractors, LLM extractors, pairs, rules, authority).

## 4.2 Modalities (fixed in the kernel)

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

## 4.3 The claim algebra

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

## 4.4 Example: a coding dialect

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

## 4.5 Core dialect

Every store extends `dialect/core`: `IS`, `HAS`, `ALIAS`, `SUPERSEDES`, `CONTRADICTS`, `DEFINES`, `SATISFIES`, `VIOLATES`, plus the meta-relations in section 4.7. `PART-OF` is a root-kernel relation, because `OWNS` inherits down it and a store must not be able to redefine that hierarchy. Structural edges (lineage, support, pins) are deliberately **not** relations. They are not beliefs, so they never appear in a dialect.

## 4.6 Self-hosting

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

## 4.7 Kernel and bootstrap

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
- **Root laws by hook** (the full declarations are in `crates/taggart-kernel/kernel@1.tg`):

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

## 4.8 Authoring and tooling

Claims-only authoring depends on fast, integrated editor support. Self-hosting makes that cheap, because the language server reads the store's dialect claims instead of having its own model of the language.

- **Grammar (kernel-level)**: one tree-sitter grammar for claim syntax (subject, modality + verb, object, contexts, tags, confidence, comment). The kernel fixes the syntax and modalities, so the grammar does not change when a dialect does. It powers highlighting in VS Code / Cursor and other tree-sitter editors.
- **Language server (dialect-driven)**: a thin layer over the Taggart engine, using the same parser and checks.
  - **Completion**: verbs from the active dialect, filtered by the subject's type (domain), then the object's type (range).
  - **Hover**: the relation's gloss, admitted modalities, class, and who may assert it.
  - **Go-to-definition**: from a verb to its relation-declaration claim.
  - **Diagnostics**: the observed-against-normative confrontation, run live (ill-typed domain or range, a modality the relation does not admit, an unknown verb with the nearest-gloss suggestion).
  - **Semantic tokens coloured by claim class**: observed, empirical, and normative verbs are visually distinct.
- **Dialect files get the same support**, driven by the kernel's meta-relations.

## 4.9 Sources, extractors, and grants

`ADMITS` on a relation says which modalities the relation *can* be used with. `ASSERTED-BY` says which sources *may* write it in each modality. The kernel checks every grant against the source's properties.

### Grants

A grant is a claim on a relation:

```text
IMPLEMENTS MUST ASSERTED-BY extractor:lsp @modality:observed
REQUIRES MUST ASSERTED-BY pair, agent @modality:empirical
```

- The object is a **source**: an entity of a kernel-defined source kind (below).
- `@modality:<value>` is a context qualifier that limits the grant to one modality. `modality` is a kernel-reserved context key, and its values are the fixed kernel modalities.
- Grants are **normative**. Writing one needs the store's authority (the `OWNS` holder of the `store` scope). Agents can propose grants but cannot write them.

### Source kinds and properties (kernel)

- **Kinds**: `Human`, `Agent`, `Pair`, `Extractor`, `Connector`, `Producer`, `Rule`, `SystemPrincipal`. A `Producer` is plug-in code that reacts to committed writes and proposes new ones, with its own inference and credentials (section 5.5). Generative output is written by whichever agent, pair, or producer refreshes a node. There is no separate authority kind: authority is whoever holds `OWNS` on a scope (section 8.6).
- **`deterministic`**: whether the same input always produces the same claims.
- **`anchor`**: what the source reads.
  - `artifact`: a revision or SHA, and nothing else;
  - `runtime`: runtime evidence such as traces, logs, or metrics;
  - `derived`: rules and the engine's own checks, which read other claims;
  - `none`: humans, agents, and anything else.

**Admissibility rule.** A grant with `@modality:observed` is valid only if the source is `deterministic: true` **and** `anchor: artifact`. Determinism alone is not enough. A trace connector can be perfectly deterministic, but it measures runtime behavior, not the artifact, so it qualifies only for empirical. LLM-backed extractors are never deterministic, so they can never be granted observed. A rule (`anchor: derived`) qualifies when it is deterministic, and its conclusion is observed only when every premise is.

**Lineage rule.** The grant says a source *may* write observed claims. Each individual claim is observed only if its anchor has **lineage to the genesis claim**: a chain back to genesis made only of authority acts (anything backed by `OWNS`, such as trusted refs, grants, source registration, and acceptance) and deterministic transformations (extractors, rules, engine checks). The chain breaks at any non-deterministic source that no authority vouched for, such as an agent write, a generative refresh, or a pair's edit. A claim whose anchor lacks lineage is capped at empirical. This is a chain of trust, like X.509; section 12.4 (D5) has the details.

### Source registration (store)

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

### Implementation specifiers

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

### Adding a new ETL (end-user flow)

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
