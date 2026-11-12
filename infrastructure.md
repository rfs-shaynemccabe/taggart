# Taggart as infrastructure: workflows, hosting, and first integration

Status: open thread, set down for later. Nothing here is decided or built. It records a design discussion about three things: reusable GitHub workflows that set up and feed a store, what it takes to run Taggart as an AI Platform service (and how much of `AI-Platform/Terraform` carries over), and what a first integration with a real repository looks like. Section references are to `ARCHITECTURE.md`; D-numbers are its decision log (section 12.4). Related notes: `authoring-and-repair.md` (plan and apply for store configuration), `visualization.md`.

---

## 1. Constraints found in the existing platform

- **The registry matches.** `taggart-runner`'s registry client is npm-style (`GET {base}/{name}` for metadata) and sends a bearer token from `TAGGART_REGISTRY_TOKEN`. So CodeArtifact can serve law and extractor packages. Two catches:
  - The CodeArtifact publisher role (`GitHubActionsRole-Codeartifact-Publisher`) may only write `@rfsmart/*` and `@rf-smart/*`, but the laws were published as `@taggart/kernel-laws`. They are now `@rfsmart/taggart-kernel-laws` and so on.
  - Law pins are part of `kernel@1`'s text and of the law root that genesis cites (D11). Renaming the scope after a real store exists means re-pinning root laws, which is why the rename went out before the first real genesis.
- **There is no Rust build path.** `AI-Platform-Actions`' `build.yaml` has `node` and `dotnet` flavors only. Taggart's build also needs the `wasm32-unknown-unknown` and `wasm32-wasip2` targets, npm (for the TypeScript server lockfile), the pinned embedding model download (about 130 MB, `crates/taggart-embed/model.lock`), and a .NET SDK for the C# extractor.
- **Copying a service stack as is would start a second writer.** `skills-mcp`'s ECS service has autoscaling on and the module's default deployment percentages, so a rolling deploy starts the new task before stopping the old one. `taggartd`'s lock (`<store>.lock`) protects only one filesystem. A store needs `desired_count = 1`, no autoscaling, and `deployment_maximum_percent = 100` with `deployment_minimum_healthy_percent = 0`.
- **What Taggart lacks for hosting** (section 15.4): `taggartd` serves only a Unix socket and not another machine; the MCP shim is a stdio shim only, with no HTTP transport or token validation; extraction does not run automatically per revision; there is no replication for local overlays; the Postgres backend is not built.

---

## 2. Reusable workflows

These would live in `AI-Platform-Actions`, next to the existing reusable workflows.

### 2.1 Taggart's own CI (in the taggart repository, not reusable)

- **On PR:** `cargo xtask test`, caching the wasm targets, the embedding model, and compiled law components.
- **On merge:**
  - publish law and source packages to CodeArtifact;
  - build the container through a new `runtime: rust` flavor of `build.yaml`, pushed to ECR with the platform's `YYYY.MM.DD.<run>` tags;
  - attach the VS Code extension (`taggart.vsix`) as a release artifact.

### 2.2 `taggart-store-config.yaml`: store setup as infrastructure-as-code

A store-config repository (or directory) holds the store's normative setup: kernels to install, source registrations with pinned specifiers, trusted refs, policies. This is where `authoring-and-repair.md`'s plan and apply land.

- **On PR:** run `plan` and comment the writes, the confrontations they would trigger, and cascade sizes.
- **On merge:** follow `deploy_service.yaml`'s pattern exactly: plan, a GitHub environment approval gate (skipped when the plan is empty), apply.

**Governance decision.** Installing kernels and writing grants needs `MUST OWNS store`, and D4 forbids a delegated connector from writing either. So the CI identity must itself own the store, for example `ci:store-config` granted `MUST OWNS store` by the genesis owner. Each write would record the GitHub approver and run URL as provenance. The alternative, carrying the approving human's identity into the write, is harder.

### 2.3 `taggart-ingest.yaml`: what consumer repositories call

A consumer adds about five lines calling this workflow.

