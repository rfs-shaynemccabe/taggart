# Taggart store visualization: design thread

Status: open thread, set down for later. Nothing here is decided or built. It records a design discussion about a graph view of a store: a node's content, its claims, and how it relates to other nodes, in a d3.js-style interactive graph. It also covers deep links an agent can put in a chat to show how it reached an answer. Section references are to `ARCHITECTURE.md`; D-numbers are its decision log (section 12.4). The repair planner mentioned below is in `authoring-and-repair.md`.

---

## 1. Users

- **First: the store maintainer and engine developer.** Debugging the running store: why a claim holds, what a law did to a write, where lineage breaks, what a source's blast radius is.
- **Long term: people asking an agent "how did you get there?"** The agent answers with a link that opens the extension on the nodes and claims it relied on, as the store stood when it read them.

Both need the same core: open the graph at an exact view of the store.

---

## 2. What the protocol has and lacks

`taggart/1` already has reads for claims about a node (`about`), explaining a claim (`why`), matching patterns (`find`, `query`), freshness, and the log. Every read's response carries its `view {branch, as_of, head}`.

It has no operation that returns:

- a revision's content (the engine has `content_at` internally);
- a node's revision history;
- a node's neighbours (section 9 plans `neighbors` and `traverse`);
- a node's nearest vectors (`IndexPort::nearest` exists behind the port);
- the support graph as a DAG, rather than the rendered `why` tree;
- change events (the language server polls `head` every two seconds; the envelope reserves lines without an `id` for events sent from the daemon).

All of these would be `read` class. The claims-by-node index from section 15.4 matters too, since every expansion of the graph is an `about` scan.

---

## 3. What goes on screen

### Nodes

The store's nodes: modules, capabilities, classes, services, clusters, derived nodes such as `Summary[mod:a]` and `Domain[...]`, and sources.

Claims are nodes too (D3), because verdicts, challenges, and `ABOUT` point at them. By default a claim is drawn as an edge. It expands into a node only when other claims are about it, such as a `VIOLATES` verdict against a norm. Otherwise the graph drowns in claim nodes.

### Edges

Edges follow section 3.2's three kinds of relationship, and must look clearly different:

- **Claims** are solid lines, coloured by class, using the language server's observed / empirical / normative palette.
  - Opacity shows resolved confidence.
  - A contested claim gets a marker.
  - `#suggested` claims are faint and dashed.
  - A `VIOLATES` verdict is red.
