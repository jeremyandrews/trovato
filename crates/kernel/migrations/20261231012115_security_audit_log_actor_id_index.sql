-- no-transaction
-- The security events an account caused. `security_audit_log.actor_id`
-- references `users(id)` with no index, so deleting one user made PostgreSQL
-- scan the whole log to clear the foreign key, and the log only grows: 20,000
-- deleted users against 5,000 events spent 18 s in that check alone.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `security_audit_log`.
CREATE INDEX CONCURRENTLY idx_security_audit_log_actor_id
    ON security_audit_log (actor_id);
