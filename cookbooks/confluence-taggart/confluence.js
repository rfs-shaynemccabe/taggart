#!/usr/bin/env node
// The shell side of the confluence-taggart cookbook.
//
// The runner hands a shell step no evaluated inputs, so this reads the run's own
// state.json (two levels above the step's $COOKBOOK_OUTPUT) for `inputs` and the
// outputs of the steps before it. Run with the taggart checkout as the working
// directory; every path below is relative to it.
//
//   confluence.js check FILE   validate the `pages` output in a step's output bus
//   confluence.js seed         track the discovered pages and run the jobs
//   confluence.js verify       search the store for the function

"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const USAGE = [
  "confluence.js check FILE   validate the `pages` output in a step's output bus",
  "confluence.js seed         track the discovered pages and run the jobs",
  "confluence.js verify       search the store for the function",
].join("\n");

const DEFAULTS = { function: "Pick Order", space: "NetSuite", store: ".taggart/rfsmart-core.db", "max-pages": "25" };
const RUNNER = process.env.RFS_AI_RUNNER_DIR || "../rfs-ai-runner";
const TOKEN = ".taggart/confluence.jwt";
const TAGGART = "target/release/taggart";
const PAGE_LINE = /^(\d+)(?:\s+(.*))?$/;

/** Thrown by `fail`, so that a `finally` still runs: `process.exit` would skip it. */
class Failure extends Error {}

function fail(message) {
  throw new Failure(message);
}

/** Parses `name=value` lines and `name<<DELIM` ... `DELIM` blocks. */
function readBus(file) {
  const out = {};
  const lines = fs.existsSync(file) ? fs.readFileSync(file, "utf8").split("\n") : [];
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const heredoc = /^([^=<]+)<<(.+)$/.exec(line);
    if (heredoc) {
      const [name, delim, body] = [heredoc[1].trim(), heredoc[2].trim(), []];
      i += 1;
      while (i < lines.length && lines[i] !== delim) {
        body.push(lines[i]);
        i += 1;
      }
      out[name] = body.join("\n");
    } else if (line.includes("=")) {
      const at = line.indexOf("=");
      out[line.slice(0, at).trim()] = line.slice(at + 1);
    }
  }
  return out;
}

/** The {id, title} pairs in a `pages` output, first mention of each id kept. */
function pagesOf(text) {
  const [pages, seen, bad] = [[], new Set(), []];
  for (const raw of (text || "").split("\n")) {
    const line = raw.trim().replace(/^[-* ]+/, "").trim();
    if (!line) {
      continue;
    }
    const m = PAGE_LINE.exec(line);
    if (!m) {
      bad.push(raw);
    } else if (!seen.has(m[1])) {
      seen.add(m[1]);
      pages.push({ id: m[1], title: (m[2] || "").trim() });
    }
  }
  return { pages, bad };
}

function runState() {
  const stepDir = path.dirname(process.env.COOKBOOK_OUTPUT);
  return { stepDir, state: JSON.parse(fs.readFileSync(path.join(stepDir, "..", "..", "state.json"), "utf8")) };
}

function settings(state) {
  const given = state.inputs || {};
  const s = {};
  for (const [name, value] of Object.entries(DEFAULTS)) {
    s[name] = String(given[name] || value);
  }
  if (!/^[A-Za-z0-9_~-]+$/.test(s.space)) {
    fail(`space '${s.space}' is not a Confluence space key`);
  }
  if (!/^\d+$/.test(s["max-pages"]) || Number(s["max-pages"]) < 1) {
    fail(`max-pages '${s["max-pages"]}' is not a positive number`);
  }
  return s;
}

function emit(outputs) {
  let text = "";
  for (const [name, value] of Object.entries(outputs)) {
    text += `${name}<<CONFLUENCE_EOF\n${value}\nCONFLUENCE_EOF\n`;
  }
  fs.appendFileSync(process.env.COOKBOOK_OUTPUT, text);
}

function taggart(store, script, extraEnv) {
  const args = ["--store", store, "--root", ".", "--prebuilt", "--embed", "--batch", script];
  const done = spawnSync(TAGGART, args, { env: { ...process.env, ...extraEnv }, encoding: "utf8" });
  if (done.error) {
    fail(`running ${TAGGART} failed: ${done.error.message}`);
  }
  if (done.status !== 0) {
    fail(`taggart exited ${done.status}:\n${(done.stderr || "").slice(-4000)}`);
  }
  return done.stdout;
}

