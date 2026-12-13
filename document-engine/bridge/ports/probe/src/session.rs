/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use same_file::Handle;
use sha2::{Digest, Sha256};
/// Supervisor acceptance limits are part of the controlled-runtime boundary, not PDF limits.
/// Callers can distinguish a bounded-closure rejection by downcasting the `io::Error` source.
pub(crate) const MAX_PROMOTION_TREE_DEPTH: usize = 32;
pub(crate) const MAX_PROMOTION_TREE_ENTRIES: u64 = 16 * 1024;
pub(crate) const MAX_PROMOTION_TREE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StagedArtifactLimit {
    Depth,
    Entries,
    AggregateBytes,
}

#[derive(Debug)]
pub(crate) struct StagedArtifactLimitExceeded {
    pub(crate) limit: StagedArtifactLimit,
    pub(crate) maximum: u64,
}

impl fmt::Display for StagedArtifactLimitExceeded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self.limit {
            StagedArtifactLimit::Depth => "depth",
            StagedArtifactLimit::Entries => "entry count",
            StagedArtifactLimit::AggregateBytes => "aggregate byte count",
        };
        write!(
            formatter,
            "staged artifact tree exceeds the {label} limit of {}",
            self.maximum
        )
    }
}

impl Error for StagedArtifactLimitExceeded {}

fn staged_artifact_limit_error(limit: StagedArtifactLimit, maximum: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        StagedArtifactLimitExceeded { limit, maximum },
    )
}

#[derive(Debug)]
pub(crate) struct BoundDirectory {
    requested_path: PathBuf,
    path: PathBuf,
    handle: Handle,
    movable: bool,
}

impl BoundDirectory {
    pub(crate) fn open(path: PathBuf) -> io::Result<Self> {
        Self::open_with_move_access(path, false)
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn open_private(path: PathBuf) -> io::Result<Self> {
        let directory = Self::open(path)?;
        require_private_directory(&directory)?;
        Ok(directory)
    }

    pub(crate) fn sync_all(&self) -> io::Result<()> {
        self.require_current()?;
        self.handle.as_file().sync_all()
    }

    pub(crate) fn current_path(&self) -> io::Result<PathBuf> {
        self.require_current()?;
        Ok(self.requested_path.clone())
    }

    fn open_movable(path: PathBuf) -> io::Result<Self> {
        Self::open_with_move_access(path, true)
    }

    fn open_with_move_access(path: PathBuf, movable: bool) -> io::Result<Self> {
        let requested_path = std::path::absolute(path)?;
        require_path_without_aliases(&requested_path)?;
        let path = requested_path.canonicalize()?;
        require_directory_without_symlink(&path)?;
        let handle = Handle::from_file(open_bound_directory_handle(&path, movable)?)?;
        let directory = Self {
            requested_path,
            path,
            handle,
            movable,
        };
        directory.require_current()?;
        Ok(directory)
    }

    fn require_current(&self) -> io::Result<()> {
        for path in [&self.requested_path, &self.path] {
            let metadata = std::fs::symlink_metadata(path)?;
            if path_metadata_is_alias(&metadata) || !metadata.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "publication parent is no longer the bound directory: {}",
                        path.display()
                    ),
                ));
            }
            let current = Handle::from_file(open_bound_directory_handle(path, self.movable)?)?;
            if !handles_match(&current, &self.handle)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "publication parent changed after output preparation: {}",
                        path.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn child_names(&self, maximum: usize) -> io::Result<Vec<OsString>> {
        self.require_current()?;
        let names = read_bound_directory_names(self, maximum)?;
        self.require_current()?;
        Ok(names)
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn open_child(&self, name: &OsStr) -> io::Result<Self> {
        immediate_child_name(Path::new(name), "bound child name")?;
        self.require_current()?;
        let requested_path = self.requested_path.join(name);
        let path = self.path.join(name);
        let metadata = std::fs::symlink_metadata(&requested_path)?;
        if path_metadata_is_alias(&metadata) || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "bound child must be a directory, not an alias or special file: {}",
                    requested_path.display()
                ),
            ));
        }
        let handle = Handle::from_file(open_bound_child_directory_handle(self, name)?)?;
        let opened = handle.as_file().metadata()?;
        if path_metadata_is_alias(&opened) || !opened.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "bound child handle must name a directory, not an alias or special file: {}",
                    requested_path.display()
                ),
            ));
        }
        let directory = Self {
            requested_path,
            path,
            handle,
            movable: false,
        };
        directory.require_current()?;
        self.require_current()?;
        Ok(directory)
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn read_single_link_child(
        &self,
        name: &OsStr,
        expected_bytes: u64,
    ) -> io::Result<Vec<u8>> {
        immediate_child_name(Path::new(name), "bound child name")?;
        self.require_current()?;
        let path = self.requested_path.join(name);
        let metadata = std::fs::symlink_metadata(&path)?;
        if path_metadata_is_alias(&metadata) || !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "bound child must be a regular file, not an alias or special file: {}",
                    path.display()
                ),
            ));
        }
        let handle = Handle::from_file(open_bound_child_file_handle(self, name)?)?;
        if !path_matches_handle(&path, &handle)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bound child changed while opening: {}", path.display()),
            ));
        }
        let before = handle.as_file().metadata()?;
        require_single_link_regular_file(handle.as_file(), &before, &path)?;
        if before.len() != expected_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "bound child byte length does not match its descriptor: {}",
                    path.display()
                ),
            ));
        }

        let capacity = usize::try_from(expected_bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bound child is too large to load: {}", path.display()),
            )
        })?;
        let mut bytes = Vec::with_capacity(capacity);
        let mut buffer = [0_u8; 64 * 1024];
        let mut offset = 0_u64;
        loop {
            let remaining = expected_bytes.saturating_sub(offset);
            let bounded = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
            let read = read_open_file_at(handle.as_file(), &mut buffer[..bounded], offset)?;
            if read == 0 {
                break;
            }
            offset = offset.checked_add(read as u64).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound child byte count overflow",
                )
            })?;
            if offset > expected_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("bound child grew while loading: {}", path.display()),
                ));
            }
            bytes.extend_from_slice(&buffer[..read]);
        }

        let after = handle.as_file().metadata()?;
        require_single_link_regular_file(handle.as_file(), &after, &path)?;
        if offset != expected_bytes ||
            after.len() != expected_bytes ||
            !path_matches_handle(&path, &handle)?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bound child changed while loading: {}", path.display()),
            ));
        }
        self.require_current()?;
        Ok(bytes)
    }

    fn try_clone(&self) -> io::Result<Self> {
        self.require_current()?;
        Ok(Self {
            requested_path: self.requested_path.clone(),
            path: self.path.clone(),
            handle: Handle::from_file(self.handle.as_file().try_clone()?)?,
            movable: self.movable,
        })
    }

    fn identity(&self) -> io::Result<String> {
        self.require_current()?;
        self.held_identity()
    }

    fn held_identity(&self) -> io::Result<String> {
        open_file_identity(self.handle.as_file(), &self.path)
    }
}

#[derive(Debug, Eq, PartialEq)]
struct PromotionTreeClosure {
    entries: u64,
    bytes: u64,
    artifacts: Vec<PromotionTreeEntry>,
}

#[derive(Debug, Eq, PartialEq)]
struct PromotionTreeEntry {
    path: String,
    kind: PromotionTreeEntryKind,
}

#[derive(Debug, Eq, PartialEq)]
enum PromotionTreeEntryKind {
    Directory,
    File { sha256: String, bytes: u64 },
}

/// Validates a bounded private artifact closure without exposing it.
///
/// The stage and its private container spellings are always forbidden inside artifact bytes;
/// callers may add other private path spellings that must not cross the publication boundary.
/// This is deliberately a structural closure check, not an artifact allowlist or schema check.
/// The supervisor must validate the exact success or typed-failure artifact contract first.
pub(crate) fn validate_staged_artifacts(
    staging: &Path,
    forbidden_utf8_prefixes: &[&Path],
) -> io::Result<()> {
    let staging = std::path::absolute(staging)?;
    let staging_name = immediate_child_name(&staging, "staging artifact root")?.to_owned();
    let container_path = staging.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging artifact root has no parent",
        )
    })?;
    let container = BoundDirectory::open(container_path.to_owned())?;
    let staged = BoundDirectory::open_movable(staging.clone())?;
    require_private_directory(&container)?;
    require_immediate_bound_child(&staging, &container, &staging_name)?;
    if promotion_filesystem_id(container.handle.as_file())? !=
        promotion_filesystem_id(staged.handle.as_file())?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private artifact tree and its container must be on the same filesystem",
        ));
    }
    let mut private_paths = vec![
        staging.as_path(),
        staged.path.as_path(),
        container.requested_path.as_path(),
        container.path.as_path(),
    ];
    private_paths.extend_from_slice(forbidden_utf8_prefixes);
    let forbidden_prefixes = promotion_private_prefixes(&private_paths)?;
    validate_promotion_tree(&staged, &forbidden_prefixes).map(|_| ())
}

