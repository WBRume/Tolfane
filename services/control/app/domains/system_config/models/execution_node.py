"""Registered execution nodes used for multi-node workspace dispatch."""

import uuid
from datetime import datetime

from sqlalchemy import CheckConstraint, Column, DateTime, Float, ForeignKey, Integer, String, Text, func

from app.database import Base


def _uuid() -> str:
    return str(uuid.uuid4())


class ExecutionNode(Base):
    __tablename__ = "execution_nodes"
    __table_args__ = (
        CheckConstraint(
            "storage_strategy IN ('worktree', 'xfs_reflink')",
            name="ck_execution_nodes_storage_strategy",
        ),
        CheckConstraint("status IN ('enabled', 'draining', 'disabled')", name="ck_execution_nodes_status"),
        CheckConstraint("workspace_agent_timeout_seconds > 0", name="ck_execution_nodes_timeout_positive"),
        CheckConstraint("max_workspaces >= 1", name="ck_execution_nodes_max_workspaces"),
        CheckConstraint("max_concurrent_sessions >= 1", name="ck_execution_nodes_max_concurrent_sessions"),
    )

    id = Column(String(36), primary_key=True, default=_uuid)
    node_id = Column(String(160), unique=True, nullable=False, index=True)
    display_name = Column(String(120), nullable=False)
    description = Column(String(500), nullable=False, default="")
    storage_strategy = Column(String(32), nullable=False, default="worktree")
    status = Column(String(20), nullable=False, default="enabled")
    workspace_agent_url = Column(String(500), nullable=False)
    workspace_agent_token_encrypted = Column(Text, nullable=False)
    workspace_agent_timeout_seconds = Column(Float, nullable=False, default=300.0)
    opencode_url = Column(String(500), nullable=False)
    opencode_username = Column(String(120), nullable=False, default="opencode")
    opencode_password_encrypted = Column(Text, nullable=False, default="")
    max_workspaces = Column(Integer, nullable=False, default=50)
    max_concurrent_sessions = Column(Integer, nullable=False, default=10)
    data_root = Column(String(500), nullable=True)
    path_style = Column(String(16), nullable=True)
    address_generation = Column(Integer, nullable=False, default=1)
    revision = Column(Integer, nullable=False, default=1)
    updated_by = Column(String(36), ForeignKey("users.id", ondelete="SET NULL"), nullable=True)
    created_at = Column(DateTime, nullable=False, default=datetime.utcnow, server_default=func.now())
    updated_at = Column(
        DateTime,
        nullable=False,
        default=datetime.utcnow,
        server_default=func.now(),
        onupdate=datetime.utcnow,
    )
