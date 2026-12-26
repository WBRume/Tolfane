use crate::{server, Node};
use anyhow::{ensure, Context, Result};
use std::{env, net::SocketAddr, path::PathBuf};

pub struct Settings {
    pub root: PathBuf,
    pub strategy: String,
    pub id: String,
    pub template_limit: usize,
    pub bind: SocketAddr,
    pub token: String,
    pub joint_token: String,
    pub tool_url: String,
    pub workers: usize,
    pub retention_hours: u64,
    pub gc_interval: u64,
}
fn var(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_owned())
}
impl Settings {
    #[cfg(test)]
    pub fn testing(root: PathBuf, strategy: &str) -> Self {
        Self {
            root,
            strategy: strategy.to_owned(),
            id: "test-node".into(),
            template_limit: 2,
            bind: "127.0.0.1:0".parse().unwrap(),
            token: uuid::Uuid::new_v4().simple().to_string(),
            joint_token: uuid::Uuid::new_v4().simple().to_string(),
            tool_url: "http://127.0.0.1".into(),
            workers: 3,
            retention_hours: 168,
            gc_interval: 60,
        }
    }
    pub fn load() -> Result<Self> {
        let token = env::var("WORKSPACE_AGENT_TOKEN").context("missing management credential")?;
        let joint_token = var("WORKSPACE_JOINT_TOKEN", "");
        ensure!(
            token.len() >= 32 && token.bytes().all(|b| b.is_ascii_graphic()),
            "management token requires at least 32 bytes"
        );
        ensure!(
            joint_token.is_empty()
                || (joint_token.len() >= 32
                    && token != joint_token
                    && joint_token.bytes().all(|b| b.is_ascii_graphic())),
            "joint credential must be separate"
        );
        let id = var("WORKSPACE_NODE_ID", "default");
        crate::segment(&id)?;
        let root =
            workspace_core::absolute(PathBuf::from(env::var("WORKSPACE_DATA_ROOT")?).as_path())?;
        ensure!(root.parent().is_some(), "dedicated root required");
        let strategy = var("WORKSPACE_STORAGE_STRATEGY", "worktree");
        ensure!(
            strategy == "worktree" || (cfg!(target_os = "linux") && strategy == "xfs_reflink"),
            "invalid storage strategy"
        );
        ensure!(
            joint_token.is_empty() || strategy == "xfs_reflink",
            "joint tools require XFS"
        );
        #[cfg(target_os = "linux")]
        ensure!(
            joint_token.is_empty() || unsafe { libc::geteuid() } != 0,
            "joint tools require an unprivileged service account"
        );
        let tool_url = var("WORKSPACE_AGENT_TOOL_URL", "http://127.0.0.1:8098");
        let u = url::Url::parse(&tool_url)?;
        ensure!(
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
                && u.fragment().is_none()
                && u.query().is_none(),
            "invalid callback base"
        );
        let bind: SocketAddr = var("WORKSPACE_AGENT_BIND", "127.0.0.1:8098").parse()?;
        ensure!(
            joint_token.is_empty() || !bind.ip().is_unspecified(),
            "bind a specific private address for joint tools"
        );
        Ok(Self {
            root,
            strategy,
            id,
            token,
            joint_token,
            tool_url,
            template_limit: var("WORKSPACE_TEMPLATE_LIMIT", "6")
                .parse::<usize>()?
                .clamp(1, 32),
            bind,
            workers: var("WORKSPACE_PARALLELISM", "6")
                .parse::<usize>()?
                .clamp(1, 64),
            retention_hours: var("WORKSPACE_AGENT_RECEIPT_TTL_HOURS", "168")
                .parse::<u64>()?
                .clamp(1, 8760),
            gc_interval: var("WORKSPACE_REPO_GC_LIGHT_INTERVAL_SECONDS", "60")
                .parse::<u64>()?
                .max(5),
        })
    }
    pub async fn serve(self) -> Result<()> {
        let bind = self.bind;
        let node = Node::open(self)?;
        server::serve(node, bind).await
    }
}