/// Removes a private source container only when the held identity is still its path target and
/// the directory is empty. A non-empty container is retained for private failure evidence.
pub(crate) fn remove_empty_private_container(container: &Path) -> io::Result<bool> {
    let container = std::path::absolute(container)?;
    let name = immediate_child_name(&container, "private staging container")?.to_owned();
    let parent_path = container.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "private staging container has no parent",
        )
    })?;
    let parent = BoundDirectory::open(parent_path.to_owned())?;
    let container = BoundDirectory::open_movable(container)?;
    require_immediate_bound_child(&container.requested_path, &parent, &name)?;
    require_private_directory(&container)?;
    let identity = container.identity()?;
    match remove_empty_bound_directory(&container, &parent, &name) {
        Ok(()) => {},
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => return Ok(false),
        Err(error) => return Err(error),
    }
    if open_file_identity(container.handle.as_file(), &container.requested_path)? != identity {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private staging container identity changed during empty removal",
        ));
    }
    drop(container);
    require_child_absent(&parent, &name, "private staging container")?;
    let _ = parent.handle.as_file().sync_all();
    Ok(true)
}

/// Atomically exposes a closed private artifact tree without replacing an existing root.
///
/// `staging` must be an immediate child of a caller-created private container. On Unix that
/// container must be owned by the effective user and have mode 0700. The private container and
/// `public` parent must be on the same filesystem. The residual race boundary is therefore the
/// current OS principal: another process running as that same principal can mutate its 0700 tree.
/// Every in-tree lease must be dropped before this function is called.
pub(crate) fn promote_staged_artifacts(
    source_container: &Path,
    staging: &Path,
    public: &Path,
) -> io::Result<()> {
    let public = std::path::absolute(public)?;
    let public_name = immediate_child_name(&public, "public artifact root")?.to_owned();
    let destination_parent_path = public.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "public artifact root has no parent",
        )
    })?;
    let destination_parent = BoundDirectory::open(destination_parent_path.to_owned())?;
    require_immediate_bound_child(&public, &destination_parent, &public_name)?;
    promote_staged_artifacts_to_bound_parent(
        source_container,
        staging,
        &destination_parent,
        &public_name,
    )
}

/// Atomically exposes one private tree below a job root whose directory authority has remained
/// held since input acceptance. The destination is selected only by a single relative name; its
/// original host pathname is never reopened as publication authority.
pub(crate) fn promote_staged_artifacts_into(
    source_container: &Path,
    staging: &Path,
    destination_parent: &BoundDirectory,
    public_name: &OsStr,
) -> io::Result<()> {
    immediate_child_name(Path::new(public_name), "public artifact root")?;
    require_held_private_directory(destination_parent)?;
    promote_staged_artifacts_to_bound_parent(
        source_container,
        staging,
        destination_parent,
        public_name,
    )
}

fn promote_staged_artifacts_to_bound_parent(
    source_container: &Path,
    staging: &Path,
    destination_parent: &BoundDirectory,
    public_name: &OsStr,
) -> io::Result<()> {
    let source_container = std::path::absolute(source_container)?;
    let staging = std::path::absolute(staging)?;
    let staging_name = immediate_child_name(&staging, "staging artifact root")?.to_owned();
    let staging_parent = staging.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging artifact root has no parent",
        )
    })?;
    if staging_parent != source_container {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging artifact root must be an immediate child of the supplied private container",
        ));
    }

    let source_container = BoundDirectory::open(source_container)?;
    let staged = BoundDirectory::open_movable(staging.clone())?;
    require_private_directory(&source_container)?;
    require_immediate_bound_child(&staging, &source_container, &staging_name)?;
    if handles_match(&source_container.handle, &destination_parent.handle)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging artifact root must be inside a separate private container",
        ));
    }
    require_same_promotion_filesystem(&source_container, &staged, &destination_parent)?;

    let source_container_identity = source_container.identity()?;
    let destination_parent_identity = destination_parent.held_identity()?;
    let staged_identity = staged.identity()?;
    require_held_child_absent(destination_parent, public_name, "public artifact root")?;
    let forbidden_prefixes = promotion_private_prefixes(&[
        &staging,
        &staged.path,
        &source_container.requested_path,
        &source_container.path,
    ])?;
    let before = validate_promotion_tree(&staged, &forbidden_prefixes)?;

    require_bound_identity(&source_container, &source_container_identity)?;
    require_held_bound_identity(destination_parent, &destination_parent_identity)?;
    staged.require_current()?;
    rename_bound_directory_no_replace(
        &staged,
        &source_container,
        &staging_name,
        destination_parent,
        public_name,
    )?;

    let after = (|| {
        require_bound_identity(&source_container, &source_container_identity)?;
        require_held_bound_identity(destination_parent, &destination_parent_identity)?;
        require_child_absent(&source_container, &staging_name, "staging artifact root")?;
        if staged.held_identity()? != staged_identity {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "held staged artifact root identity changed during promotion",
            ));
        }
        require_bound_child_identity(
            destination_parent,
            public_name,
            &staged.handle,
            "promoted artifact root",
        )?;
        let closure = validate_held_promotion_tree(&staged, &forbidden_prefixes)?;
        if closure != before {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "promoted artifact tree changed across atomic exposure",
            ));
        }
        require_bound_child_identity(
            destination_parent,
            public_name,
            &staged.handle,
            "promoted artifact root",
        )?;
        Ok(())
    })();

    if let Err(validation_error) = after {
        let rollback = rename_bound_directory_no_replace(
            &staged,
            destination_parent,
            public_name,
            &source_container,
            &staging_name,
        )
        .and_then(|()| {
            require_held_child_absent(destination_parent, public_name, "public artifact root")?;
            require_bound_child_identity(
                &source_container,
                &staging_name,
                &staged.handle,
                "rolled-back artifact root",
            )?;
            Ok(())
        });
        return match rollback {
            Ok(()) => Err(validation_error),
            Err(rollback_error) => Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "promoted artifact validation failed ({validation_error}); atomic rollback failed ({rollback_error})"
                ),
            )),
        };
    }

    let _ = source_container.handle.as_file().sync_all();
    let _ = destination_parent.handle.as_file().sync_all();
    Ok(())
}

fn immediate_child_name<'a>(path: &'a Path, label: &str) -> io::Result<&'a OsStr> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} has no final component"),
        )
    })?;
    if !matches!(
        Path::new(name).components().next(),
        Some(Component::Normal(_))
    ) || Path::new(name).components().count() != 1
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} is not one normal path component"),
        ));
    }
    Ok(name)
}

fn require_immediate_bound_child(
    path: &Path,
    parent: &BoundDirectory,
    name: &OsStr,
) -> io::Result<()> {
    if path.parent() != Some(parent.requested_path.as_path()) ||
        path != parent.requested_path.join(name)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "promotion path is not an immediate child of its bound parent: {}",
                path.display()
            ),
        ));
    }
    parent.require_current()
}

fn require_bound_identity(directory: &BoundDirectory, expected: &str) -> io::Result<()> {
    if directory.identity()? == expected {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "bound promotion directory identity changed: {}",
            directory.requested_path.display()
        ),
    ))
}

fn require_held_bound_identity(directory: &BoundDirectory, expected: &str) -> io::Result<()> {
    if directory.held_identity()? == expected {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "held promotion directory identity changed",
    ))
}

#[cfg(unix)]
fn require_private_directory(container: &BoundDirectory) -> io::Result<()> {
    container.require_current()?;
    require_held_private_directory(container)
}

#[cfg(unix)]
fn require_held_private_directory(container: &BoundDirectory) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let metadata = container.handle.as_file().metadata()?;
    if metadata.mode() & 0o7777 != 0o700 || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory must be owned by the effective user with mode 0700",
        ));
    }
    #[cfg(target_os = "macos")]
    require_no_macos_extended_acl(container.handle.as_file())?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn require_no_macos_extended_acl(file: &File) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::fd::AsRawFd;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut c_void;
        fn acl_free(object: *mut c_void) -> libc::c_int;
    }

    struct OwnedAcl(*mut c_void);
    impl Drop for OwnedAcl {
        fn drop(&mut self) {
            // SAFETY: acl_get_fd_np returned this releasable ACL allocation.
            let _ = unsafe { acl_free(self.0) };
        }
    }

    // Darwin reports a missing FILESEC_ACL property as a null ACL with ENOENT.
    unsafe { *libc::__error() = 0 };
    // SAFETY: the file descriptor remains live and ACL_TYPE_EXTENDED is the Darwin ACL type.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        // SAFETY: __error returns this thread's errno location.
        let error = unsafe { *libc::__error() };
        return if matches!(error, 0 | libc::ENOENT) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(error))
        };
    }
    let _acl = OwnedAcl(acl);
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "private directory may not inherit an extended ACL",
    ))
}

#[cfg(windows)]
fn require_private_directory(container: &BoundDirectory) -> io::Result<()> {
    container.require_current()?;
    require_held_private_directory(container)
}

#[cfg(windows)]
fn require_held_private_directory(container: &BoundDirectory) -> io::Result<()> {
    require_windows_private_directory(container.handle.as_file())
}