/** Writes a dev user JWT for the runner's principal to `file`, readable only by us. */
function mint(file) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const fd = fs.openSync(file, "w", 0o600);
  let done;
  try {
    done = spawnSync("node", ["bundle/index.js", "auth", "--environment", "dev"], {
      cwd: RUNNER,
      stdio: ["ignore", fd, "pipe"],
      encoding: "utf8",
    });
  } finally {
    fs.closeSync(fd);
  }
  if (done.error || done.status !== 0 || fs.statSync(file).size === 0) {
    fs.rmSync(file, { force: true });
    fail(`minting a dev token failed:\n${(done.error ? done.error.message : done.stderr || "").slice(-2000)}`);
  }
}

function seed() {
  const { stepDir, state } = runState();
  const s = settings(state);
  const found = ((state.steps || {}).discover || {}).outputs || {};
  const pages = pagesOf(found.pages).pages.slice(0, Number(s["max-pages"]));
  if (!pages.length) {
    fail("the discover step reported no pages");
  }
  const space = s.space;
  const root = process.cwd();
  const lines = [
    `; Pages about ${s.function} in the ${space} space, from the confluence-taggart cookbook.`,
    `:install kernel/search ${root}/crates/taggart-kernel/kernel-search.tg`,
    `:install dialect/confluence ${root}/crates/taggart-confluence-producer/dialect-confluence.tg`,
    `space:confluence/${space} MUST IS Space`,
  ];
  for (const { id } of pages) {
    lines.push(`page:confluence/${space}/${id} MUST IS Page`, `producer:confluence MUST TRACKS page:confluence/${space}/${id}`);
  }
  lines.push(":jobs");
  lines.push(...pages.map(({ id }) => `:about page:confluence/${space}/${id}`));
  const script = path.join(stepDir, "seed.tgr");
  fs.writeFileSync(script, `${lines.join("\n")}\n`);

  const token = path.join(root, TOKEN);
  mint(token);
  let out;
  try {
    out = taggart(s.store, script, { TAGGART_CONFLUENCE_TOKEN_FILE: token });
  } finally {
    fs.rmSync(token, { force: true });
  }
  fs.writeFileSync(path.join(stepDir, "seed.out"), out);

  const [fetched, missing] = [[], []];
  for (const { id, title } of pages) {
    const node = `page:confluence/${space}/${id}`;
    const after = out.split(`> :about ${node}\n`).slice(1).join(`> :about ${node}\n`);
    const about = after.split("\n> ")[0];
    (about.includes(`${node} LIKELY HAS title:`) ? fetched : missing).push(`${id} ${title}`.trim());
  }
  emit({ tracked: String(pages.length), fetched: String(fetched.length), missing: missing.join("\n") });
  process.stdout.write(`tracked ${pages.length} pages, ${fetched.length} fetched\n`);
  if (missing.length) {
    process.stdout.write(`not fetched (see the producer's deliveries):\n${missing.join("\n")}\n`);
  }
  if (!fetched.length) {
    fail("no page was fetched: is the daemon running with TAGGART_CONFLUENCE_TOKEN_FILE set?");
  }
}

function check(bus) {
  const read = readBus(bus);
  const { pages, bad } = pagesOf(read.pages);
  if (bad.length) {
    fail(`these \`pages\` lines do not start with a numeric page id:\n${bad.slice(0, 10).join("\n")}`);
  }
  if (!pages.length) {
    const why = (read.why || "").trim();
    fail(`no pages: call the \`output\` tool with \`pages\`, one \`<page id> <title>\` per line${why ? `\nwhy: ${why}` : ""}`);
  }
  process.stdout.write(`${pages.length} pages\n`);
}

function verify() {
  const { stepDir, state } = runState();
  const s = settings(state);
  const script = path.join(stepDir, "verify.tgr");
  fs.writeFileSync(script, `:search 5 @Page ${s.function}\n`);
  const out = taggart(s.store, script);
  const hits = out.split("\n").filter((line) => /^%\d+ page:confluence\//.test(line));
  emit({ hits: hits.join("\n") });
  process.stdout.write(out);
  if (!hits.length) {
    fail(`searching for '${s.function}' found no Confluence page`);
  }
}

const [command, ...rest] = process.argv.slice(2);
try {
  if (command === "check" && rest.length === 1) {
    check(rest[0]);
  } else if (command === "seed" && !rest.length) {
    seed();
  } else if (command === "verify" && !rest.length) {
    verify();
  } else {
    fail(USAGE);
  }
} catch (thrown) {
  if (!(thrown instanceof Failure)) {
    throw thrown;
  }
  process.stderr.write(`${thrown.message}\n`);
  process.exit(1);
}
