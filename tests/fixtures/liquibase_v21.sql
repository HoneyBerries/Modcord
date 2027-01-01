-- Snapshot of a database migrated by the old Java bot's Liquibase (5.0.4) up to changelog-v21,
-- with one guild and one ban in it. Used to test that the Rust bot adopts an existing database.
CREATE FUNCTION public.fn_update_timestamp() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.updated_at = CURRENT_TIMESTAMP;
    RETURN NEW;
END;
$$;
CREATE TABLE public.ai_log (
    interaction_id uuid DEFAULT gen_random_uuid() NOT NULL,
    guild_id bigint NOT NULL,
    interaction jsonb NOT NULL,
    "timestamp" timestamp without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);
CREATE TABLE public.databasechangelog (
    id character varying(255) NOT NULL,
    author character varying(255) NOT NULL,
    filename character varying(255) NOT NULL,
    dateexecuted timestamp without time zone NOT NULL,
    orderexecuted integer NOT NULL,
    exectype character varying(10) NOT NULL,
    md5sum character varying(35),
    description character varying(255),
    comments character varying(255),
    tag character varying(255),
    liquibase character varying(20),
    contexts character varying(255),
    labels character varying(255),
    deployment_id character varying(10)
);
CREATE TABLE public.databasechangeloglock (
    id integer NOT NULL,
    locked boolean NOT NULL,
    lockgranted timestamp without time zone,
    lockedby character varying(255)
);
CREATE TABLE public.guild_channel_guidelines (
    guild_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    guidelines text,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    updated_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);
CREATE TABLE public.guild_moderation_action_deletions (
    action_id uuid NOT NULL,
    channel_id bigint NOT NULL,
    message_id bigint NOT NULL
);
CREATE TABLE public.guild_moderation_action_reversals (
    action_id uuid NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    reversed_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);
CREATE TABLE public.guild_moderation_actions (
    action_id uuid DEFAULT gen_random_uuid() NOT NULL,
    guild_id bigint NOT NULL,
    user_id bigint NOT NULL,
    action text NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    timeout_duration bigint DEFAULT 0 NOT NULL,
    ban_duration bigint DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    updated_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    moderator_id bigint NOT NULL
);
CREATE TABLE public.guild_moderation_exemptions (
    guild_id bigint NOT NULL,
    user_id bigint,
    role_id bigint,
    reason text,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    channel_id bigint,
    CONSTRAINT chk_user_role_or_channel CHECK ((((user_id IS NOT NULL) AND (role_id IS NULL) AND (channel_id IS NULL)) OR ((user_id IS NULL) AND (role_id IS NOT NULL) AND (channel_id IS NULL)) OR ((user_id IS NULL) AND (role_id IS NULL) AND (channel_id IS NOT NULL))))
);
CREATE TABLE public.guild_preferences (
    guild_id bigint NOT NULL,
    ai_enabled boolean DEFAULT true NOT NULL,
    rules_channel_id bigint,
    auto_warn_enabled boolean DEFAULT true NOT NULL,
    auto_delete_enabled boolean DEFAULT true NOT NULL,
    auto_timeout_enabled boolean DEFAULT true NOT NULL,
    auto_kick_enabled boolean DEFAULT true NOT NULL,
    auto_ban_enabled boolean DEFAULT true NOT NULL,
    audit_log_channel_id bigint,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    updated_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    remove_on_delete_enabled boolean DEFAULT false NOT NULL,
    appeals_enabled boolean DEFAULT true NOT NULL
);
CREATE TABLE public.guild_rules (
    guild_id bigint NOT NULL,
    rules_channel_id bigint,
    rules_text text,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    updated_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);
