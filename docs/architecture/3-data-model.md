# 3. Data model

## 3.1 Nodes and revisions (the episodic layer)

- **Node**: a stable identity with a **type**, like a file path.
- **Revision**: an immutable, content-addressed snapshot of a node. Each revision has `parent_hashes[]`, so history is a **DAG**. Parents can be earlier revisions of the same node, or revisions of *other* nodes when the revision came from an integrate or derive step.
- **Refs**: named pointers to sets of node heads, as in git. The DAG is stored from day one. Branching is exposed mostly as **provenance-filtered views**, not as copies (see section 8.5).
- **Time**: every row has transaction time (when the store learned it). Claims can also carry valid time (when it holds in the world). For code, valid time is usually a **commit / branch scope**.

Nodes are **typed**, and each type carries a derivation policy: chunking, embedding model, similarity thresholds, allowed verbs, and merge functions. Examples for a coding store:

- `Symbol`, `File`, `Pattern`: extracted deterministically (tree-sitter / LSP) and anchored to a commit SHA.
- `Decision`, `Convention`: normative content (ADRs, rules).
- `Finding`: agent session outcomes ("tried X, failed because Y", "flaky under parallel runs").
- `Domain`, `ConsumerGroup`: derived structure.

## 3.2 Three kinds of relationship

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

## 3.3 Claims

- Shape: `subject VERB object` or `subject HAS attribute: value`, plus contexts, tags, confidence, and a comment.
- Claims attach to **node identity**. The revision a claim was extracted from lives in its **provenance**: a source span `@src:<node>@<rev>#L<first>-L<last>`, such as `@src:mod:app:shop/src/billing/ledger.ts@f3a9c01d77e2#L5-L11`, names the file's node, the revision of it the claim rests on, and the lines. When a newer revision re-extracts the same fact, the new claim continues the same belief series instead of forking a new one: `src` is a provenance context, not part of the claim key, so a span that moves changes nothing but itself.
- The **claim key** identifies the fact whose belief changes over time. Current belief is resolved per key.
- **Retraction** is an append at 0% confidence. Negation (`NOT`) is a stronger, separate assertion.
- Relationships are binary. **n-ary relationships are derived nodes** (reification as a node), with binary claims to their members.
- A verb is a **modality applied to a base relation** declared by the store's dialect (section 4). Inverses are views, never extra rows. Every composed verb has exactly one **claim class**. Extraction is limited to the dialect; anything outside it becomes a suggestion.
