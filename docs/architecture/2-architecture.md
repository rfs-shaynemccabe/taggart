# 2. Architecture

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
