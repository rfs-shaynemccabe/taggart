# 8. Governance and conflict resolution

The motivating case: human + AI pair A disagrees with pair B and with human C. How do we disentangle the disagreement, and how do we partition bad priors?

## 8.1 Four steps to disentangle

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

## 8.2 Claim classes map to resolution layers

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

## 8.3 Pair provenance

Every claim written by a pair records:

- **actor**: the agent and its model;
- **principal**: the human;
- **mode**: `human-authored`, `agent-proposed-human-accepted`, or `agent-autonomous`.

A human accepting an agent's claim is weaker evidence than a human writing it. Without this distinction, AI claims borrow human credibility.

## 8.4 Context fingerprints

Every agent write carries a fingerprint: hashes of the rules files and instructions in effect (`AGENTS.md`, `.cursor/rules`, and so on), the model, the tool, and `evaluated_as_of`.

## 8.5 Partitioning bad priors

A bad prior is a wrong premise that spreads. In coding tools it typically comes from a wrong rules file, stale context, a model-specific hallucination pattern, or a human misconception.

- **Taint closure**: every claim made under a suspect fingerprint or source, plus everything that depends on those claims. This is the exact blast radius.
- **Counterfactual views**: evaluate the belief graph with a source excluded, recomputing support without writing anything, and see what would change before retracting. Branches are views of this kind (provenance filters), not copies.
- **Independence partitions**: corroboration counts only across sources whose priors don't overlap. Two agents that read the same wrong rules file are one source, not two. This fixes the case where noisy-AND's independence assumption fails, and it stops a pair from reinforcing its own claims. Corroboration counts at most once per accountable human principal, and contexts whose content is near-identical count as one partition even when their hashes differ (section 12.4, D9).
- **Calibration**: track each source's record per `(source, claim class, domain)`, meaning how often its claims were later refuted or overruled. These numbers feed resolution policies instead of a fixed "humans beat AI" rule.

## 8.6 Authority as claims in the dialect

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
