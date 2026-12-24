//! Holding read-only Windows file handles with FILE_SHARE_READ means ordinary
//! independent writers, truncators, renamers and deleters cannot acquire
//! conflicting access until the lease is released. Do not replace an ordinary
//! source/hash check unless the exact file and expected fingerprint are covered.
//! Missing optional inputs are never leased: their absence must still be checked.
//! Native Linux callers receive None and keep their existing full hash checks.

use anyhow::Result;
#[cfg(windows)]
use anyhow::{ensure, Context};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use {
    blake2::{
        digest::{consts::U32, Digest},
        Blake2b,
    },
    std::{
        collections::BTreeSet,
        fs::{self, File, OpenOptions},
        io::{Read, Seek, SeekFrom},
        os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
    },
    windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ID_INFO,
        FILE_SHARE_READ,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileIdentity {
    volume: u64,
    file: [u8; 16],
}

#[cfg(windows)]
fn identity(file: &File) -> Result<FileIdentity> {
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: a live File owns the valid handle. Win32 initializes the output
    // structure on success; no uninitialized bytes are read on failure.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("cannot prove leased file identity");
    }
    let info = unsafe { info.assume_init() };
    Ok(FileIdentity {
        volume: info.VolumeSerialNumber,
        file: info.FileId.Identifier,
    })
}

#[cfg(unix)]
fn identity(file: &std::fs::File) -> Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file() && meta.ino() != 0, "invalid physical file identity");
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&meta.ino().to_le_bytes());
    Ok(FileIdentity { volume: meta.dev(), file: id })
}

#[cfg(not(any(windows, unix)))]
fn identity(_file: &std::fs::File) -> Result<FileIdentity> {
    anyhow::bail!("physical rename file identity is unavailable on this platform")
}

/// This receipt is only for independent physical files in the private
/// Rewriter transaction stage. Ordinary shared read handles are released
/// before File.Move, not held as write-denying read leases.
pub(crate) fn staged_rename_receipt(path: &Path) -> Result<(FileIdentity, String)> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(meta.is_file() && !meta.file_type().is_symlink(),
        "rename stage requires an actual regular file");
    #[cfg(windows)]
    anyhow::ensure!(meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "rename stage may not use reparse-point files");
    let mut file = std::fs::File::open(path)?;
    let handle_meta = file.metadata()?;
    anyhow::ensure!(handle_meta.is_file(), "invalid staged source file");
    #[cfg(windows)]
    anyhow::ensure!(handle_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "invalid staged source handle");
    let initial = identity(&file)?;
    anyhow::ensure!(initial.file != [0u8; 16], "unavailable physical staged file identity");
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let final_meta = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(final_meta.is_file() && !final_meta.file_type().is_symlink(),
        "staged source path changed");
    #[cfg(windows)]
    anyhow::ensure!(final_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "staged source path changed to a reparse point");
    anyhow::ensure!(identity(&file)? == initial
        && identity(&std::fs::File::open(path)?)? == initial,
        "staged original changed while collecting physical identity");
    Ok((initial, crate::raster::fingerprint(&bytes)))
}

#[cfg(windows)]
fn fingerprint(file: &File) -> Result<String> {
    // Read the held handle, not a potentially replaced pathname. Use the
    // original 32-byte BLAKE2b fingerprint and bounded streaming storage.
    let mut file = file;
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Blake2b::<U32>::new();
    let mut bytes = [0; 64 * 1024];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(windows)]
fn open_read_lease(path: &Path) -> Result<File> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "read lease requires a real regular file: {}",
        path.display()
    );
    // The exact share flags matter. The Rust default also shares WRITE and
    // DELETE, which would not be a lease. Read access + FILE_SHARE_READ only
    // also fails if an incompatible pre-existing writer is still open.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .with_context(|| format!("cannot hold read-only file lease: {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "leased handle is not a regular non-reparse file: {}",
        path.display()
    );
    Ok(file)
}

#[cfg(windows)]
struct HeldFile {
    file: File,
    identity: FileIdentity,
    canonical: PathBuf,
    expected: String,
}

