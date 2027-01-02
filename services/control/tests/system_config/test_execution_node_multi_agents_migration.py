"""Alembic data-preserving migration for multi-Agent execution nodes."""

import json
import uuid
from pathlib import Path

from alembic.config import Config
from alembic.migration import MigrationContext
from alembic.operations import Operations
from alembic.script import ScriptDirectory
from sqlalchemy import create_engine, inspect, text

from app.workspace_node.agent_endpoints import decrypt_agent_endpoints, encrypt_agent_endpoints
from app.workspace_node.registry import decrypt_secret, encrypt_secret


def _revision(name):
    return ScriptDirectory.from_config(Config("alembic.ini")).get_revision(name).module


def _json_value(value):
    return json.loads(value) if isinstance(value, str) else value


def test_execution_node_multi_agents_migration_roundtrip_preserves_opencode_data(monkeypatch):
    monkeypatch.chdir(Path(__file__).parents[2])
    base = _revision("b7c8d9e0f1a2")
    migration = _revision("c8d9e0f1a2b3")
    assert migration.down_revision == "b7c8d9e0f1a2"

    with create_engine("sqlite://").begin() as connection:
        connection.execute(text("CREATE TABLE users (id VARCHAR(36) PRIMARY KEY)"))
        with Operations.context(MigrationContext.configure(connection)):
            base.upgrade()

        row_id = str(uuid.uuid4())
        connection.execute(
            text(
                "INSERT INTO execution_nodes ("
                "id, node_id, display_name, workspace_agent_url, workspace_agent_token_encrypted, "
                "opencode_url, opencode_username, opencode_password_encrypted, address_generation"
                ") VALUES (:id, :node_id, :display_name, :url, :token, :opencode_url, :username, :password, :generation)"
            ),
            {
                "id": row_id,
                "node_id": "traceforge-xfs-01",
                "display_name": "XFS 01",
                "url": "http://node-01.test:7000",
                "token": encrypt_secret("agent-token-01"),
                "opencode_url": "http://node-01.test:4097",
                "username": "opencode-env",
                "password": encrypt_secret("opencode-secret-01"),
                "generation": 3,
            },
        )

        with Operations.context(MigrationContext.configure(connection)):
            migration.upgrade()
            columns = {column["name"] for column in inspect(connection).get_columns("execution_nodes")}
            assert {"agent_endpoints_encrypted", "agent_address_generations"} <= columns
            assert (
                not {
                    "opencode_url",
                    "opencode_username",
                    "opencode_password_encrypted",
                    "address_generation",
                }
                & columns
            )
            row = connection.execute(
                text("SELECT agent_endpoints_encrypted, agent_address_generations FROM execution_nodes WHERE id = :id"),
                {"id": row_id},
            ).one()
            endpoints = decrypt_agent_endpoints(row[0])
            assert endpoints == {
                "opencode": {
                    "url": "http://node-01.test:4097",
                    "username": "opencode-env",
                    "password": "opencode-secret-01",
                }
            }
            assert _json_value(row[1]) == {"opencode": 3}

            dsh_id = str(uuid.uuid4())
            connection.execute(
                text(
                    "INSERT INTO execution_nodes ("
                    "id, node_id, display_name, workspace_agent_url, workspace_agent_token_encrypted, "
                    "agent_endpoints_encrypted, agent_address_generations"
                    ") VALUES (:id, :node_id, :display_name, :url, :token, :endpoints, :generations)"
                ),
                {
                    "id": dsh_id,
                    "node_id": "dsh-only-node",
                    "display_name": "DSH Only",
                    "url": "http://node-02.test:7000",
                    "token": encrypt_secret("agent-token-02"),
                    "endpoints": encrypt_agent_endpoints(
                        {
                            "dsh": {
                                "url": "http://node-02.test:3080",
                                "browser_token": "dsh-token-02",
                                "browser_cookie": "",
                            }
                        }
                    ),
                    "generations": json.dumps({"dsh": 2}),
                },
            )

            migration.downgrade()
            columns = {column["name"] for column in inspect(connection).get_columns("execution_nodes")}
            assert {
                "opencode_url",
                "opencode_username",
                "opencode_password_encrypted",
                "address_generation",
            } <= columns
            assert not {"agent_endpoints_encrypted", "agent_address_generations"} & columns
            restored = connection.execute(
                text(
                    "SELECT opencode_url, opencode_username, opencode_password_encrypted, address_generation "
                    "FROM execution_nodes WHERE id = :id"
                ),
                {"id": row_id},
            ).one()
            assert restored[0] == "http://node-01.test:4097"
            assert restored[1] == "opencode-env"
            assert decrypt_secret(restored[2]) == "opencode-secret-01"
            assert int(restored[3]) == 3
            dsh_restored = connection.execute(
                text(
                    "SELECT opencode_url, opencode_username, opencode_password_encrypted, address_generation "
                    "FROM execution_nodes WHERE id = :id"
                ),
                {"id": dsh_id},
            ).one()
            assert dsh_restored[0] == ""
            assert dsh_restored[1] == "opencode"
            assert dsh_restored[2] == ""
            assert int(dsh_restored[3]) == 1
            assert connection.execute(text("SELECT COUNT(*) FROM execution_nodes")).scalar_one() == 2
