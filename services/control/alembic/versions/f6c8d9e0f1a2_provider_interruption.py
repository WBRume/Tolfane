"""Separate recoverable model availability from abnormal task interruption."""

from alembic import op

revision = "f6c8d9e0f1a2"
down_revision = "f4a6b7c8d9e0"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.drop_constraint("ck_tasks_interrupt_kind", "tasks", type_="check")
    op.create_check_constraint(
        "ck_tasks_interrupt_kind", "tasks", "interrupt_kind IN ('MANUAL', 'PROVIDER', 'ABNORMAL')"
    )


def downgrade() -> None:
    op.execute("UPDATE tasks SET interrupt_kind = 'ABNORMAL' WHERE interrupt_kind = 'PROVIDER'")
    op.drop_constraint("ck_tasks_interrupt_kind", "tasks", type_="check")
    op.create_check_constraint("ck_tasks_interrupt_kind", "tasks", "interrupt_kind IN ('MANUAL', 'ABNORMAL')")