#[cfg(windows)]
struct WindowsUserSid {
    storage: Vec<usize>,
}

#[cfg(windows)]
impl WindowsUserSid {
    fn as_ptr(&self) -> windows_sys::Win32::Security::PSID {
        self.storage.as_ptr().cast_mut().cast()
    }
}

#[cfg(windows)]
fn current_process_user_sid() -> io::Result<WindowsUserSid> {
    use std::mem::size_of;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by OpenProcessToken and is closed exactly once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    let mut token = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a process pseudo-handle and token points to writable storage.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token);
    let mut required = 0_u32;
    // SAFETY: the zero-length query intentionally supplies a null output to obtain the size.
    let first =
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut required) };
    if first != 0 || required < size_of::<TOKEN_USER>() as u32 {
        return Err(if first == 0 {
            io::Error::last_os_error()
        } else {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "process token returned an invalid user-information size",
            )
        });
    }
    let word_count = (required as usize).div_ceil(size_of::<usize>());
    let mut token_storage = vec![0_usize; word_count];
    // SAFETY: the aligned buffer has at least `required` bytes and the token remains live.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            token_storage.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful TokenUser query initializes a TOKEN_USER at the start of the buffer.
    let source = unsafe { (*(token_storage.as_ptr().cast::<TOKEN_USER>())).User.Sid };
    // SAFETY: TokenUser supplies a valid SID for the lifetime of token_storage.
    let sid_bytes = unsafe { GetLengthSid(source) };
    if sid_bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let sid_words = (sid_bytes as usize).div_ceil(size_of::<usize>());
    let mut storage = vec![0_usize; sid_words];
    // SAFETY: both buffers are valid for sid_bytes and do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(
            source.cast::<u8>(),
            storage.as_mut_ptr().cast::<u8>(),
            sid_bytes as usize,
        );
    }
    Ok(WindowsUserSid { storage })
}

#[cfg(windows)]
fn require_windows_private_directory(file: &File) -> io::Result<()> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, CONTAINER_INHERIT_ACE,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetSecurityDescriptorControl, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

    struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);
    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            // SAFETY: GetSecurityInfo allocated the descriptor with LocalAlloc.
            let _ = unsafe { LocalFree(self.0) };
        }
    }

    let expected_user = current_process_user_sid()?;
    let mut owner: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: the directory handle includes READ_CONTROL and all output pointers are writable.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let descriptor = OwnedSecurityDescriptor(descriptor);
    if owner.is_null() || dacl.is_null() || descriptor.0.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory has no protected owner-only DACL",
        ));
    }
    // SAFETY: both SIDs are valid while their owning buffers remain live.
    if unsafe { EqualSid(owner, expected_user.as_ptr()) } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory is not owned by the current user",
        ));
    }
    let mut control = 0_u16;
    let mut revision = 0_u32;
    // SAFETY: descriptor is live and both scalar outputs are writable.
    if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if control & SE_DACL_PROTECTED == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory DACL is not protected",
        ));
    }
    let mut acl_information = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl is part of the live descriptor and output has the advertised size.
    if unsafe {
        GetAclInformation(
            dacl,
            (&raw mut acl_information).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if acl_information.AceCount != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory DACL must grant exactly one principal",
        ));
    }
    let mut ace = std::ptr::null_mut();
    // SAFETY: the ACL reports one ACE and ace points to writable pointer storage.
    if unsafe { GetAce(dacl, 0, &mut ace) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
    let expected_flags = (CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE) as u8;
    // SAFETY: GetAce returned a live ACCESS_ALLOWED_ACE-sized record from the ACL.
    let valid = unsafe {
        (*ace).Header.AceType == 0 &&
            (*ace).Header.AceFlags == expected_flags &&
            (*ace).Mask == FILE_ALL_ACCESS &&
            EqualSid(
                std::ptr::addr_of_mut!((*ace).SidStart).cast(),
                expected_user.as_ptr(),
            ) != 0
    };
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private directory DACL is not an owner-only full-access grant",
        ));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn require_private_directory(_container: &BoundDirectory) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private directories are unsupported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn require_held_private_directory(_container: &BoundDirectory) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private directory authority is unsupported on this platform",
    ))
}

#[cfg(unix)]
fn promotion_filesystem_id(file: &File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;

    Ok(file.metadata()?.dev())
}

#[cfg(windows)]
fn promotion_filesystem_id(file: &File) -> io::Result<u64> {
    Ok(windows_file_identity(file)?.0)
}

#[cfg(not(any(unix, windows)))]
fn promotion_filesystem_id(_file: &File) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "staged artifact filesystem identity is unsupported on this platform",
    ))
}

fn require_same_promotion_filesystem(
    source_container: &BoundDirectory,
    staged: &BoundDirectory,
    destination_parent: &BoundDirectory,
) -> io::Result<()> {
    let expected = promotion_filesystem_id(destination_parent.handle.as_file())?;
    for directory in [source_container, staged] {
        if promotion_filesystem_id(directory.handle.as_file())? != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private artifact tree and public parent must be on the same filesystem",
            ));
        }
    }
    Ok(())
}

fn promotion_private_prefixes(paths: &[&Path]) -> io::Result<Vec<Vec<u8>>> {
    let mut prefixes = Vec::new();
    for path in paths {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;

            let raw = path.as_os_str().as_bytes();
            prefixes.push(raw.to_vec());
            prefixes.push(
                raw.iter()
                    .map(|byte| if *byte == b'\\' { b'/' } else { *byte })
                    .collect(),
            );
            prefixes.push(
                raw.iter()
                    .map(|byte| if *byte == b'/' { b'\\' } else { *byte })
                    .collect(),
            );
        }

        // Public JSON and diagnostics use a UTF-8 spelling. Keep scanning that representation on
        // every platform, including the replacement-character spelling of an otherwise non-UTF-8
        // OS path, while Unix additionally scans the lossless raw bytes above.
        let value = path.to_string_lossy();
        let mut candidates = Vec::new();
        append_private_utf8_spellings(&mut candidates, &value);
        if let Some(leaf) = path.file_name() {
            let leaf = leaf.to_string_lossy();
            if private_leaf_token(&leaf) {
                candidates.push(leaf.into_owned());
            }
        }
        #[cfg(windows)]
        for alias in windows_short_path_aliases(path)? {
            append_private_utf8_spellings(&mut candidates, &alias.to_string_lossy());
        }
        for candidate in candidates {
            if !candidate.is_empty() {
                prefixes.push(candidate.as_bytes().to_vec());
                let json = serde_json::to_string(&candidate).map_err(io::Error::other)?;
                prefixes.push(json[1..json.len() - 1].as_bytes().to_vec());
            }
        }
    }
    prefixes.sort();
    prefixes.dedup();
    Ok(prefixes)
}

fn append_private_utf8_spellings(candidates: &mut Vec<String>, value: &str) {
    candidates.push(value.to_owned());
    candidates.push(value.replace('\\', "/"));
    candidates.push(value.replace('/', "\\"));
}

fn private_leaf_token(value: &str) -> bool {
    let Some(nonce) = value
        .strip_prefix(".pliego-runtime-")
        .or_else(|| value.strip_prefix(".pliego-api2-stage-"))
    else {
        return false;
    };
    matches!(nonce.len(), 32 | 64) &&
        nonce
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_promotion_tree(
    root: &BoundDirectory,
    forbidden_prefixes: &[Vec<u8>],
) -> io::Result<PromotionTreeClosure> {
    root.require_current()?;
    let filesystem = promotion_filesystem_id(root.handle.as_file())?;
    let mut closure = PromotionTreeClosure {
        entries: 0,
        bytes: 0,
        artifacts: Vec::new(),
    };
    validate_promotion_directory(root, "", 0, filesystem, forbidden_prefixes, &mut closure)?;
    root.require_current()?;
    Ok(closure)
}

fn validate_held_promotion_tree(
    root: &BoundDirectory,
    forbidden_prefixes: &[Vec<u8>],
) -> io::Result<PromotionTreeClosure> {
    let identity = root.held_identity()?;
    let metadata = root.handle.as_file().metadata()?;
    if path_metadata_is_alias(&metadata) || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held promoted artifact root is not a directory",
        ));
    }
    let filesystem = promotion_filesystem_id(root.handle.as_file())?;
    let mut closure = PromotionTreeClosure {
        entries: 0,
        bytes: 0,
        artifacts: Vec::new(),
    };
    validate_held_promotion_directory(root, "", 0, filesystem, forbidden_prefixes, &mut closure)?;
    require_held_bound_identity(root, &identity)?;
    Ok(closure)
}

