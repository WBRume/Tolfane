"""Rebind task-list triggers whose PL/pgSQL bodies still refer to pre-rename tables."""

from alembic import op

revision = "c6ef9712a04d"
down_revision = "bc87f31e4a02"
branch_labels = None
depends_on = None


def _replace(prefix: str) -> None:
    # ALTER TABLE preserves trigger bindings by OID, but PL/pgSQL parses the
    # table names in these bodies at execution time. Preserve grants and OIDs.
    op.execute(f"""
        CREATE OR REPLACE FUNCTION notify_task_list_message_change() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                PERFORM pg_notify('task_list_changed', json_build_array(OLD.workspace_id, NULL)::text);
                RETURN OLD;
            END IF;
            UPDATE {prefix}tasks SET last_activity_at = NEW.created_at
            WHERE id = NEW.task_id AND last_activity_at < NEW.created_at;
            PERFORM pg_notify('task_list_changed', json_build_array(NEW.workspace_id, NULL)::text);
            RETURN NEW;
        END;
        $$
        """)
    op.execute(f"""
        CREATE OR REPLACE FUNCTION notify_task_list_pre_input_member_change() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                PERFORM pg_notify('task_list_changed', json_build_array(input.workspace_id, OLD.user_id)::text)
                FROM {prefix}task_pre_inputs AS input WHERE input.id = OLD.pre_input_id;
                RETURN OLD;
            END IF;
            PERFORM pg_notify('task_list_changed', json_build_array(input.workspace_id, NEW.user_id)::text)
            FROM {prefix}task_pre_inputs AS input WHERE input.id = NEW.pre_input_id;
            RETURN NEW;
        END;
        $$
        """)


def upgrade() -> None:
    _replace("")


def downgrade() -> None:
    _replace("sdd_")
