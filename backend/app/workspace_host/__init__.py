"""Workspace disk operations for server-side execution nodes."""

READ_ONLY_OPERATIONS = frozenset({"workspace.existing_dirs", "workspace.baselines", "node.stats"})