- **Structural edges** (support links, revision parentage, a derived node's basis) are thin and grey, hidden by default.
- **Similarity** shows only on demand ("what is near this node"), as ghost dotted lines labelled with the score and model. Principle 2 applies to the picture: a similarity line must never look like a relationship. The design review's worry about similarity leaking into decisions is at its sharpest in a visualization, where it happens by eye.

---

## 4. The content panel

Selecting a node opens its content, the part of the store the vector index was built from:

- the **revision content** at the current view;
- a **revision strip** showing the node's revision DAG;
- its **derived nodes** (summary, findings), each with a fresh / stale / missing badge, and the refresh contract when stale;
- its **claims**, grouped by relation, each expandable into its `why` tree.

**Claims linked to spans.** Claims can carry `@src:rev#L3-L7` spans, so hovering an edge highlights the lines of content it was extracted from, and the graph and the text explain each other. `extractor:lsp` does not emit spans yet (section 15.1), so this needs that first.

---

## 5. Layout

Force-directed layout works for a neighbourhood and fails for a whole store. Three layouts suit this data:

- **Ego graph** (the default): start at one node and grow outward a hop at a time with `about`.
- **Semantic zoom through the store's own structure.** Zoomed out, `Domain` nodes labelled with their generated summaries; zooming in expands them into their cluster members, then modules. The `PART-OF` hierarchy draws as enclosing hulls, so ownership scopes are visible regions.
- **Semantic map.** Positions come from embeddings reduced to 2D (for example UMAP), and edges are claims. Where the two disagree is the interesting part:
  - close nodes with no claim between them are candidate missing relations, or merge candidates for the repair planner;
  - a claim between distant nodes is surprising coupling.

---

## 6. Maintainer views and overlays

- **Raw claim detail**: id, key parts, contexts, kernel, and belief series.
- **Proposal trace**: one write through each hook, with each law's verdict and what it changed. Held and blocked writes show what they wait on.
- **Log navigation**: step through sequence numbers and watch the graph change.
- **Lineage**: select a derived claim to light up its support DAG back to observed leaves, their sources, and the trusted ref that gives them lineage. A break in the chain explains why a claim was capped at empirical.
- **Blast radius**: select a source or fingerprint to highlight its taint closure.
- **Counterfactual**: toggle a source off and see what disappears. Needs counterfactual evaluation (section 4.9's dry run), which the repair planner also needs.
- **Time**: an `as_of` slider and branch picker, with claims fading in and out, and a diff between two points.
- **Plan review**: the repair planner's proposed moves as ghost edges, demotions as fading, each with its cascade.

---

## 7. Where it runs

A webview in the existing VS Code / Cursor extension (`editors/vscode`, extension id `rfsmart.taggart`):

- The extension already reaches the daemon as a read-only client (`taggart-ls`, at the `read` tier).
- A browser cannot open a Unix socket. In the extension, the extension host holds the connection and passes messages to the webview, so no HTTP bridge is needed.
- Clicking `mod:src/checkout/cart.ts` can open the file at the span in the editor.

A standalone web app would need a small WebSocket bridge to the daemon, still at the `read` tier.

---

## 8. Deep links from agents

### Mechanism

VS Code-family editors route `<scheme>://<publisher>.<name>/<path>?<query>` to an extension that registers `window.registerUriHandler`. Cursor's scheme is `cursor://`. The extension has no URI handler yet.

```text
cursor://rfsmart.taggart/open?store=<store-id>&as_of=<seq>&focus=<claim-or-node>
```

To verify: whether Cursor's chat renders a custom-scheme markdown link as clickable, or strips it. If not, the fallback is a small `http://localhost` redirect served by the extension or the daemon.

### What a link pins

"How did you get there?" is about the past, so a link shows the store **as the agent read it**, not as it is now.

- **View.** Every read carries its `view`, so the agent always has an exact `as_of`. The panel opens at that sequence number and offers **compare with head**, which shows when a claim the agent relied on has since been retracted or become contested.
- **Focus.** Full claim and node ids, following the protocol's exact-reference rule. The panel shows each cited claim's `why` DAG back to its sources and lineage.
- **Store.** A path-derived id serves local stores. An org store needs a stable store identity; genesis is a natural anchor, being unique per store and signed.

### Models do not build URIs

A model assembling links from parts will eventually get one wrong. Following the protocol's habit of saying what to do next (`next` hints):

- The MCP shim attaches a ready-made `link` to every read result, built from that read's own `view` and ids.
- For an answer resting on several reads, a read-tier `cite {claims, nodes, view}` operation stores the set as a content-addressed **trail** and returns one short link, `cursor://rfsmart.taggart/trail/<sha256>`. A trail is immutable, so the link means the same thing forever.
- Once section 9's session tracking exists (the server records every revision and claim a session read), the fullest link is the session's read set: everything the agent looked at, not only what it chose to cite. This answers section 6's audit question, "what did the agent know when it decided this?"

---

## 9. Suggested order of work

1. A webview panel in the extension, driven by the existing read-only daemon connection.
2. The read operations in section 2.
3. The URI handler, opening at a store, `as_of`, and focus.
4. Links on MCP read results, then `cite` and trails.
5. Session read sets, once session tracking exists.

Steps 1 to 3 serve the maintainer directly; steps 4 and 5 are the agent-facing layer on top.

---

## 10. Open questions

- **Neighbourhood or whole-store map first?** They share the data layer, but the rendering problems differ.
- **Store identity** for links that must work beyond one machine.
- **Trail storage**: in the store's `BlobPort` (retained like any blob, and replicated with scopes), or in the extension's own storage?
- **Custom-scheme links in chat**: whether they render, and the fallback if not.
- **Content exposure**: working-tree revisions stay local (D10). A link into an org store must not surface content the reader's overlay does not hold.
