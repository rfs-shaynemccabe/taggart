-- The taggart store, schema version 2 (PRAGMA user_version).
--
-- Records are stored as their canonical (postcard) bytes; the columns beside
-- them are what queries select and order on. Claim ids are interned in `ids`,
-- and every other table names a claim by its integer.

CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE ids (n INTEGER PRIMARY KEY, hex TEXT NOT NULL UNIQUE);

-- LogPort: the append-only, commit-ordered log.
CREATE TABLE log (
    seq INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    proposal INTEGER,
    record BLOB NOT NULL
);
CREATE UNIQUE INDEX log_genesis ON log(kind) WHERE kind = 'genesis';
CREATE INDEX log_proposal ON log(proposal) WHERE proposal IS NOT NULL;
CREATE INDEX log_kind ON log(kind, seq);

CREATE TABLE revisions (
    node TEXT NOT NULL,
    rev TEXT NOT NULL,
    generation INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    author TEXT,
    fingerprint TEXT,
    revision BLOB NOT NULL,
    PRIMARY KEY (node, rev)
) WITHOUT ROWID;
CREATE INDEX revisions_content ON revisions(content_hash);
CREATE TABLE revision_parents (
    node TEXT NOT NULL,
    rev TEXT NOT NULL,
    parent TEXT NOT NULL,
    PRIMARY KEY (node, rev, parent)
) WITHOUT ROWID;
-- What a produced revision read: retention, and which revisions read a given one.
CREATE TABLE revision_inputs (
    node TEXT NOT NULL,
    rev TEXT NOT NULL,
    input_node TEXT NOT NULL,
    input_rev TEXT NOT NULL,
    PRIMARY KEY (node, rev, input_node, input_rev)
) WITHOUT ROWID;
CREATE INDEX revision_readers ON revision_inputs(input_node, input_rev);
CREATE TABLE heads (node TEXT PRIMARY KEY, rev TEXT NOT NULL) WITHOUT ROWID;
-- A ref exists from its first move, even one that lists no heads.
CREATE TABLE ref_moves (name TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY (name, seq)) WITHOUT ROWID;
CREATE TABLE ref_heads (
    name TEXT NOT NULL,
    node TEXT NOT NULL,
    seq INTEGER NOT NULL,
    rev TEXT NOT NULL,
    PRIMARY KEY (name, node, seq)
) WITHOUT ROWID;

-- FactPort: claims by key, belief series, and support links.
CREATE TABLE claims (
    n INTEGER PRIMARY KEY REFERENCES ids(n),
    ord INTEGER NOT NULL UNIQUE,
    subject TEXT NOT NULL,
    relation TEXT NOT NULL,
    modality TEXT NOT NULL,
    object_kind TEXT NOT NULL,
    object TEXT,
    label TEXT,
    first_seq INTEGER NOT NULL,
    key BLOB NOT NULL,
    claim BLOB NOT NULL
);
CREATE INDEX claims_relation ON claims(relation, ord);
CREATE INDEX claims_subject ON claims(subject, relation, ord);
CREATE INDEX claims_object ON claims(object, relation, ord) WHERE object_kind = 'node';
CREATE INDEX claims_label ON claims(label) WHERE label IS NOT NULL;

CREATE TABLE assertions (
    claim INTEGER NOT NULL REFERENCES claims(n),
    pos INTEGER NOT NULL,
    source TEXT NOT NULL,
    seq INTEGER NOT NULL,
    retracted INTEGER NOT NULL,
    anchor TEXT,
    assertion BLOB NOT NULL,
    PRIMARY KEY (claim, pos)
) WITHOUT ROWID;
CREATE INDEX assertions_source ON assertions(source, seq);

-- A support may name claims that are not stored yet, so it refers to ids.
CREATE TABLE supports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    claim INTEGER NOT NULL REFERENCES ids(n),
    kind TEXT NOT NULL,
    via TEXT NOT NULL
);
CREATE INDEX supports_claim ON supports(claim);
CREATE INDEX supports_via ON supports(kind, via);
CREATE TABLE support_premises (
    support INTEGER NOT NULL REFERENCES supports(id) ON DELETE CASCADE,
    pos INTEGER NOT NULL,
    premise INTEGER NOT NULL REFERENCES ids(n),
    PRIMARY KEY (support, pos)
) WITHOUT ROWID;
CREATE INDEX premises_premise ON support_premises(premise);

-- ProjectionPort: liveness intervals and the continuity map.
CREATE TABLE intervals (
    claim INTEGER NOT NULL REFERENCES ids(n),
    pos INTEGER NOT NULL,
    opened INTEGER NOT NULL,
    closed INTEGER,
    PRIMARY KEY (claim, pos)
) WITHOUT ROWID;
CREATE INDEX intervals_live ON intervals(claim) WHERE closed IS NULL;
CREATE TABLE continuity (old INTEGER PRIMARY KEY REFERENCES ids(n), new INTEGER NOT NULL REFERENCES ids(n));

-- QueuePort: durable jobs and cursors.
CREATE TABLE jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    payload BLOB NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    not_before INTEGER NOT NULL,
    leased INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX jobs_ready ON jobs(leased, kind, not_before, id);
CREATE TABLE cursors (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;

-- BlobPort: content by sha256. An evicted blob keeps its row, without bytes.
-- A rowid table, so a seek by hash reads its index and not the bytes, as a
-- WITHOUT ROWID key comparison would.
CREATE TABLE blobs (hash TEXT PRIMARY KEY, size INTEGER NOT NULL, bytes BLOB);
CREATE TABLE blob_pins (
    hash TEXT NOT NULL REFERENCES blobs(hash),
    by TEXT NOT NULL,
    PRIMARY KEY (hash, by)
) WITHOUT ROWID;

-- IndexPort: one row per model version, naming the vector engine that serves
-- it. Each vec0 model gets `index_vec_<id>` (created on first use, since
-- vec0 fixes the width), keyed by `index_keys.row`. Vectors of another
-- width than the model's are scanned from `index_scan`.
CREATE TABLE index_models (
    id INTEGER PRIMARY KEY,
    model TEXT NOT NULL UNIQUE,
    dims INTEGER NOT NULL,
    engine TEXT NOT NULL
);
CREATE TABLE index_keys (
    model INTEGER NOT NULL REFERENCES index_models(id),
    key TEXT NOT NULL,
    row INTEGER NOT NULL,
    PRIMARY KEY (model, key)
) WITHOUT ROWID;
CREATE UNIQUE INDEX index_rows ON index_keys(model, row);
CREATE TABLE index_scan (
    model INTEGER NOT NULL REFERENCES index_models(id),
    key TEXT NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (model, key)
) WITHOUT ROWID;

-- StatePort: the engine's working state that is not history.
CREATE TABLE engine_state (
    tbl TEXT NOT NULL,
    key TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (tbl, key)
) WITHOUT ROWID;
