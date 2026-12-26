"""Persist task-list activity and signal committed changes to notification sockets."""

import sqlalchemy as sa

from alembic import op

revision = "6bce7102de4a"
down_revision = "b5530911f142"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.add_column("sdd_tasks", sa.Column("last_activity_at", sa.DateTime(), nullable=True))
    op.create_table(
        "task_session_visits",
        sa.Column("user_id", sa.String(36), sa.ForeignKey("users.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("task_id", sa.String(36), sa.ForeignKey("sdd_tasks.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("last_entered_at", sa.DateTime(), nullable=False),
    )
    op.create_index("ix_task_session_visits_task_id", "task_session_visits", ["task_id"])

    # Preserve the activity of existing conversations using actual messages and status history.
    op.execute("""
        UPDATE sdd_tasks AS task
        SET last_activity_at = GREATEST(
            task.created_at,
            (SELECT max(message.created_at) FROM chat_messages AS message WHERE message.task_id = task.id),
            (SELECT max(event.created_at) FROM task_status_events AS event
             WHERE event.task_id = task.id AND event.outcome = 'APPLIED'
               AND event.from_status IS DISTINCT FROM event.to_status)
        )
        """)
    op.alter_column("sdd_tasks", "last_activity_at", nullable=False, server_default=sa.func.now())
    op.create_index("ix_sdd_tasks_workspace_activity", "sdd_tasks", ["workspace_id", "last_activity_at", "id"])
    op.create_index(
        "ix_chat_messages_workspace_sender_created",
        "chat_messages",
        ["workspace_id", "creator_id", "created_at", "task_id"],
    )

    # NOTIFY is delivered only when the source transaction commits and coalesces identical payloads.
    op.execute("""
        CREATE FUNCTION notify_task_list_task_change() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                PERFORM pg_notify('task_list_changed', json_build_array(OLD.workspace_id, NULL)::text);
                RETURN OLD;
            END IF;
            IF TG_OP = 'INSERT' THEN
                NEW.last_activity_at := NEW.created_at;
            ELSIF NEW.status IS DISTINCT FROM OLD.status THEN
                NEW.last_activity_at := GREATEST(OLD.last_activity_at, timezone('UTC', statement_timestamp()));
            ELSE
                RETURN NEW;
            END IF;
            PERFORM pg_notify('task_list_changed', json_build_array(NEW.workspace_id, NULL)::text);
            RETURN NEW;
        END;
        $$
        """)
    op.execute("""
        CREATE TRIGGER task_list_task_change BEFORE INSERT OR UPDATE OF status OR DELETE ON sdd_tasks
        FOR EACH ROW EXECUTE FUNCTION notify_task_list_task_change()
        """)

    op.execute("""
        CREATE FUNCTION notify_task_list_message_change() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                PERFORM pg_notify('task_list_changed', json_build_array(OLD.workspace_id, NULL)::text);
                RETURN OLD;
            END IF;
            UPDATE sdd_tasks SET last_activity_at = NEW.created_at
            WHERE id = NEW.task_id AND last_activity_at < NEW.created_at;
            PERFORM pg_notify('task_list_changed', json_build_array(NEW.workspace_id, NULL)::text);
            RETURN NEW;
        END;
        $$
        """)
    op.execute("""
        CREATE TRIGGER task_list_message_change AFTER INSERT OR UPDATE OF created_at, creator_id, role OR DELETE
        ON chat_messages FOR EACH ROW EXECUTE FUNCTION notify_task_list_message_change()
        """)

    op.execute("""
        CREATE FUNCTION notify_task_list_pre_input_change() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                PERFORM pg_notify('task_list_changed', json_build_array(OLD.workspace_id, NULL)::text);
                RETURN OLD;
            END IF;
            PERFORM pg_notify('task_list_changed', json_build_array(NEW.workspace_id, NULL)::text);
            RETURN NEW;
        END;
        $$
        """)
    op.execute("""
        CREATE TRIGGER task_list_pre_input_change AFTER UPDATE OF status, deadline_at OR DELETE
        ON sdd_task_pre_inputs FOR EACH ROW EXECUTE FUNCTION notify_task_list_pre_input_change()
        """)

    op.execute("""
        CREATE FUNCTION notify_task_list_pre_input_member_change() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                PERFORM pg_notify('task_list_changed', json_build_array(input.workspace_id, OLD.user_id)::text)
                FROM sdd_task_pre_inputs AS input WHERE input.id = OLD.pre_input_id;
                RETURN OLD;
            END IF;
            PERFORM pg_notify('task_list_changed', json_build_array(input.workspace_id, NEW.user_id)::text)
            FROM sdd_task_pre_inputs AS input WHERE input.id = NEW.pre_input_id;
            RETURN NEW;
        END;
        $$
        """)
    for table in ("sdd_task_pre_input_mentions", "sdd_task_pre_input_contributions"):
        op.execute(f"""
            CREATE TRIGGER task_list_pre_input_member_change AFTER INSERT OR DELETE ON {table}
            FOR EACH ROW EXECUTE FUNCTION notify_task_list_pre_input_member_change()
            """)


def downgrade() -> None:
    for trigger, table in (
        ("task_list_pre_input_member_change", "sdd_task_pre_input_contributions"),
        ("task_list_pre_input_member_change", "sdd_task_pre_input_mentions"),
        ("task_list_pre_input_change", "sdd_task_pre_inputs"),
        ("task_list_message_change", "chat_messages"),
        ("task_list_task_change", "sdd_tasks"),
    ):
        op.execute(f"DROP TRIGGER {trigger} ON {table}")
    for function in (
        "notify_task_list_pre_input_member_change",
        "notify_task_list_pre_input_change",
        "notify_task_list_message_change",
        "notify_task_list_task_change",
    ):
        op.execute(f"DROP FUNCTION {function}()")
    op.drop_index("ix_chat_messages_workspace_sender_created", table_name="chat_messages")
    op.drop_index("ix_sdd_tasks_workspace_activity", table_name="sdd_tasks")
    op.drop_table("task_session_visits")
    op.drop_column("sdd_tasks", "last_activity_at")