/// An acquired lease owns all Windows handles until Drop. It is not cloneable.
/// Release the lease before replacing those files in the caller's own commit.
/// Final verification is still required; this is not an atomic transaction
/// with the subsequent update or a claim against kernel-level modification.
pub(crate) struct ReadLease {
    #[cfg(windows)]
    held: BTreeMap<PathBuf, HeldFile>,
    #[cfg(windows)]
    absent: BTreeSet<PathBuf>,
}
impl ReadLease {
    /// All expected existing files must be opened and independently rehashed.
    /// A failure drops every partial lease and returns Err. None means the
    /// platform provides no read-share lease; keep the existing full checks.
    /// Expected None means an absent optional input: it cannot be leased.
    pub(crate) fn acquire(expected: &BTreeMap<PathBuf, Option<String>>) -> Result<Option<Self>> {
        #[cfg(not(windows))]
        {
            let _ = expected;
            Ok(None)
        }
        #[cfg(windows)]
        {
            let mut held = BTreeMap::new();
            let mut absent = BTreeSet::new();
            for (path, expected) in expected {
                match expected {
                    None => {
                        ensure!(
                            !path.try_exists()?,
                            "previously absent input now exists: {}",
                            path.display()
                        );
                        absent.insert(path.clone());
                    }
                    Some(expected) => {
                        let canonical = path.canonicalize()?;
                        let file = open_read_lease(path)?;
                        let file_id = identity(&file)?;
                        ensure!(
                            path.canonicalize()? == canonical,
                            "input pathname changed while acquiring read lease: {}",
                            path.display()
                        );
                        ensure!(
                            fingerprint(&file)? == *expected,
                            "original fingerprint differs while acquiring read lease: {}",
                            path.display()
                        );
                        held.insert(
                            path.clone(),
                            HeldFile {
                                file,
                                identity: file_id,
                                canonical,
                                expected: expected.clone(),
                            },
                        );
                    }
                }
            }
            let lease = Self { held, absent };
            lease.verify_absent()?;
            // Re-open by name under the held share mode, verifying identity
            // without copying the file. Parent-directory path changes cannot
            // silently cause coverage of an unrelated file.
            lease.verify_paths()?;
            Ok(Some(lease))
        }
    }

    /// Only an exact path and fingerprint backed by an acquired handle qualifies
    /// to avoid redundant unchanged-file hashes. Missing inputs never qualify.
    pub(crate) fn protects(&self, path: &Path, fingerprint: &str) -> bool {
        #[cfg(windows)]
        {
            self.held
                .get(path)
                .is_some_and(|f| f.expected == fingerprint)
        }
        #[cfg(not(windows))]
        {
            let _ = (path, fingerprint);
            false
        }
    }

