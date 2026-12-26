"""Add platform permission to create workspaces."""

import sqlalchemy as sa

from alembic import op

revision = "8c28af5a0ae2"
down_revision = "3469f5b017ae"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.add_column("users", sa.Column("can_create_workspace", sa.Boolean(), nullable=False, server_default=sa.false()))


def downgrade() -> None:
    op.drop_column("users", "can_create_workspace")
