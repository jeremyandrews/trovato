-- Two independent accounts, each with a row in every account table.
-- The shared item belongs to the bystander, so account deletion cannot
-- satisfy the subscription check merely by cascading from the item.
DO $$
DECLARE
    u uuid;
    shared_item uuid := 'beb00000-0000-4000-8000-000000000099';
BEGIN
    INSERT INTO item_type(type,label,plugin,settings) VALUES ('erasure_test','Test','core','{}');
    INSERT INTO users(id,name,mail,pass,status)
    SELECT id,id::text,id::text || '@example.test','x',1
    FROM unnest(ARRAY['beb00000-0000-4000-8000-000000000001','beb00000-0000-4000-8000-000000000002']::uuid[]) id;
    INSERT INTO item(id,type,title,author_id,created,changed)
    VALUES (shared_item,'erasure_test','Shared','beb00000-0000-4000-8000-000000000002',1,1);
    FOR u IN SELECT id FROM users WHERE mail LIKE '%@example.test' LOOP
        INSERT INTO external_identity (user_id,tenant_id,provider,issuer,subject,refresh_ciphertext)
        VALUES (u,'00000000-0000-0000-0000-000000000001','school','https://school.example',u::text,decode('010203','hex'));
        INSERT INTO data_export_job(id,user_id) VALUES(u,u);
        INSERT INTO password_reset_tokens (id,user_id,token_hash,expires_at)
        VALUES (u,u,u::text,now()) ON CONFLICT DO NOTHING;
        INSERT INTO api_tokens (id,user_id,name,token_hash)
        VALUES (u,u,'seed',u::text) ON CONFLICT DO NOTHING;
        INSERT INTO email_verification_tokens (id,user_id,token_hash,expires_at,purpose)
        VALUES (u,u,u::text,now(),'registration') ON CONFLICT DO NOTHING;
        INSERT INTO user_roles (user_id,role_id)
        VALUES (u,'00000000-0000-0000-0000-000000000002') ON CONFLICT DO NOTHING;
        INSERT INTO user_tenant (user_id,tenant_id)
        VALUES (u,'0193a5a0-0001-7000-8000-000000000001') ON CONFLICT DO NOTHING;
        INSERT INTO user_subscriptions (user_id,item_id)
        VALUES (u,shared_item) ON CONFLICT DO NOTHING;
        INSERT INTO webauthn_credentials (id,user_id,credential_id,passkey_json)
        VALUES (u,u,u::text,'{}') ON CONFLICT DO NOTHING;
        INSERT INTO oauth_consent (id,user_id,tenant_id,client_id,scope,requested,redirect_uri,created,changed)
        VALUES (u,u,'0193a5a0-0001-7000-8000-000000000001','erasure-test','content:read','content:read','https://client.example/cb',1,1) ON CONFLICT DO NOTHING;
        INSERT INTO oauth_token_family (id,consent_id,scope,refresh_id,created,expires)
        VALUES (u,u,'content:read',u,1,2) ON CONFLICT DO NOTHING;
        INSERT INTO recovery_codes (id,user_id,code_hash)
        VALUES (u,u,u::text) ON CONFLICT DO NOTHING;
        INSERT INTO recovery_email_challenges (id,user_id,flow_id,code_hash,expires_at)
        VALUES (u,u,u::text,u::text,now()) ON CONFLICT DO NOTHING;
        INSERT INTO ai_conversation (id,user_id,plugin,scope,title,snapshot,created,changed)
        VALUES (u,u,'test','test','test','test',1,1) ON CONFLICT DO NOTHING;
        INSERT INTO ai_proposal (id,user_id,conversation_id,scope,tool,description,risk,model,arguments,created,resolved_by)
        VALUES (u,u,u,'test','test','test','low','test','{}',1,u) ON CONFLICT DO NOTHING;
        INSERT INTO tool_proposal (id,user_id,tool,input,credential_kind,channel,summary,effect,created,expires,decided_by)
        VALUES (u,u,'test','{}','session','web','test','write',1,2,u) ON CONFLICT DO NOTHING;
        INSERT INTO user_mail_preference (user_id,plugin,token)
        VALUES (u,'test',u::text) ON CONFLICT DO NOTHING;
        INSERT INTO admin_preference (user_id)
        VALUES (u) ON CONFLICT DO NOTHING;
        INSERT INTO ai_usage_log (id,user_id,plugin_name,provider_id,operation,model)
        VALUES (u,u,'test','test','test','test') ON CONFLICT DO NOTHING;
        INSERT INTO record_event (id,author_id,title,created,changed)
        VALUES (u,u,'test',1,1) ON CONFLICT DO NOTHING;
        INSERT INTO editing_lock (entity_type,entity_id,user_id,expires_at)
        VALUES ('test',u::text,u,2) ON CONFLICT DO NOTHING;
        INSERT INTO config_revision (id,author_id,entity_type,entity_id,data,created)
        VALUES (u,u,'test','test','{}',1) ON CONFLICT DO NOTHING;
        INSERT INTO stage_deletion (stage_id,entity_type,entity_id,deleted_at,deleted_by)
        VALUES ('0193a5a0-0000-7000-8000-000000000001','test',u::text,1,u) ON CONFLICT DO NOTHING;
        INSERT INTO stage_publish (id,stage_id,stage_label,user_id,started,finished,fingerprint,resolution,plan,counts,items)
        VALUES (u,'0193a5a0-0000-7000-8000-000000000001','test',u,1,1,'test','{}','{}','{}','[]') ON CONFLICT DO NOTHING;
        INSERT INTO tool_invocation (id,user_id,created,tool,effect,channel,credential_kind,outcome)
        VALUES (u,u,1,'test','read','web','session','ok') ON CONFLICT DO NOTHING;
        INSERT INTO mail_outbox (tenant_id,kind,category,recipient,subject,locked_by)
        VALUES ('0193a5a0-0001-7000-8000-000000000001','transactional','test',u::text||'@example.test','test','worker') ON CONFLICT DO NOTHING;
        INSERT INTO mail_suppression (address,reason)
        VALUES (u::text||'@example.test','manual') ON CONFLICT DO NOTHING;
        INSERT INTO category (id,label,owner_type,owner_id)
        VALUES (replace(u::text,'-',''),'test','club',u::text) ON CONFLICT DO NOTHING;
        INSERT INTO security_audit_log (id,user_id,actor_id,kind,ip_address)
        VALUES (u,u,u,'test.audit','203.0.113.47') ON CONFLICT DO NOTHING;
        INSERT INTO form_state_cache (form_build_id,form_id,state,created,updated)
        VALUES (u::text,'user_profile_form',
                jsonb_build_object('form_id','user_profile_form','form_build_id',u,'values','{}'::jsonb,'user_id',u),
                extract(epoch FROM now())::bigint,extract(epoch FROM now())::bigint);
        INSERT INTO group_relationship(id,group_id,kind,target_type,target_id,owner_id,created)
        VALUES (u,shared_item,'member','user',u,u,1);
    END LOOP;
    INSERT INTO group_relationship(id,group_id,kind,target_type,target_id,owner_id,created)
    VALUES ('beb00000-0000-4000-8000-000000000033',shared_item,'content','item',shared_item,
            'beb00000-0000-4000-8000-000000000001',1);
    INSERT INTO ai_proposal(id,conversation_id,user_id,scope,tool,description,risk,model,arguments,created,resolved_by)
    SELECT 'beb00000-0000-4000-8000-000000000033',id,user_id,'test','test','test','low','test','{}',1,
           'beb00000-0000-4000-8000-000000000001' FROM ai_conversation WHERE user_id='beb00000-0000-4000-8000-000000000002';
    INSERT INTO tool_proposal(id,user_id,tool,input,credential_kind,channel,summary,effect,created,expires,decided_by)
    VALUES ('beb00000-0000-4000-8000-000000000033','beb00000-0000-4000-8000-000000000002',
            'test','{}','session','web','test','write',1,2,'beb00000-0000-4000-8000-000000000001');
END $$;
