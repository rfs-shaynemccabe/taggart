# Taggart kernel and coding dialect: review draft

Status: **draft v2**, normalized to decisions D1-D13 in [README.md](README.md) section 12.4. None of this is normative. The design doc remains the source of truth.

This file was first drafted on 2026-09-23 to find what was missing, superfluous, under-defined, or inconsistent. The review log at the end keeps those findings (M, S, G, I). The body is being rewritten in chunks so that each section matches the decisions that govern it. Anything that still cannot be written cleanly is logged as a new finding (N) rather than patched quietly.

Markers in comments (`[M1]`, `[G2]`, `[I5]`, `[S3]`, `[N1]`) point into the review log:

- **M**: missing from the design, as found in the first draft
- **S**: superfluous or duplicated
- **G**: a guess made while drafting
- **I**: an inconsistency in the design doc
- **N**: a new finding from normalizing this draft to D1-D10

---

## kernel@1

```text
; ======================================================================
; kernel@1 — self-description of the Taggart kernel
; Principal: system:principal. Stores read these claims but never write them.
; The unpinned engine core only resolves pins, dispatches hooks, composes
; verdicts, and talks to the ports. Every law is a pinned artifact bound to a
; hook, and is checked against its conformance suite (section 9). [N10]
; ----------------------------------------------------------------------
; Surface conventions (D2, D3):
;   S VERB O                 bare verb = observed
;   S LIKELY VERB O          empirical modality
;   S MUST|SHOULD|MAY|SHOULD-NOT|MUST-NOT VERB O
;   S NOT <modality> VERB O  negation: a polarity flag, not part of the key
;   S HAS a: v               sugar for the claim (S a v); a MUST IS Attribute
;   indented line            inherits the header's subject AND modality
;   S VERB A, B              sugar for two claims (objects only)
;   @k:v context   @ 80% confidence   #tag   ; comment
;   `...`                    opaque literal (specifier, rule, signature, shape)
;   $(S VERB O)              inline reference to a claim key
;   $label                   a label scoped to this kernel
;   $sha256:<digest>         canonical id of a claim key
;   $ref@rev:<hash>          the belief as it stood at that revision
;   $label: S VERB O         declares a label as a prefix on its claim
;   ?m                       a modality variable in a rule
;   max(?m, ?n)              the higher epistemic class, used in a rule head
;   Finding(?a, ?b)          a per-rule node, keyed by the rule's label
;   Type[?k]                 a shared accumulator, keyed by type and arguments
; ======================================================================

; kernel@1 is the root kernel. `kernel` is any compiled unit of claims
; (a dialect, a rule set, an authority file). Every kernel is a scope of its store. [D3][D4]
kernel@1 MUST IS RootKernel
  HAS version: 1
  HAS principal: system:principal
  HAS fingerprint: `sha256:<digest of this bundle>`

system:principal MUST IS SystemPrincipal
store MUST IS Scope                    ; `X MUST OWNS store` is meta-authority [D4]

; ---------------------------------------------------------------- 1. types
Thing MUST IS Type                     ; top type
Type MUST IS Type                      ; fixed point
Type MUST EXTENDS Thing                ; EXTENDS doubles as subtyping for types [G7]
Relation MUST IS Type
Relation MUST EXTENDS Thing
Attribute MUST IS Type
Attribute MUST EXTENDS Relation        ; HAS a: v is relation a
Modality MUST IS Type
ClaimClass MUST IS Type
Property MUST IS Type
AnchorKind MUST IS Type
ContextKey MUST IS Type
ValidTimeAxis MUST IS Type
Law MUST IS Type                       ; a pinned artifact bound to a hook [N10]
Hook MUST IS Type                      ; a point in the write pipeline; declared only in kernel@1
HookKind MUST IS Type
Stability MUST IS Type
Kernel MUST IS Type
  HAS gloss: "any compiled unit of claims"
Kernel MUST EXTENDS Scope
Dialect MUST IS Type
Dialect MUST EXTENDS Kernel            ; a dialect is one kind of kernel
RootKernel MUST IS Type
RootKernel MUST EXTENDS Kernel
Scope MUST IS Type
Principal MUST IS Type                 ; who can hold OWNS; Person and Group extend it in dialect/core
Claim MUST IS Type                     ; a claim key is a node [D3]
; [N1] A claim is about the type when the verb's domain includes `Type`
; (`HAS fidelity:`). Otherwise a type as subject is a norm for instances
; (`PaymentAdapter MUST IMPLEMENTS …`). Operands are `?s VERB ?t`.
  HAS gloss: "addressed by $sha256:<digest of the normalized key>; exists while its series has a live assertion"
Finding MUST IS Type                   ; moved from dialect/core: grammar/rule reads it [N12]
  HAS gloss: "A node a rule creates to report something"
Literal MUST IS Type
Text MUST IS Type
Text MUST EXTENDS Literal
Bool MUST IS Type
Bool MUST EXTENDS Literal
Number MUST IS Type
Number MUST EXTENDS Literal
Quantity MUST IS Type                  ; "2k tokens", "200k tokens/day", "5d"
Quantity MUST EXTENDS Literal
Specifier MUST IS Type
Specifier MUST EXTENDS Literal
RuleText MUST IS Type
RuleText MUST EXTENDS Literal
Shape MUST IS Type
Shape MUST EXTENDS Literal

; ---------------------------------------------------------------- 2. meta-relations
; Indented lines inherit MUST from the header (D2). There is no default modality.
IS MUST IS Relation
  HAS gloss: "X is an instance of type Y. For artifact nodes this claim is existence, and every claim about X is supported by it"  ; [D1]
  DOMAIN Thing
  RANGE Type
  INVERSE HAS-INSTANCE
  ADMITS observed, empirical, MUST, MAY, MUST-NOT
  HAS scope: timeless
HAS-INSTANCE MUST IS Relation
  INVERSE IS
  DOMAIN Type
  RANGE Thing

; `S HAS a: v` is surface sugar for the attribute claim (S a v), expanded by
; grammar/claim. HAS is never stored as itself [G8], so no law reads it and it
; is not declared (law/closure).

; A position's DOMAIN or RANGE claims form a union. A value fits if its type
; extends at least one member. A rule variable must fit every position it
; appears in, or the rule is rejected at declaration. [D6]
DOMAIN MUST IS Relation
  HAS gloss: "subjects of R must extend at least one type T (union over claims)"
  DOMAIN Relation                      ; fixed point: DOMAIN DOMAIN relation
  RANGE Type                           ; fixed point: DOMAIN RANGE type
  ADMITS MUST

RANGE MUST IS Relation
  HAS gloss: "objects of R must extend at least one type T (union over claims)"
  DOMAIN Relation
  RANGE Type
  ADMITS MUST

INVERSE MUST IS Relation
  HAS gloss: "R' is the read-only view of R with subject/object swapped"
  DOMAIN Relation
  RANGE Relation
  INVERSE INVERSE                      ; fixed point: self-inverse
  ADMITS MUST
  HAS property: symmetric, functional

ADMITS MUST IS Relation
  HAS gloss: "relation R may be composed with modality M"
  DOMAIN Relation
  RANGE Modality
  ADMITS MUST
  EXPECTS `closed-under IMPLIES`       ; ADMITS MUST => ADMITS MAY [I5]

ASSERTED-BY MUST IS Relation           ; a grant
  HAS gloss: "source S may write relation R in the modality given by @modality"
  DOMAIN Relation
  RANGE Source, Type                   ; instance grant, or a whole source kind [G9]
  INVERSE MAY-ASSERT
  ADMITS MUST
  HAS key-context: modality            ; @modality is part of the grant's key [M1]
MAY-ASSERT MUST IS Relation
  INVERSE ASSERTED-BY
  DOMAIN Source, Type
  RANGE Relation

EMITS MUST IS Relation
  HAS gloss: "source S declares its output contains the composed verb given as object"
  DOMAIN Source
  RANGE Relation
  INVERSE EMITTED-BY
  ADMITS MUST
  HAS key-context: modality
  EXPECTS `every (S EMITS <verb>) has a matching grant`  ; [S2]
EMITTED-BY MUST IS Relation
  INVERSE EMITS
  DOMAIN Relation
  RANGE Source

EXTENDS MUST IS Relation
  HAS gloss: "kernel K depends on K2; type T is a subtype of T2"   ; [G7][D3]
  DOMAIN Kernel, Type
  RANGE Kernel, Type
  INVERSE EXTENDED-BY
  ADMITS MUST
  HAS property: transitive, acyclic
EXTENDED-BY MUST IS Relation
  INVERSE EXTENDS
  DOMAIN Kernel, Type
  RANGE Kernel, Type

; ALIAS and RENAMED-TO rename vocabulary and editorial display names.
; They never merge node ids. A discarded name keeps its id and refers to
; past content; continuity between incarnations is CONTINUES-AS. [D1]
ALIAS MUST IS Relation
  HAS gloss: "name A is read and written as B; one belief series, two names"
  DOMAIN Relation, Type, Attribute, Thing
  RANGE Relation, Type, Attribute, Thing
  ADMITS MUST
  HAS property: functional, acyclic

RENAMED-TO MUST IS Relation            ; vocabulary only: reverse ALIAS plus DEPRECATES [S1]
  HAS gloss: "old verb or type A continues as B; old claims keep A; both read one series"
  DOMAIN Relation, Type, Attribute
  RANGE Relation, Type, Attribute
  ADMITS MUST
  HAS property: functional, acyclic

DEPRECATES MUST IS Relation
  HAS gloss: "kernel K refuses new writes of name N; existing claims stay readable"
  DOMAIN Kernel
  RANGE Relation, Type, Attribute
  ADMITS MUST

EXPECTS MUST IS Relation
  HAS gloss: "instances of T or uses of R must satisfy shape S; failures yield VIOLATES"
  DOMAIN Type, Relation, Kernel
  RANGE Shape
  ADMITS MUST, SHOULD

; Deontic structure. Equivalence is applied at read time and does not merge keys. [D2][M12]
IMPLIES MUST IS Relation
  HAS gloss: "a claim in modality M1 entails the same claim in modality M2"
  DOMAIN Modality
  RANGE Modality
  ADMITS MUST
  HAS property: transitive, acyclic
CONFLICTS-WITH MUST IS Relation
  HAS gloss: "M1 p together with M2 p is a norm conflict, found by confrontation"
  DOMAIN Modality
  RANGE Modality
  ADMITS MUST
  HAS property: symmetric
EQUIVALENT-TO MUST IS Relation
  HAS gloss: "read as the same at query time; the two forms keep distinct keys"
  DOMAIN Modality
  RANGE Shape
  ADMITS MUST

; Authority. No store can redefine these. [D4]
OWNS MUST IS Relation
  HAS gloss: "principal X is accountable for scope Y"
  DOMAIN Principal
  RANGE Scope
  INVERSE OWNED-BY
  ADMITS MUST, MAY
  HAS scope: timeless
  HAS property: inherits_down
  HAS along: PART-OF
OWNED-BY MUST IS Relation
  INVERSE OWNS
  DOMAIN Scope
  RANGE Principal

; The hierarchy inherits_down follows. Moved here from dialect/core because OWNS depends on it. [N5]
PART-OF MUST IS Relation
  HAS gloss: "X is a component or sub-scope of Y"
  DOMAIN Thing
  RANGE Thing
  INVERSE HAS-PART
  ADMITS observed, empirical, MUST, MAY
  HAS scope: commit
  HAS property: transitive, acyclic
HAS-PART MUST IS Relation
  INVERSE PART-OF
  DOMAIN Thing
  RANGE Thing

; Identity. Ids never collide; continuity copies claims onto the new id. [D1]
CONTINUES-AS MUST IS Relation
  HAS gloss: "incarnation A continues as incarnation B from @rev; open-world claims are copied"
  DOMAIN Thing
  RANGE Thing
  ADMITS observed, empirical
  HAS scope: commit
CONTINUES-AS MUST ASSERTED-BY Extractor

; Retention pins. law/existence turns a live PINS claim into support. [README D14]
PINS MUST IS Relation
  HAS gloss: "source X keeps derived node Y alive: a human pin is MUST, an agent pin is a LIKELY lease, a rule pin is derived"
  DOMAIN Source
  RANGE Thing
  ADMITS observed, empirical, MUST
  HAS scope: commit

; Outcomes. Root laws and engine sources write these, and root laws read them,
; so they moved here from dialect/core; its inverses stay there (law/closure). [N12]
; Objects are claim references: $label, $(S VERB O), or $sha256:... [D3]
ABOUT MUST IS Relation
  HAS gloss: "S concerns O, usually a claim reference"
SATISFIES MUST IS Relation
  HAS gloss: "X complies with norm N, checked at a scope"
  DOMAIN Thing
  RANGE Claim
  ADMITS observed, empirical
  HAS verdict: true
VIOLATES MUST IS Relation
  HAS gloss: "X breaches norm N, checked at a scope"
  DOMAIN Thing
  RANGE Claim
  ADMITS observed, empirical
  HAS verdict: true
CONFIRMS MUST IS Relation              ; an observation meets a hypothesis
  ADMITS observed
REFUTES MUST IS Relation               ; within the refute limit of law/confront
  ADMITS observed
CONTRADICTS MUST IS Relation           ; dialect/core widens it to content [S5]
  HAS gloss: "Two observations of one triple disagree (re-verify them: usually a scope or SHA mismatch), or an independent partition disputes an empirical claim"
  DOMAIN Claim, Source, Principal
  RANGE Claim
  ADMITS observed, empirical
CORROBORATES MUST IS Relation
  HAS gloss: "An independent partition of sources, or another empirical claim on the triple, agrees with an empirical claim"
  DOMAIN Claim, Source, Principal
  RANGE Claim
  ADMITS empirical
CHALLENGES MUST IS Relation
  HAS gloss: "Empirical evidence E bears against norm or decision $N"
  DOMAIN Thing, Claim
  RANGE Claim
  ADMITS empirical
; Kept as a claim, not a structural edge: "what was settled, by whom" has to be
; queryable. engine:settlement writes it under runtime provenance. [S8]
SETTLED MUST IS Relation
  HAS gloss: "A session settled a scope as of its head revision"
  DOMAIN Session
  RANGE Thing
  ADMITS observed
  HAS scope: commit
  HAS key-context: rev
SETTLED MUST ASSERTED-BY engine:settlement

; ---------------------------------------------------------------- 3. kernel attributes
; `default-modality`, `declarative-modality`, and `declarable` are dropped (D2, G1).
gloss MUST IS Attribute
  DOMAIN Relation, Attribute, Type
  RANGE Text
  HAS property: functional
version MUST IS Attribute
  HAS property: functional
principal MUST IS Attribute            ; law/independence partitions by it [D9]
  HAS gloss: "Who answers for a kernel, or for an agent's or pair's claims"
  DOMAIN Kernel, Source
  RANGE Principal
  HAS property: functional
scope MUST IS Attribute                ; valid-time axis; the word also means ownership scope [G10]
  DOMAIN Relation
  RANGE ValidTimeAxis
  HAS property: functional
commit MUST IS ValidTimeAxis
timeless MUST IS ValidTimeAxis
property MUST IS Attribute
  DOMAIN Relation
  RANGE Property
key-context MUST IS Attribute
  DOMAIN Relation
  RANGE ContextKey
along MUST IS Attribute                ; the hierarchy inherits_down follows [M14]
  DOMAIN Relation
  RANGE Relation
deterministic MUST IS Attribute
  DOMAIN Source
  RANGE Bool
  HAS property: functional
anchor MUST IS Attribute
  DOMAIN Source
  RANGE AnchorKind
  HAS property: functional
implementation MUST IS Attribute
  DOMAIN Source, Law                   ; a law is pinned like an extractor [N10]
  RANGE Specifier
  HAS property: functional             ; an upgrade replaces, it does not add [M6]
trusted-ref MUST IS Attribute          ; a branch whose ingested revisions inherit lineage [D5]
  DOMAIN Scope
  RANGE Text
  ADMITS MUST
acts-for MUST IS Attribute             ; a connector delegated by a principal [D4]
  DOMAIN Source
  RANGE Principal
  ADMITS MUST
reads MUST IS Attribute
  DOMAIN Law, Source                   ; for a law: the query shapes it uses, so the engine can memo per revision
  RANGE Shape
rule MUST IS Attribute
  DOMAIN Rule
  RANGE RuleText
  HAS property: functional
confidence MUST IS Attribute           ; rule_conf in the noisy-AND formula; defaults to 100% [D6]
  DOMAIN Rule
  RANGE Number
rule-depth MUST IS Attribute           ; required before a recursive rule is accepted [D6]
  HAS gloss: "On store: the deepest derivation chain a recursive rule may build"
  DOMAIN Scope
  RANGE Number
  HAS property: functional
; law-contract attributes [N10]
hook MUST IS Attribute                 ; the hook a law or producer is bound to
  DOMAIN Law, Producer
  RANGE Hook
  HAS property: functional
part MUST IS Attribute                 ; the named part of a computing hook's value this law computes
  DOMAIN Law
  RANGE Text
  HAS property: functional
stratum MUST IS Attribute              ; order among laws on one verdict hook
  DOMAIN Law
  RANGE Number
  HAS property: functional
matches MUST IS Attribute              ; the inputs a law applies to; a missing law blocks only these
  DOMAIN Law, Producer                 ; for a producer: the committed writes and events delivered to it
  RANGE Shape
  HAS property: functional
cell MUST IS Attribute                 ; a confront-table cell: `relation : class x class -> outcomes : class`
  DOMAIN Law
  RANGE Shape
verdicts MUST IS Attribute             ; the verdict forms a law may return
  DOMAIN Law
  RANGE Text
conformance MUST IS Attribute          ; the tests the pinned implementation must pass
  DOMAIN Law
  RANGE Specifier
  HAS property: functional
requires MUST IS Attribute             ; checked by law/requires at bootstrap, install and upgrade
  HAS gloss: "For a law: what it needs of another law: `law/X passes sha256:SUITE`, `law/X since sha256:FP`, or `law/X version RANGE`"
  DOMAIN Law
  RANGE Text
supersedes MUST IS Attribute           ; lineage, for `since`
  HAS gloss: "For a law: the sha256 of an implementation it replaces, so what was required of that one is met by this one"
  DOMAIN Law
  RANGE Text
abi MUST IS Attribute                  ; checked before a law is loaded
  HAS gloss: "For a law: the taggart:law WIT version its package was built against"
  DOMAIN Law
  RANGE Specifier
  HAS property: functional
fuel MUST IS Attribute                 ; grammar/host's fuel limit, per law
  HAS gloss: "The fuel budget of one evaluation of a law"
  DOMAIN Law
  RANGE Number
  HAS property: functional
stability MUST IS Attribute
  DOMAIN Law, Hook
  RANGE Stability
  HAS property: functional
overrides MUST IS Attribute            ; always written with @scope; see grammar/verdict
  DOMAIN Law
  RANGE Law
  HAS key-context: scope
  ADMITS MUST
; hook-declaration attributes
kind MUST IS Attribute
  DOMAIN Hook
  RANGE HookKind
  HAS property: functional
input MUST IS Attribute
  DOMAIN Hook, Source
  RANGE Shape
config MUST IS Attribute               ; opaque to Taggart: handed to the process unread [N14]
  DOMAIN Extractor, Producer
  RANGE Specifier
  HAS property: functional
registry MUST IS Attribute             ; where package specifiers resolve: https:// or file:// [D12]
  DOMAIN Scope
  RANGE Text
  HAS property: functional
delivery MUST IS Attribute             ; how an effect hook reaches what is bound to it [N14]
  DOMAIN Hook
  RANGE Shape
before MUST IS Attribute               ; pipeline order
  DOMAIN Hook
  RANGE Hook
  HAS property: transitive, acyclic
; vocabulary attributes: what modalities, classes, properties, and context keys mean
class MUST IS Attribute
  DOMAIN Modality
  RANGE ClaimClass
  HAS property: functional
spelling MUST IS Attribute
  DOMAIN Modality
  RANGE Text
  HAS property: functional
polarity MUST IS Attribute
  DOMAIN Modality
  RANGE Text
  HAS property: functional
strength MUST IS Attribute             ; law/rank and law/normative-write compare it [M12]
  HAS gloss: "A normative modality's strength: MUST and MUST-NOT 3, SHOULD and SHOULD-NOT 2, MAY 1"
  DOMAIN Modality
  RANGE Number
  HAS property: functional
epistemic MUST IS Attribute
  DOMAIN ClaimClass
  RANGE Number
  HAS property: functional
deontic MUST IS Attribute
  DOMAIN ClaimClass
  RANGE Bool
  HAS property: functional
verdict MUST IS Attribute              ; law/chain: a rule concluding one consumes exactly one normative premise
  HAS gloss: "A compliance verdict: its object is a norm, and a rule concluding it consumes exactly one normative premise"
  DOMAIN Relation
  RANGE Bool
  HAS property: functional
applies-to MUST IS Attribute
  DOMAIN Property
  RANGE ClaimClass
requires MUST IS Attribute
  DOMAIN Property
  RANGE Attribute
key-forming MUST IS Attribute
  DOMAIN ContextKey
  RANGE Bool
  HAS property: functional
role MUST IS Attribute
  HAS gloss: "What a context key or tag does"
  RANGE Text
  HAS property: functional
; policy parameters, read by the root laws named in their glosses [D9][N10]
rank MUST IS Attribute
  HAS gloss: "The order in which law/belief ranks a series' live claims"
  DOMAIN Policy
  RANGE Text
  HAS property: functional
confidence-floor MUST IS Attribute
  HAS gloss: "Below this confidence a claim is not a belief"
  DOMAIN Policy
  RANGE Quantity
  HAS property: functional
review-band MUST IS Attribute
  HAS gloss: "The confidence range that needs review; a dispute inside it or above is #contested, and a challenge must be above it"
  DOMAIN Policy
  RANGE Text
  HAS property: functional
review-budget MUST IS Attribute
  HAS gloss: "Review items a principal may raise per scope per day; beyond it they are held and ranked, never dropped"
  DOMAIN Policy
  RANGE Number
  HAS property: functional
evidence-partitions MUST IS Attribute
  HAS gloss: "Independent partitions a challenge needs behind it to reach the norm's authority"
  DOMAIN Policy
  RANGE Number
  HAS property: functional
partition-merge-similarity MUST IS Attribute
  HAS gloss: "Write contexts at least this similar are one partition of evidence"
  DOMAIN Policy
  RANGE Quantity
  HAS property: functional

; ---------------------------------------------------------------- 4. modalities (closed)
; The modality `observed` and the class `class/observed` are distinct names [I14].
; Each modality is its own claim key. Equivalence below is read-time only. [D2]
observed MUST IS Modality
  HAS class: class/observed
  HAS spelling: ""                     ; a bare verb
empirical MUST IS Modality
  HAS class: class/empirical
  HAS spelling: "LIKELY"
MUST MUST IS Modality
  HAS class: class/normative
  HAS polarity: positive
  HAS strength: 3
SHOULD MUST IS Modality
  HAS class: class/normative
  HAS polarity: positive
  HAS strength: 2
MAY MUST IS Modality
  HAS class: class/normative
  HAS polarity: positive
  HAS strength: 1
SHOULD-NOT MUST IS Modality
  HAS class: class/normative
  HAS polarity: negative
  HAS strength: 2
MUST-NOT MUST IS Modality
  HAS class: class/normative
  HAS polarity: negative
  HAS strength: 3
Modality MUST EXPECTS `closed: no kernel may declare X IS Modality`

MUST MUST IMPLIES MAY
SHOULD MUST IMPLIES MAY
MUST MUST IMPLIES SHOULD
MUST-NOT MUST EQUIVALENT-TO `NOT MAY`  ; read-time only; keys stay distinct [D2]
SHOULD-NOT MUST EQUIVALENT-TO `NOT SHOULD`
MUST MUST CONFLICTS-WITH MUST-NOT      ; hard
SHOULD MUST CONFLICTS-WITH SHOULD-NOT  ; soft
MUST MUST CONFLICTS-WITH SHOULD-NOT    ; soft

; ---------------------------------------------------------------- 5. classes
class/observed MUST IS ClaimClass
  HAS epistemic: 0
  HAS deontic: false
class/empirical MUST IS ClaimClass
  HAS epistemic: 1
  HAS deontic: false
class/normative MUST IS ClaimClass
  HAS epistemic: 0                     ; a norm's existence is an authority record [M13]
  HAS deontic: true

; ---------------------------------------------------------------- 6. relation properties
transitive MUST IS Property
  HAS applies-to: class/observed, class/empirical        ; not norms [G11]
symmetric MUST IS Property
  HAS applies-to: class/observed, class/empirical, class/normative
functional MUST IS Property
  HAS gloss: "at most one object per subject per key-context; new value supersedes"
acyclic MUST IS Property
  HAS gloss: "writes that would close a cycle are rejected (deterministic) or demoted"
inherits_down MUST IS Property
  HAS gloss: "a positive norm inherits on the subject only: types via IS and EXTENDS, scopes via PART-OF. A negative norm (MUST-NOT, SHOULD-NOT) inherits on both ends, so a prohibition meets the child on the object side too. A more specific norm on the same key overrides. Inheritance is not derivation"  ; [D6][N1][N2]
  HAS requires: along
  HAS applies-to: class/normative
closed-world MUST IS Property          ; what lets observed absence count [D1]
  HAS gloss: "Every source that writes the relation reports it in full, so UNLESS over it can support an observation"

; ---------------------------------------------------------------- 7. context keys and tags
; A context key's allowed values are its grammar's business (grammar/claim);
; the old `HAS values:` was never declared and no law read it, so it is gone.
modality MUST IS ContextKey
  HAS key-forming: true                ; grants and EMITS only
sha MUST IS ContextKey
  HAS role: valid-time                 ; not key-forming [D1]
  HAS gloss: "a set of assertion and retraction points. Visible at V when V descends from an assertion and not from a retraction. Revisions store generation numbers"
branch MUST IS ContextKey
  HAS role: view-filter                ; branches are provenance views
rev MUST IS ContextKey
  HAS role: provenance                 ; also pins a claim reference: $ref@rev:<hash> [D3]
src MUST IS ContextKey
  HAS role: provenance                 ; value `rev:<hash>:L3-L7`, never `#` [I16]