fn validate_held_promotion_directory(
    directory: &BoundDirectory,
    relative_parent: &str,
    depth: usize,
    filesystem: u64,
    forbidden_prefixes: &[Vec<u8>],
    closure: &mut PromotionTreeClosure,
) -> io::Result<()> {
    if depth > MAX_PROMOTION_TREE_DEPTH {
        return Err(staged_artifact_limit_error(
            StagedArtifactLimit::Depth,
            MAX_PROMOTION_TREE_DEPTH as u64,
        ));
    }
    if promotion_filesystem_id(directory.handle.as_file())? != filesystem {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held promoted artifact tree crosses a filesystem boundary",
        ));
    }

    let maximum = usize::try_from(MAX_PROMOTION_TREE_ENTRIES).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "promotion entry limit is not representable on this platform",
        )
    })?;
    let names = read_bound_directory_names(directory, maximum)?;
    for name in &names {
        closure.entries = closure.entries.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact entry count overflow",
            )
        })?;
        if closure.entries > MAX_PROMOTION_TREE_ENTRIES {
            return Err(staged_artifact_limit_error(
                StagedArtifactLimit::Entries,
                MAX_PROMOTION_TREE_ENTRIES,
            ));
        }

        let utf8_name = name.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact names must be valid UTF-8",
            )
        })?;
        let relative = if relative_parent.is_empty() {
            utf8_name.to_owned()
        } else {
            format!("{relative_parent}/{utf8_name}")
        };
        let display_path = directory.requested_path.join(name);
        let handle = Handle::from_file(open_bound_child_any_handle(directory, name)?)?;
        let before = handle.as_file().metadata()?;
        if path_metadata_is_alias(&before) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact tree may not contain symlinks or reparse points: {}",
                    display_path.display()
                ),
            ));
        }

        if before.is_dir() {
            let child = BoundDirectory {
                requested_path: display_path,
                path: directory.path.join(name),
                handle,
                movable: false,
            };
            if promotion_filesystem_id(child.handle.as_file())? != filesystem {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "held promoted artifact tree crosses a filesystem boundary",
                ));
            }
            closure.artifacts.push(PromotionTreeEntry {
                path: relative.clone(),
                kind: PromotionTreeEntryKind::Directory,
            });
            validate_held_promotion_directory(
                &child,
                &relative,
                depth + 1,
                filesystem,
                forbidden_prefixes,
                closure,
            )?;
            require_bound_child_identity(
                directory,
                name,
                &child.handle,
                "promoted artifact directory",
            )?;
            continue;
        }
        if !before.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact tree may only contain regular files and directories: {}",
                    display_path.display()
                ),
            ));
        }

        require_single_link_regular_file(handle.as_file(), &before, &display_path)?;
        if promotion_filesystem_id(handle.as_file())? != filesystem {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact file is on another filesystem: {}",
                    display_path.display()
                ),
            ));
        }
        let next_bytes = closure.bytes.checked_add(before.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact byte count overflow",
            )
        })?;
        if next_bytes > MAX_PROMOTION_TREE_BYTES {
            return Err(staged_artifact_limit_error(
                StagedArtifactLimit::AggregateBytes,
                MAX_PROMOTION_TREE_BYTES,
            ));
        }
        let (sha256, bytes) = hash_promotion_file(
            handle.as_file(),
            &display_path,
            before.len(),
            forbidden_prefixes,
        )?;
        let after = handle.as_file().metadata()?;
        require_single_link_regular_file(handle.as_file(), &after, &display_path)?;
        let current = Handle::from_file(open_bound_child_any_handle(directory, name)?)?;
        if bytes != before.len() ||
            after.len() != before.len() ||
            !handles_match(&current, &handle)?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact changed during validation: {}",
                    display_path.display()
                ),
            ));
        }
        closure.bytes = next_bytes;
        closure.artifacts.push(PromotionTreeEntry {
            path: relative,
            kind: PromotionTreeEntryKind::File { sha256, bytes },
        });
    }

    if read_bound_directory_names(directory, maximum)? != names {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "held promoted artifact directory changed during validation",
        ));
    }
    Ok(())
}

fn validate_promotion_directory(
    directory: &BoundDirectory,
    relative_parent: &str,
    depth: usize,
    filesystem: u64,
    forbidden_prefixes: &[Vec<u8>],
    closure: &mut PromotionTreeClosure,
) -> io::Result<()> {
    if depth > MAX_PROMOTION_TREE_DEPTH {
        return Err(staged_artifact_limit_error(
            StagedArtifactLimit::Depth,
            MAX_PROMOTION_TREE_DEPTH as u64,
        ));
    }
    directory.require_current()?;
    if promotion_filesystem_id(directory.handle.as_file())? != filesystem {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "staged artifact tree crosses a filesystem boundary: {}",
                directory.requested_path.display()
            ),
        ));
    }

    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&directory.requested_path)? {
        entries.push(entry?);
        if entries.len() as u64 > MAX_PROMOTION_TREE_ENTRIES {
            return Err(staged_artifact_limit_error(
                StagedArtifactLimit::Entries,
                MAX_PROMOTION_TREE_ENTRIES,
            ));
        }
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        closure.entries = closure.entries.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact entry count overflow",
            )
        })?;
        if closure.entries > MAX_PROMOTION_TREE_ENTRIES {
            return Err(staged_artifact_limit_error(
                StagedArtifactLimit::Entries,
                MAX_PROMOTION_TREE_ENTRIES,
            ));
        }
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact names must be valid UTF-8",
            )
        })?;
        let relative = if relative_parent.is_empty() {
            name.to_owned()
        } else {
            format!("{relative_parent}/{name}")
        };
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)?;
        if path_metadata_is_alias(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact tree may not contain symlinks or reparse points: {}",
                    path.display()
                ),
            ));
        }
        if metadata.is_dir() {
            let child = BoundDirectory::open(path)?;
            if promotion_filesystem_id(child.handle.as_file())? != filesystem {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "staged artifact tree crosses a filesystem boundary: {}",
                        child.requested_path.display()
                    ),
                ));
            }
            closure.artifacts.push(PromotionTreeEntry {
                path: relative.clone(),
                kind: PromotionTreeEntryKind::Directory,
            });
            validate_promotion_directory(
                &child,
                &relative,
                depth + 1,
                filesystem,
                forbidden_prefixes,
                closure,
            )?;
            child.require_current()?;
            continue;
        }
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact tree may only contain regular files and directories: {}",
                    path.display()
                ),
            ));
        }

        let file = File::open(&path)?;
        let handle = Handle::from_file(file)?;
        if !path_matches_handle(&path, &handle)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact path changed while opening: {}",
                    path.display()
                ),
            ));
        }
        let before = handle.as_file().metadata()?;
        require_single_link_regular_file(handle.as_file(), &before, &path)?;
        if promotion_filesystem_id(handle.as_file())? != filesystem {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact file is on another filesystem: {}",
                    path.display()
                ),
            ));
        }
        let next_bytes = closure.bytes.checked_add(before.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact byte count overflow",
            )
        })?;
        if next_bytes > MAX_PROMOTION_TREE_BYTES {
            return Err(staged_artifact_limit_error(
                StagedArtifactLimit::AggregateBytes,
                MAX_PROMOTION_TREE_BYTES,
            ));
        }
        let (sha256, bytes) =
            hash_promotion_file(handle.as_file(), &path, before.len(), forbidden_prefixes)?;
        let after = handle.as_file().metadata()?;
        require_single_link_regular_file(handle.as_file(), &after, &path)?;
        if bytes != before.len() ||
            after.len() != before.len() ||
            !path_matches_handle(&path, &handle)?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact changed during validation: {}",
                    path.display()
                ),
            ));
        }
        closure.bytes = next_bytes;
        closure.artifacts.push(PromotionTreeEntry {
            path: relative,
            kind: PromotionTreeEntryKind::File { sha256, bytes },
        });
    }
    directory.require_current()
}

#[cfg(unix)]
fn require_single_link_regular_file(
    _file: &File,
    metadata: &std::fs::Metadata,
    path: &Path,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    if metadata.is_file() && metadata.nlink() == 1 {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "staged artifact must be a single-link regular file: {}",
            path.display()
        ),
    ))
}

#[cfg(windows)]
fn require_single_link_regular_file(
    file: &File,
    metadata: &std::fs::Metadata,
    path: &Path,
) -> io::Result<()> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };

    let mut information = FILE_STANDARD_INFO::default();
    // SAFETY: the file handle remains live and the output buffer has the exact advertised size.
    let succeeded = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileStandardInfo,
            (&raw mut information).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    if !path_metadata_is_alias(metadata) && metadata.is_file() && information.NumberOfLinks == 1 {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "staged artifact must be a single-link regular file: {}",
            path.display()
        ),
    ))
}

#[cfg(not(any(unix, windows)))]
fn require_single_link_regular_file(
    _file: &File,
    _metadata: &std::fs::Metadata,
    _path: &Path,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "regular-file link-count validation is unsupported on this platform",
    ))
}