- **On push to `main`:** pack the tree canonically (section 4.9's pack procedure), record it as a revision under `repo:<name>`, and run the language extractors.
  - The job authenticates as an Entra service principal through workload identity federation (section 3.2), and also presents its GitHub OIDC token, from which the service verifies the repository, ref, commit, and workflow.
  - That maps "a push to a trusted ref, by this registered workflow" onto the lineage chain D5 requires, with the ingesting connector as a registered source.
- **On PR:** extract, then check against the store's norms without writing, and comment the `VIOLATES` verdicts: the "norm as a lint rule" payoff of section 4.4.
  - PR content has no lineage, and D10 keeps working-tree and unmerged content out of the org store.
  - This needs a new "extract as a dry run" operation; `check` takes only claim text today.

### 2.4 Where extraction runs

| Option | Toolchains | Trust | Status |
|---|---|---|---|
| In the service | All of them in one image: .NET SDK, rust-analyzer, Node, the embedding model | Simple: the daemon verifies and runs the pinned artifact | Works today |
| In the CI runner | Free: each repo's CI already has its language | Observed claims need proof that CI ran the pinned artifact, e.g. GitHub artifact attestations plus the OIDC token; otherwise this is the test-tier `emit` | Needs design |

For the pilot, extract in the service. Later, the Lambda MicroVM infrastructure `rfs-ai-runner` uses (`ai-platform-infra/microvm.tf`) is a plausible pool for running extractors out of process.

### 2.5 Later connectors

- **CODEOWNERS** feeding `OWNS` delegation through `acts-for` (D4), read from the default branch.
- **PR approvals** feeding `ACCEPTS` on merges into trusted refs, when the approver is authoritative for the merge (D5).

---

## 3. Hosting: what carries over from `AI-Platform/Terraform`

Roughly 80% of a service stack copies from `terraform/skills-mcp`:

- the ECS service (`terraform-aws-modules/ecs` service module) on the shared cluster, with the deployment circuit breaker;
- the ALB target group and listener rule on the shared ALB;
- Route 53, security groups, the CloudWatch log group, IAM, and secrets;
- a `.github/services.yml` entry, and `deploy_service.yaml`'s plan / approve / apply;
- `private = true`, VPN only, as `skills-mcp` and Agent Studio are;
- the shared SNS topics and Chatbot alarms from `ai-platform-infra`.

The remaining 20% is state and protocol.

### 3.1 Task shape

Two containers in one task:

- `taggartd`, unchanged;
- an HTTP MCP shim that serves the health check (`/v1/healthcheck`), validates tokens, and talks to the daemon over the Unix socket on a shared volume.

The socket stays the trust boundary, so the daemon needs no network transport in the first version.

### 3.2 Identity: Entra principals first-party

GitHub identities come from Entra upstream, so the store can use one identity namespace: every principal is an Entra identity, whether a person, a group, or a workload.

- **People and agents:** Entra through the Authentication-Server, as `skills-mcp` does (`OAUTH_DOMAIN`). The shim maps a token to a principal and roles to a tier, and passes both at `hello`. The principal stays bound for the connection, as `taggart/1` requires.
- **CI:** Entra workload identity federation. A job exchanges its GitHub OIDC token for an Entra token for an app registration (`taggart-ingest`, `taggart-store-config`), so CI principals are Entra service principals, validated by the same path as people.
- **Groups:** `OWNS` is held by Entra groups directly.
- **The producer:** `producer:inference` calls the Inference-Server with a service identity such as `_svc:taggart`, as `skills-mcp` uses `SERVICE_IDENTITY`.

What this buys: PR approvers, CODEOWNERS entries, and agents' Cursor sessions all resolve to the same Entra users. D5's acceptance chain (approver, `ACCEPTS`, revision) and a person's own session name one principal, not two joined by `SAME-AS`.

**Entra answers who, not what.** A federated credential only restricts which GitHub subject may obtain the token (for example `repo:org/x:ref:refs/heads/main`). The Entra token itself carries no repository, ref, commit SHA, or workflow, which lineage needs. So a CI write presents both:

- the Entra token, which binds the principal;
- the GitHub OIDC token, which supplies the ingestion context, recorded as the write's provenance and checked against the trusted ref.

An app registration holds a limited number of federated credentials, so exact-subject credentials per repository run out. Either one app per repository, or Entra's flexible (claims-matching) federated credentials.

**Membership enters as claims, never read live.** Group membership decides authority. If admission asked Entra at write time, the answer would be external state outside the log: replay could not reproduce it, and `as_of` could not answer "who could do this then?" So `connector:entra`, acting for the store owner under D4's bounded delegation, writes membership as claims with history (for example `person:<oid> MUST PART-OF group:<oid>`), and authority walks it like any scope. Entra stays the source of truth; Taggart is the auditable record of it over time.

**Principals are named by object id.** UPNs change on rename; object ids do not, which is what D1 asks of an identity. Principals are `person:<oid>`, `group:<oid>`, and `app:<oid>`, with the UPN or display name as an attribute.

### 3.3 Storage

The one piece with no existing template.

| Option | Notes |
|---|---|
| EFS | Not recommended: SQLite's WAL mode is not safe on network filesystems |
| Fargate ephemeral disk + continuous replication to S3 (Litestream-style) | Restore on boot, stream the log. A single writer is exactly this model's case, and `ai-platform-infra`'s artifacts bucket exists. A crash loses seconds of writes |
| EC2-backed ECS with a dedicated EBS volume | Durable, but a different launch type from the rest of the platform |
| Postgres | D10's long-term answer; the backend is not built |

For the pilot: ephemeral disk with S3 replication. `replay` doubles as a disaster-recovery check.

### 3.4 Smaller items

- Write the daemon's log to stdout for awslogs (today it is `<store>.taggartd.log`).
- Keep compiled law modules on the volume so reboots are fast.
- CodeArtifact tokens last at most 12 hours, but laws are vendored into the store's blobs (D11), so the token is needed only at install.
- The image is heavy, mostly from the embedding model and the .NET SDK.

---

## 4. First integration, in practice

### Stage 0: a store built in CI, no service

- A workflow checks out one pilot repository, boots a SQLite store, installs `dialect/code`, `kernel/cluster`, and optionally `dialect/summaries`, then snapshots and extracts.
- It uploads the store file as an artifact. Download it and open it with the REPL (`taggart --store FILE`) or the extension.
- This validates the extractors and dialects on real code for no infrastructure cost, and its ingest steps are the ones section 2.3 needs anyway.
- `rfsmart-warehouse-agent` is a natural pilot: its SuiteScript / AMD code is what the `ns-suitescript` fixture targets.

### Stage 1: a hosted store in dev, private

1. Rename the package scope, publish, and deploy the service.
2. Genesis with the owner as a person or group. Apply the store config: kernels, sources, `repo:rfsmart-warehouse-agent MUST HAS trusted-ref: main`, and `ci:store-config`'s ownership.
3. Add the ingest workflow to the pilot repository. Dispatch it once to backfill the current `HEAD`, not the full history.
4. Inspect the output: `DEPENDS-ON` across modules, clusters, and, with summaries on, one prompt per file plus the domain folds. Watch the refresh rate caps (D9).
5. Write one norm, for example a layering `MUST-NOT REQUIRES` between two directories, and see observed verdicts. Turn on the PR check.
6. Register the shim with the MCP gateway so Cursor agents read as their own principal.

**Debugging the pilot.** The service stack sets `enable_execute_command = true`, so ECS exec into the task and run `taggart --store <file>`. The REPL attaches to the running daemon over its socket, which gives full maintainer access before any remote tooling exists.

---

## 5. Decisions

- **Package scope:** rename to `@rfsmart/taggart-*`, or widen the publisher role's policy. Before any real genesis.
- **Store-config writer:** a CI owner principal with approval provenance, or the approving human's identity carried into the write.
- **Where extraction runs:** in the service now and attested CI extraction later, or CI from the start.
- **Pilot storage:** S3-replicated ephemeral disk, or EBS on EC2.
- **Entra-first identity (proposed, section 3.2):** CI through workload identity federation, one app per repository or flexible federated credentials; and the shape of `connector:entra`'s membership claims, including how often it syncs and how a removal is dated.
- **Network transport:** keep the socket plus shim, or give `taggartd` a TCP or WebSocket transport (needed eventually for local overlays and remote REPL sessions).