as_of MUST IS ContextKey
  HAS role: query-only
kernel MUST IS ContextKey             ; which kernel asserted the claim [N3]
  HAS role: key-forming
  HAS key-forming: true                ; the same claim in two kernels is two series
scope MUST IS ContextKey              ; the scope an override applies within [N10][G10]
  HAS role: override-scope             ; key-forming for overrides only, through their key-context
kernel-root MUST IS ContextKey        ; the law root a genesis claim vouches for [D11]
  HAS role: provenance
Tag MUST IS Type
#suggested MUST IS Tag
  HAS gloss: "demoted, or held below the evidence bar; not a belief until promoted"
#contested MUST IS Tag
  HAS role: projection-only

; ---------------------------------------------------------------- 8. sources
; There is no Authority kind. Authority is whoever holds OWNS (D4, S4).
Source MUST IS Type
Human MUST IS Type
Human MUST EXTENDS Source, Principal
Agent MUST IS Type
Agent MUST EXTENDS Source
Pair MUST IS Type
Pair MUST EXTENDS Source
Extractor MUST IS Type
Extractor MUST EXTENDS Source
Connector MUST IS Type
Connector MUST EXTENDS Source
Producer MUST IS Type                  ; plug-in code on the react hook [N14]
Producer MUST EXTENDS Source
Session MUST IS Type                   ; moved from dialect/core: engine:settlement writes it [N12]
  HAS gloss: "A span of work whose settled scopes engine:settlement records"