fn hash_promotion_file(
    file: &File,
    path: &Path,
    expected_bytes: u64,
    forbidden_prefixes: &[Vec<u8>],
) -> io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut bytes = 0_u64;
    let mut tail = Vec::new();
    let longest_prefix = forbidden_prefixes.iter().map(Vec::len).max().unwrap_or(0);
    let scans_decoded_json = matches!(
        path.extension().and_then(OsStr::to_str),
        Some("json" | "jsonl")
    );
    let mut json_scanner =
        scans_decoded_json.then(|| JsonPrivatePathScanner::new(forbidden_prefixes));
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let remaining = expected_bytes.saturating_sub(bytes);
        let bounded_read = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
        let read = read_open_file_at(file, &mut buffer[..bounded_read], bytes)?;
        if read == 0 {
            break;
        }
        if bytes.saturating_add(read as u64) > expected_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("staged artifact grew during validation: {}", path.display()),
            ));
        }
        let chunk = &buffer[..read];
        hasher.update(chunk);
        let mut searchable = Vec::with_capacity(tail.len() + chunk.len());
        searchable.extend_from_slice(&tail);
        searchable.extend_from_slice(chunk);
        if forbidden_prefixes
            .iter()
            .any(|prefix| contains_private_fragment_bytes(&searchable, prefix))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "staged artifact contains a private staging path: {}",
                    path.display()
                ),
            ));
        }
        if let Some(scanner) = &mut json_scanner {
            scanner.feed(chunk, path)?;
        }
        let retain = longest_prefix.saturating_sub(1).min(searchable.len());
        tail.clear();
        tail.extend_from_slice(&searchable[searchable.len() - retain..]);
        bytes = bytes.checked_add(read as u64).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "staged artifact byte count overflow",
            )
        })?;
    }
    if let Some(scanner) = json_scanner {
        scanner.finish(path)?;
    }
    Ok((
        format!("sha256:{}", lowercase_hex(&hasher.finalize())),
        bytes,
    ))
}

struct JsonPrivatePathScanner<'a> {
    forbidden_prefixes: &'a [Vec<u8>],
    longest_prefix: usize,
    tail: std::collections::VecDeque<u8>,
    in_string: bool,
    escaped: bool,
    unicode_digits: u8,
    unicode_value: u16,
    pending_high_surrogate: Option<u16>,
}

impl<'a> JsonPrivatePathScanner<'a> {
    fn new(forbidden_prefixes: &'a [Vec<u8>]) -> Self {
        Self {
            forbidden_prefixes,
            longest_prefix: forbidden_prefixes.iter().map(Vec::len).max().unwrap_or(0),
            tail: std::collections::VecDeque::new(),
            in_string: false,
            escaped: false,
            unicode_digits: 0,
            unicode_value: 0,
            pending_high_surrogate: None,
        }
    }

    fn feed(&mut self, bytes: &[u8], path: &Path) -> io::Result<()> {
        for byte in bytes {
            if self.unicode_digits != 0 {
                let digit = match byte {
                    b'0'..=b'9' => u16::from(*byte - b'0'),
                    b'a'..=b'f' => u16::from(*byte - b'a' + 10),
                    b'A'..=b'F' => u16::from(*byte - b'A' + 10),
                    _ => return Err(invalid_json_escape(path)),
                };
                self.unicode_value = (self.unicode_value << 4) | digit;
                self.unicode_digits -= 1;
                if self.unicode_digits == 0 {
                    self.append_unicode_escape(path)?;
                    self.escaped = false;
                }
                continue;
            }
            if !self.in_string {
                if *byte == b'"' {
                    self.in_string = true;
                    self.tail.clear();
                    self.pending_high_surrogate = None;
                }
                continue;
            }
            if self.escaped {
                match byte {
                    b'"' | b'\\' | b'/' => self.append_decoded(&[*byte], path)?,
                    b'b' => self.append_decoded(&[0x08], path)?,
                    b'f' => self.append_decoded(&[0x0c], path)?,
                    b'n' => self.append_decoded(b"\n", path)?,
                    b'r' => self.append_decoded(b"\r", path)?,
                    b't' => self.append_decoded(b"\t", path)?,
                    b'u' => {
                        self.unicode_digits = 4;
                        self.unicode_value = 0;
                        continue;
                    },
                    _ => return Err(invalid_json_escape(path)),
                }
                self.escaped = false;
                continue;
            }
            match byte {
                b'\\' => self.escaped = true,
                b'"' => {
                    if self.pending_high_surrogate.is_some() {
                        return Err(invalid_json_escape(path));
                    }
                    self.in_string = false;
                    self.tail.clear();
                },
                0x00..=0x1f => return Err(invalid_json_escape(path)),
                _ => self.append_decoded(&[*byte], path)?,
            }
        }
        Ok(())
    }

    fn append_unicode_escape(&mut self, path: &Path) -> io::Result<()> {
        let code = self.unicode_value;
        self.unicode_value = 0;
        match code {
            0xd800..=0xdbff => {
                if self.pending_high_surrogate.replace(code).is_some() {
                    return Err(invalid_json_escape(path));
                }
                Ok(())
            },
            0xdc00..=0xdfff => {
                let high = self
                    .pending_high_surrogate
                    .take()
                    .ok_or_else(|| invalid_json_escape(path))?;
                let scalar =
                    0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(code) - 0xdc00);
                self.append_scalar(scalar, path)
            },
            _ => {
                if self.pending_high_surrogate.is_some() {
                    return Err(invalid_json_escape(path));
                }
                self.append_scalar(u32::from(code), path)
            },
        }
    }

    fn append_scalar(&mut self, scalar: u32, path: &Path) -> io::Result<()> {
        let value = char::from_u32(scalar).ok_or_else(|| invalid_json_escape(path))?;
        let mut encoded = [0_u8; 4];
        self.append_decoded(value.encode_utf8(&mut encoded).as_bytes(), path)
    }

    fn append_decoded(&mut self, bytes: &[u8], path: &Path) -> io::Result<()> {
        for byte in bytes {
            self.tail.push_back(*byte);
            if self.tail.len() > self.longest_prefix {
                self.tail.pop_front();
            }
            if self
                .forbidden_prefixes
                .iter()
                .any(|prefix| deque_ends_with_private_fragment(&self.tail, prefix))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "staged JSON artifact contains a decoded private staging path: {}",
                        path.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    fn finish(self, path: &Path) -> io::Result<()> {
        if self.in_string ||
            self.escaped ||
            self.unicode_digits != 0 ||
            self.pending_high_surrogate.is_some()
        {
            return Err(invalid_json_escape(path));
        }
        Ok(())
    }
}

fn contains_private_fragment_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let first = needle[0];
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let last_start = haystack.len() - needle.len();
        let Some(relative) = haystack[offset..=last_start]
            .iter()
            .position(|byte| *byte == first || cfg!(windows) && byte.eq_ignore_ascii_case(&first))
        else {
            return false;
        };
        offset += relative;
        let candidate = &haystack[offset..offset + needle.len()];
        if candidate == needle || cfg!(windows) && candidate.eq_ignore_ascii_case(needle) {
            return true;
        }
        offset += 1;
    }
    false
}

fn deque_ends_with_private_fragment(
    haystack: &std::collections::VecDeque<u8>,
    needle: &[u8],
) -> bool {
    !needle.is_empty() &&
        needle.len() <= haystack.len() &&
        haystack
            .iter()
            .rev()
            .zip(needle.iter().rev())
            .all(|(candidate, expected)| {
                candidate == expected || cfg!(windows) && candidate.eq_ignore_ascii_case(expected)
            })
}

fn invalid_json_escape(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "staged JSON artifact has invalid string escaping: {}",
            path.display()
        ),
    )
}

#[cfg(any(unix, windows))]
fn require_bound_child_identity(
    parent: &BoundDirectory,
    name: &OsStr,
    expected: &Handle,
    label: &str,
) -> io::Result<()> {
    immediate_child_name(Path::new(name), label)?;
    // This identity-only reopen must coexist with the Windows DELETE-capable handle retained by
    // a movable staged directory. The general child-directory opener intentionally denies delete
    // sharing so input authorities cannot be renamed while held.
    let current = Handle::from_file(open_bound_child_any_handle(parent, name)?)?;
    let metadata = current.as_file().metadata()?;
    if path_metadata_is_alias(&metadata) || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not a directory"),
        ));
    }
    if handles_match(&current, expected)? {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{label} does not match the held private root"),
    ))
}

#[cfg(not(any(unix, windows)))]
fn require_bound_child_identity(
    _parent: &BoundDirectory,
    _name: &OsStr,
    _expected: &Handle,
    _label: &str,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "relative child identity is unsupported on this platform",
    ))
}

fn require_child_absent(parent: &BoundDirectory, name: &OsStr, label: &str) -> io::Result<()> {
    parent.require_current()?;
    require_held_child_absent(parent, name, label)
}

#[cfg(unix)]
fn require_held_child_absent(parent: &BoundDirectory, name: &OsStr, label: &str) -> io::Result<()> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let name = CString::new(name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} contains a NUL byte"),
        )
    })?;
    let mut metadata = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the parent descriptor and C string remain live; metadata points to writable storage.
    let result = unsafe {
        libc::fstatat(
            parent.handle.as_file().as_raw_fd(),
            name.as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == 0 {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{label} already exists"),
        ));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(windows)]