CREATE TABLE public.moderation_appeals (
    appeal_id uuid DEFAULT gen_random_uuid() NOT NULL,
    guild_id bigint NOT NULL,
    user_id bigint NOT NULL,
    reason text NOT NULL,
    resolution_note text,
    submitted_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    resolved_at timestamp with time zone,
    is_open boolean DEFAULT true NOT NULL,
    action_id uuid NOT NULL
);
CREATE TABLE public.special_users (
    user_id bigint NOT NULL,
    username text NOT NULL
);
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('1', 'modcord', 'db/changelog/changelog-initial.sql', '2026-12-31 15:19:06.991911', 1, 'EXECUTED', '9:97f05292455e21b3b25c256cb7347906', 'sql', 'Create tables', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('2', 'modcord', 'db/changelog/changelog-initial.sql', '2026-12-31 15:19:07.000187', 2, 'EXECUTED', '9:bfed25490e28a853cb5b3c59c9601071', 'sql', 'Create update timestamp function', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('3', 'modcord', 'db/changelog/changelog-initial.sql', '2026-12-31 15:19:07.009469', 3, 'EXECUTED', '9:b2d405a13ab630a248603f2fd1f6b4f4', 'sql', 'Create update timestamp triggers', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('4', 'modcord', 'db/changelog/changelog-v2.sql', '2026-12-31 15:19:07.018943', 4, 'EXECUTED', '9:a7f134e9dda66a98d8024881ec930b99', 'sql', 'Create ai_log table to store AI inputs and outputs', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('5', 'modcord', 'db/changelog/changelog-v3.sql', '2026-12-31 15:19:07.023161', 5, 'EXECUTED', '9:e8289cbe62bec4946dc129364d10e0e0', 'sql', 'Allow nullable guild_rules fields for unconfigured rules state', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('6', 'modcord', 'db/changelog/changelog-v3.sql', '2026-12-31 15:19:07.026763', 6, 'EXECUTED', '9:3668fc59be64342b1e846722f1561b63', 'sql', 'Allow nullable channel guideline text for unconfigured channels', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v4.sql', '2026-12-31 15:19:07.031872', 7, 'EXECUTED', '9:6a5a7a1e482fb491b007f4ee9c850bdc', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v5.sql', '2026-12-31 15:19:07.041081', 8, 'EXECUTED', '9:e93d641c1084fad9c5e4bfd1bc22328f', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v6.sql', '2026-12-31 15:19:07.048383', 9, 'EXECUTED', '9:755ff407a04ac50fcc7def64fcf9e606', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v7.sql', '2026-12-31 15:19:07.055341', 10, 'EXECUTED', '9:3c7cf681658a1caf33e78fed0e6ec842', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v8.sql', '2026-12-31 15:19:07.060272', 11, 'EXECUTED', '9:0d8e65f81cfd554b8e79b7c8eb70fcf1', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v9.sql', '2026-12-31 15:19:07.069406', 12, 'EXECUTED', '9:67342b8bcc0c342bc36ed6bf4f5a00e1', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v10.sql', '2026-12-31 15:19:07.074037', 13, 'EXECUTED', '9:6dd36129d04abaf98684d409b93e035a', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v11.sql', '2026-12-31 15:19:07.081544', 14, 'EXECUTED', '9:ec19fb12e8b71457cc9f311406eda1a7', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v12.sql', '2026-12-31 15:19:07.091777', 15, 'EXECUTED', '9:cebb283cd727e7db5cd20ad3bddf5e2d', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v13.sql', '2026-12-31 15:19:07.1059', 16, 'EXECUTED', '9:daf2052978e39c90388eecae53ae3e91', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v14.sql', '2026-12-31 15:19:07.114093', 17, 'EXECUTED', '9:fc7e47ea67094ffe874f7237cbba341d', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v15.sql', '2026-12-31 15:19:07.117794', 18, 'EXECUTED', '9:b941c8101bfcfee3999d37c7b3c66e62', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('raw', 'includeAll', 'db/changelog/changelog-v16.sql', '2026-12-31 15:19:07.121842', 19, 'EXECUTED', '9:1e7c7e58b537ee50f45517156be62b0d', 'sql', '', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('17', 'modcord', 'db/changelog/changelog-v17.sql', '2026-12-31 15:19:07.126822', 20, 'EXECUTED', '9:2a449447d01f0e48a845e136099b3523', 'sql', 'Add created_at indices for improved sorting performance', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('18', 'modcord', 'db/changelog/changelog-v18.sql', '2026-12-31 15:19:07.131387', 21, 'EXECUTED', '9:d95a1938d2a5e5be45f10975ac9343f4', 'sql', 'Make action_id required for appeals (action IDs are now mandatory)', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('20', 'modcord', 'db/changelog/changelog-v20.sql', '2026-12-31 15:19:07.134394', 22, 'EXECUTED', '9:8d9e87384d42f5d9bf2f00490eed5cd3', 'sql', 'Add remove_on_delete_enabled flag to control whether deleted messages are removed from the moderation queue', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangelog (id, author, filename, dateexecuted, orderexecuted, exectype, md5sum, description, comments, tag, liquibase, contexts, labels, deployment_id) VALUES ('21', 'modcord', 'db/changelog/changelog-v21.sql', '2026-12-31 15:19:07.137397', 23, 'EXECUTED', '9:f7c3ef0ffedfb06c5d56d5cb1a6ff4d9', 'sql', 'Add appeals_enabled flag to control whether users can submit moderation appeals', NULL, '5.0.4', NULL, NULL, '8730344929');
INSERT INTO public.databasechangeloglock (id, locked, lockgranted, lockedby) VALUES (1, false, NULL, NULL);
INSERT INTO public.guild_moderation_actions (action_id, guild_id, user_id, action, reason, timeout_duration, ban_duration, created_at, updated_at, moderator_id) VALUES ('6f3c1d1e-0000-4000-8000-000000000001', 111, 333, 'BAN', 'kept across the move to Rust', 0, 3600, '2026-12-31 15:19:07.214332+00', '2026-12-31 15:19:07.214332+00', 444);
INSERT INTO public.guild_preferences (guild_id, ai_enabled, rules_channel_id, auto_warn_enabled, auto_delete_enabled, auto_timeout_enabled, auto_kick_enabled, auto_ban_enabled, audit_log_channel_id, created_at, updated_at, remove_on_delete_enabled, appeals_enabled) VALUES (111, false, NULL, true, true, true, true, true, 222, '2026-12-31 15:19:07.213309+00', '2026-12-31 15:19:07.213309+00', true, true);
ALTER TABLE ONLY public.ai_log
    ADD CONSTRAINT ai_log_pkey PRIMARY KEY (interaction_id);
ALTER TABLE ONLY public.databasechangeloglock
    ADD CONSTRAINT databasechangeloglock_pkey PRIMARY KEY (id);
ALTER TABLE ONLY public.special_users
    ADD CONSTRAINT discord_usernames_pkey PRIMARY KEY (user_id);
ALTER TABLE ONLY public.guild_channel_guidelines
    ADD CONSTRAINT guild_channel_guidelines_pkey PRIMARY KEY (guild_id, channel_id);
ALTER TABLE ONLY public.guild_moderation_action_deletions
    ADD CONSTRAINT guild_moderation_action_deletions_pkey PRIMARY KEY (action_id, channel_id, message_id);
ALTER TABLE ONLY public.guild_moderation_action_reversals
    ADD CONSTRAINT guild_moderation_action_reversals_pkey PRIMARY KEY (action_id);
ALTER TABLE ONLY public.guild_moderation_actions
    ADD CONSTRAINT guild_moderation_actions_pkey PRIMARY KEY (action_id);
ALTER TABLE ONLY public.guild_preferences
    ADD CONSTRAINT guild_preferences_pkey PRIMARY KEY (guild_id);
ALTER TABLE ONLY public.guild_rules
    ADD CONSTRAINT guild_rules_pkey PRIMARY KEY (guild_id);
ALTER TABLE ONLY public.moderation_appeals
    ADD CONSTRAINT moderation_appeals_pkey PRIMARY KEY (appeal_id);
CREATE INDEX idx_actions_action_guild_id ON public.guild_moderation_actions USING btree (action, guild_id);
CREATE INDEX idx_actions_created_at_desc ON public.guild_moderation_actions USING btree (created_at DESC);
CREATE INDEX idx_actions_guild_id_action_id_desc ON public.guild_moderation_actions USING btree (guild_id, action_id DESC);
CREATE INDEX idx_actions_guild_id_created_at_desc ON public.guild_moderation_actions USING btree (guild_id, created_at DESC);
CREATE INDEX idx_actions_guild_user_id_action_id_desc ON public.guild_moderation_actions USING btree (guild_id, user_id, action_id DESC);
CREATE INDEX idx_actions_guild_user_id_created_at_desc ON public.guild_moderation_actions USING btree (guild_id, user_id, created_at DESC);
CREATE INDEX idx_appeals_guild_is_open ON public.moderation_appeals USING btree (guild_id, is_open);
CREATE INDEX idx_exemptions_channel ON public.guild_moderation_exemptions USING btree (guild_id, channel_id);
CREATE INDEX idx_exemptions_role ON public.guild_moderation_exemptions USING btree (guild_id, role_id);
CREATE INDEX idx_exemptions_user ON public.guild_moderation_exemptions USING btree (guild_id, user_id);
CREATE INDEX idx_reversals_action_id ON public.guild_moderation_action_reversals USING btree (action_id);
CREATE UNIQUE INDEX uq_exemptions_guild_channel ON public.guild_moderation_exemptions USING btree (guild_id, channel_id) WHERE (channel_id IS NOT NULL);
CREATE UNIQUE INDEX uq_exemptions_guild_role ON public.guild_moderation_exemptions USING btree (guild_id, role_id) WHERE (role_id IS NOT NULL);
CREATE UNIQUE INDEX uq_exemptions_guild_user ON public.guild_moderation_exemptions USING btree (guild_id, user_id) WHERE (user_id IS NOT NULL);
CREATE TRIGGER trg_guild_channel_guidelines_update BEFORE UPDATE ON public.guild_channel_guidelines FOR EACH ROW EXECUTE FUNCTION public.fn_update_timestamp();
CREATE TRIGGER trg_guild_moderation_actions_update BEFORE UPDATE ON public.guild_moderation_actions FOR EACH ROW EXECUTE FUNCTION public.fn_update_timestamp();
CREATE TRIGGER trg_guild_preferences_update BEFORE UPDATE ON public.guild_preferences FOR EACH ROW EXECUTE FUNCTION public.fn_update_timestamp();
CREATE TRIGGER trg_guild_rules_update BEFORE UPDATE ON public.guild_rules FOR EACH ROW EXECUTE FUNCTION public.fn_update_timestamp();
ALTER TABLE ONLY public.guild_moderation_action_deletions
    ADD CONSTRAINT fk_action FOREIGN KEY (action_id) REFERENCES public.guild_moderation_actions(action_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.moderation_appeals
    ADD CONSTRAINT fk_appeal_action FOREIGN KEY (action_id) REFERENCES public.guild_moderation_actions(action_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.moderation_appeals
    ADD CONSTRAINT fk_appeal_guild FOREIGN KEY (guild_id) REFERENCES public.guild_preferences(guild_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.guild_moderation_exemptions
    ADD CONSTRAINT fk_exemptions_guild FOREIGN KEY (guild_id) REFERENCES public.guild_preferences(guild_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.guild_channel_guidelines
    ADD CONSTRAINT fk_guild_channel_guidelines_guild FOREIGN KEY (guild_id) REFERENCES public.guild_preferences(guild_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.guild_rules
    ADD CONSTRAINT fk_guild_rules_guild FOREIGN KEY (guild_id) REFERENCES public.guild_preferences(guild_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.guild_moderation_actions
    ADD CONSTRAINT fk_moderation_guild FOREIGN KEY (guild_id) REFERENCES public.guild_preferences(guild_id) ON DELETE CASCADE;
ALTER TABLE ONLY public.guild_moderation_action_reversals
    ADD CONSTRAINT fk_reversal_action FOREIGN KEY (action_id) REFERENCES public.guild_moderation_actions(action_id) ON DELETE CASCADE;
