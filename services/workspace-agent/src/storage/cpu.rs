//! Resolve per-group CPU accounting in both host and nested cgroup namespaces.
use super::*;
pub(super) fn affinity() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: sched_getaffinity populates exactly the supplied CPU set on success.
        let mut cpus = std::mem::MaybeUninit::<libc::cpu_set_t>::zeroed();
        unsafe {
            if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), cpus.as_mut_ptr())
                == 0
            {
                let count = libc::CPU_COUNT(&cpus.assume_init());
                if count > 0 && i64::from(count) < libc::sysconf(libc::_SC_NPROCESSORS_ONLN) as i64
                {
                    return Some(f64::from(count));
                }
            }
        }
    }
    None
}
fn mounts(proc: &Path) -> Result<BTreeMap<String, (PathBuf, PathBuf)>> {
    let mut groups = BTreeMap::new();
    let members = fs::read_to_string(proc.join("cgroup"))?;
    for row in members.lines() {
        let fields: Vec<_> = row.splitn(3, ':').collect();
        if let [_, controllers, path] = fields[..] {
            if path.split('/').any(|s| s == "..") || !path.starts_with('/') {
                continue;
            }
            for k in controllers.split(',') {
                groups.insert(k, path);
            }
        }
    }
    let mut maps = BTreeMap::new();
    let unescape = |s: &str| {
        s.replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\")
    };
    for row in fs::read_to_string(proc.join("mountinfo"))?.lines() {
        let Some((mount, desc)) = row.split_once(" - ") else {
            continue;
        };
        let fields = mount.split_whitespace().collect::<Vec<_>>();
        let options = desc.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 5 || options.len() < 3 {
            continue;
        }
        let controllers = match options[0] {
            "cgroup2" => "",
            "cgroup" => options[2],
            _ => continue,
        };
        let root = unescape(fields[3]);
        let target = PathBuf::from(unescape(fields[4]));
        for k in controllers.split(',') {
            if let Some(membership) = groups.get(k) {
                let rel = Path::new(membership)
                    .strip_prefix(&root)
                    .or_else(|_| Path::new(membership).strip_prefix("/"))?;
                let leaf = target.join(rel);
                if leaf.is_dir() {
                    maps.insert(k.to_owned(), (leaf, target.clone()));
                }
            }
        }
    }
    Ok(maps)
}
fn quota(dir: &Path, usage: &Path, v2: bool, affinity: Option<f64>) -> Option<(u64, f64)> {
    let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
    let number = |name: &str| read(name)?.trim().parse::<i64>().ok();
    let (used, limit, period) = if v2 {
        let limit = read("cpu.max").unwrap_or_else(|| "max 100000".to_owned());
        let (a, b) = limit.trim().split_once(' ')?;
        let used = read("cpu.stat")?
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec ")?.parse::<u64>().ok())?;
        (
            used,
            if a == "max" { -1 } else { a.parse().ok()? },
            b.parse::<i64>().ok()?,
        )
    } else {
        let ns = read("cpuacct.usage")
            .or_else(|| fs::read_to_string(usage.join("cpuacct.usage")).ok())?;
        (
            ns.trim().parse::<u64>().ok()? / 1000,
            number("cpu.cfs_quota_us")?,
            number("cpu.cfs_period_us")?,
        )
    };
    let cpus = if limit < 0 {
        affinity?
    } else {
        (limit as f64 / period as f64).min(affinity.unwrap_or(f64::INFINITY))
    };
    (period > 0 && cpus > 0.).then_some((used, cpus))
}
pub(super) fn counters(
    proc: &Path,
    affinity: Option<f64>,
) -> Result<BTreeMap<PathBuf, (u64, f64)>> {
    let mut values = BTreeMap::new();
    let groups = mounts(proc)?;
    for controller in ["", "cpu"] {
        let Some((leaf, mount)) = groups.get(controller) else {
            continue;
        };
        let v2 = controller.is_empty();
        let usage = if v2 {
            leaf
        } else {
            let Some((path, _)) = groups.get("cpuacct") else {
                continue;
            };
            path
        };
        for dir in leaf.ancestors().take_while(|p| p.starts_with(mount)) {
            if let Some(pair) = quota(dir, usage, v2, if dir == leaf { affinity } else { None }) {
                values.insert(dir.to_owned(), pair);
            }
        }
        if !values.is_empty() {
            break;
        }
    }
    Ok(values)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ancestor_budgets_and_private_cpuacct_mounts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mount = root.path().join("mount");
        let parent = mount.join("tenant");
        let leaf = parent.join("agent");
        fs::create_dir_all(&leaf)?;
        let directory = mount.to_string_lossy().replace(' ', "\\040");
        fs::write(root.path().join("cgroup"), "0::/group/tenant/agent\n")?;
        fs::write(
            root.path().join("mountinfo"),
            format!("30 12 0:28 /group {directory} rw - cgroup2 cgroup rw\n"),
        )?;
        fs::write(leaf.join("cpu.max"), "max 100000")?;
        fs::write(leaf.join("cpu.stat"), "usage_usec 200000\n")?;
        fs::write(parent.join("cpu.max"), "150000 100000")?;
        fs::write(parent.join("cpu.stat"), "usage_usec 1400000\n")?;
        assert_eq!(
            counters(root.path(), None)?,
            BTreeMap::from([(parent, (1_400_000, 1.5))])
        );
        assert_eq!(counters(root.path(), Some(1.))?[&leaf], (200_000, 1.));
        fs::write(root.path().join("cgroup"), "3:cpu,cpuacct:/\n")?;
        fs::write(
            root.path().join("mountinfo"),
            format!("30 12 0:28 /container {directory} rw - cgroup cgroup rw,cpu,cpuacct\n"),
        )?;
        fs::write(mount.join("cpuacct.usage"), "450000000\n")?;
        fs::write(mount.join("cpu.cfs_quota_us"), "50000")?;
        fs::write(mount.join("cpu.cfs_period_us"), "100000")?;
        assert_eq!(counters(root.path(), None)?[&mount], (450_000, 0.5));
        Ok(())
    }
}
