"""Durable collaboration state, immutable manifests and idempotent operations."""

from sqlalchemy import (
    JSON,
    BigInteger,
    Boolean,
    Column,
    DateTime,
    ForeignKey,
    ForeignKeyConstraint,
    Index,
    Integer,
    LargeBinary,
    String,
    UniqueConstraint,
    func,
)

from app.database import Base


class CollaborationState(Base):
    __tablename__ = "task_collaboration_states"

    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), primary_key=True)
    enabled = Column(Boolean, nullable=False, default=False)
    sync_phase = Column(String(32), nullable=False, default="DELIVERY_PENDING")
    state_version = Column(Integer, nullable=False, default=1)
    workspace_revision = Column(Integer, nullable=False, default=0)
    session_generation = Column(Integer, nullable=False)
    session_revision = Column(Integer, nullable=False)
    repository_set_digest = Column(String(64), nullable=False)
    binding_id = Column(String(36), nullable=True)
    driver_user_id = Column(String(36), nullable=True)
    client_id = Column(String(128), nullable=True)
    instance_id = Column(String(128), nullable=True)
    lease_epoch = Column(Integer, nullable=False, default=1)
    lease_expires_at = Column(DateTime, nullable=True)
    snapshot_id = Column(String(36), nullable=True)
    input_snapshot_id = Column(String(36), nullable=True)
    progress_snapshot_id = Column(String(36), nullable=True)
    progress_seq = Column(Integer, nullable=False, default=0)
    final_progress_seq = Column(Integer, nullable=True)
    run_id = Column(String(36), nullable=True)
    execution_epoch = Column(Integer, nullable=False, default=0)
    pending_submission_id = Column(String(36), nullable=True)
    input_submission_id = Column(String(36), nullable=True)
    input_cut_seq = Column(Integer, nullable=True)
    reconciled_revision = Column(Integer, nullable=False, default=0)
    recovery_kind = Column(String(32), nullable=True)
    recovery_message = Column(String(1000), nullable=True)
    recovery_operation_id = Column(String(128), nullable=True)
    restore_operation_id = Column(String(80), nullable=True)
    conflicts_json = Column(JSON, nullable=False, default=list)
    pending_local_changes_json = Column(JSON, nullable=False, default=list)
    updated_at = Column(DateTime, server_default=func.now(), onupdate=func.now(), nullable=False)

    def reset_for_input(self, task, repository_digest: str) -> None:
        """Begin a new input cut without resetting the durable revision or lease epoch."""
        self.enabled = False
        self.binding_id = self.lease_expires_at = None
        self.driver_user_id = self.client_id = self.instance_id = None
        self.input_cut_seq = None
        self.sync_phase = "READY"
        self.session_generation = task.session_generation or 0
        self.session_revision = task.session_revision or 0
        self.repository_set_digest = repository_digest
        self.conflicts_json = []
        self.pending_local_changes_json = []
        self.pending_submission_id = None
        self.input_submission_id = None
        self.run_id = None
        self.progress_seq = 0
        self.progress_snapshot_id = None
        self.final_progress_seq = None
        self.execution_epoch = 0
        self.reconciled_revision = 0
        self.recovery_kind = None
        self.recovery_message = None
        self.recovery_operation_id = None


class CollaborationManifest(Base):
    """One compressed repository inventory per task and content digest."""

    __tablename__ = "task_collaboration_manifests"

    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), primary_key=True)
    content_digest = Column(String(64), primary_key=True)
    repositories_zstd = Column(LargeBinary, nullable=False)


class CollaborationTreePage(Base):
    """One compressed V3 version-tree page, content-addressed by page hash."""

    __tablename__ = "task_collaboration_tree_pages"
    __table_args__ = (Index("ix_collaboration_tree_page_hash", "task_id", "tree_root", "page_hash"),)

    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), primary_key=True)
    tree_root = Column(String(64), primary_key=True)
    page_index = Column(Integer, primary_key=True)
    page_hash = Column(String(64), nullable=False)
    first_path = Column(String(1024), nullable=False)
    last_path = Column(String(1024), nullable=False)
    entry_count = Column(Integer, nullable=False)
    total_bytes = Column(BigInteger, nullable=False)
    entries_zstd = Column(LargeBinary, nullable=False)
    created_at = Column(DateTime, server_default=func.now(), nullable=False)


