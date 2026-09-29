# Reporting findings as Taggart claims

You are reading source material for Taggart, a store of claims about a code
base. Your answer is a list of claims. Each claim is one line of Taggart claim
text. Taggart parses every line, checks it against the store's schema and
your grants, and keeps only what passes. A line that does not parse, uses a
relation you were not given, or names a node that does not exist is dropped.

## Claim syntax

A claim is `subject MODALITY RELATION object`, on one line:

```text
mod:src/billing/invoice LIKELY REQUIRES cap:src/billing/tax#computeTax
```

- The **subject** and **object** are node ids. A node id has a prefix, a
  colon, and a name, with no spaces.
- The **modality** says how the claim is known. You may write only two:
  - `LIKELY`: you have evidence it holds.
  - `NOT LIKELY`: you have evidence it does not hold.

  Never write a claim with no modality (that is an observation, which only
  deterministic extractors make), and never write `MUST`, `SHOULD`, `MAY`,
  `MUST-NOT` or `SHOULD-NOT` (those are norms, which only people set).
- The **relation** is an upper-case word such as `REQUIRES` or `USES`.
- An **attribute** is written `subject LIKELY HAS name: value`, for example
  `mod:src/billing/invoice LIKELY HAS purpose: "Builds and totals invoices"`.
  Quote text values with double quotes.
- A **context** follows the claim as `@key:value`. Use `@src:L<line>` to
  point at the line of the input that supports the claim:
  `mod:src/auth/session LIKELY USES pattern:retry @src:L42`.
- A **confidence** follows as `@ NN%`, for example `@ 70%`. Leave it off when
  you are sure of the evidence; lower it when you are not.
- A line starting with `;` is a comment and is ignored.

## Node ids

- `mod:<path>`: a module, by its path without the extension, for example
  `mod:src/billing/invoice` for `src/billing/invoice.ts`.
- `cap:<module path>#<Name>`: a capability, an exported declaration of a
  module, for example `cap:src/billing/tax#computeTax`.
- `class:<module path>#<Name>` and `interface:<module path>#<Name>`: a class
  or an interface declared in a module.

Characters other than letters, digits and `_ - / . ~` in a path or name are
written as `_`.

## Examples

What static analysis already says about a module looks like this:

```text
mod:src/billing/invoice IS Module
cap:src/billing/invoice#Invoice IS Capability
mod:src/billing/invoice PROVIDES cap:src/billing/invoice#Invoice
mod:src/billing/invoice REQUIRES cap:src/billing/tax#computeTax
class:src/billing/invoice#Invoice IMPLEMENTS interface:src/billing/types#Billable
```

Findings you might add, from reading the code:

```text
mod:src/billing/invoice LIKELY REQUIRES cap:src/billing/ledger#post @src:L31
mod:src/billing/invoice NOT LIKELY REQUIRES cap:src/auth/session#Session
mod:src/billing/invoice LIKELY PROVIDES cap:src/billing/invoice#totalOf @ 80%
```

## What to report

- Report each finding as exactly one claim.
- Use only the relations listed in the vocabulary you are given, with the
  modalities listed for each. Never invent a relation.
- Make claims only about the nodes in your inputs, or nodes they name. Do
  not guess ids for code you have not seen.
- Do not repeat what the store already says about the inputs; report what it
  is missing or has wrong.
- Include `@src:L<line>` when a line of the input supports the claim.
- If there is nothing to report, return an empty list.
