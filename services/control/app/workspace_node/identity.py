"""Stable content identity shared with the node and expert decisions."""

import hashlib
import json


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def repository_identity(repo):
    return repo["repository_id"], repo["branch_name"], repo["repo_url"], repo["base_commit_sha"]
