# Taggart authoring language and store repair: design thread

Status: open thread, set down for later. Nothing here is decided or built. It records a design discussion about a higher-level authoring surface over claims, and a planner that repairs a store toward a desired end state. Section references are to `ARCHITECTURE.md`; D-numbers are its decision log (section 12.4).

---

## 1. Motivation

The claim grammar is an instruction set. It is flat triples, admitted one at a time in file order, with no abstraction above a single claim. `crates/taggart-testkit/fixtures/dialect-code.tg` shows the cost: seventeen grant lines repeat four relations across four extractors, and rules are opaque backticked strings inside `HAS rule:`.

Two problems follow for the people who write dialects and maintain stores:

1. **Ambient state.** The REPL's `:as`, `:view`, and `:extractor` stay in force until the next one. Reading any line correctly means remembering every command above it.
2. **Declarations pose a world but assert nothing about outcomes.** A dialect declares vocabulary, grants, and rules, but never says what should come out of them. Engineers expect a "precondition, algorithm, result" shape: describe the end state, and let a compiler work out the claim writes.

---

## 2. Constraint: claims stay the only stored and governed surface

Section 4.6 says claims are the only authoring surface. This thread narrows that to: claims are the only surface that is **stored and governed**. The higher-level language is a front-end that lowers to claims, so `why`, `as_of`, taint closure, per-claim admission, and dialect fingerprints keep working unchanged.

Where the lowering runs is open:

- **As a governed `parse` part.** D11 lets a plug-in bind a new part on the `parse` computing hook, as `grammar/signature` does. A `grammar/dialect` law would be pinned, fingerprinted, and deterministic. Each lowered claim could carry a `@src:` span into the high-level source, so `why` and diagnostics point at the construct that was written.
- **Client-side**, in the CLI or language server. This is simpler, but it puts unpinned code between the author and the store.

---

## 3. Scoped context instead of ambient state

A block binds context lexically and restores it at the end. Nothing leaks to the next line.

```text
as extractor:lsp {
  observe mod:a { mod:a IS Module; mod:a REQUIRES cap:x }
}
as agent:eve at branch feature/x {
  mod:a LIKELY REQUIRES cap:y
}
at as-of @before-upgrade {
  why mod:a DEPENDS-ON mod:b
}
```

A scope can bind:

- **subject and modality**, generalizing today's indentation rule;
- **a scope endpoint**: `within path:services/payments/** { ... }` writes scoped norms, and the language server can warn as you type when the session's principal does not own that scope;
- **contexts**: `@project`, `@branch`, and `@kernel` stamped on every claim inside;
- **parameters**: a block instantiated several times, such as "an LSP extractor for language X".

The suite format already works this way within one case: `write extractor:cluster lineage` names the principal and anchor right where the write happens.

**A scope never confers authority.** In `taggart/1` the principal is fixed at `hello`, and `set_principal` is an operator operation. So scoped `as` means one of two things:

- **against a real store**, `as` may only narrow what the session already is (a write context or an anchor), never switch identity;
- **in a simulation** (a test store, a dry run, an example), `as` can be anyone, as suites already allow.

### Sketch

