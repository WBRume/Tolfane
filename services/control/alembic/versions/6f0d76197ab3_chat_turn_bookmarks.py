"""Store personal bookmarks on conversation inputs."""

import sqlalchemy as sa

from alembic import op

revision = "6f0d76197ab3"
down_revision = "b5530911f142"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.create_table(
        "chat_turn_bookmarks",
        sa.Column("message_id", sa.String(36), sa.ForeignKey("chat_messages.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("user_id", sa.String(36), sa.ForeignKey("users.id", ondelete="CASCADE"), primary_key=True),
    )
    op.create_index("ix_chat_turn_bookmarks_user_id", "chat_turn_bookmarks", ["user_id"])


def downgrade() -> None:
    op.drop_index("ix_chat_turn_bookmarks_user_id", table_name="chat_turn_bookmarks")
    op.drop_table("chat_turn_bookmarks")
