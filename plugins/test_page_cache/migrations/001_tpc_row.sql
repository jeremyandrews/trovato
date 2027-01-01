-- B644 fixture: the rows the public page `/tpc/show` lists.
CREATE TABLE IF NOT EXISTS tpc_row (
    slug TEXT PRIMARY KEY,
    body TEXT NOT NULL DEFAULT ''
);