fn require_held_child_absent(parent: &BoundDirectory, name: &OsStr, label: &str) -> io::Result<()> {
    immediate_child_name(Path::new(name), label)?;
    match open_bound_child_any_handle(parent, name) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{label} already exists"),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(not(any(unix, windows)))]
fn require_held_child_absent(
    _parent: &BoundDirectory,
    _name: &OsStr,
    _label: &str,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "relative child validation is unsupported on this platform",
    ))
}

#[cfg(unix)]
fn remove_empty_bound_directory(
    directory: &BoundDirectory,
    parent: &BoundDirectory,
    name: &OsStr,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    directory.require_current()?;
    parent.require_current()?;
    let name = CString::new(name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "private container name contains a NUL byte",
        )
    })?;
    // SAFETY: the held parent descriptor and normal basename remain live for the unlinkat call.
    let result = unsafe {
        libc::unlinkat(
            parent.handle.as_file().as_raw_fd(),
            name.as_ptr(),
            libc::AT_REMOVEDIR,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn remove_empty_bound_directory(
    directory: &BoundDirectory,
    parent: &BoundDirectory,
    _name: &OsStr,
) -> io::Result<()> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    if !directory.movable {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private container was not opened with Windows delete access",
        ));
    }
    directory.require_current()?;
    parent.require_current()?;
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the identity-bound directory handle remains live and the disposition buffer has
    // the exact advertised size. Windows rejects this operation while the directory is non-empty.
    let succeeded = unsafe {
        SetFileInformationByHandle(
            directory.handle.as_file().as_raw_handle() as _,
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if succeeded == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(unix, windows)))]
fn remove_empty_bound_directory(
    _directory: &BoundDirectory,
    _parent: &BoundDirectory,
    _name: &OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "identity-bound private container removal is unsupported on this platform",
    ))
}

#[cfg(target_os = "linux")]
fn rename_bound_directory_no_replace(
    _source: &BoundDirectory,
    source_parent: &BoundDirectory,
    source_name: &OsStr,
    destination_parent: &BoundDirectory,
    destination_name: &OsStr,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let source_name = CString::new(source_name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging name contains a NUL byte",
        )
    })?;
    let destination_name = CString::new(destination_name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "public name contains a NUL byte",
        )
    })?;
    // SAFETY: both names and held parent descriptors remain live for the syscall. RENAME_NOREPLACE
    // makes destination creation exclusive; ENOSYS or unsupported-filesystem errors fail closed.
    let result = unsafe {
        libc::renameat2(
            source_parent.handle.as_file().as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.handle.as_file().as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn rename_bound_directory_no_replace(
    _source: &BoundDirectory,
    source_parent: &BoundDirectory,
    source_name: &OsStr,
    destination_parent: &BoundDirectory,
    destination_name: &OsStr,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let source_name = CString::new(source_name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging name contains a NUL byte",
        )
    })?;
    let destination_name = CString::new(destination_name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "public name contains a NUL byte",
        )
    })?;
    // SAFETY: both names and held parent descriptors remain live for the call. RENAME_EXCL
    // forbids replacement and there is intentionally no path-based fallback.
    let result = unsafe {
        libc::renameatx_np(
            source_parent.handle.as_file().as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.handle.as_file().as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn rename_bound_directory_no_replace(
    source: &BoundDirectory,
    _source_parent: &BoundDirectory,
    _source_name: &OsStr,
    destination_parent: &BoundDirectory,
    destination_name: &OsStr,
) -> io::Result<()> {
    use std::mem::{offset_of, size_of};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
    };
    use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    if !source.movable {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staged directory was not opened with Windows move access",
        ));
    }
    let destination_name: Vec<u16> = destination_name.encode_wide().collect();
    if destination_name.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "public name contains an embedded NUL",
        ));
    }
    let name_bytes = destination_name
        .len()
        .checked_mul(size_of::<u16>())
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "public name is too long"))?;
    let information_bytes = offset_of!(FILE_RENAME_INFORMATION, FileName)
        .checked_add(name_bytes as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "public name is too long"))?
        .max(size_of::<FILE_RENAME_INFORMATION>());
    let information_length = u32::try_from(information_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "public name is too long"))?;
    let word_count = information_bytes.div_ceil(size_of::<usize>());
    let mut storage = vec![0_usize; word_count];
    let information = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();

    // SAFETY: storage is aligned and sized for the fixed header plus UTF-16 tail. The movable
    // source handle and destination-parent root handle remain owned for the whole call.
    let status = unsafe {
        (*information).Anonymous.ReplaceIfExists = false;
        (*information).RootDirectory = destination_parent.handle.as_file().as_raw_handle() as _;
        (*information).FileNameLength = name_bytes;
        std::ptr::copy_nonoverlapping(
            destination_name.as_ptr(),
            std::ptr::addr_of_mut!((*information).FileName).cast::<u16>(),
            destination_name.len(),
        );
        let mut io_status = IO_STATUS_BLOCK::default();
        NtSetInformationFile(
            source.handle.as_file().as_raw_handle() as _,
            &mut io_status,
            information.cast(),
            information_length,
            FileRenameInformation,
        )
    };
    if status < 0 {
        // SAFETY: this is a pure status-code conversion.
        let windows_error = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(windows_error as i32));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_bound_directory_no_replace(
    _source: &BoundDirectory,
    _source_parent: &BoundDirectory,
    _source_name: &OsStr,
    _destination_parent: &BoundDirectory,
    _destination_name: &OsStr,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace artifact promotion is unsupported on this platform",
    ))
}

fn require_directory_without_symlink(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if path_metadata_is_alias(&metadata) || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "bundle artifact root must be a directory, not a symlink or special file: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn require_path_without_aliases(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        let metadata = std::fs::symlink_metadata(ancestor)?;
        if path_metadata_is_alias(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "publication paths may not contain symlink or reparse-point components: {}",
                    ancestor.display()
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn path_metadata_is_alias(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
pub(crate) fn path_metadata_is_alias(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn path_matches_handle(path: &Path, expected: &Handle) -> io::Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if path_metadata_is_alias(&metadata) || !metadata.is_file() {
        return Ok(false);
    }
    handles_match(&Handle::from_path(path)?, expected)
}

#[cfg(not(windows))]
fn handles_match(left: &Handle, right: &Handle) -> io::Result<bool> {
    Ok(left == right)
}

#[cfg(unix)]
fn open_file_identity(file: &File, _path: &Path) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata()?;
    Ok(format!(
        "unix:{:016x}:{:016x}",
        metadata.dev(),
        metadata.ino()
    ))
}

#[cfg(windows)]
fn open_file_identity(file: &File, _path: &Path) -> io::Result<String> {
    let (volume, identifier) = windows_file_identity(file)?;
    Ok(format!(
        "windows:{volume:016x}:{}",
        lowercase_hex(&identifier)
    ))
}

#[cfg(not(any(unix, windows)))]
fn open_file_identity(_file: &File, path: &Path) -> io::Result<String> {
    Ok(format!("path:{}", receipt_path(path)?))
}

#[cfg(windows)]
fn handles_match(left: &Handle, right: &Handle) -> io::Result<bool> {
    Ok(windows_file_identity(left.as_file())? == windows_file_identity(right.as_file())?)
}

#[cfg(windows)]
fn windows_file_identity(file: &File) -> io::Result<(u64, [u8; 16])> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut identity = FILE_ID_INFO::default();
    // SAFETY: the file handle remains live and the output buffer has the exact
    // FILE_ID_INFO size required by FileIdInfo.
    let succeeded = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileIdInfo,
            (&raw mut identity).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((identity.VolumeSerialNumber, identity.FileId.Identifier))
}

#[cfg(unix)]
fn read_open_file_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;

    file.read_at(buffer, offset)
}

#[cfg(windows)]
fn read_open_file_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;

    // Unlike Unix read_at, seek_read sets the handle's shared cursor to the end
    // of each read. Do not write through this handle after verification unless
    // the cursor is restored or synchronized; concurrent use also needs synchronization.
    file.seek_read(buffer, offset)
}

#[cfg(not(any(unix, windows)))]
fn read_open_file_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::io::{Seek, SeekFrom};

    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(offset))?;
    file.read(buffer)
}
fn lowercase_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

