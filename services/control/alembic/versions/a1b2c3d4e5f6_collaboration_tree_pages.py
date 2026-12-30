"""Persist V3 version-tree roots and sharded pages."""

import sqlalchemy as sa

from alembic import op

revision = "a1b2c3d4e5f6"
down_revision = "f6c8d9e0f1a2"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.create_table(
        "task_collaboration_tree_pages",
        sa.Column("task_id", sa.String(36), sa.ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False),
        sa.Column("tree_root", sa.String(64), nullable=False),
        sa.Column("page_index", sa.Integer(), nullable=False),
        sa.Column("page_hash", sa.String(64), nullable=False),
        sa.Column("first_path", sa.String(1024), nullable=False),
        sa.Column("last_path", sa.String(1024), nullable=False),
        sa.Column("entry_count", sa.Integer(), nullable=False),
        sa.Column("total_bytes", sa.BigInteger(), nullable=False),
        sa.Column("entries_zstd", sa.LargeBinary(), nullable=False),
        sa.Column("created_at", sa.DateTime(), server_default=sa.func.now(), nullable=False),
        sa.PrimaryKeyConstraint("task_id", "tree_root", "page_index"),
    )
    op.create_index(
        "ix_collaboration_tree_page_hash",
        "task_collaboration_tree_pages",
        ["task_id", "tree_root", "page_hash"],
    )
    op.create_table(
        "task_collaboration_tree_roots",
        sa.Column("task_id", sa.String(36), sa.ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False),
        sa.Column("content_digest", sa.String(64), nullable=False),
        sa.Column("protocol_version", sa.Integer(), nullable=False, server_default="3"),
        sa.Column("repositories_meta_json", sa.JSON(), nullable=False),
        sa.PrimaryKeyConstraint("task_id", "content_digest"),
    )


def downgrade() -> None:
    op.drop_table("task_collaboration_tree_roots")
    op.drop_index("ix_collaboration_tree_page_hash", table_name="task_collaboration_tree_pages")
    op.drop_table("task_collaboration_tree_pages")
