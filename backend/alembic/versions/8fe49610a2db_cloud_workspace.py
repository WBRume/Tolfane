"""A versioned cloud workspace can exist without a desktop lease."""

import sqlalchemy as sa

from alembic import op

revision = "8fe49610a2db"
down_revision = "5ee702fb6c49"
branch_labels = None
depends_on = None

_FIELDS = {
    "binding_id": sa.String(36),
    "driver_user_id": sa.String(36),
    "client_id": sa.String(128),
    "instance_id": sa.String(128),
    "lease_expires_at": sa.DateTime(),
}


def _nullable(value):
    with op.batch_alter_table("task_collaboration_states") as table:
        for name, datatype in _FIELDS.items():
            table.alter_column(name, existing_type=datatype, nullable=value)


def upgrade():
    _nullable(True)


def downgrade():
    # Refuse a lossy downgrade while unbound workspaces exist.
    _nullable(False)
