"""Add inbox recipients and outbound transport configuration."""

import sqlalchemy as sa

from alembic import op

revision = "b5530911f142"
down_revision = "8c28af5a0ae2"
branch_labels = None
depends_on = None


def upgrade() -> None:
    with op.batch_alter_table("task_awareness_events") as batch:
        batch.add_column(sa.Column("recipient_user_ids_json", sa.JSON(), nullable=True))
        batch.alter_column("task_id", existing_type=sa.String(36), nullable=True)
        batch.alter_column("workspace_id", existing_type=sa.String(36), nullable=True)
    op.add_column(
        "task_webhook_endpoints", sa.Column("channel_type", sa.String(32), nullable=False, server_default="webhook")
    )
    op.add_column("task_webhook_endpoints", sa.Column("config_json", sa.JSON(), nullable=True))


def downgrade() -> None:
    with op.batch_alter_table("task_awareness_events") as batch:
        batch.alter_column("workspace_id", existing_type=sa.String(36), nullable=False)
        batch.alter_column("task_id", existing_type=sa.String(36), nullable=False)
        batch.drop_column("recipient_user_ids_json")
    with op.batch_alter_table("task_webhook_endpoints") as batch:
        batch.drop_column("config_json")
        batch.drop_column("channel_type")