#[cfg(unix)]
pub(crate) fn create_private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(path)?;
    #[cfg(target_os = "macos")]
    {
        let validation = File::open(path).and_then(|file| require_no_macos_extended_acl(&file));
        if let Err(error) = validation {
            let _ = std::fs::remove_dir(path);
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn windows_long_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    const LEGACY_CREATE_DIRECTORY_LIMIT: usize = 248;
    const SEP: u16 = b'\\' as u16;
    const QUESTION: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const U: u16 = b'U' as u16;
    const N: u16 = b'N' as u16;
    const C: u16 = b'C' as u16;
    const VERBATIM_PREFIX: &[u16] = &[SEP, SEP, QUESTION, SEP];
    const NT_PREFIX: &[u16] = &[SEP, QUESTION, QUESTION, SEP];
    const DEVICE_PREFIX: &[u16] = &[SEP, SEP, DOT, SEP];
    const UNC_PREFIX: &[u16] = &[SEP, SEP, QUESTION, SEP, U, N, C, SEP];

    let absolute = std::path::absolute(path)?;
    let mut path: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private directory path contains an embedded NUL",
        ));
    }
    if path.starts_with(VERBATIM_PREFIX) || path.starts_with(NT_PREFIX) {
        path.push(0);
        return Ok(path);
    }
    if path.len() + 1 < LEGACY_CREATE_DIRECTORY_LIMIT {
        path.push(0);
        return Ok(path);
    }

    let mut verbatim = Vec::with_capacity(path.len() + UNC_PREFIX.len() + 1);
    if path.starts_with(DEVICE_PREFIX) {
        verbatim.extend_from_slice(VERBATIM_PREFIX);
        verbatim.extend_from_slice(&path[DEVICE_PREFIX.len()..]);
    } else if path.starts_with(&[SEP, SEP]) {
        verbatim.extend_from_slice(UNC_PREFIX);
        verbatim.extend_from_slice(&path[2..]);
    } else if path.get(1) == Some(&(b':' as u16)) && path.get(2) == Some(&SEP) {
        verbatim.extend_from_slice(VERBATIM_PREFIX);
        verbatim.extend_from_slice(&path);
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private directory path could not be normalized for Win32 creation",
        ));
    }
    verbatim.push(0);
    Ok(verbatim)
}

#[cfg(windows)]
pub(crate) fn create_private_directory(path: &Path) -> io::Result<()> {
    use std::mem::size_of;

    use windows_sys::Win32::Security::{
        ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE, InitializeAcl,
        InitializeSecurityDescriptor, OBJECT_INHERIT_ACE, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
        SetSecurityDescriptorOwner,
    };
    use windows_sys::Win32::Storage::FileSystem::{CreateDirectoryW, FILE_ALL_ACCESS};

    let user = current_process_user_sid()?;
    // SAFETY: current_process_user_sid always returns a validated copied SID.
    let sid_bytes = unsafe { windows_sys::Win32::Security::GetLengthSid(user.as_ptr()) };
    if sid_bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let acl_bytes = size_of::<ACL>()
        .checked_add(size_of::<windows_sys::Win32::Security::ACCESS_ALLOWED_ACE>())
        .and_then(|bytes| bytes.checked_sub(size_of::<u32>()))
        .and_then(|bytes| bytes.checked_add(sid_bytes as usize))
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "private DACL is too large"))?;
    let acl_words = (acl_bytes as usize).div_ceil(size_of::<usize>());
    let mut acl_storage = vec![0_usize; acl_words];
    let acl = acl_storage.as_mut_ptr().cast::<ACL>();
    // SAFETY: ACL storage is aligned, writable, and has acl_bytes capacity.
    if unsafe { InitializeAcl(acl, acl_bytes, ACL_REVISION) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let inheritance = CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE;
    // SAFETY: the initialized ACL and copied current-user SID remain live through directory create.
    if unsafe {
        AddAccessAllowedAceEx(
            acl,
            ACL_REVISION,
            inheritance,
            FILE_ALL_ACCESS,
            user.as_ptr(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut descriptor = SECURITY_DESCRIPTOR::default();
    // SAFETY: descriptor points to writable SECURITY_DESCRIPTOR storage.
    if unsafe { InitializeSecurityDescriptor((&raw mut descriptor).cast(), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: descriptor, SID, and ACL all remain live until CreateDirectoryW returns.
    if unsafe { SetSecurityDescriptorOwner((&raw mut descriptor).cast(), user.as_ptr(), 0) } == 0 ||
        unsafe { SetSecurityDescriptorDacl((&raw mut descriptor).cast(), 1, acl, 0) } == 0 ||
        unsafe {
            SetSecurityDescriptorControl(
                (&raw mut descriptor).cast(),
                SE_DACL_PROTECTED,
                SE_DACL_PROTECTED,
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: (&raw mut descriptor).cast(),
        bInheritHandle: 0,
    };
    let path_wide = windows_long_path(path)?;
    // SAFETY: the UTF-16 path is terminated and all security descriptor storage remains live.
    if unsafe { CreateDirectoryW(path_wide.as_ptr(), &raw mut attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let validation =
        open_directory_handle(path).and_then(|file| require_windows_private_directory(&file));
    if let Err(error) = validation {
        let _ = std::fs::remove_dir(path);
        return Err(error);
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn create_private_directory(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

#[cfg(unix)]
fn open_directory_handle(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_bound_directory_names(
    directory: &BoundDirectory,
    maximum: usize,
) -> io::Result<Vec<OsString>> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStringExt;

    let current = CString::new(".").unwrap();
    // SAFETY: the held directory descriptor and static child name remain live. Opening `.` creates
    // an independent directory description for fdopendir without consulting the replaceable path.
    let descriptor = unsafe {
        libc::openat(
            directory.handle.as_file().as_raw_fd(),
            current.as_ptr(),
            libc::O_RDONLY |
                libc::O_CLOEXEC |
                libc::O_DIRECTORY |
                libc::O_NOFOLLOW |
                libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: descriptor is a new owned directory descriptor. fdopendir assumes ownership on
    // success; on failure we reconstruct a File so the descriptor is closed exactly once.
    let stream = unsafe { libc::fdopendir(descriptor) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        drop(unsafe { File::from_raw_fd(descriptor) });
        return Err(error);
    }

    struct DirectoryStream(*mut libc::DIR);
    impl Drop for DirectoryStream {
        fn drop(&mut self) {
            // SAFETY: fdopendir returned this live stream and it has not otherwise been closed.
            unsafe { libc::closedir(self.0) };
        }
    }
    let stream = DirectoryStream(stream);
    let mut names = Vec::new();
    loop {
        // SAFETY: errno is thread-local on the supported Unix targets. Clearing it before readdir
        // distinguishes clean EOF from an enumeration error, which must not look like closure.
        unsafe { *directory_errno_pointer() = 0 };
        // SAFETY: stream is live and this loop does not call readdir concurrently on it.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            // SAFETY: this reads the same thread-local errno cleared immediately above.
            let error = unsafe { *directory_errno_pointer() };
            if error == 0 {
                break;
            }
            return Err(io::Error::from_raw_os_error(error));
        }
        // SAFETY: readdir returned a live entry whose d_name remains valid until the next call.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if names.len() == maximum {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bound directory contains more than {maximum} entries"),
            ));
        }
        names.push(OsString::from_vec(name.to_vec()));
    }
    names.sort();
    Ok(names)
}

#[cfg(target_os = "linux")]
unsafe fn directory_errno_pointer() -> *mut libc::c_int {
    // SAFETY: caller treats the returned pointer as thread-local libc errno storage.
    unsafe { libc::__errno_location() }
}

#[cfg(target_os = "macos")]
unsafe fn directory_errno_pointer() -> *mut libc::c_int {
    // SAFETY: caller treats the returned pointer as thread-local libc errno storage.
    unsafe { libc::__error() }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn read_bound_directory_names(
    _directory: &BoundDirectory,
    _maximum: usize,
) -> io::Result<Vec<OsString>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "descriptor-relative directory enumeration is unsupported on this platform",
    ))
}

#[cfg(windows)]
fn read_bound_directory_names(
    directory: &BoundDirectory,
    maximum: usize,
) -> io::Result<Vec<OsString>> {
    use std::mem::{align_of, offset_of, size_of};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_BOTH_DIR_INFO, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
        GetFileInformationByHandleEx,
    };

    const BUFFER_BYTES: usize = 64 * 1024;
    let word_count = BUFFER_BYTES.div_ceil(size_of::<usize>());
    let mut storage = vec![0_usize; word_count];
    let buffer_bytes = storage.len() * size_of::<usize>();
    let buffer_bytes_u32 = u32::try_from(buffer_bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "bound directory enumeration buffer is too large",
        )
    })?;
    let name_offset = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
    let mut restart = true;
    let mut names = Vec::new();

    loop {
        storage.fill(0);
        let information_class = if restart {
            FileIdBothDirectoryRestartInfo
        } else {
            FileIdBothDirectoryInfo
        };
        // SAFETY: the directory handle and aligned output buffer remain live, and the advertised
        // byte length covers the complete storage allocation.
        let succeeded = unsafe {
            GetFileInformationByHandleEx(
                directory.handle.as_file().as_raw_handle() as _,
                information_class,
                storage.as_mut_ptr().cast(),
                buffer_bytes_u32,
            )
        };
        restart = false;
        if succeeded == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(error);
        }

        let mut offset = 0usize;
        loop {
            if offset % align_of::<FILE_ID_BOTH_DIR_INFO>() != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory enumeration returned a misaligned record",
                ));
            }
            let header_end = offset.checked_add(name_offset).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory enumeration record offset overflow",
                )
            })?;
            if header_end > buffer_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory enumeration returned a truncated record",
                ));
            }
            // SAFETY: storage is pointer-aligned and header_end proves the fixed record prefix is
            // inside the output buffer. Variable-length name bounds are checked before reading it.
            let information = unsafe {
                &*storage
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<FILE_ID_BOTH_DIR_INFO>()
            };
            let name_bytes = usize::try_from(information.FileNameLength).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory entry name is too large",
                )
            })?;
            if name_bytes % size_of::<u16>() != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory entry name has an invalid UTF-16 byte length",
                ));
            }
            let record_bytes = name_offset.checked_add(name_bytes).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory entry length overflow",
                )
            })?;
            let record_end = offset.checked_add(record_bytes).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory entry offset overflow",
                )
            })?;
            if record_end > buffer_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory enumeration returned a truncated name",
                ));
            }
            let next = information.NextEntryOffset as usize;
            if next != 0 && (next < record_bytes || offset.saturating_add(next) > buffer_bytes) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory enumeration returned an invalid next-entry offset",
                ));
            }

            let name_words = name_bytes / size_of::<u16>();
            // SAFETY: record_end proves this exact UTF-16 name range lies inside storage.
            let name = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::addr_of!(information.FileName).cast::<u16>(),
                    name_words,
                )
            };
            if name.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bound directory entry name contains an embedded NUL",
                ));
            }
            let name = OsString::from_wide(name);
            if name != OsStr::new(".") && name != OsStr::new("..") {
                if names.len() == maximum {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("bound directory contains more than {maximum} entries"),
                    ));
                }
                names.push(name);
            }

            if next == 0 {
                break;
            }
            offset += next;
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(unix)]
fn open_bound_child_any_handle(parent: &BoundDirectory, name: &OsStr) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    let name = CString::new(name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "bound child name contains a NUL byte",
        )
    })?;
    // SAFETY: the held parent descriptor and child name remain live. O_NOFOLLOW binds the opened
    // object itself rather than an alias, and O_NONBLOCK prevents special files from stalling.
    let descriptor = unsafe {
        libc::openat(
            parent.handle.as_file().as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned this new owned descriptor.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(unix)]
fn open_bound_child_directory_handle(parent: &BoundDirectory, name: &OsStr) -> io::Result<File> {
    let file = open_bound_child_any_handle(parent, name)?;
    let metadata = file.metadata()?;
    if metadata.is_dir() && !path_metadata_is_alias(&metadata) {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bound child is not a directory",
        ))
    }
}