class CollaborationTreeRoot(Base):
    """Repository tree roots and page summaries for one immutable inventory."""

    __tablename__ = "task_collaboration_tree_roots"

    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), primary_key=True)
    content_digest = Column(String(64), primary_key=True)
    protocol_version = Column(Integer, nullable=False, default=3)
    repositories_meta_json = Column(JSON, nullable=False)


class CollaborationSnapshot(Base):
    __tablename__ = "task_collaboration_snapshots"
    __table_args__ = (
        ForeignKeyConstraint(
            ["task_id", "content_digest"],
            ["task_collaboration_manifests.task_id", "task_collaboration_manifests.content_digest"],
            name="fk_collaboration_snapshot_manifest",
            ondelete="CASCADE",
        ),
        Index("ix_collaboration_snapshot_lookup", "task_id", "content_digest", "source", "created_at", "id"),
    )

    id = Column(String(36), primary_key=True)
    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False, index=True)
    manifest_json = Column(JSON, nullable=False)  # Snapshot metadata; inventory lives in CollaborationManifest.
    content_digest = Column(String(64), nullable=False)
    source = Column(String(32), nullable=False)
    created_at = Column(DateTime, server_default=func.now(), nullable=False)


class CollaborationOperation(Base):
    __tablename__ = "task_collaboration_operations"
    __table_args__ = (UniqueConstraint("task_id", "operation_id", name="uq_collaboration_operation"),)

    id = Column(String(36), primary_key=True)
    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False, index=True)
    operation_id = Column(String(128), nullable=False)
    kind = Column(String(32), nullable=False)
    payload_hash = Column(String(64), nullable=False)
    status = Column(String(24), nullable=False, default="COMPLETED")
    result_json = Column(JSON, nullable=False, default=dict)
    created_at = Column(DateTime, server_default=func.now(), nullable=False)


class CollaborationPerformance(Base):
    """Durable phase timings for the collaboration critical path."""

    __tablename__ = "task_collaboration_performance"
    __table_args__ = (Index("ix_collaboration_performance_trace", "task_id", "trace_id", "created_at"),)

    id = Column(String(36), primary_key=True)
    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False, index=True)
    trace_id = Column(String(128), nullable=False)
    stage = Column(String(64), nullable=False)
    duration_ms = Column(Integer, nullable=False)
    outcome = Column(String(24), nullable=False, default="ok")
    metadata_json = Column(JSON, nullable=False, default=dict)
    created_at = Column(DateTime, server_default=func.now(), nullable=False)


class CollaborationHandoff(Base):
    __tablename__ = "task_collaboration_handoffs"
    __table_args__ = (
        UniqueConstraint("task_id", "operation_id", name="uq_collaboration_handoff"),
        Index("ix_collaboration_handoff_history", "task_id", "created_at", "id"),
    )

    id = Column(String(36), primary_key=True)
    task_id = Column(String(36), ForeignKey("tasks.id", ondelete="CASCADE"), nullable=False, index=True)
    operation_id = Column(String(128), nullable=False)
    submission_id = Column(String(36), nullable=True)
    source = Column(String(32), nullable=False, default="ROUND_SNAPSHOT")
    actor_user_id = Column(String(36), nullable=False)
    client_id = Column(String(128), nullable=False)
    binding_id = Column(String(36), nullable=False)
    lease_epoch = Column(Integer, nullable=False)
    base_snapshot_id = Column(String(36), nullable=False)
    input_snapshot_id = Column(String(36), nullable=False)
    repository_deltas_json = Column(JSON, nullable=False)
    created_at = Column(DateTime, server_default=func.now(), nullable=False)
