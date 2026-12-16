-- BG95: the `system` and `deleted user` accounts are protected where every
-- path goes through: refuse to unblock them, to give them a password, to clear
-- their service marker, and to take the `system` role from the `system`
-- account. (Deleting one is refused by `User::delete_row`.) The `system` role's
-- grants stay editable like any role's.
--
-- Expand only: the previous release never writes these rows' status, password
-- or marker, and never removes this assignment.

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
