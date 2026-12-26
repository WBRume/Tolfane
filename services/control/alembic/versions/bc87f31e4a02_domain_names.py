"""Use domain table names without the retired workflow prefix."""

from alembic import op

revision = "bc87f31e4a02"
down_revision = "8fe49610a2db"
branch_labels = None
depends_on = None

# Freeze the previous revision's table set. Never rename other schemas or
# infer the migration from a future ORM registry.
_TABLES = [
    "ai_jobs",
    "ai_outputs",
    "api_mock_collab_events",
    "api_mock_endpoints",
    "api_mock_entities",
    "api_mock_jobs",
    "api_mock_projects",
    "api_mock_rules",
    "api_mock_source_versions",
    "asset_document_drafts",
    "asset_resolution_proposals",
    "asset_thread_anchor_mappings",
    "asset_thread_messages",
    "asset_threads",
    "asset_versions",
    "assets",
    "case_review_records",
    "cases",
    "clarification_threads",
    "clarifications",
    "context_token_segments",
    "context_token_snapshots",
    "dashboard_metrics",
    "decisions",
    "delta_regions",
    "diagnosis_results",
    "evidence",
    "execution_logs",
    "human_deltas",
    "human_review_comments",
    "human_reviews",
    "job_attempts",
    "job_events",
    "knowledge_assets",
    "local_resource_operations",
    "local_resources",
    "plan_nodes",
    "provision_jobs",
    "rag_outbox",
    "rag_sync_queue",
    "requirement_audit_logs",
    "requirement_document_links",
    "requirement_documents",
    "requirement_import_batches",
    "requirement_import_items",
    "requirements",
    "review_clarification_links",
    "skill_analyses",
    "skill_expert_ratings",
    "skill_review_comments",
    "skill_runtime_events",
    "skill_versions",
    "skills",
    "task_baselines",
    "task_change_proposal_files",
    "task_change_proposal_repos",
    "task_change_proposals",
    "task_chat_submissions",
    "task_cli_bootstraps",
    "task_confirmation_replies",
    "task_conflict_reports",
    "task_deletion_cleanup",
    "task_execution_bindings",
    "task_final_summaries",
    "task_followers",
    "task_pre_input_contributions",
    "task_pre_input_mentions",
    "task_pre_inputs",
    "task_process_audit_logs",
    "task_repositories",
    "task_requirements",
    "task_session_operations",
    "task_session_shares",
    "task_session_turns",
    "task_share_accesses",
    "task_share_suggestions",
    "task_skills",
    "task_verification_runs",
    "tasks",
    "test_results",
    "user_notifications",
]

_NAMED = [
    "uq_task_followers_task_user",
    "uq_task_repositories_task_repo",
    "uq_task_skills_task_skill",
    "uq_asset_versions_asset_version",
    "uq_task_final_summaries_task",
    "uq_task_requirements_requirement_task",
    "uq_task_baselines_task_version",
    "uq_asset_thread_anchor_mapping_thread_version",
    "uq_review_clarification_links_review_clarification",
    "fk_requirements_owner_id",
    "ck_tasks_interrupt_kind",
]

# These indexes were already unprefixed before this migration.
_UNCHANGED = [
    "ix_task_confirmation_replies_question",
    "ix_task_confirmation_replies_recovery",
    "ix_task_session_shares_expires",
    "ix_task_session_shares_task_creator_created",
    "ix_task_share_suggestions_recipient_task_status",
]


def _array(names):
    return "ARRAY[" + ", ".join(f"'{name}'" for name in names) + "]"


def _rename(before, after):
    # Postgres binds foreign keys by OID. Rename in place to retain grants,
    # data, index contents and dependencies. RENAME CONSTRAINT also renames
    # the backing index, so only independent indexes are handled separately.
    op.execute(f"""
        DO $migration$
        DECLARE
            ns text := current_schema();
            stem text;
            src text;
            dst text;
            source_table oid;
            item text;
            renamed text;
        BEGIN
            FOREACH stem IN ARRAY {_array(_TABLES)} LOOP
                src := '{before}' || stem;
                dst := '{after}' || stem;
                source_table := format('%I.%I', ns, src)::regclass;
                FOR item IN SELECT conname FROM pg_constraint WHERE conrelid = source_table LOOP
                    IF starts_with(item, src || '_') THEN
                        renamed := dst || substr(item, length(src) + 1);
                    ELSIF substr(item, 4, {len(before)}) = '{before}'
                        AND (left(item, 3) || substr(item, {4 + len(before)})) = ANY({_array(_NAMED)}) THEN
                        renamed := left(item, 3) || '{after}' || substr(item, {4 + len(before)});
                    ELSE
                        CONTINUE;
                    END IF;
                    EXECUTE format('ALTER TABLE %I.%I RENAME CONSTRAINT %I TO %I', ns, src, item, renamed);
                END LOOP;
                FOR item IN
                    SELECT i.relname FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid
                    WHERE x.indrelid = source_table AND (
                        starts_with(i.relname, 'ix_' || src || '_')
                        OR i.relname = 'uq_{before}context_token_segments_thinking_job'
                    )
                    AND i.relname <> ALL({_array(_UNCHANGED)})
                LOOP
                    renamed := left(item, 3) || dst || substr(item, length(src) + 4);
                    EXECUTE format('ALTER INDEX %I.%I RENAME TO %I', ns, item, renamed);
                END LOOP;
                EXECUTE format('ALTER TABLE %I.%I RENAME TO %I', ns, src, dst);
            END LOOP;
        END
        $migration$;
    """)


def upgrade():
    _rename("sdd_", "")


def downgrade():
    _rename("", "sdd_")
