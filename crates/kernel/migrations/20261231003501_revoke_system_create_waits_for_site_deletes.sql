-- BG106e: deleting a network item type no longer deadlocks with a statement
-- deleting sites.
--
-- `item_type_revoke_system_create` deletes every `system` role's grant for the
-- type, across every site, in the order it scans `role_permissions`. A
-- statement deleting two sites cascades to the first site's roles and grants,
-- then the second's. The two met in the middle and deadlocked (40P01), as
-- `grant_system_create` did before 20261231003401 gave it the shared side of
-- the lock `tenant_delete_waits_for_grants` takes alone. The revocation now
-- takes the same shared lock before it touches a grant, so a type deleted
-- while sites are deleted waits for the deletion, or the deletion for it.
--
-- Only the function body changes: the previous release fires the same trigger
-- and takes one more advisory lock, which nothing else it runs holds alone
-- except a site deletion.
CREATE OR REPLACE FUNCTION item_type_revoke_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(96, 1);
    DELETE FROM role_permissions rp
    USING roles r
    WHERE rp.role_id = r.id
      AND rp.permission = 'create ' || OLD.type || ' content'
      AND r.machine_name = 'system';
    RETURN NULL;
END;
$$;
