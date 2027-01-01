WITH account(u) AS (VALUES ($1::uuid))
SELECT 'data_export_job' AS name, to_jsonb(t) AS data FROM data_export_job t, account WHERE user_id=u
UNION ALL
SELECT 'external_identity' AS name, to_jsonb(t) AS data FROM external_identity t, account WHERE user_id=u
UNION ALL
SELECT 'password_reset_tokens' AS name, to_jsonb(t) AS data FROM password_reset_tokens t, account WHERE id=u
UNION ALL
SELECT 'api_tokens' AS name, to_jsonb(t) AS data FROM api_tokens t, account WHERE id=u
UNION ALL
SELECT 'email_verification_tokens' AS name, to_jsonb(t) AS data FROM email_verification_tokens t, account WHERE id=u
UNION ALL
SELECT 'user_roles' AS name, to_jsonb(t) AS data FROM user_roles t, account WHERE user_id=u
UNION ALL
SELECT 'user_tenant' AS name, to_jsonb(t) AS data FROM user_tenant t, account WHERE user_id=u
UNION ALL
SELECT 'user_subscriptions' AS name, to_jsonb(t) AS data FROM user_subscriptions t, account WHERE user_id=u
UNION ALL
SELECT 'webauthn_credentials' AS name, to_jsonb(t) AS data FROM webauthn_credentials t, account WHERE id=u
UNION ALL
SELECT 'oauth_consent' AS name, to_jsonb(t) AS data FROM oauth_consent t, account WHERE id=u
UNION ALL
SELECT 'oauth_token_family' AS name, to_jsonb(t) AS data FROM oauth_token_family t, account WHERE id=u
UNION ALL
SELECT 'recovery_codes' AS name, to_jsonb(t) AS data FROM recovery_codes t, account WHERE id=u
UNION ALL
SELECT 'recovery_email_challenges' AS name, to_jsonb(t) AS data FROM recovery_email_challenges t, account WHERE id=u
UNION ALL
SELECT 'ai_conversation' AS name, to_jsonb(t) AS data FROM ai_conversation t, account WHERE id=u
UNION ALL
SELECT 'ai_proposal' AS name, to_jsonb(t) AS data FROM ai_proposal t, account WHERE id=u
UNION ALL
SELECT 'tool_proposal' AS name, to_jsonb(t) AS data FROM tool_proposal t, account WHERE id=u
UNION ALL
SELECT 'user_mail_preference' AS name, to_jsonb(t) AS data FROM user_mail_preference t, account WHERE user_id=u
UNION ALL
SELECT 'admin_preference' AS name, to_jsonb(t) AS data FROM admin_preference t, account WHERE user_id=u
UNION ALL
SELECT 'ai_usage_log' AS name, to_jsonb(t) AS data FROM ai_usage_log t, account WHERE id=u
UNION ALL
SELECT 'record_event' AS name, to_jsonb(t) AS data FROM record_event t, account WHERE id=u
UNION ALL
SELECT 'editing_lock' AS name, to_jsonb(t) AS data FROM editing_lock t, account WHERE entity_id=u::text
UNION ALL
SELECT 'config_revision' AS name, to_jsonb(t) AS data FROM config_revision t, account WHERE id=u
UNION ALL
SELECT 'stage_deletion' AS name, to_jsonb(t) AS data FROM stage_deletion t, account WHERE entity_id=u::text
UNION ALL
SELECT 'stage_publish' AS name, to_jsonb(t) AS data FROM stage_publish t, account WHERE id=u
UNION ALL
SELECT 'tool_invocation' AS name, to_jsonb(t) AS data FROM tool_invocation t, account WHERE id=u
UNION ALL
SELECT 'mail_outbox' AS name, to_jsonb(t) AS data FROM mail_outbox t, account WHERE recipient=u::text||'@example.test'
UNION ALL
SELECT 'mail_suppression' AS name, to_jsonb(t) AS data FROM mail_suppression t, account WHERE address=u::text||'@example.test'
UNION ALL
SELECT 'category' AS name, to_jsonb(t) AS data FROM category t, account WHERE owner_id=u::text
UNION ALL
SELECT 'security_audit_log' AS name, to_jsonb(t) AS data FROM security_audit_log t, account WHERE id=u
UNION ALL
SELECT 'form_state_cache', to_jsonb(t) FROM form_state_cache t, account WHERE form_build_id=u::text
UNION ALL
SELECT 'group_relationship', to_jsonb(t) FROM group_relationship t, account WHERE id=u
