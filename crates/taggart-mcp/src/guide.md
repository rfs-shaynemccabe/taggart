# Using Taggart

Taggart is shared, governed memory for agents and the people working with them, starting with code. It holds **claims**, such as "this module needs that capability" or "this page sits under that one", together with where each claim came from and why it holds. Language servers, rules, a similarity model, LLM and Confluence producers, people, and agents like you all write to the same store, and laws judge every write. Read it to find out how code and the documents about it fit together without opening every file. Write to it to record what you have established, so the next agent or person starts from there.

This server serves one store, as one principal (shown in every write outcome), at a fixed tier: `read`, `write` or `govern`. A tool above your tier is refused as `forbidden`.

## 1. Claims

A claim reads `subject MODALITY RELATION object`:

```
mod:app:shop/src/cart.ts LIKELY REQUIRES cap:app:shop/src/money.ts#Money
```

The **modality** says what kind of statement it is. The set is fixed:

| Written | Class | Means |
|---|---|---|
| bare verb (`REQUIRES`) | observed | Found in the artifact itself, by a deterministic extractor |
| `LIKELY` | empirical | Believed on evidence: a trace, a test, your reading of the code |
| `MUST`, `SHOULD`, `MAY`, `SHOULD-NOT`, `MUST-NOT` | normative | What ought to be: rules, decisions, ownership |

- **A bare verb always means observed.** Agents may not write observed claims, so always write the modality, usually `LIKELY`.
- **Relations are declared by the store's dialect** (section 3). A relation it does not declare is refused.
- **Contexts** follow as `@key:value`. The most common is `@src:<file node>@<file rev>#L<a>-L<b>`, the evidence an extractor cites: which file, at which revision, and which lines. Cite your own evidence as `@evidence:<path>#L<a>-L<b>`, such as `@evidence:crates/taggart-mcp/src/daemon.rs#L23-L44`.
- **Tags** such as `#suggested` mark a claim that was demoted for review. It is stored, and `find` and `about` show it, but `query`, `get` and rules skip it.
- **Confidence** is written as a percentage, `@ 80%`.
- **Every claim has an id**: 64 hex digits, shown short in brackets. You can refer to a claim by its full id, by a hex prefix of at least 4 digits, or by its exact text.

## 2. Nodes

Subjects and objects are **nodes** with stable names. A tree that was snapshotted, such as `app:taggart`, names everything extracted from it:

| Node | What it is |
|---|---|
| `mod:<tree>/<path>` | A source file, as a module: `mod:app:taggart/crates/taggart-engine/src/eval.rs` |
| `cap:<tree>/<path>#<Name>` | Something a module exports or another file uses |
| `class:<tree>/<path>#<Name>`, `interface:...#<Name>` | A class or struct, an interface or trait |
| `doc:<tree>/<path>` | A data or configuration file, such as a `package.json` |
| `pkg:npm/<name>`, `pkg:netsuite/N/...` | Something the tree names but does not contain |
| `cluster:<tree>/<path>` | A group of similar files, named after its central member |
| `page:confluence/<space>/<id>` | A Confluence page a store mirrors (dialect/confluence); its revisions are its versions, as Markdown |
| `folder:confluence/<space>/<id>` | A Confluence folder above a mirrored page; it has a title but no content |
| `Summary[mod:...]`, `Findings[mod:...]`, `Domain[cluster:...]` | Derived nodes a recipe fills in (dialect/summaries): a module in a sentence, what static analysis missed in it, what a cluster does together |
| `Finding(rule/...:...)` | A finding a rule derived, such as a hidden dependency |

**A node must exist before anything is said about it.** It exists once an extractor observes `X IS T`, or an owner declares `X MUST IS T`. A claim about a node nobody introduced is refused by `law/exists`. Use names you have read from the store, and never invent them.

## 3. Where claims come from