    /// Cheap recheck for optional provider inputs that were absent when every
    /// existing file was leased; their new creation isn't prevented by a lease.
    pub(crate) fn verify_absent(&self) -> Result<()> {
        #[cfg(windows)]
        for path in &self.absent {
            ensure!(
                !path.try_exists()?,
                "previously absent leased-context input was created: {}",
                path.display()
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    fn verify_paths(&self) -> Result<()> {
        for (path, held) in &self.held {
            ensure!(
                path.canonicalize()? == held.canonical,
                "leased input pathname changed: {}",
                path.display()
            );
            let current = open_read_lease(path)?;
            ensure!(
                identity(&current)? == held.identity,
                "leased pathname no longer identifies the held file: {}",
                path.display()
            );
        }
        Ok(())
    }

    /// Final exact fingerprint of every held file, same original handle and
    /// actual current pathname. Leave handles held until the caller explicitly
    /// drops the lease to begin its own update. No persistent file is changed.
    pub(crate) fn verify(&self) -> Result<()> {
        #[cfg(windows)]
        {
            self.verify_absent()?;
            self.verify_paths()?;
            for (path, held) in &self.held {
                ensure!(
                    identity(&held.file)? == held.identity
                        && fingerprint(&held.file)? == held.expected,
                    "leased original fingerprint no longer matches: {}",
                    path.display()
                );
            }
            self.verify_paths()?;
            self.verify_absent()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(any(windows, unix))]
    fn independently_moved_same_bytes_have_distinct_staged_file_identities() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("画面甲.png");
        let b = dir.path().join("画面乙.png");
        std::fs::write(&a, b"identical synthetic source")?;
        std::fs::write(&b, b"identical synthetic source")?;
        let ra = staged_rename_receipt(&a)?;
        let rb = staged_rename_receipt(&b)?;
        assert_eq!(ra.1, rb.1);
        assert_ne!(ra.0, rb.0);
        let aa = dir.path().join("u753bu9762u7532.png");
        let bb = dir.path().join("u753bu9762u4e59.png");
        std::fs::rename(a, &aa)?;
        std::fs::rename(b, &bb)?;
        assert_eq!(staged_rename_receipt(&aa)?, ra);
        assert_eq!(staged_rename_receipt(&bb)?, rb);
        // Same bytes at an old target name do not prove that its physical
        // original survived the move.
        let replacement = dir.path().join("replacement.png");
        std::fs::write(&replacement, b"identical synthetic source")?;
        let other = staged_rename_receipt(&replacement)?;
        assert_eq!(other.1, ra.1);
        assert_ne!(other.0, ra.0);
        std::fs::rename(&aa, dir.path().join("moved-original.png"))?;
        std::fs::rename(replacement, &aa)?;
        assert_eq!(staged_rename_receipt(&aa)?, other);
        assert_ne!(staged_rename_receipt(&aa)?, ra);
        Ok(())
    }
    #[test]
    #[cfg(not(windows))]
    fn no_file_share_lease_on_other_platforms() -> Result<()> {
        let root = tempfile::tempdir()?;
        let input = root.path().join("synthetic");
        std::fs::write(&input, b"scope only")?;
        let map = BTreeMap::from([(input, Some("not a claimed Windows lease".into()))]);
        assert!(ReadLease::acquire(&map)?.is_none());
        Ok(())
    }

    #[cfg(windows)]
    mod windows {
        use super::*;
        use std::{io::Write, process::Command};

        const ORIGINAL: &[u8] = b"synthetic windy read lease independent child fixture";
        const MARKER: &[u8] = b"windy read lease test scope only";
        const INPUT: &str = "windy-lease-fixture.bin";
        const ALT: &str = "windy-lease-renamed.bin";

        fn report_denial<T>(operation: &str, outcome: std::io::Result<T>) {
            let error = match outcome {
                Ok(_) => panic!("independent {operation} unexpectedly succeeded"),
                Err(e) => e,
            };
            // CreateFile access conflicts report sharing violation (32);
            // file rename/delete may also report access denied (5) through
            // MoveFileEx/DeleteFile. Success after drop distinguishes both.
            assert!(
                matches!(error.raw_os_error(), Some(5 | 32 | 33)),
                "unexpected failure {operation}: {error}"
            );
            eprintln!(
                "independent Windows {operation} denied: {:?}",
                error.raw_os_error()
            );
        }

        // A real second process, deliberately ignored when running the normal
        // suite alone. The parent supplies only its own new tempfile fixture.
        #[test]
        #[ignore = "child process of windows_file_share_lease_actual_writer_exclusion"]
        fn lease_child_operations() -> Result<()> {
            let root = PathBuf::from(
                std::env::var_os("WINDY_LEASE_FIXTURE_DIR")
                    .context("not invoked by lease parent")?,
            );
            let state = std::env::var("WINDY_LEASE_FIXTURE_STATE")?;
            let root = root.canonicalize()?;
            ensure!(root.starts_with(std::env::temp_dir().canonicalize()?));
            ensure!(fs::read(root.join(".windy-lease-synthetic-test"))? == MARKER);
            ensure!(matches!(state.as_str(), "held" | "released"));
            let input = root.join(INPUT);
            let alt = root.join(ALT);
            assert!(!alt.try_exists()?);
            assert_eq!(fs::read(&input)?, ORIGINAL);
            eprintln!("independent Windows read succeeded ({state})");
            if state == "held" {
                report_denial("write open", OpenOptions::new().write(true).open(&input));
                assert_eq!(fs::read(&input)?, ORIGINAL);
                report_denial(
                    "truncate open",
                    OpenOptions::new().write(true).truncate(true).open(&input),
                );
                assert_eq!(fs::read(&input)?, ORIGINAL);
                report_denial("rename", fs::rename(&input, &alt));
                assert!(!alt.try_exists()?);
                assert_eq!(fs::read(&input)?, ORIGINAL);
                report_denial("delete", fs::remove_file(&input));
                assert_eq!(fs::read(&input)?, ORIGINAL);
            } else {
                let mut file = OpenOptions::new().write(true).open(&input)?;
                file.write_all(b"changed")?;
                drop(file);
                assert_ne!(fs::read(&input)?, ORIGINAL);
                let file = OpenOptions::new().write(true).truncate(true).open(&input)?;
                drop(file);
                assert_eq!(fs::metadata(&input)?.len(), 0);
                fs::write(&input, ORIGINAL)?;
                fs::rename(&input, &alt)?;
                assert!(!input.try_exists()?);
                assert_eq!(fs::read(&alt)?, ORIGINAL);
                fs::rename(&alt, &input)?;
                fs::remove_file(&input)?;
                assert!(!input.try_exists()?);
                fs::write(&input, ORIGINAL)?;
                eprintln!(
                    "independent Windows write, truncate, rename, delete restored after lease drop"
                );
            }
            Ok(())
        }

        fn child(root: &Path, state: &str) -> Result<()> {
            // libtest names omit the crate name. Use the real module path so
            // the helper also works in an independent test harness.
            let path = module_path!()
                .split_once("::")
                .map(|x| x.1)
                .context("test module name")?;
            let name = format!("{path}::lease_child_operations");
            let output = Command::new(std::env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    &name,
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("WINDY_LEASE_FIXTURE_DIR", root)
                .env("WINDY_LEASE_FIXTURE_STATE", state)
                .output()?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprint!("{stdout}{stderr}");
            ensure!(
                output.status.success() && stdout.contains("1 passed"),
                "independent file operation subprocess did not pass"
            );
            Ok(())
        }

        #[test]
        fn windows_file_share_lease_actual_writer_exclusion() -> Result<()> {
            let root = tempfile::tempdir()?;
            fs::write(root.path().join(".windy-lease-synthetic-test"), MARKER)?;
            let input = root.path().join(INPUT);
            let optional = root.path().join("optional-provider.ini");
            fs::write(&input, ORIGINAL)?;
            let expected = format!("{:x}", Blake2b::<U32>::digest(ORIGINAL));
            let map = BTreeMap::from([
                (input.clone(), Some(expected.clone())),
                (optional.clone(), None),
            ]);
            // A conflicting already-open writer may not be mistaken for a lease.
            let existing_writer = OpenOptions::new()
                .write(true)
                .share_mode(
                    FILE_SHARE_READ
                        | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE
                        | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE,
                )
                .open(&input)?;
            assert!(ReadLease::acquire(&map).is_err());
            drop(existing_writer);
            assert!(
                ReadLease::acquire(&BTreeMap::from([(input.clone(), Some("wrong".into()))]))
                    .is_err()
            );
            let lease =
                ReadLease::acquire(&map)?.context("Windows actual read-share lease required")?;
            assert!(lease.protects(&input, &expected));
            assert!(!lease.protects(&input, "different"));
            assert!(!lease.protects(&optional, &expected));
            lease.verify()?;
            child(root.path(), "held")?;
            // Missing optional context is not protected merely by holding other files.
            fs::write(&optional, b"created outside the lease")?;
            assert!(lease.verify_absent().is_err());
            assert!(lease.verify().is_err());
            fs::remove_file(&optional)?;
            lease.verify()?;
            drop(lease);
            child(root.path(), "released")?;
            assert_eq!(fs::read(&input)?, ORIGINAL);
            Ok(())
        }
    }
}
