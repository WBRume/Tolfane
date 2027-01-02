"""Move execution node agent credentials to a generic multi-Agent map."""

import json

import sqlalchemy as sa

from alembic import op

revision = "c8d9e0f1a2b3"
down_revision = "b7c8d9e0f1a2"
branch_labels = None
depends_on = None


def _offline() -> bool:
    return bool(op.get_context().as_sql)


def _upgrade_table():
    return sa.table(
        "execution_nodes",
        sa.column("id", sa.String(36)),
        sa.column("opencode_url", sa.String(500)),
        sa.column("opencode_username", sa.String(120)),
        sa.column("opencode_password_encrypted", sa.Text()),
        sa.column("address_generation", sa.Integer()),
        sa.column("agent_endpoints_encrypted", sa.Text()),
        sa.column("agent_address_generations", sa.JSON()),
    )


def _migrate_up() -> None:
    from app.workspace_node.agent_endpoints import encrypt_agent_endpoints
    from app.workspace_node.registry import decrypt_secret

    bind = op.get_bind()
    table = _upgrade_table()
    rows = (
        bind.execute(
            sa.select(
                table.c.id,
                table.c.opencode_url,
                table.c.opencode_username,
                table.c.opencode_password_encrypted,
                table.c.address_generation,
            )
        )
        .mappings()
        .all()
    )
    for row in rows:
        try:
            password = decrypt_secret(row["opencode_password_encrypted"] or "")
        except Exception:
            password = ""
        endpoints = {
            "opencode": {
                "url": row["opencode_url"] or "",
                "username": row["opencode_username"] or "opencode",
                "password": password,
            }
        }
        generations = {"opencode": int(row["address_generation"] or 1)}
        bind.execute(
            table.update()
            .where(table.c.id == row["id"])
            .values(
                agent_endpoints_encrypted=encrypt_agent_endpoints(endpoints),
                agent_address_generations=generations,
            )
        )


def _parse_generations(value) -> dict:
    if isinstance(value, dict):
        return value
    if isinstance(value, str) and value:
        try:
            parsed = json.loads(value)
            return parsed if isinstance(parsed, dict) else {}
        except ValueError:
            return {}
    return {}


def _migrate_down() -> None:
    from app.workspace_node.agent_endpoints import decrypt_agent_endpoints
    from app.workspace_node.registry import encrypt_secret

    bind = op.get_bind()
    table = sa.table(
        "execution_nodes",
        sa.column("id", sa.String(36)),
        sa.column("opencode_url", sa.String(500)),
        sa.column("opencode_username", sa.String(120)),
        sa.column("opencode_password_encrypted", sa.Text()),
        sa.column("address_generation", sa.Integer()),
        sa.column("agent_endpoints_encrypted", sa.Text()),
        sa.column("agent_address_generations", sa.JSON()),
    )
    rows = (
        bind.execute(
            sa.select(
                table.c.id,
                table.c.agent_endpoints_encrypted,
                table.c.agent_address_generations,
            )
        )
        .mappings()
        .all()
    )
    for row in rows:
        try:
            endpoints = decrypt_agent_endpoints(row["agent_endpoints_encrypted"] or "")
        except Exception:
            endpoints = {}
        opencode = endpoints.get("opencode") if isinstance(endpoints, dict) else None
        opencode = opencode if isinstance(opencode, dict) else {}
        generations = _parse_generations(row["agent_address_generations"])
        bind.execute(
            table.update()
            .where(table.c.id == row["id"])
            .values(
                opencode_url=opencode.get("url") or "",
                opencode_username=opencode.get("username") or "opencode",
                opencode_password_encrypted=encrypt_secret(opencode.get("password") or ""),
                address_generation=int(generations.get("opencode") or 1),
            )
        )


def upgrade() -> None:
    with op.batch_alter_table("execution_nodes") as batch:
        batch.add_column(sa.Column("agent_endpoints_encrypted", sa.Text(), nullable=False, server_default=""))
        batch.add_column(sa.Column("agent_address_generations", sa.JSON(), nullable=True))
    if not _offline():
        _migrate_up()
    with op.batch_alter_table("execution_nodes") as batch:
        batch.alter_column("agent_address_generations", existing_type=sa.JSON(), nullable=False)
        batch.drop_column("opencode_url")
        batch.drop_column("opencode_username")
        batch.drop_column("opencode_password_encrypted")
        batch.drop_column("address_generation")


def downgrade() -> None:
    with op.batch_alter_table("execution_nodes") as batch:
        batch.add_column(sa.Column("opencode_url", sa.String(500), nullable=True))
        batch.add_column(sa.Column("opencode_username", sa.String(120), nullable=False, server_default="opencode"))
        batch.add_column(sa.Column("opencode_password_encrypted", sa.Text(), nullable=False, server_default=""))
        batch.add_column(sa.Column("address_generation", sa.Integer(), nullable=False, server_default=sa.text("1")))
    if not _offline():
        _migrate_down()
    with op.batch_alter_table("execution_nodes") as batch:
        batch.alter_column("opencode_url", existing_type=sa.String(500), nullable=False)
        batch.drop_column("agent_address_generations")
        batch.drop_column("agent_endpoints_encrypted")
