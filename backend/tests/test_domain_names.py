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