```text
dialect code extends kernel@1 {
  gloss "Modules, capabilities, and the dependencies between them"

  type Module, Class, Interface, Capability
  type Document "A data or configuration file"
  type HiddenDependency : Finding

  relation REQUIRES (Module | Document) -> (Capability | Package) {
    gloss "S needs capability or package O"
    alias NEEDS
  }

  let lsp(name, impl, extra) = extractor name {
    implementation impl
    anchor artifact
    emits observed IS, REQUIRES, PROVIDES, extra   ; EMITS + ASSERTED-BY grants
  }
  lsp(extractor:lsp,      `file://...`, IMPLEMENTS)
  lsp(extractor:lsp-rust, `file://...`, IMPLEMENTS)
  lsp(extractor:lsp-json, `file://...`, LINKS-TO)

  rule satisfaction(a: Module, b: Module, c: Capability) =
    a ?m REQUIRES c, b ?n PROVIDES c => a max(m, n) DEPENDS-ON b
}
```

What this buys:

- declarations in any order, sorted by the compiler, which removes the "declare before use" convention in section 15.2;
- typed rule parameters, which make `law/type-check-declare` failures readable;
- rules as syntax rather than strings, so the language server can analyse them;
- fused declarations, such as one `emits observed` line producing both `EMITS` and the matching grant.

### Hazards

- **Fusion hides distinctions.** `EMITS` means closed-world absence; `ASSERTED-BY` is a permission. Sugar that fuses them must not let authors forget which one they rely on.
- **Name stability.** Rule-created node ids are keyed by rule labels (D6). If a closure generates labels, refactoring the source can silently re-key everything the rule created. Generated labels need a scheme that survives refactoring, and a lint when a change would re-key nodes.
- **Partial admission.** One construct lowers to many claims, each admitted separately. Either a construct installs atomically, or failures are reported against the construct that produced them.
- **Who defines abstractions.** Macros defined by dialects would be code, and so would have to be pinned laws. Keep abstraction in the language itself, generic over the kernel's meta-relations, at least at first.

---

## 4. End state compiled to a plan

The model is Terraform or Kubernetes: describe the desired state, compute a plan against the store's head, apply it. It maps well onto Taggart because claims are append-only and retraction is a write at 0%:

- a desired claim the store lacks is an assertion;
- a claim the store has that is no longer desired is a retraction;
- a changed value is a re-assertion.

**What a file owns.** A desired-state system must know which existing things belong to the file. Taggart already has the answer: claims installed by a kernel carry `@kernel:<label>`, and the kernel is part of the claim key (D3). A kernel's source is its desired state, closed-world over its own key space, just as an extractor is closed-world over what it `EMITS`. Claims outside that key space, including hand-written norms, are left alone; at most they show up in a drift report for the scopes the file covers. (Not yet checked: whether reinstalling a kernel label today retracts what the new version dropped, or only appends.)

**Plan** is the counterfactual dry run from section 4.9, which is not built. It shows the writes, the confrontations they trigger, and how far each retraction cascades through support:

```text
$ taggart plan dialect/code
dialect/code  +3  -1
  + REQUIRES MUST ADMITS empirical
  - LINKS-TO MUST ASSERTED-BY extractor:lsp @modality:observed
      cascade: 214 claims lose support
  examples: 4 pass, 1 fail
