"""DDL regression on a temporary PostgreSQL schema with real metadata dependencies."""

from pathlib import Path

from alembic.config import Config
from alembic.migration import MigrationContext
from alembic.operations import Operations
from alembic.script import ScriptDirectory
from sqlalchemy import inspect, text

from tests.postgres_support import temporary_postgres_schema


def test_upgrade_domain_names_without_rebuilding_existing_relations(monkeypatch):
    monkeypatch.chdir(Path(__file__).parents[1])
    migration = ScriptDirectory.from_config(Config("alembic.ini")).get_revision("bc87f31e4a02").module
    with temporary_postgres_schema() as engine, engine.begin() as db:
        monkeypatch.setattr(migration, "op", Operations(MigrationContext.configure(db)))
        for name in migration._TABLES:
            db.execute(text(f"CREATE TABLE sdd_{name} (id integer PRIMARY KEY)"))
        db.execute(text("ALTER TABLE sdd_tasks ADD COLUMN owner_id integer REFERENCES sdd_requirements(id)"))
        db.execute(text("CREATE INDEX ix_sdd_tasks_owner_id ON sdd_tasks(owner_id)"))
        db.execute(
            text("CREATE UNIQUE INDEX uq_sdd_context_token_segments_thinking_job ON sdd_context_token_segments(id)")
        )
        db.execute(text("CREATE INDEX ix_task_session_shares_expires ON sdd_task_session_shares(id)"))
        db.execute(text("INSERT INTO sdd_requirements VALUES (1)"))
        db.execute(text("INSERT INTO sdd_tasks VALUES (2, 1)"))

        def objects():
            return dict(
                db.execute(
                    text(
                        "SELECT oid, relname FROM pg_class WHERE relnamespace = current_schema()::regnamespace "
                        "UNION ALL SELECT oid, conname FROM pg_constraint WHERE connamespace = current_schema()::regnamespace"
                    )
                ).all()
            )

        before = objects()
        migration.upgrade()
        after = objects()
        assert before.keys() == after.keys()
        assert not any("sdd_" in name for name in after.values())
        assert db.scalar(text("SELECT owner_id FROM tasks WHERE id = 2")) == 1
        assert inspect(db).get_foreign_keys("tasks")[0]["referred_table"] == "requirements"
        migration.downgrade()
        assert objects() == before
        assert db.scalar(text("SELECT owner_id FROM sdd_tasks WHERE id = 2")) == 1


def test_task_list_triggers_write_after_upgrade_and_rollback(monkeypatch):
    monkeypatch.chdir(Path(__file__).parents[1])
    scripts = ScriptDirectory.from_config(Config("alembic.ini"))
    tables = scripts.get_revision("bc87f31e4a02").module
    triggers = scripts.get_revision("c6ef9712a04d").module
    with temporary_postgres_schema() as engine, engine.begin() as db:
        operations = Operations(MigrationContext.configure(db))
        for migration in (tables, triggers):
            monkeypatch.setattr(migration, "op", operations)
        for name in tables._TABLES:
            db.execute(text(f"CREATE TABLE sdd_{name} (id integer PRIMARY KEY)"))
        db.execute(text("ALTER TABLE sdd_tasks ADD COLUMN last_activity_at integer"))
        db.execute(text("ALTER TABLE sdd_task_pre_inputs ADD COLUMN workspace_id integer"))
        db.execute(text("INSERT INTO sdd_tasks VALUES (1, 0)"))
        db.execute(text("INSERT INTO sdd_task_pre_inputs VALUES (1, 7)"))
        db.execute(text("CREATE TABLE chat_messages (task_id integer, workspace_id integer, created_at integer)"))
        db.execute(
            text("ALTER TABLE sdd_task_pre_input_mentions ADD COLUMN user_id integer, ADD COLUMN pre_input_id integer")
        )
        triggers.downgrade()
        db.execute(
            text(
                "CREATE TRIGGER messages AFTER INSERT OR DELETE ON chat_messages "
                "FOR EACH ROW EXECUTE FUNCTION notify_task_list_message_change()"
            )
        )
        db.execute(
            text(
                "CREATE TRIGGER members AFTER INSERT OR DELETE ON sdd_task_pre_input_mentions "
                "FOR EACH ROW EXECUTE FUNCTION notify_task_list_pre_input_member_change()"
            )
        )

        def write_and_check(prefix, timestamp):
            db.execute(text("INSERT INTO chat_messages VALUES (1, 7, :ts)"), {"ts": timestamp})
            assert db.scalar(text(f"SELECT last_activity_at FROM {prefix}tasks")) == timestamp
            db.execute(text("DELETE FROM chat_messages"))
            db.execute(text(f"INSERT INTO {prefix}task_pre_input_mentions VALUES (1, 9, 1)"))
            db.execute(text(f"DELETE FROM {prefix}task_pre_input_mentions"))

        write_and_check("sdd_", 1)
        tables.upgrade()
        triggers.upgrade()
        write_and_check("", 2)
        triggers.downgrade()
        tables.downgrade()
        write_and_check("sdd_", 3)