Rule MUST IS Type
Rule MUST EXTENDS Source
SystemPrincipal MUST IS Type
SystemPrincipal MUST EXTENDS Source, Principal

artifact MUST IS AnchorKind
runtime MUST IS AnchorKind
none MUST IS AnchorKind
derived MUST IS AnchorKind            ; rules and engine checks [D5]

Human MUST EXPECTS `deterministic = false; anchor = none`
Agent MUST EXPECTS `deterministic = false; anchor = none`
Pair MUST EXPECTS `deterministic = false; anchor = none; principal: Human; actor: Agent; mode in {human-authored, agent-proposed-human-accepted, agent-autonomous}`
Extractor MUST EXPECTS `implementation required; deterministic declared; anchor declared; EMITS declared`
Connector MUST EXPECTS `implementation required; deterministic declared; anchor declared`
Producer MUST EXPECTS `implementation required; deterministic = false; anchor = none; hook = react; matches declared`
Rule MUST EXPECTS `deterministic = true; anchor = derived; passes register (law/type-check-declare, law/chain); firings ranked by law/rank`

; ---------------------------------------------------------------- 9. engine core, hooks, verdicts
; The only unpinned code is the core: resolving and checking pins
; (grammar/specifier, law/fingerprint), dispatching hooks in `before` order,
; composing verdicts (grammar/verdict), logging and releasing proposals
; (grammar/proposal), and the engine ports. Everything else
; is a law. Hooks are declared only here; a plug-in kernel cannot add one. [N10]
; Core laws below: grammar/verdict, grammar/host, grammar/proposal. In section 11:
; grammar/specifier, law/fingerprint.

core MUST IS Stability                 ; unpinned; ships in the engine binary
frozen MUST IS Stability               ; pinned; changing it re-keys or re-times the store, so it needs a migration
upgradable MUST IS Stability           ; pinned; a new pin applies forward from a revision

computing MUST IS HookKind
  HAS gloss: "returns a value made of named parts; exactly one law is bound per part; a plug-in may bind a new part, or replace one by override unless frozen"
verdict MUST IS HookKind
  HAS gloss: "returns a verdict; many laws attach, run in stratum order, composed by grammar/verdict"
table MUST IS HookKind
  HAS gloss: "laws contribute cells keyed by (relation, class x class); the most specific cell wins; a plug-in adds cells only for relations it declares, otherwise by override"
effect MUST IS HookKind               ; [N14]
  HAS gloss: "fires after commit, asynchronously and at least once; producers bind to it, never laws; its only output is new proposals, admitted like any write; returns no verdict and blocks nothing"

parse MUST IS Hook
  HAS kind: computing
  HAS input: `source text`
  HAS before: key
key MUST IS Hook
  HAS kind: computing
  HAS stability: frozen
  HAS input: `syntax tree of one claim`
  HAS before: register, admit
register MUST IS Hook                  ; once per declaration, not per write
  HAS kind: verdict
  HAS input: `a declaration (rule, source, function, law, grant), view@base-rev`
  HAS before: admit
fire MUST IS Hook
  HAS kind: computing
  HAS input: `a rule firing: premises with class and confidence`
  HAS before: admit                    ; a conclusion is a write, admitted like any other
confront MUST IS Hook
  HAS kind: table
  HAS input: `two claims that overlap`
  HAS before: admit                    ; an outcome is a write, admitted like any other
admit MUST IS Hook
  HAS kind: verdict
  HAS input: `pending write, view@base-rev`
  HAS before: commit
commit MUST IS Hook
  HAS kind: computing
  HAS stability: frozen
  HAS input: `admitted write`
  HAS before: react
react MUST IS Hook                     ; how plug-in code generates [N14]
  HAS kind: effect
  HAS input: `a committed write, or an event (a node became stale), selected by the producer's matches`
  HAS delivery: `QueuePort; at least once; in commit order per node; a producer that is down delays delivery and blocks nothing`
  HAS isolation: `out of process (README D12); the producer's model, endpoints, and credentials come from its environment and config, and never enter the store`
replay MUST IS Hook
  HAS kind: computing
  HAS stability: frozen
  HAS input: `a read at a past revision`
resolve MUST IS Hook                   ; the read path, so reading has no unstated axioms [N12]
  HAS kind: computing
  HAS input: `a read: claim keys or a query, a view revision, a policy`

Law MUST EXPECTS `hook declared, and not an effect hook; stability declared; implementation and conformance required unless stability = core; stratum and verdicts declared on a verdict hook`
Law SHOULD EXPECTS `matches declared; without it, a missing law blocks its whole hook. A plug-in law defaults to writes by its kernel's sources or using its kernel's relations`
Law MUST EXPECTS `pure: input, a read-only view at the base revision, and parameters read from claims. No writes, no clock, no network`

grammar/verdict MUST IS Law
  HAS stability: core
  HAS hook: admit                      ; also interprets register
  HAS ebnf: `
    verdict := "pass"
             | "cap(" modality "," why ")"
             | "demote(" tag "," why ")"
             | "hold(" queue "," why ")"
             | "reject(" why ")"
             | "split(" part "," part { "," part } "," why ")"
    why     := claim-ref { "," claim-ref }
    part    := a strictly smaller sub-subject of the input:
               one scope, one merge parent, one member, one side of a pair
  `
  HAS one: `one law evaluation returns exactly one verdict`
  HAS severity: `reject > hold > demote > cap > pass`
  HAS compose: `laws on one hook run in stratum order; the most severe verdict wins; every verdict is recorded in the claim's why`
  HAS split: `each part is evaluated again by the same law; the parent's verdict is the most severe of its parts; a part that is not strictly smaller is reject`
  HAS cap: `the capped write re-enters admit as a new write; cap only lowers modality, so this terminates`
  HAS override: `L HAS overrides: X @scope:S replaces X's verdict (or X's value on a computing hook) with L's, for inputs inside S. Accepted by the store owner at install. Never on a frozen or core law`
  HAS hold: `hold(queue, why) is a law's verdict (law/review). It is not how a missing law is handled; see grammar/proposal`

; How the core runs a law. Laws are WebAssembly components, root laws included,
; so the pinned artifact is exactly what runs. [N12][README D12]
grammar/host MUST IS Law
  HAS stability: core
  HAS runtime: `WebAssembly components on wasmtime; one interface per hook kind`
  HAS input: `the hook's input in canonical form, plus policy parameters named in HAS reads`
  HAS imports: `query(shape, bindings), limited to the shapes in the law's HAS reads. No clock, network, filesystem, or randomness; NaNs are canonicalized`
  HAS output: `verdict hook: one verdict; computing hook: the value of its part; table hook: outcomes for its cells`
  HAS fuel: `every evaluation runs under a fuel limit`
  HAS read-set: `the queries a law made and their results are recorded with its result. The law re-runs only when its read set changes; the read set is also the audit trail`
  HAS failure: `a trap, fuel exhaustion, or an undeclared query is deterministic, so retrying cannot help: reject(why: the law and the failure) for that write only; for a read, an error naming the law. A law that cannot be loaded at all is not a verdict; see grammar/proposal`
  HAS cache: `compiled code is cached by (fingerprint, runtime version)`
  HAS conformance: `a suite is test code in the law's package, built as a test component the host links against the law`

; What belongs in kernel@1. Checked on every start and in CI. [N12]
law/closure MUST IS Law
  HAS hook: register
  HAS stratum: 5
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/closure@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/closure@sha256:...`
  HAS matches: `the kernel@1 bundle`
  HAS rule: `a term is in kernel@1 iff the core or a root law reads it (HAS reads, hook inputs, grammars). Reading starts at the laws, the hooks, and the engine sources`
  HAS flags: `declared but never read: move to a dialect or plug-in. Read but never declared: the kernel is incomplete`

; A write is durable at intake, before any law runs. A missing law produces no
; verdict; the core marks the proposal blocked until the law is available again.
grammar/proposal MUST IS Law
  HAS stability: core
  HAS hook: admit
  HAS records: `
    proposal #p (write, principal, base-rev, intake-seq)   ; LogPort; the caller gets #p
    verdict  #p <composed verdict>                          ; one per admission attempt
    blocked  #p (law, fingerprint)                          ; a matching law could not run
    release  (law, fingerprint)                             ; the law is available again
    commit   #p rev R
  `
  HAS common-path: `proposal, verdict, and commit in one step when nothing blocks`
  HAS blocked: `a proposal is blocked when a law whose matches covers it cannot be resolved, fails its fingerprint, or fails conformance. Proposals the law does not match proceed`
  HAS retry: `a QueuePort job re-resolves (law, fingerprint) with backoff from every configured source: registry, mirrors, peer stores, an owner upload. Any bytes that hash to the fingerprint and pass conformance are accepted, then written to BlobPort and a release record is logged`
  HAS readmit: `on release, blocked proposals are admitted again in intake order, in full (every law), against the current head, not their original base-rev`
  HAS order: `a later proposal on the same claim key waits behind a blocked one; other keys proceed`
  HAS exits: `with MUST OWNS store: repin the law (blocked proposals are admitted under the new pin), uninstall its kernel (admitted without it; recorded in why), or reject the blocked proposals. No timeout admits or drops anything`
  HAS frozen: `a missing key, commit, or replay law makes the store read-only until the kernel bundle is restored`

; ---------------------------------------------------------------- 10. laws
; Every law is pinned like an extractor. The root laws ship in one package, and
; `#<export>` selects the entry point (grammar/specifier). The fingerprint covers
; the whole package. HAS rule / HAS gloss text describes; the pin is what runs.
; Parameters come from claims (policy/default-resolution), never from code. [N10]
; Computing hooks: exactly one law per named part of the value.

; ---- key (frozen)
law/claim-key MUST IS Law              ; [D1][D2]
  HAS hook: key
  HAS part: key
  HAS stability: frozen
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/claim-key@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/claim-key@sha256:...`
  HAS rule: `key = ( node-id(subject),
                     canonical(base-relation)        ; after ALIAS / RENAMED-TO
                     , modality                      ; each modality is its own key
                     , node-id(object) | attr (if functional) | attr+value (otherwise)
                     , key-forming contexts )`
  HAS excludes: `polarity, confidence, @sha, provenance (@src, @rev), tags`
  HAS includes: `@kernel`              ; key-forming [N3]

; ---- parse
grammar/claim MUST IS Law
  HAS hook: parse
  HAS part: claim
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#grammar/claim@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#grammar/claim@sha256:...`
  HAS gloss: "the surface conventions at the top of this kernel"

grammar/rule MUST IS Law               ; [D2][D6]
  HAS hook: parse
  HAS part: rule-text
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#grammar/rule@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#grammar/rule@sha256:...`
  HAS premise: `bare matches observed only; LIKELY matches empirical only; ?m ranges over a class`
  HAS head: `modality is stated from the premise variables, for example max(?m, ?n)`
  HAS nodes: `Finding(?a, ?b) is per-rule, keyed by the rule label; Type[?k] is a shared accumulator`
  HAS calls: `a head may name a registered node by label, name(node, args...). The form is generic; a kernel such as kernel/generative gives it meaning (a derivation dependency, nothing runs)`  ; [N12][N13]
  HAS unless: `UNLESS <premise>, stratified`

; ---- register (once per declaration)
law/grant-kind MUST IS Law             ; [D4]
  HAS hook: register
  HAS stratum: 1
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/grant-kind@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/grant-kind@sha256:...`
  HAS rule: `a grant is normative; its writer MUST OWNS store as_of the write. The root owner may grant itself; there is no separation of duties at the root`

law/install MUST IS Law                ; [N10]
  HAS hook: register
  HAS stratum: 1
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/install@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/install@sha256:...`
  HAS rule: `a law declared outside kernel@1 is registered only if the installer MUST OWNS store; it binds only to a hook kernel@1 declares`
  HAS vendor: `at registration, fetch the artifact, verify its fingerprint, run its conformance suite, and store it in BlobPort by fingerprint. Any failure rejects the install`
  HAS overrides: `an overrides claim names its @scope, never targets a frozen or core law, and is accepted by the same installer`
  HAS cells: `a confront cell names a relation the law's kernel declares, or its law overrides law/confront for the cell's scope`

