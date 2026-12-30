//! NTFS USN change-journal evidence.
//!
//! USN is only an *additional* hint about which paths changed between two
//! scans. It never authorizes skipping physical inventory, stamp comparison
//! or content reads: every scan still enumerates paths and verifies stamps.
//! When the journal is unreadable (normal non-admin rights on Windows, non
//! NTFS volumes, or non-Windows hosts) the caller falls back to `notify`
//! events, the persistent checkpoint index and physical verification.
//!
//! A saved proof is only usable after validating volume serial, journal id
//! and `first_usn <= saved.next_usn <= current.next_usn`; a rebuild, purge or
//! hole marks the delta incomplete and forces a controlled re-enumeration.
use super::*;

pub const USN_REASON_DATA_OVERWRITE: u32 = 0x0000_0001;
pub const USN_REASON_DATA_EXTEND: u32 = 0x0000_0002;
pub const USN_REASON_DATA_TRUNCATION: u32 = 0x0000_0004;
pub const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
pub const USN_REASON_CLOSE: u32 = 0x8000_0000;
pub const USN_REASON_DATA_MASK: u32 =
    USN_REASON_DATA_OVERWRITE | USN_REASON_DATA_EXTEND | USN_REASON_DATA_TRUNCATION;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsnProof {
    pub volume_serial: u64,
    pub journal_id: u64,
    pub next_usn: i64,
    pub first_usn: i64,
    pub root_file_id: u128,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsnDelta {
    pub changed_paths: BTreeSet<String>,
    pub complete: bool,
    pub reason: Option<String>,
    pub next_proof: Option<UsnProof>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsnAvailability {
    Available,
    Unavailable(String),
}

impl UsnAvailability {
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Unavailable(reason) => Some(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsnRecord {
    pub usn: i64,
    pub length: u32,
    pub file_id: u128,
    pub parent_id: u128,
    pub name: String,
    pub reason: u32,
    pub is_dir: bool,
}

/// Validate that a previously persisted proof can be continued from the
/// current journal state. Journal id alone is not enough: truncation and
/// range holes are rejected as well.
pub fn validate_continuity(
    saved: &UsnProof,
    current: &UsnProof,
) -> std::result::Result<(), &'static str> {
    if saved.volume_serial != current.volume_serial {
        return Err("volume_changed");
    }
    if saved.root_file_id != current.root_file_id {
        return Err("root_changed");
    }
    if saved.journal_id != current.journal_id {
        return Err("journal_id_changed");
    }
    if current.next_usn < current.first_usn {
        return Err("journal_invalid");
    }
    if saved.next_usn < saved.first_usn {
        return Err("saved_proof_invalid");
    }
    if saved.next_usn < current.first_usn {
        return Err("journal_truncated");
    }
    if saved.next_usn > current.next_usn {
        return Err("journal_range_hole");
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct UsnReplayer {
    root: u128,
    dirs: BTreeMap<u128, String>,
    pending_renames: BTreeMap<u128, String>,
    open_writes: BTreeSet<u128>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnknownParent {
    Incomplete,
    Outside,
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn replace_prefix(path: &str, old: &str, new: &str) -> Option<String> {
    if path == old {
        return Some(new.to_owned());
    }
    let rest = path.strip_prefix(old)?.strip_prefix('/')?;
    Some(join(new, rest))
}

impl UsnReplayer {
    pub fn new(root_file_id: u128, mut dirs: BTreeMap<u128, String>) -> Self {
        dirs.insert(root_file_id, String::new());
        Self {
            root: root_file_id,
            dirs,
            pending_renames: BTreeMap::new(),
            open_writes: BTreeSet::new(),
        }
    }

    pub fn open_writes(&self) -> &BTreeSet<u128> {
        &self.open_writes
    }

    pub fn pending_renames(&self) -> &BTreeMap<u128, String> {
        &self.pending_renames
    }

    /// Replay records from `saved.next_usn` up to `final_next_usn`. Any gap,
    /// unknown parent, unmatched rename half or unclosed write marks the
    /// delta incomplete so the caller performs a controlled re-enumeration.
    pub fn replay(
        &mut self,
        saved: &UsnProof,
        records: &[UsnRecord],
        final_next_usn: i64,
    ) -> UsnDelta {
        self.run(saved, records, final_next_usn, UnknownParent::Incomplete)
    }

    /// Variant used after a filesystem directory refresh proved that an
    /// unknown parent lies outside the repository root: foreign volume churn
    /// is ignored instead of tainting every delta. Unknown parents that are
    /// still unresolvable after a full refresh can only be foreign.
    pub(crate) fn replay_dropping_outside(
        &mut self,
        saved: &UsnProof,
        records: &[UsnRecord],
        final_next_usn: i64,
    ) -> UsnDelta {
        self.run(saved, records, final_next_usn, UnknownParent::Outside)
    }

    fn parent_path(&mut self, parent: u128) -> Option<String> {
        if parent == self.root {
            return Some(String::new());
        }
        self.dirs.get(&parent).cloned()
    }

    fn rename_dir(&mut self, old: &str, new: &str) {
        if old.is_empty() || old == new {
            if old.is_empty() {
                self.dirs.insert(self.root, String::new());
            }
            return;
        }
        for value in self.dirs.values_mut() {
            if let Some(next) = replace_prefix(value, old, new) {
                *value = next;
            }
        }
        for value in self.pending_renames.values_mut() {
            if let Some(next) = replace_prefix(value, old, new) {
                *value = next;
            }
        }
    }

    fn run(
        &mut self,
        saved: &UsnProof,
        records: &[UsnRecord],
        final_next_usn: i64,
        unknown: UnknownParent,
    ) -> UsnDelta {
        let mut complete = true;
        let mut reason: Option<String> = None;
        let mut changed = BTreeSet::new();
        let fail = |reason_: &str, complete: &mut bool, reason: &mut Option<String>| {
            if *complete {
                *complete = false;
                *reason = Some(reason_.to_owned());
            }
        };
        let mut expected = saved.next_usn;
        for record in records {
            if record.usn < expected {
                // Already covered by the saved proof (overlapping read start).
                continue;
            }
            if record.usn > expected {
                fail("record_gap", &mut complete, &mut reason);
            }
            expected = record.usn.saturating_add(i64::from(record.length.max(1)));
            let old_flag = record.reason & USN_REASON_RENAME_OLD_NAME != 0;
            let new_flag = record.reason & USN_REASON_RENAME_NEW_NAME != 0;
            if old_flag || new_flag {
                let mut skip = false;
                if old_flag {
                    match self.parent_path(record.parent_id) {
                        Some(parent) => {
                            let old = join(&parent, &record.name);
                            if record.is_dir {
                                changed.insert(format!("{old}/"));
                            } else {
                                changed.insert(old.clone());
                            }
                            self.pending_renames.insert(record.file_id, old);
                        }
                        None => {
                            if unknown == UnknownParent::Incomplete {
                                fail("missing_parent", &mut complete, &mut reason);
                            }
                            if !new_flag {
                                skip = true;
                            }
                        }
                    }
                }
                if new_flag && !skip {
                    match self.parent_path(record.parent_id) {
                        Some(parent) => {
                            let new = join(&parent, &record.name);
                            let old = self.pending_renames.remove(&record.file_id);
                            if old.is_none() && !old_flag {
                                fail("missing_rename_old", &mut complete, &mut reason);
                            }
                            if record.is_dir {
                                if let Some(prev) =
                                    old.or_else(|| self.dirs.get(&record.file_id).cloned())
                                {
                                    self.rename_dir(&prev, &new);
                                }
                                self.dirs.insert(record.file_id, new.clone());
                                changed.insert(format!("{new}/"));
                            } else {
                                changed.insert(new);
                            }
                        }
                        None => {
                            if unknown == UnknownParent::Incomplete {
                                fail("missing_parent", &mut complete, &mut reason);
                            }
                            // Keep a pending old half pending so the pair
                            // remains unmatched; otherwise this rename belongs
                            // to another subtree and is simply skipped.
                            skip = !self.pending_renames.contains_key(&record.file_id);
                        }
                    }
                }
                if skip {
                    continue;
                }
            } else {
                match self.parent_path(record.parent_id) {
                    Some(parent) => {
                        let path = join(&parent, &record.name);
                        if record.is_dir {
                            let deleted = record.reason & USN_REASON_FILE_DELETE != 0;
                            let created = record.reason & USN_REASON_FILE_CREATE != 0;
                            if !deleted || created {
                                self.dirs.insert(record.file_id, path.clone());
                            }
                            changed.insert(format!("{path}/"));
                        } else {
                            changed.insert(path);
                        }
                    }
                    None => {
                        if unknown == UnknownParent::Incomplete {
                            fail("missing_parent", &mut complete, &mut reason);
                        }
                        continue;
                    }
                }
            }
            if record.reason & USN_REASON_CLOSE != 0 {
                self.open_writes.remove(&record.file_id);
            } else if record.reason & USN_REASON_DATA_MASK != 0 {
                self.open_writes.insert(record.file_id);
            }
        }
        if final_next_usn < expected {
            fail("journal_rewound", &mut complete, &mut reason);
        } else if final_next_usn > expected {
            fail("record_gap", &mut complete, &mut reason);
        }
        if !self.pending_renames.is_empty() {
            fail("unmatched_rename", &mut complete, &mut reason);
        }
        if !self.open_writes.is_empty() {
            fail("unclosed_write", &mut complete, &mut reason);
        }
        let next_proof = (final_next_usn >= saved.next_usn && final_next_usn >= expected)
            .then_some(UsnProof {
                next_usn: final_next_usn,
                ..*saved
            });
        UsnDelta {
            changed_paths: changed,
            complete,
            reason,
            next_proof,
        }
    }
}

fn hex_u128(value: u128) -> String {
    format!("{value:032x}")
}

fn parse_hex_u128(value: &str) -> Option<u128> {
    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(value, 16).ok()
}

fn proof_to_json(proof: &UsnProof) -> Value {
    json!({
        "volume_serial": proof.volume_serial.to_string(),
        "journal_id": proof.journal_id.to_string(),
        "next_usn": proof.next_usn,
        "first_usn": proof.first_usn,
        "root_file_id": hex_u128(proof.root_file_id),
    })
}

fn proof_from_json(v: &Value) -> Option<UsnProof> {
    Some(UsnProof {
        volume_serial: v["volume_serial"].as_str()?.parse().ok()?,
        journal_id: v["journal_id"].as_str()?.parse().ok()?,
        next_usn: v["next_usn"].as_i64()?,
        first_usn: v["first_usn"].as_i64()?,
        root_file_id: parse_hex_u128(v["root_file_id"].as_str()?)?,
    })
}

/// Per-repository USN tracker cached in `scan::Index`.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Tracker {
    scope: String,
    path: Option<PathBuf>,
    saved: Option<UsnProof>,
    replayer: Option<UsnReplayer>,
    unavailable: Option<UsnAvailability>,
    #[cfg(windows)]
    volume: Option<native::Volume>,
}

/// Which evidence class a scan used for a repository. All classes still run
/// the full physical inventory and stamp verification.
#[derive(Clone, Debug)]
pub enum Evidence {
    /// Continuous journal delta from the saved proof was complete.
    Usn(UsnDelta),
    /// Continuous watcher notifications + checkpoint + physical verification.
    Notify(String),
    /// No trustworthy delta: controlled full re-enumeration (and full reads).
    FullRescan(String),
}

impl Tracker {
    pub fn new(objects_dir: &Path, task: &str, r: &Value) -> Self {
        let scope = sha(json!([
            "usn-1",
            task,
            rid(r),
            r["generation"],
            r["local_worktree_path"],
            r["git_dir"],
            r["common_git_dir"],
            r["task_branch"]
        ])
        .to_string());
        let name = sha(json!([task, rid(r)]).to_string());
        let path = child(objects_dir, &format!("indexes/{name}.usn")).ok();
        let mut tracker = Self {
            scope,
            path,
            saved: None,
            replayer: None,
            unavailable: None,
            #[cfg(windows)]
            volume: None,
        };
        tracker.load();
        tracker
    }

    fn load(&mut self) {
        let Some(path) = &self.path else { return };
        let Ok(v) = read(path) else { return };
        if v["version"] != 1 || v["scope"] != json!(self.scope) {
            return;
        }
        if let Some(proof) = proof_from_json(&v["proof"]) {
            self.saved = Some(proof);
        }
    }

    fn save(&self) {
        let (Some(path), Some(proof)) = (&self.path, &self.saved) else {
            return;
        };
        let v = json!({"version":1,"scope":self.scope,"proof":proof_to_json(proof)});
        if let Ok(bytes) = serde_json::to_vec(&v) {
            // Evidence cache only: a failed write forces a safe full rescan.
            let _ = atomic(path, bytes);
        }
    }

    pub fn availability(&self) -> UsnAvailability {
        if let Some(v) = &self.unavailable {
            return v.clone();
        }
        #[cfg(windows)]
        {
            if self.volume.is_some() {
                return UsnAvailability::Available;
            }
        }
        UsnAvailability::Unavailable("not_probed".into())
    }

    /// Best-effort probe used by diagnostics/tests: opens the volume and
    /// queries the journal once without modifying persisted state.
    #[allow(dead_code)]
    pub fn probe(root: &Path) -> UsnAvailability {
        #[cfg(windows)]
        {
            match native::Volume::open(root) {
                Ok(v) => {
                    drop(v);
                    UsnAvailability::Available
                }
                Err(avail) => avail,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            UsnAvailability::Unavailable("non_windows".into())
        }
    }

    /// Persist the advanced proof after the scan that used it succeeded. A
    /// failed scan must be able to replay the same range next time.
    pub fn persist(&self) {
        self.save();
    }

    /// Poll journal evidence since the persisted proof. Never returns an
    /// error: every failure degrades to `Notify` or `FullRescan` so the caller
    /// continues with physical verification.
    pub fn observe(&mut self, root: &Path) -> Evidence {
        if let Some(UsnAvailability::Unavailable(reason)) = &self.unavailable {
            return Evidence::Notify(reason.clone());
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            self.unavailable = Some(UsnAvailability::Unavailable("non_windows".into()));
            Evidence::Notify("non_windows".into())
        }
        #[cfg(windows)]
        {
            if self.volume.is_none() {
                match native::Volume::open(root) {
                    Ok(v) => self.volume = Some(v),
                    Err(avail) => {
                        let reason = avail.reason().unwrap_or("unavailable").to_owned();
                        if matches!(reason.as_str(), "access_denied" | "not_ntfs") {
                            self.unavailable = Some(avail);
                        }
                        return Evidence::Notify(reason);
                    }
                }
            }
            let volume = self.volume.as_mut().expect("volume opened above");
            if let Err(reason) = volume.refresh() {
                if matches!(reason.as_str(), "access_denied" | "not_ntfs") {
                    self.unavailable = Some(UsnAvailability::Unavailable(reason.clone()));
                }
                return Evidence::Notify(reason);
            }
            let current = volume.proof();
            let Some(saved) = self.saved else {
                // First usable observation: establish the baseline proof.
                // This scan itself is a full controlled enumeration.
                self.saved = Some(current);
                return Evidence::FullRescan("bootstrap".into());
            };
            if let Err(reason) = validate_continuity(&saved, &current) {
                // Journal rebuilt, truncated or rewound: discard the old
                // range and restart from the fresh journal state after a
                // controlled full rescan.
                self.saved = Some(current);
                self.replayer = None;
                return Evidence::FullRescan(reason.to_owned());
            }
            if self.replayer.is_none() {
                let dirs = volume.seed_directories(root);
                self.replayer = Some(UsnReplayer::new(current.root_file_id, dirs));
            }
            let (records, final_next) = match volume.read(&current, saved.next_usn) {
                Ok(v) => v,
                Err(reason) => {
                    // The full rescan below covers everything up to the fresh
                    // current.next_usn, so restart from the fresh proof.
                    self.saved = Some(current);
                    return Evidence::FullRescan(reason);
                }
            };
            let base = self.replayer.take().expect("replayer initialized above");
            let mut replayer = base.clone();
            let mut delta = replayer.replay(&saved, &records, final_next);
            if delta.reason.as_deref() == Some("missing_parent") {
                // Refresh known directories from disk once; parents that are
                // still unknown belong to other volumes subtrees and are
                // ignored instead of tainting every delta on a busy volume.
                let mut dirs = volume.seed_directories(root);
                for (id, path) in &replayer.dirs {
                    dirs.entry(*id).or_insert_with(|| path.clone());
                }
                let mut retry = UsnReplayer::new_with_state(
                    current.root_file_id,
                    dirs,
                    replayer.pending_renames().clone(),
                    replayer.open_writes().clone(),
                );
                let second = retry.replay_dropping_outside(&saved, &records, final_next);
                replayer = retry;
                delta = second;
            }
            self.replayer = Some(replayer);
            if let Some(mut proof) = delta.next_proof {
                proof.first_usn = current.first_usn;
                proof.journal_id = current.journal_id;
                proof.volume_serial = current.volume_serial;
                proof.root_file_id = current.root_file_id;
                delta.next_proof = Some(proof);
                self.saved = Some(proof);
            } else {
                self.saved = Some(current);
            }
            if delta.complete {
                Evidence::Usn(delta)
            } else {
                Evidence::FullRescan(
                    delta
                        .reason
                        .clone()
                        .unwrap_or_else(|| "incomplete".to_owned()),
                )
            }
        }
    }
}

impl UsnReplayer {
    fn new_with_state(
        root_file_id: u128,
        mut dirs: BTreeMap<u128, String>,
        pending_renames: BTreeMap<u128, String>,
        open_writes: BTreeSet<u128>,
    ) -> Self {
        dirs.insert(root_file_id, String::new());
        Self {
            root: root_file_id,
            dirs,
            pending_renames,
            open_writes,
        }
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdBothDirectoryInfo, FileIdInfo, GetFileInformationByHandleEx,
        GetVolumeInformationByHandleW, GetVolumePathNameW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_BOTH_DIR_INFO, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00f4;
    const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00bb;
    const ERROR_JOURNAL_DELETE_IN_PROGRESS: i32 = 1178;
    const ERROR_JOURNAL_NOT_ACTIVE: i32 = 1179;
    const ERROR_NO_MORE_FILES: i32 = 18;
    const MAX_SEED_DIRECTORIES: usize = 200_000;
    const READ_BUFFER_BYTES: usize = 64 * 1024;
    const MAX_READ_ROUNDS: usize = 512;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct UsnJournalDataV0 {
        journal_id: u64,
        first_usn: i64,
        next_usn: i64,
        lowest_valid_usn: i64,
        max_usn: i64,
        maximum_size: u64,
        allocation_delta: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ReadUsnJournalDataV0 {
        start_usn: i64,
        reason_mask: u32,
        return_only_on_close: u32,
        timeout: u64,
        bytes_to_wait_for: u64,
        journal_id: u64,
    }

    struct Owned(HANDLE);
    // Windows handles are process-wide kernel object references; access is
    // serialized through `&mut Collaboration` / `&mut Tracker`.
    unsafe impl Send for Owned {}
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
    impl Owned {
        fn new(handle: HANDLE) -> Option<Self> {
            (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Self(handle))
        }
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    fn last_error() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    fn wide_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    fn open_path(
        path: &Path,
        access: u32,
        share: u32,
        flags: u32,
    ) -> std::result::Result<Owned, i32> {
        let w = wide(path);
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                access,
                share,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        Owned::new(handle).ok_or_else(last_error)
    }

    pub struct Volume {
        _handle: Owned,
        root: PathBuf,
        volume_serial: u64,
        root_file_id: u128,
        journal_id: u64,
        first_usn: i64,
        next_usn: i64,
    }

    impl Volume {
        pub fn open(root: &Path) -> std::result::Result<Self, UsnAvailability> {
            let deny = |reason: &str| UsnAvailability::Unavailable(reason.to_owned());
            let root = dunce::canonicalize(root).map_err(|_| deny("root_unavailable"))?;
            let root_w = wide(&root);
            let mut mount = [0u16; 260];
            let ok = unsafe {
                GetVolumePathNameW(root_w.as_ptr(), mount.as_mut_ptr(), mount.len() as u32)
            };
            if ok == 0 {
                return Err(deny("volume_path_unavailable"));
            }
            let mount = wide_to_string(&mount);
            let bytes: Vec<u16> = mount.encode_utf16().collect();
            // Only drive-letter local volumes are supported for now.
            let device = if bytes.len() == 3 && bytes[1] == b':' as u16 && bytes[2] == b'\\' as u16
            {
                format!("\\\\.\\{}:", (bytes[0] as u8) as char)
            } else {
                return Err(deny("unsupported_volume"));
            };
            let root_handle = open_path(
                &root,
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
            .map_err(|_| deny("root_unavailable"))?;
            let mut id: FILE_ID_INFO = Default::default();
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    root_handle.raw(),
                    FileIdInfo,
                    (&mut id as *mut FILE_ID_INFO).cast(),
                    std::mem::size_of::<FILE_ID_INFO>() as u32,
                )
            };
            if ok == 0 {
                return Err(deny("file_id_unavailable"));
            }
            let volume_serial = id.VolumeSerialNumber;
            let mut raw_id = [0u8; 8];
            raw_id.copy_from_slice(&id.FileId.Identifier[..8]);
            let root_file_id = u128::from(u64::from_le_bytes(raw_id));

            let device_w = wide(Path::new(&device));
            let handle = unsafe {
                CreateFileW(
                    device_w.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            let Some(handle) = Owned::new(handle) else {
                let code = last_error();
                return Err(if code == ERROR_ACCESS_DENIED as i32 {
                    deny("access_denied")
                } else {
                    UsnAvailability::Unavailable(format!("volume_open_failed:{code}"))
                });
            };
            let mut fs_name = [0u16; 32];
            let ok = unsafe {
                GetVolumeInformationByHandleW(
                    handle.raw(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fs_name.as_mut_ptr(),
                    fs_name.len() as u32,
                )
            };
            if ok == 0 {
                let code = last_error();
                return Err(if code == ERROR_ACCESS_DENIED as i32 {
                    deny("access_denied")
                } else {
                    UsnAvailability::Unavailable(format!("volume_info_failed:{code}"))
                });
            }
            if !wide_to_string(&fs_name).eq_ignore_ascii_case("NTFS") {
                return Err(deny("not_ntfs"));
            }
            let mut volume = Self {
                _handle: handle,
                root,
                volume_serial,
                root_file_id,
                journal_id: 0,
                first_usn: 0,
                next_usn: 0,
            };
            volume.refresh().map_err(UsnAvailability::Unavailable)?;
            Ok(volume)
        }

        pub fn refresh(&mut self) -> std::result::Result<(), String> {
            let mut data = UsnJournalDataV0::default();
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    self._handle.raw(),
                    FSCTL_QUERY_USN_JOURNAL,
                    std::ptr::null(),
                    0,
                    (&mut data as *mut UsnJournalDataV0).cast(),
                    std::mem::size_of::<UsnJournalDataV0>() as u32,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let code = last_error();
                return Err(match code {
                    x if x == ERROR_ACCESS_DENIED as i32 => "access_denied".to_owned(),
                    ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS => {
                        "journal_inactive".to_owned()
                    }
                    _ => format!("journal_query_failed:{code}"),
                });
            }
            if (returned as usize) < std::mem::size_of::<UsnJournalDataV0>() {
                return Err("journal_query_short".to_owned());
            }
            self.journal_id = data.journal_id;
            self.first_usn = data.first_usn;
            self.next_usn = data.next_usn;
            Ok(())
        }

        pub fn proof(&self) -> UsnProof {
            UsnProof {
                volume_serial: self.volume_serial,
                journal_id: self.journal_id,
                next_usn: self.next_usn,
                first_usn: self.first_usn,
                root_file_id: self.root_file_id,
            }
        }

        pub fn read(
            &self,
            current: &UsnProof,
            start_usn: i64,
        ) -> std::result::Result<(Vec<UsnRecord>, i64), String> {
            if start_usn >= current.next_usn {
                return Ok((Vec::new(), start_usn));
            }
            let mut records = Vec::new();
            let mut cursor = start_usn;
            let mut buffer = vec![0u64; READ_BUFFER_BYTES / 8];
            let mut rounds = 0;
            while cursor < current.next_usn && rounds < MAX_READ_ROUNDS {
                rounds += 1;
                let input = ReadUsnJournalDataV0 {
                    start_usn: cursor,
                    reason_mask: u32::MAX,
                    return_only_on_close: 0,
                    timeout: 0,
                    bytes_to_wait_for: 0,
                    journal_id: current.journal_id,
                };
                let mut returned = 0u32;
                let ok = unsafe {
                    DeviceIoControl(
                        self._handle.raw(),
                        FSCTL_READ_USN_JOURNAL,
                        (&input as *const ReadUsnJournalDataV0).cast(),
                        std::mem::size_of::<ReadUsnJournalDataV0>() as u32,
                        buffer.as_mut_ptr().cast(),
                        READ_BUFFER_BYTES as u32,
                        &mut returned,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    let code = last_error();
                    return Err(format!("journal_read_failed:{code}"));
                }
                let returned = returned as usize;
                if !(8..=READ_BUFFER_BYTES).contains(&returned) {
                    return Err("journal_read_short".to_owned());
                }
                let bytes =
                    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), returned) };
                let next = i64::from_ne_bytes(bytes[..8].try_into().unwrap());
                let mut offset = 8usize;
                while offset + 60 <= bytes.len() {
                    let u32_at =
                        |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
                    let u16_at =
                        |at: usize| u16::from_ne_bytes(bytes[at..at + 2].try_into().unwrap());
                    let record_length = u32_at(offset) as usize;
                    let major = u16_at(offset + 4);
                    if major != 2 || record_length < 60 || offset + record_length > bytes.len() {
                        return Err("journal_record_invalid".to_owned());
                    }
                    let file_ref =
                        u64::from_ne_bytes(bytes[offset + 8..offset + 16].try_into().unwrap());
                    let parent_ref =
                        u64::from_ne_bytes(bytes[offset + 16..offset + 24].try_into().unwrap());
                    let usn =
                        i64::from_ne_bytes(bytes[offset + 24..offset + 32].try_into().unwrap());
                    let reason =
                        u32::from_ne_bytes(bytes[offset + 40..offset + 44].try_into().unwrap());
                    let attrs =
                        u32::from_ne_bytes(bytes[offset + 52..offset + 56].try_into().unwrap());
                    let name_len = u16_at(offset + 56) as usize;
                    let name_off = u16_at(offset + 58) as usize;
                    if name_len % 2 != 0 || name_off < 60 || name_off + name_len > record_length {
                        return Err("journal_record_invalid".to_owned());
                    }
                    let units = unsafe {
                        std::slice::from_raw_parts(
                            bytes.as_ptr().add(offset + name_off).cast::<u16>(),
                            name_len / 2,
                        )
                    };
                    let name = String::from_utf16_lossy(units);
                    records.push(UsnRecord {
                        usn,
                        length: record_length as u32,
                        file_id: u128::from(file_ref),
                        parent_id: u128::from(parent_ref),
                        name,
                        reason,
                        is_dir: attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
                    });
                    offset += record_length;
                }
                let next_cursor = next.max(cursor);
                if next_cursor == cursor && cursor < current.next_usn {
                    // No progress while the journal claims a later next USN:
                    // report the gap so replay marks it incomplete.
                    return Ok((records, current.next_usn.max(cursor)));
                }
                cursor = next_cursor;
            }
            let final_next = if cursor < current.next_usn {
                current.next_usn
            } else {
                cursor
            };
            Ok((records, final_next))
        }

        /// Walk directories under `root` and map NTFS file ids to relative
        /// paths. Private directories excluded from every manifest are skipped.
        pub fn seed_directories(&self, _root: &Path) -> BTreeMap<u128, String> {
            let mut out = BTreeMap::new();
            out.insert(self.root_file_id, String::new());
            let mut stack: Vec<(PathBuf, String)> = vec![(self.root.clone(), String::new())];
            while let Some((path, rel)) = stack.pop() {
                if out.len() >= MAX_SEED_DIRECTORIES {
                    break;
                }
                let Ok(handle) = open_path(
                    &path,
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ) else {
                    continue;
                };
                let mut buffer = vec![0u64; 8192];
                loop {
                    let ok = unsafe {
                        GetFileInformationByHandleEx(
                            handle.raw(),
                            FileIdBothDirectoryInfo,
                            buffer.as_mut_ptr().cast(),
                            (buffer.len() * 8) as u32,
                        )
                    };
                    if ok == 0 {
                        let code = last_error();
                        if code == ERROR_NO_MORE_FILES {
                            break;
                        }
                        break;
                    }
                    let raw = unsafe {
                        std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8)
                    };
                    let mut offset = 0usize;
                    loop {
                        const NAME: usize = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
                        if offset % 8 != 0
                            || offset + std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>() > raw.len()
                        {
                            break;
                        }
                        let ptr = unsafe { raw.as_ptr().add(offset) };
                        let entry = unsafe { &*ptr.cast::<FILE_ID_BOTH_DIR_INFO>() };
                        let len = entry.FileNameLength as usize;
                        if len % 2 != 0 || offset + NAME + len > raw.len() {
                            break;
                        }
                        let units = unsafe {
                            std::slice::from_raw_parts(ptr.add(NAME).cast::<u16>(), len / 2)
                        };
                        let name = String::from_utf16_lossy(units);
                        if name != "." && name != ".." {
                            let is_dir = entry.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                            let reparse = entry.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                            if is_dir && !reparse && !super::super::private(&name) {
                                let child = join(&rel, &name);
                                let id = u128::from(entry.FileId as u64);
                                out.entry(id).or_insert_with(|| child.clone());
                                stack.push((path.join(&name), child));
                            }
                        }
                        if entry.NextEntryOffset == 0 {
                            break;
                        }
                        offset += entry.NextEntryOffset as usize;
                    }
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof(next: i64) -> UsnProof {
        UsnProof {
            volume_serial: 7,
            journal_id: 9,
            next_usn: next,
            first_usn: 50,
            root_file_id: 1,
        }
    }

    fn record(usn: i64, length: u32, id: u128, parent: u128, name: &str, reason: u32) -> UsnRecord {
        UsnRecord {
            usn,
            length,
            file_id: id,
            parent_id: parent,
            name: name.to_owned(),
            reason,
            is_dir: false,
        }
    }

    fn dirs() -> BTreeMap<u128, String> {
        BTreeMap::from([(1u128, String::new()), (10u128, "src".to_owned())])
    }

    #[test]
    fn continuity_rejects_rebuild_truncation_hole_and_range_inversion() {
        let saved = UsnProof {
            next_usn: 100,
            first_usn: 10,
            ..proof(100)
        };
        let ok = UsnProof {
            next_usn: 200,
            first_usn: 50,
            ..saved
        };
        assert_eq!(validate_continuity(&saved, &ok), Ok(()));
        // Same ranges, rebuilt journal: only the journal id changed.
        assert_eq!(
            validate_continuity(
                &saved,
                &UsnProof {
                    journal_id: 10,
                    ..ok
                }
            ),
            Err("journal_id_changed")
        );
        // Journal purged past our saved cursor.
        assert_eq!(
            validate_continuity(
                &saved,
                &UsnProof {
                    first_usn: 101,
                    ..ok
                }
            ),
            Err("journal_truncated")
        );
        assert_eq!(
            validate_continuity(
                &UsnProof {
                    next_usn: 60,
                    first_usn: 10,
                    ..saved
                },
                &UsnProof {
                    first_usn: 80,
                    ..ok
                }
            ),
            Err("journal_truncated")
        );
        // Saved cursor ahead of the current journal end: range hole.
        assert_eq!(
            validate_continuity(&saved, &UsnProof { next_usn: 99, ..ok }),
            Err("journal_range_hole")
        );
        assert_eq!(
            validate_continuity(
                &saved,
                &UsnProof {
                    volume_serial: 8,
                    ..ok
                }
            ),
            Err("volume_changed")
        );
        assert_eq!(
            validate_continuity(
                &saved,
                &UsnProof {
                    root_file_id: 2,
                    ..ok
                }
            ),
            Err("root_changed")
        );
        assert_eq!(
            validate_continuity(
                &saved,
                &UsnProof {
                    first_usn: 300,
                    next_usn: 200,
                    ..ok
                }
            ),
            Err("journal_invalid")
        );
        assert_eq!(
            validate_continuity(
                &UsnProof {
                    first_usn: 150,
                    ..saved
                },
                &ok
            ),
            Err("saved_proof_invalid")
        );
    }

    #[test]
    fn replay_continuous_and_rename_tracks_both_ends() {
        let saved = proof(100);
        let mut replayer = UsnReplayer::new(1, dirs());
        let records = [
            record(
                100,
                40,
                1001,
                10,
                "a.txt",
                USN_REASON_DATA_OVERWRITE | USN_REASON_CLOSE,
            ),
            record(140, 40, 1001, 10, "a.txt", USN_REASON_RENAME_OLD_NAME),
            record(180, 40, 1001, 1, "b.txt", USN_REASON_RENAME_NEW_NAME),
        ];
        let delta = replayer.replay(&saved, &records, 220);
        assert!(delta.complete, "{:?}", delta.reason);
        assert_eq!(delta.reason, None);
        assert_eq!(
            delta.changed_paths,
            BTreeSet::from(["src/a.txt".to_owned(), "b.txt".to_owned()])
        );
        let next = delta.next_proof.expect("advanced proof");
        assert_eq!((next.next_usn, next.journal_id), (220, saved.journal_id));
        // A second contiguous replay starts exactly where the first ended.
        let delta = replayer.replay(
            &next,
            &[record(
                220,
                40,
                1002,
                1,
                "c.txt",
                USN_REASON_FILE_CREATE | USN_REASON_CLOSE,
            )],
            260,
        );
        assert!(delta.complete);
        assert_eq!(delta.changed_paths, BTreeSet::from(["c.txt".to_owned()]));
        // Empty contiguous range is complete and changes nothing.
        let empty = replayer.replay(
            &UsnProof {
                next_usn: 260,
                ..next
            },
            &[],
            260,
        );
        assert!(empty.complete && empty.changed_paths.is_empty());
        assert_eq!(empty.next_proof.unwrap().next_usn, 260);
    }

    #[test]
    fn replay_record_gap_truncated_range_and_empty_advance_are_incomplete() {
        let saved = proof(100);
        // Jump from 100 to 140 with no records for [100, 140).
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(
            &saved,
            &[record(
                140,
                40,
                1001,
                1,
                "a.txt",
                USN_REASON_DATA_EXTEND | USN_REASON_CLOSE,
            )],
            180,
        );
        assert!(!delta.complete && delta.reason.as_deref() == Some("record_gap"));
        assert!(delta.changed_paths.contains("a.txt"));
        assert_eq!(delta.next_proof.unwrap().next_usn, 180);
        // Journal advanced but zero records returned: also a gap.
        assert_eq!(
            UsnReplayer::new(1, dirs())
                .replay(&saved, &[], 180)
                .reason
                .as_deref(),
            Some("record_gap")
        );
        // Final cursor behind processed records: rewound, never advance proof.
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(
            &saved,
            &[record(
                100,
                40,
                1001,
                1,
                "a.txt",
                USN_REASON_FILE_CREATE | USN_REASON_CLOSE,
            )],
            120,
        );
        assert!(!delta.complete && delta.reason.as_deref() == Some("journal_rewound"));
        assert!(delta.next_proof.is_none());
        // Trailing unread range after valid records.
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(
            &saved,
            &[record(
                100,
                40,
                1001,
                1,
                "a.txt",
                USN_REASON_FILE_CREATE | USN_REASON_CLOSE,
            )],
            160,
        );
        assert!(!delta.complete && delta.reason.as_deref() == Some("record_gap"));
    }

    #[test]
    fn replay_unclosed_write_requires_close_before_complete() {
        let saved = proof(100);
        let mut replayer = UsnReplayer::new(1, dirs());
        let open = record(100, 40, 1001, 10, "a.txt", USN_REASON_DATA_OVERWRITE);
        let delta = replayer.replay(&saved, std::slice::from_ref(&open), 140);
        assert!(!delta.complete && delta.reason.as_deref() == Some("unclosed_write"));
        assert!(delta.changed_paths.contains("src/a.txt"));
        assert!(replayer.open_writes().contains(&1001));
        // A close record (even without data flags) closes the write.
        let close = record(140, 40, 1001, 10, "a.txt", USN_REASON_CLOSE);
        let delta = replayer.replay(&delta.next_proof.unwrap(), &[close], 180);
        assert!(delta.complete, "{:?}", delta.reason);
        assert!(!replayer.open_writes().contains(&1001));
        // Data + CLOSE in one record never marks an open write.
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(
            &saved,
            &[record(
                100,
                40,
                1002,
                10,
                "b.txt",
                USN_REASON_DATA_EXTEND | USN_REASON_CLOSE,
            )],
            140,
        );
        assert!(delta.complete && delta.changed_paths.contains("src/b.txt"));
    }

    #[test]
    fn replay_missing_parent_is_incomplete_and_outside_mode_ignores_foreign_records() {
        let saved = proof(100);
        let records = [
            record(
                100,
                40,
                2001,
                999,
                "other.txt",
                USN_REASON_DATA_OVERWRITE | USN_REASON_CLOSE,
            ),
            record(
                140,
                40,
                1001,
                10,
                "a.txt",
                USN_REASON_FILE_CREATE | USN_REASON_CLOSE,
            ),
        ];
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(&saved, &records, 180);
        assert!(!delta.complete && delta.reason.as_deref() == Some("missing_parent"));
        assert!(delta.changed_paths.contains("src/a.txt"));
        // After a directory refresh proved 999 is outside the repository, the
        // same batch becomes a complete delta for the inside record only.
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay_dropping_outside(&saved, &records, 180);
        assert!(delta.complete, "{:?}", delta.reason);
        assert_eq!(
            delta.changed_paths,
            BTreeSet::from(["src/a.txt".to_owned()])
        );
    }

    #[test]
    fn replay_rename_without_old_or_new_is_incomplete() {
        let saved = proof(100);
        // NEW without OLD cannot identify the old path.
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(
            &saved,
            &[record(
                100,
                40,
                1001,
                1,
                "new.txt",
                USN_REASON_RENAME_NEW_NAME,
            )],
            140,
        );
        assert!(!delta.complete && delta.reason.as_deref() == Some("missing_rename_old"));
        assert!(delta.changed_paths.contains("new.txt"));
        // OLD without NEW leaves a pending rename at the end of the batch.
        let mut replayer = UsnReplayer::new(1, dirs());
        let delta = replayer.replay(
            &saved,
            &[record(
                100,
                40,
                1001,
                10,
                "a.txt",
                USN_REASON_RENAME_OLD_NAME,
            )],
            140,
        );
        assert!(!delta.complete && delta.reason.as_deref() == Some("unmatched_rename"));
        assert!(delta.changed_paths.contains("src/a.txt"));
        // The NEW half arrives in the next batch and completes the rename.
        let delta = replayer.replay(
            &delta.next_proof.unwrap(),
            &[record(
                140,
                40,
                1001,
                1,
                "moved.txt",
                USN_REASON_RENAME_NEW_NAME,
            )],
            180,
        );
        assert!(delta.complete, "{:?}", delta.reason);
        assert_eq!(
            delta.changed_paths,
            BTreeSet::from(["moved.txt".to_owned()])
        );
        assert!(!replayer.pending_renames().contains_key(&1001));
    }

    fn tracker(tmp: &Path) -> Tracker {
        Tracker::new(
            &tmp.join("state"),
            "task",
            &json!({
                "task_repository_id":"api",
                "generation":"g",
                "local_worktree_path":tmp,
                "git_dir":tmp,
                "common_git_dir":tmp,
                "task_branch":"main",
            }),
        )
    }

    #[test]
    fn real_volume_probe_degrades_safely_without_privilege() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        match Tracker::probe(tmp.path()) {
            UsnAvailability::Unavailable(reason) => {
                assert!(!reason.is_empty());
                // Ordinary users on NTFS usually hit access_denied or
                // non_windows; both must be clean fallbacks, never a panic.
                let mut watch = tracker(tmp.path());
                assert!(matches!(watch.observe(tmp.path()), Evidence::Notify(_)));
                assert!(matches!(
                    watch.availability(),
                    UsnAvailability::Unavailable(_)
                ));
            }
            UsnAvailability::Available => {
                // Elevated NTFS run: a real delta after our write must either
                // report probe.txt as changed or conservatively request a
                // full rescan; never a silent empty success.
                let mut live = tracker(tmp.path());
                assert!(matches!(
                    live.observe(tmp.path()),
                    Evidence::FullRescan(_) | Evidence::Usn(_)
                ));
                fs::write(tmp.path().join("probe.txt"), "changed")?;
                match live.observe(tmp.path()) {
                    Evidence::Usn(delta) if delta.complete => {
                        assert!(
                            delta.changed_paths.iter().any(|p| p == "probe.txt"),
                            "{:?}",
                            delta.changed_paths
                        );
                    }
                    Evidence::Usn(_) | Evidence::FullRescan(_) | Evidence::Notify(_) => {}
                }
            }
        }
        Ok(())
    }
}
