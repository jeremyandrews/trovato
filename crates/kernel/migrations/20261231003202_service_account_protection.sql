-- BG95: the `system` and `deleted user` accounts are protected where every
-- path goes through: refuse to unblock them, to give them a password, to clear
-- their service marker, to take the `system` role from the `system` account,
-- and to rename or delete a `system` role (the network's, or a site's while its
-- site exists). (Deleting an account is refused by `User::delete_row`.) The
-- `system` role's grants stay editable like any role's.
--
-- Expand only: the previous release never writes these rows' status, password
-- or marker, never removes this assignment, and has no `system` role to rename.

CREATE OR REPLACE FUNCTION protect_service_account() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.service_kind IN ('system', 'deleted') THEN
        IF NEW.service_kind IS DISTINCT FROM OLD.service_kind THEN
            RAISE EXCEPTION 'cannot clear the service account marker of %', OLD.name
                USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.status <> 0 THEN
            RAISE EXCEPTION 'cannot unblock the service account %', OLD.name
                USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.pass <> '' THEN
            RAISE EXCEPTION 'cannot enable sign in for the service account %', OLD.name
                USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER users_protect_service_account
    BEFORE UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION protect_service_account();

CREATE OR REPLACE FUNCTION protect_system_role_assignment() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM users u WHERE u.id = OLD.user_id AND u.service_kind = 'system')
       AND EXISTS (SELECT 1 FROM roles r WHERE r.id = OLD.role_id
                   AND r.name = 'system' AND r.tenant_id IS NULL) THEN
        RAISE EXCEPTION 'cannot remove the system role from the system account'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN OLD;
END;
$$;

CREATE OR REPLACE TRIGGER user_roles_protect_system_role
    BEFORE DELETE ON user_roles
    FOR EACH ROW EXECUTE FUNCTION protect_system_role_assignment();

-- A `system` role keeps its name and stays: background work finds it by name,
-- and the assignment guard above asks for it by name. A site's goes with its
-- site (the site row is gone by the time the cascade reaches the role).
-- Configuration import moving the role to the id its file names (its grants
-- and members go along) says so for its own transaction with
-- `trovato.role_rekey`.
CREATE OR REPLACE FUNCTION protect_system_role() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('trovato.role_rekey', true) IS NOT DISTINCT FROM 'on' THEN
        IF TG_OP = 'DELETE' THEN
            RETURN OLD;
        END IF;
        RETURN NEW;
    END IF;
    IF (OLD.tenant_id IS NULL AND OLD.name = 'system')
       OR (OLD.tenant_id IS NOT NULL AND OLD.local_name = 'system'
           AND EXISTS (SELECT 1 FROM tenant t WHERE t.id = OLD.tenant_id)) THEN
        IF TG_OP = 'DELETE' THEN
            RAISE EXCEPTION 'cannot delete the system role: background work acts with it'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.name IS DISTINCT FROM OLD.name
           OR NEW.local_name IS DISTINCT FROM OLD.local_name
           OR NEW.tenant_id IS DISTINCT FROM OLD.tenant_id THEN
            RAISE EXCEPTION 'cannot rename the system role: background work finds it by name'
                USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER roles_protect_system
    BEFORE UPDATE OR DELETE ON roles
    FOR EACH ROW EXECUTE FUNCTION protect_system_role();