```

### Declarations and expectations

An author can only write the normative layer: types, relations, grants, rules, and norms. Observed facts come from extractors, and derived facts come from rules. So an end state has two kinds of statement:

- **Declare** statements lower to normative claims and are reconciled by plan and apply.
- **Expect** statements lower to checks: `EXPECTS` shape claims for invariants over the live store (`law/expects`), or suite-style examples run in a simulated store.

This gives "precondition, algorithm, result" directly. The precondition is the scoped `given` context and its observations; the algorithm is the dialect's rules and recipes; the result is the expected derived claims and verdicts. It is the law suite's `given` / `write` / `expect` shape lifted from laws to dialects, giving dialects what D14 gave laws: a conformance suite checked at install.

```text
kernel dialect/code {
  relation DEPENDS-ON (Module | Document) -> (Module | Document)
    derived by a ?m REQUIRES c, b ?n PROVIDES c => a max(m, n) DEPENDS-ON b

  example "using an export means depending on its module" {
    as extractor:lsp observe tree {
      mod:a REQUIRES cap:x
      mod:b PROVIDES cap:x
    }
    expect mod:a DEPENDS-ON mod:b because rule
    as agent:eve { mod:a MUST REQUIRES cap:y } expect demoted by law/normative-write
  }
}
```

`derived by` is itself an end-state statement ("this relation holds exactly when..."). It lowers to the relation declaration, the rule, and the rule's implied grant on its head relation (D6).

---

## 5. The store planner: minimal repair toward an end state

The main user is the store maintainer, the `OWNS store` holder. Normative repair, realigning claims, and merging near-duplicates are expected to be much of the work.

Given the current store and a goal state, the planner finds the cheapest set of changes that makes the goal hold without breaking a hard constraint. This is minimal repair (belief revision in logic, consistent repair in databases). Its three moves are the classic three: fill gaps (expansion), update (revision), and demote (contraction).

Taggart suits this well. Support links say exactly why something holds or does not. Claim classes limit what can be changed at all. Authority limits who can change it. Every law is a constraint oracle through `check`.

### Principle: repair the resolved view, not the log

Principle 5 says contradictions are data and resolution is a read-time policy. A planner that retracts until the store is consistent would quietly violate that. The goal is for the store's **resolved view** to match the end state. The log keeps its disagreements, and the plan changes how they resolve. Most down-ranking therefore goes through policy, overrules, and grants, not retraction.

### The move set

Every move is a new write that passes admission.

**Additive (fill gaps).**

- *Missing normative structure* is written by the owner: a type, a relation, a widened domain or range, a grant, an `EXTENDS` or `PART-OF` link.
- *Missing facts.* Why-not provenance walks back from an unsatisfied goal through rule heads to the missing premise ("`mod:a DEPENDS-ON mod:b` needs `mod:b PROVIDES cap:x`"). The planner must not write that premise: an owner writing `LIKELY PROVIDES` as themselves manufactures evidence. For observed and empirical gaps the move is an **evidence task**: register or grant an extractor, re-extract, settle a scope, or accept a revision to restore lineage (D5).

**Updating (mutate).**

- vocabulary: `RENAMED-TO`, `ALIAS`, `DEPRECATES`;
- types: re-typing through `EXTENDS`;
- rules: new rule text under the same label, which keeps the ids of what the rule created (D6);
- node identity: `CONTINUES-AS`;
- norms: `SUPERSEDES` or `DECIDES`, or a narrower-scope exception written by that scope's owner.

**Demoting (down-rank).**

- *The owner's own norms:* retract them, or have an authority write `OVERRULES`.
- *Other principals' claims:* do not retract them. Change how they rank through `policy/default-resolution` (precedence, calibration, confidence floor); revoke grants to stop future writes; or exclude a source or fingerprint in a counterfactual view and run a taint closure.
- *Evidence:* a `CHALLENGES`, or a `REFUTES` backed by a new observation.

**Where the planner stops.** An observed fact against a norm has no repair by writing. `svc:storefront-api ACCESSES svc:ledger` at a commit, meeting `MUST-NOT ACCESSES`, leaves two real options: change the code (an evidence task), or change the norm (a normative move by the owner). The planner presents that fork rather than hiding it. It is the line between a soft goal and a hard contradiction.

### Fuzzy near-matches

Three kinds of near-duplicate need three different moves:

| Kind | Example | Move | Works today |
|---|---|---|---|
| Vocabulary synonyms | `NEEDS` / `REQUIRES`; near-identical relations across dialects | `ALIAS`, `RENAMED-TO` | Yes: the engine keys aliases as their target |
| Node identity across sources | `trace-svc:checkout-api` / `svc:checkout` | `SAME-AS` | No: no root law reads `SAME-AS`, so claims about the two nodes never meet |
| Incarnations | renames and moves | `CONTINUES-AS` | Yes: `engine:continuity` copies claims |

`SAME-AS` needs real semantics before a planner can merge nodes: either read-time canonicalization like `ALIAS` keys, or a copy rule like `engine:continuity`. Confrontation then surfaces any conflicts the merge creates.

Candidates come from the similarity index, where they only nominate (principle 2). The planner proposes a merge with its evidence (embedding score, overlap of shared claims, gloss similarity). Only an accepted merge becomes a claim.

### Where it runs and how it searches

- **Outside the engine.** Laws are deterministic single-verdict judgments with no search, and the engine core is deliberately small. The planner is a client at the `govern` or `operator` tier. It reads the store, scores candidate plans against a hypothetical view, and emits a plan: proposals tagged additive, updating, demoting, or evidence task. The plan could be recorded as a node the owner reviews and approves. Applying it is ordinary writes.
- **Hard constraints are the laws.** Each candidate write is validated with `check` as the principal who would have to make it. A plan needing a write some law refuses is pruned, or becomes "needs owner X".
- **Soft constraints are the goals, with a cost.** Cheapest first: additive, then updating, then demoting. Within that, weigh each move by its support cascade, the number of distinct owners who must sign off, and whether it needs evidence work.
- **Local search, backwards from each goal.** Candidate moves are generated only from the support neighbourhood of each unsatisfied goal, keeping the search within principle 9's bounded work rather than over the whole store.
- **The solver shape is answer set programming.** Rules, integrity constraints, and choice rules over candidate moves with prioritized minimization are what clingo does out of the box, and Taggart's stratified negation fits. Either compile a scoped slice of the store and the goals to ASP, or write a narrower custom search; the formulation is the same.

### Built-in store-health goals

A library of goals gives the maintainer repair work without writing any end state:

- norms that went dark because their subject was deleted (D1's accepted trade-off, surfaced from the retraction log);
- grants to sources that no longer resolve;
- piles of `#suggested` claims that point to a missing relation;
- near-synonym relations across dialects;
- stuck escalations;
- review queues over budget.

