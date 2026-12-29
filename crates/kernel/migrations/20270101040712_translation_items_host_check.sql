-- The rule that a comment and a translation have a host and nothing else does
-- (`item_host_by_kind`), checked over the rows from before it. In a file of its
-- own: it reads the whole table, and holds up no write while it does.
ALTER TABLE item VALIDATE CONSTRAINT item_host_by_kind;
