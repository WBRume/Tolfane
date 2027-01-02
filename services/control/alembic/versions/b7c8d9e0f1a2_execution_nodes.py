"""Register execution nodes for multi-node workspace dispatch."""

import sqlalchemy as sa

from alembic import op

revision = "b7c8d9e0f1a2"
down_revision = "a1b2c3d4e5f6"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.create_table(
        "execution_nodes",
        sa.Column("id", sa.String(36), nullable=False),
        sa.Column("node_id", sa.String(160), nullable=False),
        sa.Column("display_name", sa.String(120), nullable=False),
        sa.Column("description", sa.String(500), server_default="", nullable=False),
        sa.Column("storage_strategy", sa.String(32), server_default="worktree", nullable=False),
        sa.Column("status", sa.String(20), server_default="enabled", nullable=False),
        sa.Column("workspace_agent_url", sa.String(500), nullable=False),
        sa.Column("workspace_agent_token_encrypted", sa.Text(), nullable=False),
        sa.Column("workspace_agent_timeout_seconds", sa.Float(), server_default=sa.text("300"), nullable=False),
        sa.Column("opencode_url", sa.String(500), nullable=False),
        sa.Column("opencode_username", sa.String(120), server_default="opencode", nullable=False),
        sa.Column("opencode_password_encrypted", sa.Text(), server_default="", nullable=False),
        sa.Column("max_workspaces", sa.Integer(), server_default=sa.text("50"), nullable=False),
        sa.Column("max_concurrent_sessions", sa.Integer(), server_default=sa.text("10"), nullable=False),
        sa.Column("data_root", sa.String(500), nullable=True),
        sa.Column("path_style", sa.String(16), nullable=True),
        sa.Column("address_generation", sa.Integer(), server_default=sa.text("1"), nullable=False),
        sa.Column("revision", sa.Integer(), server_default=sa.text("1"), nullable=False),
        sa.Column(
            "updated_by",
            sa.String(36),
            sa.ForeignKey("users.id", ondelete="SET NULL"),
            nullable=True,
        ),
        sa.Column("created_at", sa.DateTime(), server_default=sa.func.now(), nullable=False),
        sa.Column("updated_at", sa.DateTime(), server_default=sa.func.now(), nullable=False),
        sa.CheckConstraint(
            "storage_strategy IN ('worktree', 'xfs_reflink')",
            name="ck_execution_nodes_storage_strategy",
        ),
        sa.CheckConstraint("status IN ('enabled', 'draining', 'disabled')", name="ck_execution_nodes_status"),
        sa.CheckConstraint("workspace_agent_timeout_seconds > 0", name="ck_execution_nodes_timeout_positive"),
        sa.CheckConstraint("max_workspaces >= 1", name="ck_execution_nodes_max_workspaces"),
        sa.CheckConstraint("max_concurrent_sessions >= 1", name="ck_execution_nodes_max_concurrent_sessions"),
        sa.PrimaryKeyConstraint("id"),
    )
    op.create_index("ix_execution_nodes_node_id", "execution_nodes", ["node_id"], unique=True)


def downgrade() -> None:
    op.drop_index("ix_execution_nodes_node_id", table_name="execution_nodes")
    op.drop_table("execution_nodes")