---

## 6. Debugging a running store

The REPL is assembly-level too (`:find`, `:why`, `%N`). A higher-level debug surface is mostly a view and query layer, with no new semantics:

- **Decompile** the store's dialect into the high-level form, so `taggart:/store.tg` shows grouped declarations. This needs lowering to be reversible or source-mapped.
- **Hypothetical blocks**: `what-if { ... }` shows the claims, confrontations, and cascades a block would cause, without writing. `check` covers single claims today.
- **Pipeline tracing**: step one proposal through the hooks and see each law's verdict. The `judged` data mostly exists already.
- **Watches**: live support changes on a claim key or pattern, with `why` trees rendered against source constructs.

---

## 7. Engine prerequisites

In rough order of dependency:

1. **Counterfactual evaluation**: apply hypothetical writes and exclusions and read the resolved view without committing (section 4.9's dry run). Every plan score depends on it.
2. **A why-not query**: given a goal claim, the rule and missing premises that would make it hold. `why` covers only the positive direction.
3. **`SAME-AS` semantics**, if fuzzy merging is in scope.
4. **The claims-by-node index** (section 15.4). The planner reads support neighbourhoods constantly, and that scan is already the known hot spot.

---

## 8. Open questions

- **Lowering location**: a governed `parse` part, or client-side tooling?
- **Audience**: dialect authors and store maintainers only, or also agents writing claims through MCP?
- **Failing examples**: does a failing dialect example refuse the install, as a failing law suite does (D11), or only warn? Refusing is consistent but makes dialect evolution heavier.
- **Reconciliation reach**: should plan and apply reach beyond one kernel's key space? Authority files (`OWNS` sets) are the obvious case; there, drift from hand-written claims is a governance question, not a tidiness one.
- **Plan provenance**: should every write an applied plan produces cite `plan:<id>`? Then "why was this demoted?" answers with the goal that required it, and the whole plan can be reverted as a unit through a taint closure.
- **Cost tuning**: per-store policy attributes, like the review budget, so the owner tunes the planner's preferences without a release?
- **First milestone**: diagnosis only ("every way the end state is unmet, and why", from why-not and counterfactuals), or ranked repair on top of it?
- **The REPL's future**: its own command set, or the interactive "open a scope and inspect it" form of the same language?
