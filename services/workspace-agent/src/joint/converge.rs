//! A last Read is a historical observation. Once the writers stop, refresh
//! their disposable directories from the final independently installed heads.
//! Never alter a tool's live input or promote a joint file to an author delta.
use super::*;

#[cfg(target_os = "linux")]
struct Journal<'a>(&'a Node, &'a str);
#[cfg(target_os = "linux")]
impl Drop for Journal<'_> {
    fn drop(&mut self) {
        watch::forget(self.0, self.1);
    }
}

fn settled(plan: &Plan) -> bool {
    plan.members.iter().all(|a| {
        !a.open
            && a.call.is_none()
            && a.head == a.installed
            && a.failed.is_empty()
            && !a.blocked
            && a.clashes.is_empty()
            && a.proposals.is_empty()
    })
}

pub(super) fn close(node: &Node, owner: &Author) -> Result<()> {
    let plan = owner.plan(node)?;
    #[cfg(target_os = "linux")]
    if owner.document.is_some() || !owner.participating || plan.members.len() < 2 {
        watch::forget(node, &owner.id);
    }
    if owner.document.is_some() || plan.members.len() < 2 || plan.members.iter().any(|a| a.open) {
        return Ok(());
    }
    // Never hold two author locks. Each recipient needs its own repository
    // projection (relative paths and private files can differ across tasks).
    for peer in plan.members.iter().filter(|m| m.participating) {
        let lock = node.lock(&format!("joint.author.{}", peer.id));
        let _guard = lock.lock();
        let Some(raw) = node.get(AUTHOR, &peer.id)? else {
            continue;
        };
        let mut a: Author = serde_json::from_value(raw)?;
        if !a.participating
            || a.job != peer.job
            || a.epoch != peer.epoch
            || a.head != peer.head
            || a.open
        {
            continue;
        }
        #[cfg(target_os = "linux")]
        let _cleanup = Journal(node, &peer.id);
        let current = a.plan(node)?;
        if !settled(&current) {
            continue;
        }
        let base = sessions::anchor(node, &a)?;
        let Ok(layers) = compose::layers(node, &current.members, &a, &base, true) else {
            // Overlaps are handled by the existing evidence/review workflow.
            eprintln!("workspace-phase task={} alignment=held", a.id);
            continue;
        };
        if review::check_view(&a, &layers).is_err() {
            continue;
        }
        let target = compose::view(node, &a, &base, &layers)?;
        if target == a.view {
            continue;
        }
        let before = trees::inventory(&base, &a.view);
        let after = trees::inventory(&base, &target);
        ensure!(
            trees::scan(node, &a, None)? == before,
            "Closed joint view changed"
        );
        let workspace = node.lock(&format!("joint.work.{}", a.workspace));
        let _gate = workspace.lock();
        if !current.fresh(node)? {
            continue;
        }
        if let Err(err) = trees::update(node, &a, &before, &after) {
            trees::reset(node, &a, &base)?;
            return Err(err);
        }
        let prior = std::mem::replace(&mut a.view, target);
        if let Err(err) = a.save(node) {
            a.view = prior;
            trees::reset(node, &a, &base)?;
            return Err(err);
        }

        eprintln!("workspace-phase task={} alignment=refreshed", a.id);
    }
    Ok(())
}
