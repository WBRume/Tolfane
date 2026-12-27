//! Overlap cold XFS reads. Only the owner of the task lock publishes
//! immutable objects, their manifest and the stamp cache, in that order.
use super::*;

pub(super) const LIMIT: usize = 128;
type Entry = (String, PathBuf, Value);

pub(super) fn drain(
    t: &Task,
    batch: &mut batch::Batch,
    pending: &mut Vec<Entry>,
    files: &mut Value,
    next: &mut Value,
) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let source = &*batch;
    let prepare = |chunk: &[Entry]| -> Result<Vec<_>> {
        let mut out = Vec::with_capacity(chunk.len());
        for (_, path, meta) in chunk {
            t.check()?;
            let file = blobs::open(path)?;
            let before = file.metadata()?;
            ensure!(stamp(&before) == *meta, "file changed before capture");
            let (tmp, hash) = source.small(&file)?;
            ensure!(
                hash.size == before.len() && stamp(&file.metadata()?) == *meta,
                "file changed during capture"
            );
            out.push((tmp, hash, blobs::mode(&before)));
        }
        Ok(out)
    };
    let prepared = if pending.len() < 16 {
        prepare(pending)?
    } else {
        std::thread::scope(|scope| -> Result<Vec<_>> {
            let jobs: Vec<_> = pending
                .chunks(pending.len().div_ceil(8))
                .map(|chunk| scope.spawn(move || prepare(chunk)))
                .collect();
            let mut out = Vec::with_capacity(pending.len());
            for job in jobs {
                out.extend(
                    job.join()
                        .map_err(|_| anyhow::anyhow!("snapshot reader stopped"))??,
                );
            }
            Ok(out)
        })?
    };
    ensure!(prepared.len() == pending.len(), "incomplete snapshot batch");
    for ((key, path, meta), (tmp, hash, mode)) in pending.drain(..).zip(prepared) {
        t.check()?;
        let hash = if let Some(tmp) = tmp {
            batch.stage(t, tmp, hash)?
        } else {
            hash
        };
        ensure!(
            stamp(&absolute(&path)?.symlink_metadata()?) == meta,
            "file changed during capture"
        );
        let item = blobs::entry(&hash, mode);
        next[&key] = json!([meta, item]);
        files[&key] = item;
    }
    Ok(())
}
