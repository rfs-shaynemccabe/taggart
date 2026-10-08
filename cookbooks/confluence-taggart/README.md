# confluence-taggart

An [rfs-ai-runner](../../../rfs-ai-runner/README.md) cookbook that finds the
Confluence pages about one RF-SMART function and makes a Taggart store track
them, so they can be searched by meaning with `:search` (or the MCP `search`
tool).

| Step | Kind | What it does |
|---|---|---|
| `discover` | agent | Searches the space with the Atlassian tools on the MCP-Gateway connection `2751722c-…` and reports page ids through `output`. Read-only tools. |
| `seed` | shell | Installs kernel/search and dialect/confluence, declares each page and writes `producer:confluence MUST TRACKS page:confluence/<space>/<id>`, then runs `:jobs`, which fetches, records, chunks and embeds every page. |
| `verify` | shell | Runs `:search 5 @Page <function>` and fails if no Confluence page comes back. |

The agent only picks pages. The page text never passes through it: the
producer fetches each page itself, through the same relay.

## Running it

The store's daemon must be able to embed and to reach the relay:

```sh
cd Tools/taggart
cargo xtask build-laws && cargo build --release --features embed
TAGGART_CONFLUENCE_TOKEN_FILE="$PWD/.taggart/confluence.jwt" \
  target/release/taggartd --owner user:owner --root . --prebuilt --embed \
  --store .taggart/rfsmart-core.db
```

If no daemon is running, the seed step's `taggart --embed` starts one with the
same settings. A daemon that was started without `--embed` or without the token
file variable has to be stopped first (`:shutdown`).

Then, from `Tools/rfs-ai-runner`, as a principal that is a member of the
Atlassian connection (the gateway refuses anyone else):

```sh
AUTH_USER_PRINCIPAL=<member> AUTH_ACCOUNT_ID=<their account> \
  RFS_AI_RUNNER_CONFIG_DIR="$(mktemp -d)" \
  node bundle/index.js run ../taggart/cookbooks/confluence-taggart \
  --input function="Pick Order"
```

The runner caches its platform JWT per environment, not per principal, so
without its own config directory a run reuses the `.runner` principal's cached
token. Inference-Server then attaches no Atlassian tools (the gateway answers
403, and the session is created without them), and the discover step fails.
Delete that directory afterwards: it holds the member's token.

| Input | Default | |
|---|---|---|
| `function` | `Pick Order` | what the pages should be about |
| `space` | `NetSuite` | the Confluence space key |
| `store` | `.taggart/rfsmart-core.db` | relative to the taggart checkout |
| `max-pages` | `25` | the most pages one run tracks |

The seed step mints a dev JWT for the same principal into
`.taggart/confluence.jwt` (mode 0600), and deletes it when the jobs are done.
The producer reads that file on every fetch, so later syncs need a fresh
token: run the cookbook again, or mint one into the same file yourself.

## Afterwards

- `:search pick order exceptions`, `:search 3 @Page short picks`: the best chunk of each page.
- `:about page:confluence/NetSuite/<id>`: title, url, version, links, and the pages and folders above it.
- `producer:confluence MUST SYNCS space:confluence/NetSuite`, then `:jobs`: re-fetch every
  tracked page in the space; a page still at the version the store has is not recorded again.
- `TAGGART_CONFLUENCE_LOG=<file>` on the daemon appends one JSON line per fetch,
  with its timing and any error.

Each run leaves `seed.tgr`, the script it ran, and `seed.out`, what the store
answered, under the run's `steps/seed/`.
