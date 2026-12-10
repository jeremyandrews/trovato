-- Votes (B294a, docs/votes.md).
--
-- `vote_kind` holds the configuration entity `vote_kind.<name>`, the kinds a
-- site lets users cast. `vote` is one row per user, kind and target: a target is
-- an item or a comment. `vote_aggregate` and `vote_reaction_count` are kept
-- exact by the kernel in the transaction that changes a vote, and rebuilt by
-- `vote_recompute` when a target or a voter is deleted (triggers below, so every
-- delete path is covered, whichever code runs it).
--
-- Expand only: nothing reads or writes another table differently, and the
-- previous release ignores all of it.

CREATE TABLE IF NOT EXISTS vote_kind (
    name VARCHAR(64) PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9_]*$'),
    config JSONB NOT NULL DEFAULT '{}'::jsonb,
    changed BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS vote (
    id UUID PRIMARY KEY,
    kind VARCHAR(64) NOT NULL,
    target_type VARCHAR(16) NOT NULL CHECK (target_type IN ('item', 'comment')),
    target_id UUID NOT NULL,
    user_id UUID NOT NULL,
    value DOUBLE PRECISION NOT NULL,
    reaction VARCHAR(64),
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL,
    UNIQUE (kind, target_type, target_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_vote_target ON vote (target_type, target_id);
CREATE INDEX IF NOT EXISTS idx_vote_user ON vote (user_id, kind);

CREATE TABLE IF NOT EXISTS vote_aggregate (
    kind VARCHAR(64) NOT NULL,
    target_type VARCHAR(16) NOT NULL,
    target_id UUID NOT NULL,
    count BIGINT NOT NULL,
    sum DOUBLE PRECISION NOT NULL,
    average DOUBLE PRECISION NOT NULL,
    bayesian DOUBLE PRECISION NOT NULL,
    PRIMARY KEY (kind, target_type, target_id)
);
CREATE INDEX IF NOT EXISTS idx_vote_aggregate_bayesian
    ON vote_aggregate (kind, target_type, bayesian DESC);
CREATE INDEX IF NOT EXISTS idx_vote_aggregate_count
    ON vote_aggregate (kind, target_type, count DESC);
-- A deleted target is found without naming a kind.
CREATE INDEX IF NOT EXISTS idx_vote_aggregate_target ON vote_aggregate (target_type, target_id);

CREATE TABLE IF NOT EXISTS vote_reaction_count (
    kind VARCHAR(64) NOT NULL,
    target_type VARCHAR(16) NOT NULL,
    target_id UUID NOT NULL,
    reaction VARCHAR(64) NOT NULL,
    count BIGINT NOT NULL,
    PRIMARY KEY (kind, target_type, target_id, reaction)
);
CREATE INDEX IF NOT EXISTS idx_vote_reaction_count_rank
    ON vote_reaction_count (kind, target_type, reaction, count DESC);
CREATE INDEX IF NOT EXISTS idx_vote_reaction_count_target
    ON vote_reaction_count (target_type, target_id);

-- Rebuild the aggregates of one target and kind from `vote`. The prior is read
-- from the kind's stored configuration: `bayesian = (C * m + sum) / (C + count)`.
CREATE OR REPLACE FUNCTION vote_recompute(p_kind TEXT, p_type TEXT, p_id UUID)
RETURNS VOID AS $$
DECLARE
    c DOUBLE PRECISION := 0;
    m DOUBLE PRECISION := 0;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended(p_kind || ':' || p_type || ':' || p_id::text, 0));
    SELECT COALESCE((config->>'prior_weight')::double precision, 0),
           COALESCE((config->>'prior_mean')::double precision, 0)
      INTO c, m FROM vote_kind WHERE name = p_kind;
    IF NOT FOUND THEN c := 0; m := 0; END IF;
    DELETE FROM vote_aggregate
     WHERE kind = p_kind AND target_type = p_type AND target_id = p_id;
    DELETE FROM vote_reaction_count
     WHERE kind = p_kind AND target_type = p_type AND target_id = p_id;
    INSERT INTO vote_aggregate (kind, target_type, target_id, count, sum, average, bayesian)
    SELECT kind, target_type, target_id, count(*), sum(value), avg(value),
           (c * m + sum(value)) / (c + count(*))
      FROM vote
     WHERE kind = p_kind AND target_type = p_type AND target_id = p_id
     GROUP BY kind, target_type, target_id;
    INSERT INTO vote_reaction_count (kind, target_type, target_id, reaction, count)
    SELECT kind, target_type, target_id, reaction, count(*)
      FROM vote
     WHERE kind = p_kind AND target_type = p_type AND target_id = p_id
       AND reaction IS NOT NULL
     GROUP BY kind, target_type, target_id, reaction;
END;
$$ LANGUAGE plpgsql;

-- A deleted item or comment takes its votes and aggregates with it.
CREATE OR REPLACE FUNCTION vote_purge_target() RETURNS TRIGGER AS $$
BEGIN
    DELETE FROM vote WHERE target_type = TG_ARGV[0] AND target_id = OLD.id;
    DELETE FROM vote_aggregate WHERE target_type = TG_ARGV[0] AND target_id = OLD.id;
    DELETE FROM vote_reaction_count WHERE target_type = TG_ARGV[0] AND target_id = OLD.id;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER vote_purge_item AFTER DELETE ON item
    FOR EACH ROW EXECUTE FUNCTION vote_purge_target('item');
CREATE OR REPLACE TRIGGER vote_purge_comment AFTER DELETE ON comment
    FOR EACH ROW EXECUTE FUNCTION vote_purge_target('comment');

-- A deleted user takes their votes, and every target they voted on is recounted.
-- The targets are locked first, in one order, before any vote goes: two accounts
-- deleted at once with targets in common take the locks in the same order, and a
-- vote being cast (which takes the one lock it needs, then writes) never waits
-- on a lock this holds while this waits on it.
CREATE OR REPLACE FUNCTION vote_purge_user_votes(p_user UUID) RETURNS VOID AS $$
DECLARE
    ks TEXT[];
    ts TEXT[];
    ids UUID[];
    i INT;
BEGIN
    SELECT COALESCE(array_agg(kind), '{}'), COALESCE(array_agg(target_type), '{}'),
           COALESCE(array_agg(target_id), '{}')
      INTO ks, ts, ids
      FROM (SELECT DISTINCT kind, target_type, target_id FROM vote
             WHERE user_id = p_user ORDER BY kind, target_type, target_id) d;
    FOR i IN 1 .. COALESCE(array_length(ks, 1), 0) LOOP
        PERFORM pg_advisory_xact_lock(hashtextextended(ks[i] || ':' || ts[i] || ':' || ids[i]::text, 0));
    END LOOP;
    DELETE FROM vote WHERE user_id = p_user;
    FOR i IN 1 .. COALESCE(array_length(ks, 1), 0) LOOP
        PERFORM vote_recompute(ks[i], ts[i], ids[i]);
    END LOOP;
END;
$$ LANGUAGE plpgsql;

-- AFTER the delete, so a vote cast for this user meanwhile (which holds the
-- user row shared) either finishes first and is purged here, or finds no user.
CREATE OR REPLACE FUNCTION vote_purge_user() RETURNS TRIGGER AS $$
BEGIN
    PERFORM vote_purge_user_votes(OLD.id);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER vote_purge_user AFTER DELETE ON users
    FOR EACH ROW EXECUTE FUNCTION vote_purge_user();