- **Extractors** read a revision of a tree and write observed claims that cite their evidence (`@src:`). For example, `extractor:lsp` handles TypeScript and JavaScript, `extractor:lsp-rust` handles Rust, `extractor:lsp-csharp` handles C# (it needs .NET on the daemon's host; without it, `warnings` says so), and `extractor:lsp-json` handles JSON. Each writes `IS`, `PROVIDES`, `REQUIRES` and `IMPLEMENTS`, plus `LINKS-TO` for documents.
- **Rules** derive claims from others. In the coding dialect, `rule/satisfaction` derives `A DEPENDS-ON B` whenever A `REQUIRES` something that B `PROVIDES`. A derived claim keeps its premises as support, so it goes away if they do.
- **`extractor:cluster`** embeds files and writes `LIKELY SIMILAR-TO` (with a `@score:`) and cluster membership, `LIKELY IN`. **Similarity is evidence, not truth**: it nominates candidates and never says two files are related.
- **`producer:confluence`** mirrors the Confluence pages a store's owner tracks (`producer:confluence MUST TRACKS page:...`), and re-fetches them when told to sync a space (`MUST SYNCS space:...`). Each version is a revision of the page node, with `LIKELY HAS title:`, `url:` and `page-version:`, and `LIKELY LINKS-TO` the pages it links to. It also records every page and folder above the page, each with its title, and a `LIKELY CHILD-OF` from each to the next one up. Each claim cites the version as `@src:`.
- **`producer:inference`** fills in derived nodes through the AI Platform Inference-Server when a store has `dialect/summaries`: `Summary[mod:...]` for each module, `Domain[cluster:...]` for each cohesive cluster, and `Findings[mod:...]`, whose `LIKELY REQUIRES`, `PROVIDES` and `USES` claims it writes under its own name.
- **Agents and people** write what they establish. Laws decide what each source may write. Agents are trusted least, and an agent may write only what the store grants agents.

Claims describe the **revision that was recorded**, which is named in each `@src:` span. If you have edited a file since, check the file itself. Running `extract` re-reads a node's head revision, but does not record a new one. The store's operator usually records a tree's revisions by snapshotting it; `record_revision` records one revision of one node, with content you send, and `put_chunk` sends a large content in parts first, for `record_revision` or `refresh`.

## 4. Find out what this store knows

Every store declares its own dialect, so look before you write.

- `sources` lists the extractors and producers, and whether each one runs.
- `rules` lists the rules by name. `about` on a rule (`about rule/satisfaction`) shows its text.
- `about` on a relation shows everything declared about it: its gloss (`REQUIRES Must gloss "..."`), what it connects (`DOMAIN`, `RANGE`), aliases (`NEEDS Must ALIAS REQUIRES`), which extractors emit it, and who may assert it (`ASSERTED-BY`). Run `about REQUIRES` before writing a `REQUIRES` claim.
- `laws` lists the laws in force, and `warnings` shows what the store has warned about, including source health.
- `search` works only on types that declare `HAS index: embedding`. `about Page` (or another type) shows whether it does, and which relation its chunks take their context from (`HAS index-context:`). One node can say otherwise for itself: `about` shows `HAS index-as: unindexed` on a node its owner keeps out of search, which is why a page the store holds may never come back from `search`.

## 5. Reading

| To find | Call |
|---|---|
| Everything about a file or symbol | `about {node}`, paged |
| What a module depends on | `query "mod:... DEPENDS-ON ?d"` |
| Who depends on a module | `query "?m DEPENDS-ON mod:..."` |
| Where a capability is defined | `query "?m PROVIDES cap:...#Name"` |
| Who uses a capability | `query "?m REQUIRES cap:...#Name"` |
| What implements an interface | `query "?c IMPLEMENTS interface:...#Name"` |
| Files similar to one, and its cluster | `query "mod:... LIKELY SIMILAR-TO ?f"`, `query "mod:... LIKELY IN ?k"` |
| One exact triple, suggestions included | `find {subject, relation, object}`; `get` with a modality, beliefs only |
| Pages or other text about a topic, in words | `search {text}`, optionally `k` and `types: ["Page"]` |
| The pages and folders above a page | `query "page:... LIKELY CHILD-OF ?p, ?p LIKELY HAS title: ?t"`, then the same from `?p` |
| A derived node's content and whether it is current | `about Summary[mod:...]`, `freshness {node}` |
| Why a claim holds | `why {claim: {id}}` |
| What a reference names | `lookup {claim}` |
| What rests on a suspect source | `taint {source}` |