law/grant-admissibility MUST IS Law    ; [D5]
  HAS hook: register
  HAS stratum: 2
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/grant-admissibility@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/grant-admissibility@sha256:...`
  HAS rule: `an observed grant requires deterministic, and anchor artifact or derived`

law/rule-authority MUST IS Law         ; [D6]
  HAS hook: register
  HAS stratum: 2
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/rule-authority@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/rule-authority@sha256:...`
  HAS rule: `registering a rule in a kernel is the grant for its head relations`
  HAS provenance: `work a kernel's rule causes belongs to that kernel's author; engine checks belong to the runtime`

law/type-check-declare MUST IS Law     ; the declaration half of type-check [D6]
  HAS hook: register
  HAS stratum: 3
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/type-check-declare@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/type-check-declare@sha256:...`
  HAS rule: `a rule variable must fit every position it appears in; every DOMAIN or RANGE object is a type`

law/chain MUST IS Law                  ; the declaration half of chaining [D6][N8]
  HAS hook: register
  HAS stratum: 3
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/chain@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/chain@sha256:...`
  HAS rule: `a head may not claim more certainty than its premise variables allow`
  HAS rule: `a deontic conclusion requires a deontic premise. A normative premise may select who the conclusion is about, but the head's modality sets the rank: LIKELY on an empirical premise, never SHOULD`
  HAS rule: `rules cannot conclude norms. Quantified norms are inherits_down, not derivation`
  HAS rule: `a verdict head consumes exactly one normative premise and is not itself deontic`
  HAS rule: `UNLESS is stratified`

law/expects MUST IS Law
  HAS hook: register
  HAS stratum: 4
  HAS verdicts: pass, reject, demote
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/expects@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/expects@sha256:...`
  HAS rule: `a declaration that fails an EXPECTS shape on its type is rejected (MUST) or demoted (SHOULD); the verdict names the EXPECTS claim`

; ---- fire (computing)
law/rank MUST IS Law                   ; the runtime half of chaining [D5][D6]
  HAS hook: fire
  HAS part: rank
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/rank@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/rank@sha256:...`
  HAS rule: `epistemic(concl) >= max(epistemic(premises))`
  HAS rule: `epistemic 0 requires every premise observed, the rule deterministic, and lineage`
  HAS rule: `strength(concl) <= min strength of normative premises`
  HAS unless: `over a closed-world relation UNLESS can support observed; over an open-world relation it caps the conclusion at empirical`

law/confidence MUST IS Law
  HAS hook: fire
  HAS part: confidence
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/confidence@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/confidence@sha256:...`
  HAS rule: `conf(concl) = rule.confidence * product(conf(premise)); default rule.confidence = 100%`
  HAS rule: `multiple derivations => max`
  HAS rule: `retraction = append at 0%; NOT = a polarity flip at confidence c, same key`

; ---- confront (table) [N10]
; A cell is keyed by (relation, class x class). `*` matches any relation.
; The most specific cell wins: an exact relation, then a relation it EXTENDS
; or ALIASes, then `*`. A kernel's law may add cells, and new outcome kinds,
; only for relations that kernel declares; any other cell needs
; `HAS overrides: law/confront @scope:...`. Registering a cell is the grant
; for its outcome relations, as with rules, and outcomes belong to the
; contributing kernel's author. Every outcome is a write and goes through admit.
law/confront MUST IS Law
  HAS hook: confront
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/confront@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/confront@sha256:...`
  HAS applies-when: `same canonical base relation, same subject and object, overlapping valid time`
  ; a cell is `RELATION class x class -> OUTCOME, ... as class`; each outcome
  ; is a relation the law writes about the claim it judges
  HAS cell: `* observed x normative -> SATISFIES, VIOLATES as observed`
  HAS cell: `* empirical x normative -> SATISFIES, VIOLATES, CHALLENGES as empirical`
  HAS cell: `* observed x empirical -> CONFIRMS, REFUTES as observed`
  HAS cell: `* normative x normative -> CONFLICTS-WITH as observed`    ; escalated to the norms' owners
  HAS cell: `* observed x observed -> CONTRADICTS as observed`         ; agreement writes nothing; a disagreement is re-verified
  HAS refute-limit: `a static absence never refutes a runtime claim`  ; [D1][I15]

law/independence MUST IS Law           ; contributes the empirical x empirical cell [D9]
  HAS hook: confront
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/independence@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/independence@sha256:...`
  HAS reads: `policy: partition-merge-similarity`
  HAS cell: `* empirical x empirical -> CORROBORATES, CONTRADICTS as empirical`
  HAS rule: `corroboration counts at most once per accountable human principal`
  HAS rule: `contexts at or above partition-merge-similarity are one partition, even when their hashes differ`

; ---- admit (per write)
law/genesis MUST IS Law                ; [D4]
  HAS hook: admit
  HAS stratum: 1
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/genesis@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/genesis@sha256:...`
  HAS rule: `a store's first write is <owner> MUST OWNS store under system:principal; system:principal writes nothing else`
  HAS after: `it changes only through ordinary OWNS store authority`

