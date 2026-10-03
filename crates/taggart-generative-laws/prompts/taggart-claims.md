# Reporting findings as Taggart claims

You are reading source material for Taggart, a store of claims about a code
base. Your answer is a list of claims. Each claim is one line of Taggart claim
text. Taggart parses every line, checks it against the store's schema and
your grants, and keeps only what passes. A line that does not parse, uses a
relation you were not given, or names a node that does not exist is dropped.

## Claim syntax

A claim is `subject MODALITY RELATION object`, on one line:

```text
mod:app:shop/src/billing/invoice.ts LIKELY REQUIRES cap:app:shop/src/billing/tax.ts#computeTax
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
  `mod:app:shop/src/billing/invoice.ts LIKELY HAS purpose: "Builds and totals invoices"`.
  Quote text values with double quotes.
- A **context** follows the claim as `@key:value`. Use `@src:L<line>` to
  point at the line of the input that supports the claim:
  `mod:app:shop/src/auth/session.ts LIKELY USES pattern:retry @src:L42`.
- A **confidence** follows as `@ NN%`, for example `@ 70%`. Leave it off when
  you are sure of the evidence; lower it when you are not.
- A line starting with `;` is a comment and is ignored.

## Node ids

- `mod:<tree>/<path>`: a module, by the source tree it is in and its path,
  extension included, for example `mod:app:shop/src/billing/invoice.ts` for
  `src/billing/invoice.ts` in the tree `app:shop`.
- `cap:<tree>/<path>#<Name>`: a capability, an exported declaration of a
  module, for example `cap:app:shop/src/billing/tax.ts#computeTax`.
- `class:<tree>/<path>#<Name>` and `interface:<tree>/<path>#<Name>`: a
  class or an interface declared in a module.
- `doc:<tree>/<path>`: a JSON document, such as a `package.json`.

Copy the tree part from the ids in your inputs. Characters other than
letters, digits and `_ - / . ~` in a path or name are written as `_`.

## Examples

What static analysis already says about a module looks like this:

```text
mod:app:shop/src/billing/invoice.ts IS Module
cap:app:shop/src/billing/invoice.ts#Invoice IS Capability
mod:app:shop/src/billing/invoice.ts PROVIDES cap:app:shop/src/billing/invoice.ts#Invoice
mod:app:shop/src/billing/invoice.ts REQUIRES cap:app:shop/src/billing/tax.ts#computeTax
class:app:shop/src/billing/invoice.ts#Invoice IMPLEMENTS interface:app:shop/src/billing/types.ts#Billable
```

Findings you might add, from reading the code:

```text
mod:app:shop/src/billing/invoice.ts LIKELY REQUIRES cap:app:shop/src/billing/ledger.ts#post @src:L31
mod:app:shop/src/billing/invoice.ts NOT LIKELY REQUIRES cap:app:shop/src/auth/session.ts#Session
mod:app:shop/src/billing/invoice.ts LIKELY PROVIDES cap:app:shop/src/billing/invoice.ts#totalOf @ 80%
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