**`query`** takes a rule body: patterns joined with commas, `?variables` shared between them, and optionally `UNLESS pattern`. Each row is the bindings plus the claims it matched. A pattern matches modalities exactly: a bare verb matches observed claims only, `LIKELY` matches empirical ones only, and a modality variable matches any, as in `?a ?m REQUIRES ?c`. Queries read live, non-negated claims that are not `#suggested`, at the head. To see suggestions, use `suggested` (every one waiting on an owner, optionally under a `scope`), or `find` and `about` for one triple or node.

```
?a ?m DEPENDS-ON mod:app:taggart/crates/taggart-model/src/claim.rs, ?a LIKELY IN ?k
```

**`search`** ranks indexed text by meaning: the head revisions of the types that declare `HAS index: embedding` (kernel/search), cut into chunks of about 300 words at headings, then paragraphs, never inside a code block. Each chunk is embedded under its node's title and its heading. A type that declares `HAS index-context: R` adds the title of the nearest titled node its node reaches through `R`: a Confluence page "Design Decisions" under "Receive Order" is embedded as "Receive Order > Design Decisions", so a short section still says what it is about. Each hit is a node with its best chunk (heading, text, and which chunk of which revision), its title, and a cosine score; `k` defaults to 10, at most 100. `types` keeps nodes of those types or their subtypes. A node whose owner wrote `MUST HAS index-as: unindexed` is left out, and one that wrote `index-as: embedding` is taken in though its type is not indexed. The store answers `bad_request` when its daemon does not embed. Only the store's operator can re-embed everything, so if a page you expect is missing, check `about` for `index-as:` and otherwise say so rather than searching harder. A hit tells you where to read, not what is true: read the chunk, then `about` the node for what the store holds of it (a page's `url`, its parent, the pages it links to).

**`why`** answers "why should I believe this?". It returns the claim's supports (asserted by a source, derived by a rule from premises, or existing because of a type), the verdicts laws gave it, the laws that admitted it, and for each source that wrote it the artifact it ran (`stamps`: version and fingerprint). `taint {source}` lists what a suspect source, or one artifact of it (`source@sha256:<fingerprint>`), wrote and everything resting on it. Follow a derived claim's premises to the observed claims underneath, then use their `@src:` spans to open the exact lines.

**Results are paged.** A page holds 500 items unless you pass `page: {limit}` (at most 5000), and you get back `{items, total, next_cursor}`. Pass `next_cursor` unchanged to get the next page, which reads the store as it was when you got the first one. A walk such as `taint` says `complete: false` while it is still going; `total` is then how many it has found so far.

**Every read names its view**, with the log head. To read the store later as it is now, keep the head and pass `view: {as_of: head}` to the reads that take a view (`about`, `find`, `get`, `lookup`). `as_of` is a log sequence number from `head` or `log`, never a date.

Other reads, for when something looks off:

| To see | Call |
|---|---|
| Writes waiting for review, all or one queue | `held`, `review_queue {queue}` |
| Proposals stuck on a law the store cannot load | `blocked` |
| What is waiting to be delivered to a producer | `deliveries {producer}` |
| Nodes kept alive only by their pins | `degraded` |
| Call heads rules fired, recorded but never run | `calls` |
| What happened, in order | `log`, with `tail` for the last few records |
| The law root, and one law's inclusion proof | `root`, `root {label}` |
| Terms the root kernel declares but never reads, or reads but never declares | `closure` |
| The version a law package range resolves to, without installing it | `resolve_pin {package, export, range}` |

## 6. Writing

1. **Look, then `check`.** `find` the triple first: it shows `#suggested` claims too, so you'll see whether someone already wrote it. Then `check` shows what each claim would get (committed, demoted, refused) and why, without writing anything. Pass `principal` to see what another source would get.
2. **Write the modality** (`LIKELY ...`), and use only relations the dialect declares and nodes that exist.
3. **`write`** proposes claims, one string each, or objects `{subject, modality, relation, object, context}`. Each outcome says what happened:
   - `committed`: stored as written.
   - `committed_with_changes`: stored, but not as written. For example, it was demoted to `#suggested` because you lack a grant, or capped to a weaker modality. `changes` says how.
   - `held`: waiting in a review queue (`review_queue`).
   - `blocked`: waiting on a law the store cannot load. Polling will not help.
   - `refused`: rejected by a law, which `why` names. Fix the claim, don't resend it.
4. **Give a write a `request_key`** to make resending it safe: the daemon answers a key it has seen with the first response, marked `replayed`. Keys last only while the daemon runs.
5. **Retract by `id` with `expect`**, the claim's text as you read it. If the stored claim has changed since, nothing is retracted.

What agents may write depends on the store. A claim you have no grant for is usually kept as `#suggested`: recorded and visible, but skipped by queries and rules until someone reviews it. An owner of its scope approves it by writing it themselves, or dismisses it with `MUST DISMISSES`, after which `suggested` no longer lists it. That is still worth writing when you have good evidence. A grant to a type, such as `REQUIRES MUST ASSERTED-BY Agent`, covers only the sources declared as one. If the demotion says the grant "covers only declared members", the store's owner has to declare you (it names the claim, such as `agent:cursor MUST IS Agent`). Until then, your claims are leads that rules don't use.

In the coding dialect, a believed `LIKELY REQUIRES` that no extractor observed becomes a finding through `rule/hidden-dependency`: `query "?f LIKELY IS HiddenDependency"` lists them, named like `Finding(rule/hidden-dependency:mod:...,cap:...)`. That is the place to record a dependency the code hides: one through a spawned process, a socket, a file path, a serialized format, or a component interface. Normative claims (`MUST` and the rest) bind only when a scope's owner writes them. A norm you write about a scope you don't own is demoted to `#suggested`: you can propose norms, but you don't decide them.

**`extract {extractor, node}`** re-runs an extractor over a node's head revision, as the artifact the store pins. It commits what it finds and retracts what it no longer finds once the run finishes. It is safe to send again, and sending it while it runs answers the same operation. The LSP and cluster extractors cache their work, so a rerun redoes only the files that changed. It returns a summary: counts by status and by relation, and in full only what did not commit as written and what it retracted (up to 50 of each). Read the committed claims back with `about` and `query`. If `extract` fails to start, `sources` and `warnings` say why, such as a pin the store's operator has to update.

`extract` and `run_jobs` (at the `govern` tier, with `settle`) are **operations**: the daemon runs them in slices between other requests, committing as it goes, so reads stay fast while they run. The tool waits for one for a while (sending progress notifications when your call asks for them) and answers its result as before. When it takes longer, it answers `started` with the operation's `id`: call `wait` with that id to keep waiting, or `operation` to look in on it. `operations` lists them. You may `pause`, `resume` or `cancel` an operation you started. An extraction that is paused or cancelled keeps the batches it committed, and retracts nothing until a run finishes.

At the `govern` tier, `run_jobs` runs the store's queued work now instead of waiting for the daemon: law retries, queued extractions, held writes and deliveries. `settle {session, scope}` settles a scope for a session now. Installing laws, re-indexing, retention and replay are for the store's operator, and are not offered over MCP.

## 7. When something goes wrong

Every outcome and error carries `hint` and `next`. Follow them rather than retrying.

- `ambiguous`: the reference matched several claims, which are listed as candidates. Choose one and call again.
- `not_found`: check the node's or claim's exact name with `about` or `query`.
- `bad_request`: the hint names the parameter. A common one is a date given as `as_of`.
- `forbidden`: the operation is above this session's tier, or not offered over MCP at all.
- **The daemon went away.** Reads and `extract` are resent automatically. A `write`, `retract`, `refresh` or `record_revision` is not, because it may already have landed. The error names the read that tells you whether it did, such as `find` for a write. Do that read before sending again.

## 8. Derived nodes

A store with recipes, such as file summaries, has derived nodes. `freshness {node}` says whether one is fresh, stale or missing. When you may refresh it, it also gives the contract: the recipe, its inputs, and the `basis` to pass to `refresh`. `stale` lists the stale ones. If `refresh` says the basis has moved, read `freshness` again and recompute; don't resend.

## 9. Trust

- **Observed claims** cite the exact lines they came from. They are as good as the revision they were read at.
- **Empirical claims**, including your own, other agents' and similarity, are evidence with a confidence. Corroboration counts only across independent sources.
- **`#suggested` claims** have not been reviewed. Treat them as leads.
- Before you change code on the strength of a claim, look at its `@src:` lines, or `why` a derived claim down to them.

## Resources

- `taggart://node/{node}` reads the claims about a node, like `about`.
- `taggart://claim/{id or hex prefix}` reads why a claim holds, like `why`.
- `taggart://guide` is this guide.
