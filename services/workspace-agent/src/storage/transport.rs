//! Validate the actual transport as well as the user-supplied address before any Git network operation.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

const HOSTS: &str = "github.com,gitee.com,gitlab.com";

fn remote(value: &str, allowed: &str) -> Result<&'static str> {
    static SCP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[a-zA-Z0-9_][a-zA-Z0-9_.-]*@)?([a-zA-Z0-9][a-zA-Z0-9_.-]*):[a-zA-Z0-9_~/][^\s:\\?#]*$").unwrap()
    });
    static USER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$").unwrap());
    ensure!(
        !value.contains(['\\', '?', '#']) && !value.chars().any(char::is_whitespace),
        "Invalid Git address"
    );
    let (scheme, host, service) = if let Some((_, tail)) = value.split_once("://") {
        let parsed = url::Url::parse(value)?;
        let scheme = match parsed.scheme() {
            "http" => "http",
            "https" => "https",
            "ssh" => "ssh",
            "git" => "git",
            _ => {
                return Err(fault(
                    400,
                    "GIT_PROTOCOL_FORBIDDEN",
                    "不允许使用此 Git 协议。",
                ))
            }
        };
        let authority = tail.split_once('/').context("Missing repository path")?.0;
        let service = if let Some((user, service)) = authority.split_once('@') {
            if scheme != "ssh" || !USER.is_match(user) || parsed.password().is_some() {
                return Err(fault(
                    400,
                    "GIT_INLINE_CREDENTIALS",
                    "请使用执行节点的 Git 凭证，仓库地址中不能包含密码或令牌。",
                ));
            }
            service
        } else {
            authority
        };
        let host = parsed.host_str().context("Missing Git host")?;
        ensure!(
            !host.starts_with('-') && !host.ends_with('.') && parsed.path().len() > 1,
            "Invalid repository"
        );
        // Do not let a URL parser and Git's transport disagree over escaped authorities,
        // non-canonical numeric addresses, or malformed host/port delimiters.
        let (actual, rest) = service
            .split_at_checked(host.len())
            .context("Invalid Git host")?;
        ensure!(
            actual.eq_ignore_ascii_case(host)
                && (rest.is_empty()
                    || rest
                        .strip_prefix(':')
                        .is_some_and(|port| port.parse::<u16>().is_ok_and(|p| p > 0))),
            "Ambiguous Git host"
        );
        (scheme, host.to_owned(), service)
    } else {
        let host = SCP
            .captures(value)
            .and_then(|c| c.get(1))
            .context("Invalid Git remote")?
            .as_str();
        ("ssh", host.to_owned(), host)
    };
    if !allowed.split(',').any(|entry| {
        entry.trim().eq_ignore_ascii_case(&host) || entry.trim().eq_ignore_ascii_case(service)
    }) {
        return Err(fault(
            403,
            "GIT_HOST_FORBIDDEN",
            "当前 Git 主机未列入执行节点的允许列表。",
        ));
    }
    Ok(scheme)
}
fn inspect(node: &Node, value: &str) -> Result<(String, &'static str)> {
    let value = value.trim();
    ensure!(
        !value.is_empty() && !value.starts_with('-') && !value.chars().any(char::is_control),
        "Invalid Git URL"
    );
    if Path::new(value).is_absolute() {
        let p = absolute(Path::new(value))?;
        let imports = child(&node.root, "imports")?;
        ensure!(
            within(&p, &imports) && p != imports && p.is_dir(),
            "Invalid local repository"
        );
        return Ok((pathstr(&p)?.to_owned(), "file"));
    }
    let allowed = std::env::var("WORKSPACE_GIT_HOSTS").unwrap_or_else(|_| HOSTS.to_owned());
    Ok((value.to_owned(), remote(value, &allowed)?))
}
pub fn allowed_url(node: &Node, value: &str) -> Result<String> {
    Ok(inspect(node, value)?.0)
}
pub(super) struct Transport {
    pub(super) position: usize,
    pub(super) url: String,
    pub(super) protocol: &'static str,
}
pub(super) fn resolve(
    node: &Node,
    root: &Path,
    args: &[&str],
    deadline: Option<Instant>,
) -> Result<Option<Transport>> {
    let position = match args.first() {
        Some(&"clone") => args
            .iter()
            .position(|v| *v == "--")
            .map(|i| i + 1)
            .or_else(|| args.len().checked_sub(2)),
        Some(&"fetch" | &"ls-remote") => args
            .iter()
            .position(|v| *v == "--")
            .map(|i| i + 1)
            .or_else(|| {
                args.iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(i, v)| (!v.starts_with('-')).then_some(i))
            }),
        _ => return Ok(None),
    }
    .context("Missing Git remote")?;
    let value = *args.get(position).context("Missing Git address")?;
    let advertised = if value == "origin" {
        git(
            node,
            root,
            &["config", "--local", "--get", "remote.origin.url"],
        )?
    } else {
        value.to_owned()
    };
    let (url, protocol) = inspect(node, &advertised)?;
    // --get-url expands url.*.insteadOf without opening a connection.
    let (ok, bytes) = git_trial(
        node,
        root,
        &[
            "-c",
            "protocol.allow=never",
            "ls-remote",
            "--get-url",
            "--",
            &url,
        ],
        &[],
        &[],
        deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(10)),
    )?;
    let effective = std::str::from_utf8(&bytes)?.trim_end_matches(['\r', '\n']);
    if !ok || effective != url {
        return Err(fault(
            403,
            "GIT_URL_REWRITE",
            "节点的 Git 配置改写了仓库地址。请为该主机配置独立凭证，并取消节点的 insteadOf 规则。",
        ));
    }
    Ok(Some(Transport {
        position,
        url,
        protocol,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosts_and_ssh_identity_are_explicit() {
        for allowed in [
            "https://gitee.com/org/repo.git",
            "git@gitee.com:repo/r.git",
            "ssh://git@gitee.com:22/a.git",
            "https://internal:8443/x",
        ] {
            assert!(
                remote(allowed, "gitee.com,internal:8443").is_ok(),
                "{allowed}"
            );
        }
        for denied in [
            "http://internal:8080/x",
            "https://gitee.com.evil/x",
            "https://user@gitee.com/r",
            "https://git:password@gitee.com/r",
            "https://gitee.com/r?key=secret",
            "ssh://git:password@gitee.com/r",
            "ssh://-x@gitee.com/r",
            "https://%67itee.com/r",
            "https://gitee.com@other/r",
            "git@other:repo",
        ] {
            assert!(
                remote(denied, "gitee.com,internal:8443").is_err(),
                "{denied}"
            );
        }
    }
    #[test]
    fn instead_of_cannot_replace_an_import() {
        let tmp = tempfile::tempdir().unwrap();
        let node = Node::open(crate::Settings::testing(tmp.path().join("n"), "worktree")).unwrap();
        let source = absolute(&node.root.join("imports/source")).unwrap();
        fs::create_dir_all(&source).unwrap();
        let url = pathstr(&source).unwrap();
        git(&node, &source, &["init"]).unwrap();
        git(
            &node,
            &source,
            &["config", "url.https://invalid.test/.insteadOf", url],
        )
        .unwrap();
        assert!(resolve(&node, &source, &["fetch", "--", url], None).is_err());
    }
}
