"""Persist collaboration critical-path timings."""

import sqlalchemy as sa

from alembic import op

revision = "f4a6b7c8d9e0"
down_revision = "c6ef9712a04d"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.create_table(
        "task_collaboration_performance",
        sa.Column("id", sa.String(36), primary_key=True),
        sa.Column("task_id", sa.String(36), sa.ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False),
        sa.Column("trace_id", sa.String(128), nullable=False),
        sa.Column("stage", sa.String(64), nullable=False),
        sa.Column("duration_ms", sa.Integer(), nullable=False),
        sa.Column("outcome", sa.String(24), nullable=False, server_default="ok"),
        sa.Column("metadata_json", sa.JSON(), nullable=False, server_default=sa.text("'{}'")),
        sa.Column("created_at", sa.DateTime(), server_default=sa.func.now(), nullable=False),
    )
    op.create_index("ix_task_collaboration_performance_task_id", "task_collaboration_performance", ["task_id"])
    op.create_index(
        "ix_collaboration_performance_trace",
        "task_collaboration_performance",
        ["task_id", "trace_id", "created_at"],
    )


def downgrade() -> None:
    op.drop_index("ix_collaboration_performance_trace", table_name="task_collaboration_performance")
    op.drop_index("ix_task_collaboration_performance_task_id", table_name="task_collaboration_performance")
    op.drop_table("task_collaboration_performance")