#[cfg(windows)]
fn open_bound_child_directory_handle(parent: &BoundDirectory, name: &OsStr) -> io::Result<File> {
    use windows_sys::Wdk::Storage::FileSystem::FILE_DIRECTORY_FILE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_TRAVERSE, READ_CONTROL, SYNCHRONIZE,
    };

    open_bound_child_handle(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        FILE_DIRECTORY_FILE,
    )
}

#[cfg(windows)]
fn open_bound_child_any_handle(parent: &BoundDirectory, name: &OsStr) -> io::Result<File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, READ_CONTROL, SYNCHRONIZE,
    };

    open_bound_child_handle(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        0,
    )
}

#[cfg(not(any(unix, windows)))]
fn open_bound_child_any_handle(_parent: &BoundDirectory, _name: &OsStr) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "relative child open is unsupported on this platform",
    ))
}

#[cfg(unix)]
fn open_bound_child_file_handle(parent: &BoundDirectory, name: &OsStr) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    let name = CString::new(name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "bound child name contains a NUL byte",
        )
    })?;
    // SAFETY: the held parent descriptor and child name remain live. O_NOFOLLOW and O_NONBLOCK
    // make aliases and blocking special files fail before any bytes are read.
    let descriptor = unsafe {
        libc::openat(
            parent.handle.as_file().as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned this new owned descriptor.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(windows)]
fn open_bound_child_file_handle(parent: &BoundDirectory, name: &OsStr) -> io::Result<File> {
    use windows_sys::Wdk::Storage::FileSystem::FILE_NON_DIRECTORY_FILE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, READ_CONTROL, SYNCHRONIZE,
    };

    open_bound_child_handle(
        parent,
        name,
        FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ,
        FILE_NON_DIRECTORY_FILE,
    )
}

#[cfg(windows)]
fn open_bound_child_handle(
    parent: &BoundDirectory,
    name: &OsStr,
    desired_access: u32,
    share_access: u32,
    object_kind: u32,
) -> io::Result<File> {
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
        NtOpenFile,
    };
    use windows_sys::Win32::Foundation::{OBJ_DONT_REPARSE, RtlNtStatusToDosError, UNICODE_STRING};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let mut name: Vec<u16> = name.encode_wide().collect();
    if name.is_empty() || name.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bound child name is empty or contains an embedded NUL",
        ));
    }
    let name_bytes = name
        .len()
        .checked_mul(size_of::<u16>())
        .and_then(|bytes| u16::try_from(bytes).ok())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "bound child name is too long")
        })?;
    let name = UNICODE_STRING {
        Length: name_bytes,
        MaximumLength: name_bytes,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.handle.as_file().as_raw_handle() as _,
        ObjectName: &raw const name,
        Attributes: OBJ_DONT_REPARSE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut handle = std::ptr::null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    // SAFETY: the held parent, UTF-16 name, object attributes, output handle, and status block all
    // remain live. RootDirectory makes the single validated name relative to the bound parent,
    // while OBJ_DONT_REPARSE and FILE_OPEN_REPARSE_POINT prevent traversal through aliases.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            desired_access,
            &attributes,
            &mut io_status,
            share_access,
            object_kind |
                FILE_OPEN_FOR_BACKUP_INTENT |
                FILE_OPEN_REPARSE_POINT |
                FILE_SYNCHRONOUS_IO_NONALERT,
        )
    };
    if status < 0 {
        // SAFETY: RtlNtStatusToDosError is a pure status-code conversion.
        let error = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    if handle.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bound child open succeeded without returning a handle",
        ));
    }
    // SAFETY: successful NtOpenFile returned this newly owned handle exactly once.
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(unix)]
fn open_bound_directory_handle(path: &Path, _movable: bool) -> io::Result<File> {
    open_directory_handle(path)
}

#[cfg(windows)]
fn open_directory_handle(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, READ_CONTROL,
        SYNCHRONIZE,
    };

    OpenOptions::new()
        .access_mode(
            FILE_ADD_FILE |
                FILE_ADD_SUBDIRECTORY |
                FILE_LIST_DIRECTORY |
                FILE_READ_ATTRIBUTES |
                FILE_TRAVERSE |
                READ_CONTROL |
                SYNCHRONIZE,
        )
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Return every distinct 8.3 spelling that can address an existing Windows path.
///
/// The full short path covers aliases in any parent component; the leaf token covers decoded
/// relative diagnostics. An unavailable alias is represented by an empty vector, while query,
/// sizing, encoding, or identity ambiguity fails closed.
#[cfg(windows)]
pub(crate) fn windows_short_path_aliases(path: &Path) -> io::Result<Vec<OsString>> {
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    let wide = windows_long_path(path)?;

    // SAFETY: wide is a live NUL-terminated input and the documented zero-sized query accepts a
    // null output pointer.
    let required = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if required == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut short = vec![0_u16; required as usize];
    // SAFETY: both buffers remain live, the input is NUL-terminated, and the output has exactly
    // the capacity returned by the first query.
    let copied = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), required) };
    if copied == 0 {
        return Err(io::Error::last_os_error());
    }
    if copied >= required || short[copied as usize] != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short-path query returned an ambiguous buffer length",
        ));
    }
    short.truncate(copied as usize);
    if short.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short-path query returned an embedded NUL",
        ));
    }

    let short_path = PathBuf::from(OsString::from_wide(&short));
    let original = Handle::from_path(path)?;
    let shortened = Handle::from_path(&short_path)?;
    if !handles_match(&original, &shortened)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short-path query returned a different filesystem object",
        ));
    }

    let mut aliases = Vec::new();
    if short_path != path {
        aliases.push(short_path.as_os_str().to_owned());
    }
    if let (Some(short_leaf), Some(long_leaf)) = (short_path.file_name(), path.file_name()) {
        if short_leaf != long_leaf {
            aliases.push(short_leaf.to_owned());
        }
    }
    aliases.sort();
    aliases.dedup();
    Ok(aliases)
}

#[cfg(windows)]
fn open_bound_directory_handle(path: &Path, movable: bool) -> io::Result<File> {
    if !movable {
        return open_directory_handle(path);
    }

    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        READ_CONTROL, SYNCHRONIZE,
    };

    OpenOptions::new()
        .access_mode(
            DELETE |
                FILE_LIST_DIRECTORY |
                FILE_READ_ATTRIBUTES |
                FILE_TRAVERSE |
                READ_CONTROL |
                SYNCHRONIZE,
        )
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_directory_handle(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_bound_directory_handle(path: &Path, _movable: bool) -> io::Result<File> {
    open_directory_handle(path)
}

#[cfg(unix)]
pub(crate) fn private_file_options() -> OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;

    let mut options = OpenOptions::new();
    options.mode(0o600);
    options
}

#[cfg(not(unix))]
pub(crate) fn private_file_options() -> OpenOptions {
    OpenOptions::new()
}