law/admits MUST IS Law                 ; [D2]
  HAS hook: admit
  HAS stratum: 2
  HAS verdicts: pass, demote, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/admits@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/admits@sha256:...`
  HAS rule: `the writer holds a grant for (relation, modality), and the relation ADMITS the modality`
  HAS on-fail: `a capped write, or an agent or pair: demote(#suggested). Otherwise reject`
  HAS bare-verb: `a bare (observed) claim from a source not granted observed is rejected, not demoted`

law/type-check MUST IS Law             ; the write half of type-check [D6]
  HAS hook: admit
  HAS stratum: 2
  HAS verdicts: pass, demote, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/type-check@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/type-check@sha256:...`
  HAS rule: `a value fits a position if its type extends at least one type in that position's union`
  HAS on-fail: `deterministic sources: reject; agents and pairs: demote(#suggested)`
  HAS why: `the violated $(R MUST DOMAIN T) or $(R MUST RANGE T)`

law/exists MUST IS Law                 ; the admit half of existence; law/existence is the commit half [D1]
  HAS hook: admit
  HAS stratum: 2
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS reads: existence
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/exists@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/exists@sha256:...`
  HAS rule: `every node a write names, as subject or object, has a live existence claim, and so does the type of an IS; an ALIAS brings its alias into existence; a claim reference exists while its claim is live. Attribute values and literals are not nodes`

law/acyclic MUST IS Law
  HAS hook: admit
  HAS stratum: 2
  HAS verdicts: pass, demote, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/acyclic@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/acyclic@sha256:...`
  HAS rule: `a write that would close a cycle on an acyclic relation: deterministic sources reject; others demote`

law/normative-write MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS verdicts: pass, demote, reject, split
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/normative-write@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/normative-write@sha256:...`
  HAS rule: `class(c) = normative => author OWNS a scope containing scope(c), inherits_down, as_of the write`
  HAS split: `a write whose scope spans several owned scopes splits into one part per scope`
  HAS on-fail: `agents and pairs: demote(#suggested) and the review queue; others: reject`

law/delegation MUST IS Law             ; [D4]
  HAS hook: admit
  HAS stratum: 3
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/delegation@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/delegation@sha256:...`
  HAS rule: `a connector with acts-for P may write MUST OWNS only strictly below scopes P owns, only from a trusted ref, and never grants, policies, or further delegations`
  HAS why: `P's OWNS claim; law/existence makes it support, so the delegated claim retracts with it`

law/continuity-norms MUST IS Law       ; [D1]
  HAS hook: admit
  HAS stratum: 3
  HAS verdicts: pass, demote
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/continuity-norms@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/continuity-norms@sha256:...`
  HAS rule: `a norm copied by engine:continuity is admitted on B only if B is in a scope the original author OWNS; otherwise demote(#suggested)`
  HAS rule: `a carried pin is its source's act of retention, not a norm over B, and passes. engine:continuity carries it at its own modality only when the continuity claim is observed; otherwise it is a LIKELY lease at the product of the two confidences`

law/lineage MUST IS Law                ; [D5]
  HAS hook: admit
  HAS stratum: 4
  HAS verdicts: pass, cap
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/lineage@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/lineage@sha256:...`
  HAS reads: `lineage(anchor) memoized per revision`
  HAS rule: `a claim is observed only if its anchor's chain to the genesis claim is authority acts (backed by OWNS) plus deterministic transformations`
  HAS breaks-at: `agent writes, generative refreshes, pair edits, unless an authority vouched (ACCEPTS on a trusted-ref merge)`
  HAS on-fail: `cap(empirical). The capped write re-enters admit, where law/admits demotes it if the relation does not admit empirical`

law/review MUST IS Law                 ; [D9]
  HAS hook: admit
  HAS stratum: 5
  HAS verdicts: pass, hold
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/review@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/review@sha256:...`
  HAS reads: `policy: review-budget, review-band, evidence-partitions`
  HAS rule: `a review item beyond the accountable principal's daily review-budget for its scope is hold(ranked); never dropped`
  HAS rule: `a challenge reaches an authority only above review-band and with evidence-partitions independent partitions; otherwise hold(challenger)`

; ---- commit (frozen)
law/valid-time MUST IS Law             ; [D1]
  HAS hook: commit
  HAS part: visibility
  HAS stability: frozen
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/valid-time@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/valid-time@sha256:...`
  HAS rule: `asserted at A, retracted at B, visible at V iff V descends from A and not from B`
  HAS functional: `on a functional relation, a new value supersedes the old at the same revision`
  HAS mechanism: `revisions store generation numbers`

law/existence MUST IS Law              ; [D1][D4]
  HAS hook: commit
  HAS part: support
  HAS stability: frozen
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/existence@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/existence@sha256:...`
  HAS rule: `every claim naming X, as subject or object, is supported by X's existence claim`
  HAS rule: `a claim written under acts-for P is supported by the OWNS claim law/delegation named`
  HAS rule: `a live X PINS Y supports Y; retention is reachability from base facts, axioms, and live pin claims`  ; [README D14]
  HAS on-retract: `cascade hides supported claims at descendants; earlier revisions and as_of still show them`
  HAS records: `each commit records the fingerprints of the laws that admitted it`

; ---- replay (frozen)
law/replay MUST IS Law                 ; [D7]
  HAS hook: replay
  HAS part: replay
  HAS stability: frozen
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/replay@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/replay@sha256:...`
  HAS rule: `a revision produced by a non-deterministic source is recorded with the source's fingerprint and the input revision hashes`
  HAS replay: `reads recorded revisions and recorded verdicts; never re-runs a source or a law`
  HAS retention: `keep a revision while something depends on it; otherwise evict, keeping the hash and memo key`
  HAS law-artifacts: `a commit depends on the law fingerprints that admitted it, so those artifacts are never evicted; local overlays copy them with the scopes they pull`

; ---- resolve (the read path) [N12]
law/belief MUST IS Law
  HAS hook: resolve
  HAS part: rank
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/belief@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/belief@sha256:...`
  HAS reads: `policy: rank, confidence-floor, review-band`
  HAS rule: `rank a belief series' live claims by the read's policy (explicit precedence, calibration, confidence, recency); below confidence-floor is not a belief`

law/projection MUST IS Law
  HAS hook: resolve
  HAS part: projection
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-laws@1.0.0#law/projection@sha256:...`
  HAS conformance: `@taggart/kernel-conformance@1.0.0#law/projection@sha256:...`
  HAS rule: `apply view filters (branch, as_of), mark #contested where ranked claims conflict inside review-band, and hide #suggested unless asked`

; ---- upgrades [N10]
; A new pin on an upgradable law applies from a revision forward. An optional
; re-admission sweep runs the new pin over past writes and writes
; #suggested or retractions for ones that would now fail; it never rewrites
; history. A frozen law changes only by store migration.

; ---- policy
; Parameters the root laws read, tunable here without a new kernel. [D9][N10]
Policy MUST IS Type                    ; moved from dialect/core: root laws read it [N12]
policy/default-resolution MUST IS Policy
  HAS rank: `explicit-precedence, calibration(source, class, domain), confidence, recency`
  HAS confidence-floor: 30%
  HAS review-band: `30%..70%`
  HAS review-budget: 20                ; law/review: items per accountable principal, per scope, per day
  HAS evidence-partitions: 2           ; law/review: independent partitions a challenge needs
  HAS partition-merge-similarity: 95%  ; law/independence: contexts at or above this are one partition

; ---------------------------------------------------------------- 11. core (unpinned)
; No similarity law. Rule-facing similarity is kernel/cluster, a plug-in. [N9]
grammar/specifier MUST IS Law
  HAS stability: core
  HAS hook: register                   ; checked when a source or law is declared
  HAS ebnf: `
    impl    := "`" spec [ "#" export ] "@" alg ":" digest "`"
    spec    := pkg | git | file
    pkg     := [ "@" scope "/" ] name "@" exact-semver      ; ranges rejected
    git     := ("git+https://" | "git+ssh://" | "git+file://") host-path "#" commit-sha
    file    := "file://" relpath                             ; relative to store root
    export  := path                                          ; entry point inside the package [N10]
    alg     := "sha256" | "sha512" | npm-integrity
    ; the fingerprint is split at the LAST "@" alg ":"; it covers the whole package, not the export
  `
  HAS procedure: `resolve -> canonical pack -> hash -> compare. The canonical pack is a ustar archive of the artifact's regular files, sorted by path, mtime/uid/gid 0, mode 0644 or 0755 by the exec bit, .git excluded; a git commit is read from its objects, not a checkout. A law pin is the exception: it is the sha256 of the component bytes`
  HAS registry: `package specifiers resolve from store HAS registry:, else the runner's default; the root kernel's pins resolve before any store exists, from the runner's registry`
  HAS cache-key: fingerprint

law/root MUST IS Law
  HAS stability: core
  HAS hook: admit                      ; checked on the genesis claim
  HAS leaf: `{label, fingerprint, conformance, abi, supersedes, requires}, one per active law, sorted by label, as canonical JSON`
  HAS hash: `RFC 6962: leaf = sha256(0x00 || leaf), node = sha256(0x01 || left || right), split at the largest power of two below n`
  HAS record: `Laws {root, prev, leaves} at bootstrap and whenever the active set changes; prev links each to the one before`
  HAS rule: `the genesis claim carries @kernel-root:<root>; missing or different => reject, naming the leaves that differ`
  HAS on-replay: `every Laws record is recomputed and compared; a mismatch names the law: law root differs at law/X: fingerprint A -> B`

law/requires MUST IS Law
  HAS stability: core
  HAS hook: register                   ; at bootstrap, install and upgrade
  HAS rule: `L HAS requires: law/X passes sha256:S => law/X's pinned component passes suite S`
  HAS rule: `L HAS requires: law/X since sha256:F => law/X's fingerprint is F, or supersedes F through a chain of HAS supersedes`
  HAS rule: `L HAS requires: law/X version RANGE => law/X's pinned version satisfies the semver RANGE`
  HAS on-mismatch: `refuse the install or upgrade, naming the dependent law and the requirement; the old pin stays. At bootstrap the kernel does not boot`

law/fingerprint MUST IS Law
  HAS stability: core
  HAS hook: register
  HAS rule: `S EMITS R, or S IS Law with stability other than core => S HAS implementation: <specifier with @alg:digest>`
  HAS on-mismatch: `disable S; raise health violation; write nothing. For a law: proposals it matches are blocked (grammar/proposal), never admitted unchecked`
  HAS root-laws: `kernel@N's law pins resolve through the runner into its fingerprint cache before bootstrap; the engine reads only the cache, so a pin that is not vendored is not available`
  HAS exception: `file:// without digest => dry-run only`

; ---------------------------------------------------------------- 12. engine sources (built-in)
; Provenance is the runtime. Their kernel is the root kernel. [D6]
; These are the sources under which the core writes what laws produce:
; verdict claims, confrontation outcomes, continuity copies, settlement. [N10]
engine:confront MUST IS Rule
  HAS deterministic: true
  HAS anchor: derived
engine:typecheck MUST IS Rule
  HAS deterministic: true
  HAS anchor: derived
engine:continuity MUST IS Rule         ; copies claims across CONTINUES-AS [D1]
  HAS deterministic: true
  HAS anchor: derived
  HAS rule: `A CONTINUES-AS B @rev:R, A ?m ?r ?o => B ?m ?r ?o`   ; supported by both; confidence = product; class = max
  ; it also carries pins: `?s ?m PINS A => ?s ?m PINS B`, as a LIKELY lease when the link is empirical
  HAS excludes: `extractor claims; the extractor re-emits them, and closed-world absence retracts them on A`
engine:settlement MUST IS Rule         ; writes `session SETTLED scope @rev:head` [S8]
  HAS reads: `terms: SETTLED, Session`
  HAS deterministic: true
  HAS anchor: derived

; An approval that restores lineage for a merged revision. [D5]
ACCEPTS MUST IS Relation
  HAS gloss: "principal X approved revision Y into a trusted ref, and was authoritative for that merge"
  DOMAIN Principal
  RANGE Thing
  ADMITS MUST
  HAS scope: timeless
```

---

## kernel/cluster

Clustering is a capability, not a kernel feature [N9]. The root kernel knows nothing about similarity. This kernel is an ordinary plug-in: it declares its vocabulary, one extractor, its grants, and one law on the existing `admit` hook, and every guarantee D8 and D9 asked for falls out of mechanisms any plug-in can use. A store that does not install it has no rule-facing similarity; the vector index still nominates for queries (README 3.2).

**Status: built** as `crates/taggart-cluster-laws/kernel-cluster.tg`, with `law/cluster-writes` and its suite. It differs from the text below in three ways:

- `extractor:cluster` reads a source tree (the pack `:snapshot` records), not the index, and embeds each file with the bge-small-en-v1.5 model bundled in its artifact.
- Continuity is the engine's: `engine:continuity` writes `CONTINUES-AS` between a retracted cluster and a new one whose members overlap it by Jaccard 0.5 or more. So the extractor emits no `CONTINUES-AS`, and it holds no grant for one.
- The extractor has no `HAS input:`. The lineage condition is checked by `law/cluster-writes`.

```text
kernel/cluster MUST IS Kernel
  EXTENDS kernel@1                     ; unpinned: tracks the current head [N6]
  HAS version: 1
  ; Installing means the store owner accepts these grants (law/grant-kind) and law (law/install).

; ======================================================== types
; Minted by extractor:cluster and kept across rebuilds by Jaccard continuity
; (the extractor emits CONTINUES-AS). [D1][D8][N4]
Cluster MUST IS Type

; ======================================================== relations and attributes
; ADMITS empirical only, so no source can ever write these as observed or as a
; norm. [D8]
SIMILAR-TO MUST IS Relation
  HAS gloss: "X and Y are close under the embedding model, with score and model fingerprint"
  DOMAIN Thing
  RANGE Thing
  ADMITS empirical
  HAS scope: commit
  HAS property: symmetric
IN MUST IS Relation
  HAS gloss: "X is a member of cluster Y, on similarity evidence"
  DOMAIN Thing
  RANGE Cluster
  INVERSE CONTAINS
  ADMITS empirical
  HAS scope: commit
CONTAINS MUST IS Relation
  INVERSE IN
  DOMAIN Cluster
  RANGE Thing
cohesion MUST IS Attribute
  HAS gloss: "mean pairwise similarity of cluster X's members"
  DOMAIN Cluster
  RANGE Number
  ADMITS empirical
  HAS scope: commit

; ======================================================== sources
; An extractor, so it is closed-world for what it emits (D1): a rebuild that
; no longer emits a claim retracts it. The model is part of the fingerprint, so
; a model change is a new implementation, and its first rebuild retracts the
; old model's claims.
extractor:cluster MUST IS Extractor
  HAS implementation: `@rfsmart/taggart-extractor-cluster@1.0.0@sha256:...`
  HAS deterministic: true              ; reproducible from content and model, no generative producer [N4]
  HAS anchor: artifact
  HAS reads: index                     ; the Index engine port (README 10)
  HAS input: `revisions with lineage`  ; content without lineage stays query-only [D9]
  HAS model: `bge-small@1.5`
  HAS top-k: 10
  EMITS LIKELY SIMILAR-TO, LIKELY IN, LIKELY IS, LIKELY HAS cohesion, LIKELY CONTINUES-AS

; ======================================================== grants
; Empirical only. Every conclusion built on these is empirical at most by
; law/rank, with no similarity-specific law. [D8]
SIMILAR-TO MUST ASSERTED-BY extractor:cluster @modality:empirical
IN MUST ASSERTED-BY extractor:cluster @modality:empirical
IS MUST ASSERTED-BY extractor:cluster @modality:empirical          ; narrowed by law/cluster-writes
cohesion MUST ASSERTED-BY extractor:cluster @modality:empirical
CONTINUES-AS MUST ASSERTED-BY extractor:cluster @modality:empirical ; narrowed by law/cluster-writes

; ======================================================== laws
; The plug-in checks its own limits with a law on an existing hook. It only
; narrows, so it needs no override. [N9][N10]
law/cluster-writes MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@rfsmart/taggart-kernel-cluster@1.0.0#law/cluster-writes@sha256:...`
  HAS conformance: `@rfsmart/taggart-kernel-cluster@1.0.0#conformance/cluster-writes@sha256:...`
  HAS matches: `writes by extractor:cluster, or using SIMILAR-TO, IN, CONTAINS, cohesion`   ; if missing, only these are blocked
  HAS rule: `a write by extractor:cluster using IS has object Cluster`
  HAS rule: `a write by extractor:cluster using CONTINUES-AS has a Cluster on both ends`
  HAS rule: `SIMILAR-TO and IN claims name only revisions whose anchors have lineage to genesis`  ; [D9]
  HAS reads: `lineage(anchor) memoized per revision`
```

---

## kernel/generative

Generative derivation is a capability, not a kernel feature [N12]. Taggart runs no generative work [N13]: a rule head naming a recipe declares that a node derives from its inputs, reads report when that node is stale, and a consumer that wants it fresher writes a refresh, admitted against the recipe's contract. The root kernel keeps only what any non-deterministic write needs: no lineage (`law/lineage`), and recorded revisions are never re-run (`law/replay`). A store that does not install this kernel has no generative derived nodes.

**Status: built** as `crates/taggart-generative-laws/kernel-generative.tg`, with `grammar/signature`, `law/recipe-contract`, `law/freshness`, and `law/refresh`, each with a suite. `engine:generative` computes bases, freshness, reduction trees, levels, fan-out, and early cutoff. The shipped kernel differs from the text below:

- **A third mode.** `analyze` (`Module -> Findings`) reports what its inputs show as claims. Its recipe names a `Prompt`, a system prompt pinned by content hash (`prompt/taggart-claims`, which teaches the claim syntax). A refresh's findings are admitted under the producer's grants, anchored to the refresh revision, and are closed-world per output node.
- **The engine writes `REFRESHES`** for a producer's refresh, because claim text cannot name a rule-minted node such as `Summary[mod:x]`.
- **Levels.** There is no `LEVEL` relation. A recipe's level is `0 -> 1`, or for a fold `1 + highest member level`.
- **Reads.** `HAS reads:` lists `content`, `claims(R, ...)`, and attribute names. The part before a dot, as in `symbol.claims(USES)`, names an input role and is documentation only.
- **Not built:** currying.

```text
kernel/generative MUST IS Kernel
  EXTENDS kernel@1                     ; unpinned: tracks the current head [N6]
  HAS version: 1
  ; Installing means the store owner accepts its grants and laws (law/grant-kind, law/install).

; ======================================================== types
; A recipe is a node, not a source. It runs nowhere; the producer of each
; refresh is the source. [N13]
Recipe MUST IS Type
signature MUST IS Type
signature MUST EXTENDS Literal
FnMode MUST IS Type
integrate MUST IS FnMode              ; join: moves up the fidelity lattice
derive MUST IS FnMode                 ; meet: moves down
Freshness MUST IS Type
fresh MUST IS Freshness
stale MUST IS Freshness
missing MUST IS Freshness

Recipe MUST EXPECTS `spec required (content hash); output declared; signature conforms to grammar/signature`

; ======================================================== contract attributes (README 5.5)
; DOMAIN claims form a union, so these widen kernel attributes to recipes.
reads MUST DOMAIN Recipe               ; the input parts a refresh may read; they define the basis
; `output` and `pins` moved here from kernel@1: only recipe-backed rules use
; them, and no root law reads them (law/closure). [N12]
output MUST IS Attribute               ; the output type, and so its schema
  DOMAIN Rule, Recipe
  RANGE Type
pins MUST IS Attribute                 ; which of a derived node's inputs it keeps alive
  DOMAIN Rule
  RANGE Shape
spec MUST IS Attribute                 ; the instructions a producer follows
  DOMAIN Recipe
  RANGE Specifier
  HAS property: functional
mode MUST IS Attribute
  DOMAIN Recipe
  RANGE FnMode
signature MUST IS Attribute
  DOMAIN Recipe
  RANGE signature
input-cap MUST IS Attribute
  DOMAIN Recipe
  RANGE Quantity
level MUST IS Attribute
  DOMAIN Recipe
  RANGE Shape                          ; "in -> out"
fanout MUST IS Attribute
  DOMAIN Recipe
  RANGE Number
branching MUST IS Attribute
  DOMAIN Recipe
  RANGE Number
verify MUST IS Attribute
  DOMAIN Recipe
  RANGE Shape
cutoff MUST IS Attribute
  DOMAIN Recipe
  RANGE Shape
; A fold accumulator is either `references` (unread while building) or `bounded`
; (only the previous step's state). Anything else is rejected at registration. [D6]
accumulator-kind MUST IS Attribute
  DOMAIN Recipe
  RANGE Text
fidelity MUST IS Attribute             ; about the type, because DOMAIN is type [N1]
  DOMAIN Type
  RANGE Number
reconstructs MUST IS Attribute         ; the reconstruction check, performed by a consumer [N13]
  HAS gloss: "revision X of an integrate node lets each basis input be reconstructed, to degree V"
  DOMAIN Thing
  RANGE Number
  ADMITS empirical
  HAS scope: commit

; ======================================================== refresh
; A refresh writes a new revision of a derived node plus this claim. The basis
; is the input revision hashes the producer read. [N13]
REFRESHES MUST IS Relation
  HAS gloss: "producer X wrote revision @rev of derived node Y from basis @basis, following its recipe"
  DOMAIN Source
  RANGE Thing
  ADMITS empirical
  HAS key-context: basis
  HAS scope: commit
basis MUST IS ContextKey
  HAS gloss: "hash(recipe hash, the parts of each input revision the recipe reads)"
  HAS key-forming: true                ; REFRESHES only

REFRESHES MUST ASSERTED-BY Agent, Pair, Person @modality:empirical   ; a store may narrow this per output type
; A producer refreshes only under a grant naming it; see dialect/code. [N14]
reconstructs MUST ASSERTED-BY Agent, Pair, Person @modality:empirical

; ======================================================== laws
; grammar/signature binds a new part on the existing parse hook. A plug-in may
; add a part to a computing hook; it may not add a hook. [N10][N12]
grammar/signature MUST IS Law
  HAS hook: parse
  HAS part: signature
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-generative@1.0.0#grammar/signature@sha256:...`
  HAS conformance: `@taggart/kernel-generative@1.0.0#conformance/signature@sha256:...`
  HAS ebnf: `
    sig    := input [ "," input ] "->" TypeName
    input  := TypeName                                      ; declared type, not Literal
    ; forbidden: set<..>, list<..>, map<..>, arity > 2
    fold   := A "," M "->" A                                ; accumulator form
  `

law/recipe-contract MUST IS Law        ; [D6][D7]
  HAS hook: register
  HAS stratum: 3
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-generative@1.0.0#law/recipe-contract@sha256:...`
  HAS conformance: `@taggart/kernel-generative@1.0.0#conformance/recipe-contract@sha256:...`
  HAS matches: `declarations of recipes, and rules whose head names one`
  HAS rule: `mode=integrate => fidelity(out) >= join(fidelity(inputs)); mode=derive => <= meet`
  HAS rule: `a fold declares branching and accumulator-kind; accumulator-kind is references or bounded`
  HAS rule: `level = 1 + highest member level, including interior reduction-tree nodes. Adding members does not raise it`
  HAS rule: `curried(r, x) is a new recipe; hash = hash(recipe hash, rev-hash(x)); arity - 1`

law/freshness MUST IS Law              ; [N13]
  HAS hook: resolve
  HAS part: freshness
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-generative@1.0.0#law/freshness@sha256:...`
  HAS conformance: `@taggart/kernel-generative@1.0.0#conformance/freshness@sha256:...`
  HAS matches: `reads of nodes some rule derives by a recipe`
  HAS rule: `fresh iff the latest REFRESHES basis equals the basis from current settled input revisions; stale otherwise; missing if never refreshed`
  HAS contract: `a stale or missing node reports its recipe, mode, and exact basis (at most branching children for a fold node), within input-cap`
  HAS cutoff: `a refresh whose output hash is unchanged, or whose embedding moved less than the recipe's epsilon, leaves downstream nodes fresh`
  HAS verification-due: `a pinned integrate node whose latest revision has no reconstructs claim reports verification due`
  HAS event: `when a commit makes a node stale, the core raises "became stale" on react, with the node and its refresh contract` ; [N14]

law/refresh MUST IS Law                ; [N13]
  HAS hook: admit
  HAS stratum: 3
  HAS verdicts: pass, reject
  HAS stability: upgradable
  HAS implementation: `@taggart/kernel-generative@1.0.0#law/refresh@sha256:...`
  HAS conformance: `@taggart/kernel-generative@1.0.0#conformance/refresh@sha256:...`
  HAS matches: `writes using REFRESHES, and the revisions they introduce`
  HAS rule: `the basis equals the contract law/freshness reports at the write's base revision; otherwise reject`
  HAS cas: `if the node is already fresh at that basis, reject(already fresh at basis)`
  HAS rule: `the output fits the recipe's output type and schema`
  HAS rule: `the recipe's embedding check passes; a derive refresh must show a measurable gain`
  HAS reads: `policy: rate caps (D9)`
```

---

## dialect/core

```text
dialect/core MUST IS Dialect
  EXTENDS kernel@1                     ; unpinned: tracks the current head of kernel@1 [N6]
  HAS version: 1

; --------------------------------------------------------------- types
; OWNS, Scope, Principal, PART-OF, and ACCEPTS come from the root kernel, and
; so do Session, Policy, Finding, and the outcome relations, which root laws
; read. Group, Path, and SAME-AS live here: no root law reads them. [N12]
Group MUST IS Type
Group MUST EXTENDS Principal, Scope
Path MUST IS Type
Path MUST EXTENDS Scope
Person MUST IS Type
Person MUST EXTENDS Human              ; one chain: Person, Human, Source and Principal [S4]
Team MUST IS Type
Team MUST EXTENDS Group
Decision MUST IS Type
Action MUST IS Type
Domain MUST IS Type
Domain MUST EXTENDS Scope

; --------------------------------------------------------------- relations
; PART-OF is not redeclared here [N5].

SAME-AS MUST IS Relation               ; identity across sources; moved from the root kernel [D1][N12]
  HAS gloss: "X and Y name the same thing across sources; does not merge their ids"
  DOMAIN Thing
  RANGE Thing
  INVERSE SAME-AS
  ADMITS observed, empirical, MUST
  HAS property: symmetric
  HAS scope: commit

SUPERSEDES MUST IS Relation
  HAS gloss: "X replaces Y; Y remains readable"
  DOMAIN Thing
  RANGE Thing
  INVERSE SUPERSEDED-BY
  ADMITS observed, MUST, MAY           ; observed from integrate lineage; MUST for decisions
  HAS scope: timeless
  HAS property: acyclic, transitive
SUPERSEDED-BY MUST IS Relation
  INVERSE SUPERSEDES
  DOMAIN Thing
  RANGE Thing

; CONTRADICTS is the root kernel's disagreement outcome. Here it also relates
; content: the content of X asserts the opposite of the content of Y. DOMAIN
; and RANGE claims form a union, so this widens it without a kernel change. [S5]
CONTRADICTS MUST DOMAIN Thing
CONTRADICTS MUST RANGE Thing

DEFINES MUST IS Relation
  HAS gloss: "X is where Y is introduced (file defines symbol, ADR defines convention)"
  DOMAIN Thing
  RANGE Thing
  INVERSE DEFINED-IN
  ADMITS observed, empirical
  HAS scope: commit
DEFINED-IN MUST IS Relation
  INVERSE DEFINES
  DOMAIN Thing
  RANGE Thing

; SATISFIES, VIOLATES, ABOUT, CHALLENGES, and SETTLED are root-kernel
; relations; their inverses and read-side checks live here. [N12]
SATISFIES MUST INVERSE SATISFIED-BY
SATISFIES MUST EXPECTS `object is a live normative claim`
SATISFIED-BY MUST IS Relation
  INVERSE SATISFIES
  DOMAIN Claim
  RANGE Thing
VIOLATES MUST INVERSE VIOLATED-BY
VIOLATES MUST EXPECTS `object is a live normative claim`
VIOLATED-BY MUST IS Relation
  INVERSE VIOLATES
  DOMAIN Claim
  RANGE Thing

; OWNS is a root-kernel relation. Not redeclared here. [D4]

ABOUT MUST INVERSE SUBJECT-OF
ABOUT MUST DOMAIN Decision, Thing
ABOUT MUST RANGE Thing, Claim
SUBJECT-OF MUST IS Relation
  INVERSE ABOUT
  DOMAIN Thing, Claim
  RANGE Thing

DECIDES MUST IS Relation
  HAS gloss: "decision D establishes norm $N, or rules between contested claims"
  DOMAIN Decision
  RANGE Claim
  ADMITS MUST
OVERRULES MUST IS Relation
  HAS gloss: "decision D marks claim $C overruled. Overruling is not retraction; $C still exists and ranks below D"
  DOMAIN Decision
  RANGE Claim
  ADMITS MUST

; --------------------------------------------------------------- core grants
; Engine rules need no ASSERTED-BY: registering them in the root kernel is the
; grant (law/rule-authority). Cluster facts come from kernel/cluster, if installed.
ABOUT MUST ASSERTED-BY Agent, Pair, Person @modality:empirical
DECIDES MUST ASSERTED-BY Person, Group @modality:MUST
OVERRULES MUST ASSERTED-BY Person, Group @modality:MUST

; --------------------------------------------------------------- core shape expectations
Relation MUST EXPECTS `has gloss`
Relation MUST EXPECTS `INVERSE declared on both sides`
Relation MUST EXPECTS `every DOMAIN or RANGE object is a type`
Relation MUST EXPECTS `ADMITS closed under IMPLIES`
Relation MUST EXPECTS `transitive => RANGE extends some DOMAIN type`
Relation MUST EXPECTS `ASSERTED-BY @modality:m => ADMITS m`
Rule MUST EXPECTS `rule-text parses (grammar/rule); passes register (law/type-check-declare, law/chain)`

; --------------------------------------------------------------- core actions
; policy/default-resolution is in the root kernel: root laws read it. [N10]
act/record-finding MUST IS Action
  HAS params: `target: Thing, text: text, evidence: text`
  HAS precondition: `principal IS Agent | Pair | Person`
  HAS writes: `Finding(?principal, ?target) LIKELY IS Finding; Finding(?principal, ?target) LIKELY ABOUT ?target`
  HAS max-class: class/empirical
act/propose-relation MUST IS Action
  HAS writes: `?r IS Relation #suggested`
  HAS routes-to: `OWNS store`
```

---

## dialect/code@1

```text
dialect/code@1 MUST IS Dialect
  EXTENDS dialect/core                 ; unpinned: tracks the current head [N6]
  EXTENDS kernel/cluster               ; opt-in capability, needed by rule/domain-identification [N9]
  EXTENDS kernel/generative            ; opt-in capability, needed by recipe/consumer-group and recipe/domain [N12]
  HAS version: 1

; ======================================================== node types
; Artifact ids are locator plus birth revision, and they never collide [D1]:
;   sym:services/checkout/src/checkout.ts#Checkout~<birth-rev>
; Writers use the bare locator. It resolves to the incarnation live at the
; view's revision. Editorial names (svc:, cap:, group:) are chosen, and
; renamed with ALIAS, which does not merge ids.
Symbol MUST IS Type
  HAS extraction: deterministic
  HAS fidelity: 0                      ; rank in the fidelity lattice [M15]
Class MUST IS Type
Class MUST EXTENDS Symbol
Interface MUST IS Type
Interface MUST EXTENDS Symbol
Contract MUST IS Type
Interface MUST EXTENDS Contract             ; multiple supertypes [G7]
File MUST IS Type
File MUST EXTENDS Scope
  HAS chunking: `tree-sitter:top-level-decls`
  HAS embedding-model: `bge-small@1.5`
  HAS similarity-band: `0.80..0.92 => #suggested`
  HAS fidelity: 0
Pattern MUST IS Type
  HAS fidelity: 0
Module MUST IS Type
Module MUST EXTENDS Scope
Service MUST IS Type
Service MUST EXTENDS Scope
Capability MUST IS Type
Test MUST IS Type
Test MUST EXTENDS Symbol
Convention MUST IS Type
Convention MUST EXTENDS Decision            ; normative content
Finding MUST IS Type
  HAS fidelity: 0
ConsumerGroup MUST IS Type
  HAS fidelity: 1
  ; shared accumulator, written ConsumerGroup[?p], keyed by the pattern [D6]
Domain MUST HAS fidelity: 2            ; Domain is declared in dialect/core [N1]
PaymentAdapter MUST IS Type
PaymentAdapter MUST EXTENDS Class
; inherited norm, not a rule conclusion [D6][N2]
PaymentAdapter MUST IMPLEMENTS iface:IdempotentClient

; ======================================================== relations
IMPLEMENTS MUST IS Relation
  HAS gloss: "X fulfils the contract defined by interface Y"
  DOMAIN Class, Module
  RANGE Interface, Contract
  INVERSE IMPLEMENTED-BY
  ADMITS observed, MUST, MAY           ; MAY added [I5]
  HAS scope: commit
IMPLEMENTED-BY MUST IS Relation
  INVERSE IMPLEMENTS
  DOMAIN Interface, Contract
  RANGE Class, Module

REQUIRES MUST IS Relation
  HAS gloss: "X cannot function without Y being available"
  DOMAIN Module, Service, Symbol, Capability
  RANGE Capability, Module, Service
  INVERSE REQUIRED-BY
  ADMITS observed, empirical, MUST, MAY, MUST-NOT
  HAS scope: commit
  HAS property: transitive             ; Capability is in the domain, so a capability can REQUIRE another [N7]
REQUIRED-BY MUST IS Relation
  INVERSE REQUIRES
  DOMAIN Capability, Module, Service
  RANGE Module, Service, Symbol, Capability

PROVIDES MUST IS Relation
  HAS gloss: "X offers capability Y to other components"
  DOMAIN Module, Service
  RANGE Capability
  INVERSE PROVIDED-BY
  ADMITS observed, empirical
  HAS scope: commit
PROVIDED-BY MUST IS Relation
  INVERSE PROVIDES
  DOMAIN Capability
  RANGE Module, Service

DEPENDS-ON MUST IS Relation                 ; its own relation, not ALIAS REQUIRES [I3]
  HAS gloss: "X's requirements are satisfied by Y (derived via capabilities)"
  DOMAIN Module, Service, Symbol
  RANGE Module, Service
  INVERSE DEPENDED-ON-BY
  ADMITS observed, empirical, MUST-NOT, MAY
  HAS scope: commit
  HAS property: transitive
DEPENDED-ON-BY MUST IS Relation
  INVERSE DEPENDS-ON
  DOMAIN Module, Service
  RANGE Module, Service, Symbol

CALLS MUST IS Relation                      ; used but undeclared in the doc [I8]
  HAS gloss: "X invokes Y at runtime or in code"
  DOMAIN Symbol, Service
  RANGE Symbol, Service
  INVERSE CALLED-BY
  ADMITS observed, empirical, MAY, MUST-NOT
  HAS scope: commit
CALLED-BY MUST IS Relation
  INVERSE CALLS
  DOMAIN Symbol, Service
  RANGE Symbol, Service

IMPORTS MUST IS Relation
  HAS gloss: "file or module X statically imports Y"
  DOMAIN File, Module
  RANGE File, Module
  INVERSE IMPORTED-BY
  ADMITS observed, MUST-NOT, MAY
  HAS scope: commit
IMPORTED-BY MUST IS Relation
  INVERSE IMPORTS
  DOMAIN File, Module
  RANGE File, Module

USES MUST IS Relation
  HAS gloss: "X applies pattern/library/convention Y"
  DOMAIN Symbol, Module, Service
  RANGE Pattern, Module, Convention
  INVERSE USED-BY
  ADMITS observed, empirical, MUST, MAY, SHOULD, SHOULD-NOT, MUST-NOT
  HAS scope: commit
USED-BY MUST IS Relation
  INVERSE USES
  DOMAIN Pattern, Module, Convention
  RANGE Symbol, Module, Service

INVESTIGATES MUST IS Relation               ; empirical when the evidence is LIKELY [N8]
  HAS gloss: "person/team X looks into Y"
  DOMAIN Person, Group
  RANGE Thing
  INVERSE INVESTIGATED-BY
  ADMITS observed, empirical, SHOULD, MUST, MAY
  HAS scope: timeless
INVESTIGATED-BY MUST IS Relation
  INVERSE INVESTIGATES
  DOMAIN Thing
  RANGE Person, Group

flaky MUST IS Attribute
  HAS gloss: "X fails intermittently under condition V"
  DOMAIN Test, Symbol
  RANGE Text
  ADMITS empirical
  HAS scope: commit

NEEDS MUST ALIAS REQUIRES                   ; kept for continuity; gloss mapping already covers phrasing [S1]

; ======================================================== sources
extractor:lsp MUST IS Extractor
  HAS implementation: `git+https://github.com/rfsmart/taggart-lsp-extractor.git#4f1e2c9@sha256:9f2c...`
  HAS deterministic: true
  HAS anchor: artifact
  HAS input: `File where lang = typescript`    ; doc writes `File #lang:typescript` [I16]
  EMITS IS, IMPLEMENTS, CALLS, IMPORTS, DEFINES

extractor:openapi MUST IS Extractor
  HAS implementation: `@rfsmart/taggart-extractor-openapi@1.2.0@sha256:ab12...`
  HAS deterministic: true
  HAS anchor: artifact
  HAS input: `File where glob = **/openapi.yaml`
  EMITS PROVIDES

connector:datadog-traces MUST IS Connector
  HAS implementation: `@rfsmart/taggart-connector-datadog@0.4.0@sha256:c3d9...`
  HAS deterministic: true
  HAS anchor: runtime
  EMITS LIKELY CALLS, LIKELY REQUIRES          ; runtime evidence is empirical [D2]

connector:codeowners MUST IS Connector
  HAS implementation: `@rfsmart/taggart-connector-codeowners@0.1.0@sha256:77aa...`
  HAS deterministic: true
  HAS anchor: artifact
  HAS acts-for: group:architecture             ; bounded delegation [D4]
  EMITS MUST OWNS

connector:git MUST IS Connector
  HAS implementation: `@rfsmart/taggart-connector-git@0.1.0@sha256:...`
  HAS deterministic: true
  HAS anchor: artifact
  ; revisions ingested from a trusted ref inherit lineage [D5]

connector:review MUST IS Connector
  HAS implementation: `@rfsmart/taggart-connector-review@0.1.0@sha256:...`
  HAS deterministic: true
  HAS anchor: artifact
  HAS acts-for: group:architecture
  EMITS MUST ACCEPTS                       ; only when the approver was authoritative for the merge [D5]

agent:cursor MUST IS Agent
  HAS model: `claude-opus`
person:alice MUST IS Person
pair:alice+cursor MUST IS Pair
  HAS principal: person:alice
  HAS actor: agent:cursor
  ; mode is provenance on each claim, not a property of the pair [D5]

; ======================================================== grants (authority: OWNS store)
; Rules are not granted here. Registering a rule is its grant (law/rule-authority). [D6]
IS MUST ASSERTED-BY extractor:lsp @modality:observed
IMPLEMENTS MUST ASSERTED-BY extractor:lsp @modality:observed
CALLS MUST ASSERTED-BY extractor:lsp @modality:observed
IMPORTS MUST ASSERTED-BY extractor:lsp @modality:observed
DEFINES MUST ASSERTED-BY extractor:lsp @modality:observed
PROVIDES MUST ASSERTED-BY extractor:openapi @modality:observed
CALLS MUST ASSERTED-BY connector:datadog-traces @modality:empirical
REQUIRES MUST ASSERTED-BY connector:datadog-traces @modality:empirical
REQUIRES MUST ASSERTED-BY Pair, Agent @modality:empirical
flaky MUST ASSERTED-BY Pair, Agent, connector:datadog-traces @modality:empirical
OWNS MUST ASSERTED-BY connector:codeowners @modality:MUST
OWNS MUST ASSERTED-BY Person, Group @modality:MUST
ACCEPTS MUST ASSERTED-BY connector:review @modality:MUST
; REJECTED at register by law/grant-admissibility (anchor: runtime):
;   CALLS MUST ASSERTED-BY connector:datadog-traces @modality:observed
; REJECTED by law/delegation (a connector may not grant OWNS on store or a kernel):
;   store MUST OWNS ... written by connector:codeowners

; ======================================================== producers
; Optional. A store that wants unattended summaries installs a producer; the
; engine and the rules never generate. Its inference and credentials are its own. [N14]
; producer:summarizer MUST IS Producer
;   HAS implementation: `@acme/taggart-summarizer@1.2.0@sha256:...`
;   HAS config: `blob:sha256:...`
;   HAS hook: react
;   HAS matches: `became stale: recipe/consumer-group, recipe/domain`
; REFRESHES MUST ASSERTED-BY producer:summarizer @modality:empirical

; ======================================================== recipes
; Taggart never runs these. Reads report staleness and a refresh contract;
; a consumer that refreshes follows the spec and names its basis. [N13]
recipe/consumer-group MUST IS Recipe
  HAS spec: `blob:sha256:...`
  HAS output: ConsumerGroup
  HAS mode: integrate
  HAS signature: `ConsumerGroup, Symbol -> ConsumerGroup`
  HAS accumulator-kind: bounded         ; previous summary plus the new member; never re-reads members [D6]
  HAS branching: 2
  HAS reads: `group.summary, symbol.signature, symbol.claims(USES)`
  HAS input-cap: 2k tokens
  HAS level: `1 + highest member level`
  HAS fanout: 3
  HAS verify: `embedding`               ; gates admission; creates no belief [D8]
  HAS cutoff: `output-hash, embedding-epsilon 0.02`

recipe/domain MUST IS Recipe
  HAS spec: `blob:sha256:...`
  HAS output: Domain
  HAS mode: integrate
  HAS signature: `Domain, ConsumerGroup -> Domain`
  HAS accumulator-kind: bounded
  HAS branching: 2
  HAS reads: `domain.summary, group.summary`
  HAS input-cap: 2k tokens
  HAS level: `1 + highest member level`
  HAS fanout: 1
  HAS verify: `embedding, reconstruction-on-pin`   ; reconstruction is advertised as due, done by a consumer
  ; refreshed revisions are kept while something depends on them, and replay never re-runs anything [D7]

; ======================================================== rules
; A bare premise matches observed only. LIKELY matches empirical only.
; ?m ranges over observed and empirical. UNLESS is stratified. [D2][D6]
; Registering a rule here is its grant. Provenance of what it spawns is this kernel's author.

rule/capability-deps MUST IS Rule
  HAS rule: `?a ?m REQUIRES ?c, ?c IS Capability, ?b ?n PROVIDES ?c => ?a max(?m, ?n) DEPENDS-ON ?b`
  HAS confidence: 95%

rule/unprovided-requirement MUST IS Rule
  HAS rule: `?a REQUIRES ?c, ?c IS Capability, UNLESS ?b PROVIDES ?c => Finding(?a, ?c) IS Finding`
  ; UNLESS over PROVIDES is closed-world (extractor), so the finding can be observed [D6]

rule/hidden-dependency MUST IS Rule
  HAS rule: `?a LIKELY REQUIRES ?b, UNLESS ?a REQUIRES ?b => Finding(?a, ?b) LIKELY IS Finding, Finding(?a, ?b) LIKELY ABOUT $(?a LIKELY REQUIRES ?b)`
  HAS output: Finding

rule/flaky-owner MUST IS Rule
  HAS rule: `?t LIKELY HAS flaky: ?why, ?t PART-OF ?p, ?g MUST OWNS ?p => ?g LIKELY INVESTIGATES ?t`
  ; OWNS selects ?g. The head's LIKELY is the epistemic rank. [N8]

rule/pattern-consumers MUST IS Rule
  HAS rule: `?s ?m USES ?p, ?p IS Pattern, ?s IS Symbol => integrate(recipe/consumer-group, ConsumerGroup[?p], ?s)`
  HAS output: ConsumerGroup

; Cluster, IN, and cohesion come from kernel/cluster [N9]
rule/domain-identification MUST IS Rule
  HAS rule: `?k LIKELY IS Cluster, ?g LIKELY IN ?k, ?k LIKELY HAS cohesion: ?c, ?c > 0.7 => integrate(recipe/domain, Domain[?k], ?g)`
  HAS output: Domain
  HAS pins: inputs
  ; [N4] Empirical because the cluster is rebuilt from content and model, not observed and not generated.

; Quantified norms are claims, not rules [D6]. See authority below.
; rule/adapter-idempotent and rule/layering are dropped.

; ======================================================== authority
group:payments-leads MUST IS Team
group:platform-leads MUST IS Team
group:architecture MUST IS Team

; Genesis: the system principal writes this at store creation. It is not
; authorized by an OWNS claim. Afterwards only OWNS store can change it. [D4]
group:architecture MUST OWNS store @src:system:principal

group:payments-leads MUST OWNS path:services/payments/**
group:payments-leads MUST OWNS domain:Payments
group:platform-leads MUST OWNS path:libs/shared/**
repo:checkout MUST HAS trusted-ref: main

; Inherited norms. The layering norm inherits on both ends [D6][N2].
path:web/** MUST-NOT REQUIRES path:db/**

authority/escalation MUST IS Policy
  HAS chain: `scope-owner, parent-scope-owner, group:architecture`
  HAS peer-conflict: lowest-common-scope
  HAS unresolved-for: 5d
  HAS blast-radius: 50

store MUST HAS kernel: kernel@1
store MUST HAS dialect: dialect/code@1
store MUST HAS registry: `https://npm.rfsmart.internal/`
store MUST HAS max-level: 3

; ======================================================== example data, verdicts, settlement
$no-ledger-calls: svc:checkout MUST-NOT CALLS svc:ledger
decision:adr-0042 MUST IS Decision
decision:adr-0042 MUST DECIDES $no-ledger-calls
svc:checkout CALLS svc:ledger @sha:ab12cd @src:rev:9e1f:L40-L41
svc:checkout LIKELY CALLS svc:ledger @src:trace:7a0c @ 90%
svc:checkout VIOLATES $no-ledger-calls @sha:ab12cd          ; engine:confront, observed if the CALLS anchor has lineage
person:alice MUST ACCEPTS rev:ab12cd                        ; restores lineage; alice owned the trusted ref at merge time
session:7f3a SETTLED path:services/payments/** @rev:ab12cd  ; engine:settlement, runtime provenance
```

---

## Review log

Each first-draft item is marked **resolved** (with the decision), **kept** (still open), or **dropped**. New findings from this normalization are N1-N8.

### Missing

- **M1. Claim keys.** Resolved by D1 and D2. `law/claim-key`: each modality is its own key. Polarity, confidence, `@sha`, provenance, and tags are excluded. Grants keep `@modality` in the key.
- **M2. Empirical spelling.** Resolved by D2. Spelled `LIKELY`. Connectors `EMITS LIKELY CALLS`.
- **M3. Claim references.** Resolved by D3. `$label`, `$(S VERB O)`, `$sha256:`, optional `@rev:`. Verdicts, decisions, and challenges take `Claim`.
- **M4. Declarations as normative.** Resolved by D2. Declarations are written `MUST`. A bare verb is observed everywhere.
- **M5. Subtyping.** Resolved. `EXTENDS` is subtyping. A value fits a position if its type extends at least one type in the union (D6).
- **M6. Attribute declarations.** Resolved in form: attributes are declared, and `implementation` is functional. Per-type derivation-policy attributes are still thin (see M15).
- **M7. Node identity.** Resolved by D1. Locator plus birth revision. Ids never collide. `CONTINUES-AS` copies claims. `ALIAS` renames vocabulary and editorial names only.
- **M8. Context semantics.** Resolved by D1 and D3. `@sha` is ancestry-based valid time and is not part of the key. `@branch` is a view filter. `@rev` pins a reference or records provenance. `@kernel` records which kernel a claim belongs to (N3).
- **M9. Accumulator and per-rule node keys.** Resolved by D6. `Finding(?a, ?b)` is per rule, keyed by the rule label. `Type[?k]` is a shared accumulator.
- **M10. Rule language.** Resolved by D2 and D6. Modality variables, stratified `UNLESS`, union typing, `rule_conf` defaulting to 100%, and registering a rule is its grant.
- **M11. Quantified norms.** Resolved by D6. Written on a type or a scope and inherited. `rule/adapter-idempotent` and `rule/layering` are dropped. See N2.
- **M12. Deontic details.** Resolved by README D14. `IMPLIES`, `CONFLICTS-WITH`, and read-time `EQUIVALENT-TO` are in the root kernel. Norms carry no confidence: 100% or retracted at 0%. Strength is the modality, priority is the more specific `OWNS` scope, and doubt is a challenge.
- **M13. Epistemic class of norms.** Resolved by N8. Normative modalities stay epistemic 0. A head that needs a higher rank is written `LIKELY`, not `SHOULD`.
- **M14. `inherits_down`.** Resolved by D6, N2, and README D14: positive norms on the subject, negative norms on both ends. `x/**` names the subtree scope of `x/` (final segment only), and inheritance walks `PART-OF`. Importers expand other globs.
- **M15. Missing types.** Resolved in part. `Action`, `Policy`, `Decision`, `Principal`, `Group`, and `Path` are declared. `store MUST HAS kernel:` records the target. Fidelity ranks stay integers, a total order with max as join and min as meet (README D14).
- **M16. Undeclared relations.** Resolved. `CALLS`, `IMPORTS`, `USES`, `IN`, `SETTLED`, `INVESTIGATES`, `DECIDES`, `OVERRULES`, `CHALLENGES`, `ABOUT`, and `ACCEPTS` are declared.
- **M17. `NOT` and modalities.** Resolved by D2. `NOT` is a polarity flag on the same key. `MAY` and `MUST-NOT` are different keys. `EQUIVALENT-TO` is read-time only.

### Superfluous

- **S1.** Kept as two relations with a narrower `RENAMED-TO` (vocabulary only). `NEEDS ALIAS REQUIRES` is kept because the README still has it.
- **S2.** Kept both. The shape check is "every EMITS has a matching grant".
- **S3.** Resolved. Recipe declarations (formerly function registrations) no longer repeat `deterministic` and `anchor`. Level is `1 + highest member level` (D6).
- **S4.** Resolved by D4. No `Authority` kind and no `authority:meta`. `Person EXTENDS Human`. Pair mode is provenance on each claim.
- **S5.** Kept. `PART-OF` moved to the root kernel (N5) and still overlaps the structural chunk edge. `SUPERSEDES` stays a content relation. `CONTRADICTS` became the root kernel's disagreement outcome (law/confront, law/independence), and dialect/core widens its DOMAIN and RANGE to content.
- **S6.** Resolved. `IS`, `HAS`, and `ALIAS` are root-kernel relations. Core does not redeclare them.
- **S7.** Resolved. Rules name `recipe/consumer-group` with no `@1`. The content hash is on `HAS spec:` (N13).
- **S8.** Dropped as a recommendation. `SETTLED` stays a claim so settlement is queryable. `engine:settlement` writes it.
- **S9.** Kept. See N4. `IS` is also existence for artifact nodes (D1), so it is not only a duplicate of an intrinsic type.

### Under-defined (guesses)

- **G1.** Dropped. No default modality. Declarations use `MUST` (D2).
- **G2.** Dropped. Empirical is `LIKELY`, not `SEEN` (D2).
- **G3.** Dropped. Bare premises match observed only. Rules use `?m` (D2, D6).
- **G4.** Resolved, except modality is not normalized. The rest of the key formula stands (D1, D2).
- **G5.** Dropped. `MUST-NOT` is not stored as `NOT MAY` (D2).
- **G6.** Resolved. An indented line inherits the subject and the modality (D2).
- **G7.** Kept. `EXTENDS` is still also subtyping.
- **G8.** Kept. `HAS` is still sugar.
- **G9.** Kept. Grants may name a source kind (`Pair`, `Agent`).
- **G10.** Kept. `HAS scope:` is only the valid-time axis.
- **G11.** Kept. `transitive` does not apply to norms. Layering is an inherited `MUST-NOT`, not a transitive relation.
- Other first-draft guesses: `anchor: derived` is now D5. Epistemic 0 for norms is kept and bites (N8). Fold levels are D6, not "fold steps do not increment". `acc(Type, key:)` is replaced by `Type[?k]`. `acts-for` is D4. Pair mode is per claim.

### Inconsistencies in the design doc

- **I1.** Resolved by D2. Authority examples in this draft use `MUST OWNS`.
- **I2.** Resolved by D4. `OWNS` is in the root kernel. `Group` and `Path` are too. `store` is a `Scope`.
- **I3.** Resolved by D6. `DEPENDS-ON` is its own relation. Transitive `REQUIRES` is not declared (N7).
- **I4.** Resolved in this draft. Inverses are declared on both sides.
- **I5.** Kept as a shape check. `ADMITS` must be closed under `IMPLIES`. `IMPLEMENTS` admits `MAY` because it admits `MUST`.
- **I6.** Resolved by D5. Rules have `anchor: derived`, and observed conclusions also need lineage.
- **I7.** Resolved by D4. `connector:codeowners` writes `MUST OWNS` only under bounded delegation.
- **I8.** Resolved. `CALLS` and `IMPORTS` are declared. Datadog emits `LIKELY CALLS` and `LIKELY REQUIRES`.
- **I9.** Resolved. Grants name `Pair` and `Agent`, which are source kinds.
- **I10.** Resolved by D6. A fold's level is one more than its highest member, not one more than its accumulator input.
- **I11.** Resolved by D6 and D8. `?s` must fit every position, so it is a `Symbol`. The cluster rule binds `?k` with `LIKELY IN`. Cohesion is an empirical attribute.
- **I12.** Resolved by D3. A verdict's object is a claim reference, not a dialect node.
- **I13.** Resolved by README D14. A retention pin is a `PINS` claim (`MUST PINS` for humans, `LIKELY PINS` for agents), and `law/existence` derives its support edge. "Revision pin" names `@rev:`.
- **I14.** Kept. Modalities and classes still share the words observed and empirical. Spellings differ (`class/observed`, modality `observed`).
- **I15.** Resolved by D1 and `law/confront`. A static absence does not refute a runtime claim. Hidden dependencies are findings.
- **I16.** Resolved in examples. Source spans use `:L3-L7`, not `#`. Extractor input uses `where lang =`, not `#lang`.
- **I17.** Resolved by M5. `Class EXTENDS Symbol`, so an LSP symbol that is a class fits `IMPLEMENTS`.

### New findings

- **N1. A type as subject.** Resolved. The verb decides. `?s VERB ?t` must fit the position's domain or range, including subtypes. Domain includes `Type` means the claim is about the type (`fidelity` is now `DOMAIN Type`). Otherwise a type as subject is a norm for instances.
- **N2. Norms on both ends.** Resolved. A positive norm inherits on the subject only. A negative norm inherits on both ends.
- **N3. Which kernel a claim belongs to.** Resolved. `@kernel` is part of the key. The same assertion in two kernels is two belief series, and the canonical id includes the kernel.
- **N4. Cluster existence.** Resolved. `?k LIKELY IS Cluster`, because a cluster is rebuilt from content and model, with no observation and no generative producer. The `Cluster` type is declared in `kernel/cluster` (N9).
- **N5. `PART-OF` moved.** Resolved. It stays in the root kernel, because `OWNS` inherits down it. README section 4.5 no longer lists it under core.
- **N6. `EXTENDS` between kernels.** Resolved. It is not pinned. `EXTENDS kernel@1` means the current head. Claim references across kernels stay pinned.
- **N7. Transitive `REQUIRES`.** Resolved. `Capability` is added to the domain, so a capability can `REQUIRE` another, and `transitive` stays.
- **N8. Normative heads and epistemic rank.** Resolved. The head's modality is the rank. `rule/flaky-owner` concludes `LIKELY INVESTIGATES`. `MUST OWNS` only selects who. A `SHOULD` head stays illegal on a `LIKELY` premise. `INVESTIGATES` now admits empirical, so the head type-checks.
- **N9. Clustering is a plug-in.** Resolved. `law/similarity`, `engine:cluster`, and `IN` left the root kernel. `kernel/cluster` declares `Cluster`, `SIMILAR-TO`, `IN`/`CONTAINS`, `cohesion`, and `extractor:cluster`, and `dialect/code@1` extends it. Each old law clause maps to a general mechanism: "empirical, fixed" is `ADMITS empirical` plus empirical-only grants; "at most empirical downstream" is `law/rank`; "closed-world, a model change retracts" is extractor semantics plus the model in the fingerprint; "rule-facing only with lineage", and the limits on `IS` and `CONTINUES-AS`, are `law/cluster-writes`, a law the plug-in ships on the `admit` hook (N10).
- **N10. Laws were prose.** Resolved by README D11. Every law is pinned (`HAS implementation:`, `HAS conformance:`) and bound to a hook declared in section 9. The unpinned core is `grammar/specifier`, `law/fingerprint`, and `grammar/verdict`. Laws split where they had a declaration half and a write half (`law/type-check-declare` and `law/type-check`, `law/chain` and `law/rank`). `law/continuity`'s copy step is now `engine:continuity`'s rule, and its norms clause is `law/continuity-norms`. `law/fold` is folded into the recipe contract law (now `law/recipe-contract`, N13). New laws make previously implicit checks explicit: `law/install`, `law/admits`, `law/acyclic`, `law/expects`. Policy numbers moved to `policy/default-resolution`. The confront table is split across `law/confront` and `law/independence`, keyed by relation so plug-ins can add cells.
- **N11. What happens when a law can't run.** Resolved by README D11. Every write is a durable proposal in the log before admission (`grammar/proposal`). A missing law produces no verdict: the proposals its `matches` covers are `blocked`, and a queue job re-resolves the exact fingerprint from any source. On release they are re-admitted in full at head, in intake order, with per-key ordering kept. Law artifacts are stored at install and retained by dependency, and root laws ship in the bundle, so a block needs blob loss or a new overlay. Review holds stay a separate verdict (`hold`, from `law/review`).
- **N12. Kernel contents, the read path, and hosting.** Resolved by README D11 and D12.
  - A term is in `kernel@1` if and only if the core or a root law reads it, checked by `law/closure`.
  - Moved out on that basis: `Group`, `Path`, and `SAME-AS` go to `dialect/core`. The generative contract (the modes, the contract attributes, `fidelity`, `grammar/signature`, and the contract law) becomes `kernel/generative`, which `dialect/code@1` extends. N13 then replaced its `Function` source with `Recipe`.
  - `law/replay` is generic: it covers any non-deterministic source. `grammar/rule` has a generic call form in heads.
  - The read path is a `resolve` hook, with `law/belief` computing the rank part and `law/projection` the projection part.
  - The rule-firing hook is renamed `fire`, so it no longer collides with the `derive` function mode.
  - Laws run as WebAssembly components under `grammar/host`. A deterministic failure on an input rejects that write.
- **N13. Taggart ran generative work.** Resolved by README D13. `kernel/generative` no longer declares a `Function` source with an implementation, cost, budget cap, or evaluation mode.
  - A `Recipe` is a node with a content-hashed `spec` and an `output` type. It runs nowhere. A rule head naming one declares a derivation dependency.
  - `law/freshness` (on `resolve`) reports `fresh`, `stale`, or `missing`, and for a stale node the recipe, mode, and exact basis to read. It also reports reconstruction as verification due on pinned `integrate` nodes.
  - A refresh is a revision plus a `REFRESHES` claim keyed by `basis`. `law/refresh` (on `admit`) checks the basis against the contract, rejects a second refresh at the same basis as already fresh, and checks the schema and the embedding. Any granted agent, pair, or person may refresh. The producer is provenance.
  - A consumer that performs the reconstruction check writes it as an empirical `reconstructs` claim.
  - `law/function-contract` is now `law/recipe-contract`, and `fn/consumer-group` and `fn/domain` are `recipe/consumer-group` and `recipe/domain`.

- **N14. Plug-in code could not generate.** Resolved by README D13. `kernel@1` adds a `Producer` source kind, an `effect` hook kind, and the `react` hook after `commit`. A producer is pinned and launched out of process like an extractor, receives the committed writes and "became stale" events its `matches` selects, and writes proposals under its grants, empirical at most. It owns its inference and credentials; `config` is an opaque blob. Laws may not bind to an effect hook. A missing producer blocks nothing.

## Still open

The first draft's "top 10 spec decisions" are D1-D10 in the README, and they are decided. What this normalization did not close:

The `kernel@1` section above now declares what the shipped bundle, `crates/taggart-kernel/kernel@1.tg`, declares: the same terms, and each law on the same hook. The `the_shipped_bundle_matches_the_draft` test checks this, and `law/closure` passes on the bundle. Every root law has a golden-case suite and declares `HAS reads:`. Reconciling them moved `Session`, `Policy`, `Finding`, `policy/default-resolution`, and the outcome relations from dialect/core into `kernel@1`, and moved `output` and `pins` from `kernel@1` into kernel/generative. `HAS` is no longer declared as a relation, and `HAS values:` is gone from context keys.

Still open:

- A Taggart-aware refresher agent is deferred and out of core scope (N13). Unattended freshness is a producer (N14).
- Producer delivery: back-pressure, coalescing deliveries to the latest basis per node, and SDK acknowledgement (N14). Delivery is in commit order per producer, not per node.
- Git and `file://` law specifiers, including `#export` on git (`.git#sha#export`). A law pin is a package specifier today, and its bytes come from any `LawSource` that has the fingerprint; root law artifacts ship with the bundle.

