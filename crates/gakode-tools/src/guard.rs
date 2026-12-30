use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{self as rfs, AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

/// Path confinement for the file tools. `confine = true` means the resolved path must stay
/// inside one of the allowed roots (the project root, its Git common/worktree directories,
/// `/tmp` and `/nix/store`, per IF-10). Every directory component up to the target's parent is
/// opened relative to the already-opened parent directory fd with `O_NOFOLLOW`, so a symlink or
/// a parent swapped mid-call is rejected by the kernel at open time, never trusted from an
/// earlier check. A symlink at the final, leaf position is followed (one hop at a time, each
/// confined the same way) rather than refused outright, matching "opened without following a
/// symlink out of these [roots]": a leaf symlink that stays inside is fine, one that would leave
/// them is not.
pub struct Guard {
    root: PathBuf,
    anchors: Vec<(PathBuf, OwnedFd)>,
}

#[derive(Debug)]
pub enum GuardError {
    Outside,
    Io(io::Error),
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuardError::Outside => write!(f, "path is outside the allowed roots"),
            GuardError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for GuardError {
    fn from(e: io::Error) -> Self {
        GuardError::Io(e)
    }
}

const WALK_DIR_FLAGS: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::RDONLY)
    .union(OFlags::CLOEXEC);

fn normalize(path: &Path) -> PathBuf {
    let mut out: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.last(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out.into_iter().collect()
}

fn already_exists() -> GuardError {
    GuardError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "destination already exists",
    ))
}

fn too_many_symlinks() -> GuardError {
    GuardError::Io(io::Error::new(
        io::ErrorKind::InvalidInput,
        "too many levels of symbolic links",
    ))
}

fn is_symlink_mode(st_mode: u32) -> bool {
    (st_mode & 0o170000) == 0o120000
}

fn open_anchor(path: &Path) -> io::Result<OwnedFd> {
    rfs::open(
        path,
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)
}

/// `<root>/.git` points outside the root for a linked worktree. Resolve that indirection the
/// same way `git` does: read the `gitdir:` pointer, then its `commondir` if present.
fn git_common_dirs(root: &Path) -> Vec<PathBuf> {
    let dot_git = root.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return Vec::new();
    };
    if meta.is_dir() {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&dot_git) else {
        return Vec::new();
    };
    let Some(rest) = text.trim().strip_prefix("gitdir:") else {
        return Vec::new();
    };
    let gitdir = PathBuf::from(rest.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        root.join(gitdir)
    };
    let gitdir = std::fs::canonicalize(&gitdir).unwrap_or(gitdir);
    let mut dirs = vec![gitdir.clone()];
    if let Ok(common) = std::fs::read_to_string(gitdir.join("commondir")) {
        let common_path = PathBuf::from(common.trim());
        let common_path = if common_path.is_absolute() {
            common_path
        } else {
            gitdir.join(common_path)
        };
        if let Ok(resolved) = std::fs::canonicalize(&common_path) {
            dirs.push(resolved);
        }
    }
    dirs
}

fn read_link_at(dir: &OwnedFd, name: &OsStr) -> io::Result<PathBuf> {
    let link = rfs::readlinkat(dir, name, Vec::new()).map_err(io::Error::from)?;
    Ok(PathBuf::from(OsString::from_vec(link.into_bytes())))
}

impl Guard {
    /// `jailed` does not change which places are allowed: IF-10 allows the root, Git
    /// directories, `/tmp` and `/nix/store` unconditionally.
    pub fn new(root: PathBuf, _jailed: bool) -> Self {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let mut candidates = vec![root.clone()];
        candidates.extend(git_common_dirs(&root));
        candidates.push(PathBuf::from("/tmp"));
        candidates.push(PathBuf::from("/nix/store"));
        candidates.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
        candidates.dedup();
        let anchors = candidates
            .into_iter()
            .filter_map(|p| open_anchor(&p).ok().map(|fd| (p, fd)))
            .collect();
        Guard { root, anchors }
    }

    /// Resolves a possibly-relative path against the project root given to `Tools::new`. Never
    /// depends on the process's own working directory, for either value of `confine`.
    pub fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        }
    }

    fn candidates(&self, absolute: &Path) -> Vec<(&OwnedFd, PathBuf)> {
        let normalized = normalize(absolute);
        self.anchors
            .iter()
            .filter_map(|(root, fd)| {
                normalized
                    .strip_prefix(root)
                    .ok()
                    .map(|rel| (fd, rel.to_path_buf()))
            })
            .collect()
    }

    fn walk_to_parent(
        &self,
        anchor: &OwnedFd,
        rel: &Path,
    ) -> Result<(OwnedFd, OsString), GuardError> {
        let mut components: Vec<Component<'_>> = rel.components().collect();
        let name = components
            .pop()
            .ok_or(GuardError::Outside)?
            .as_os_str()
            .to_owned();
        let mut cur =
            rfs::openat(anchor, ".", WALK_DIR_FLAGS, Mode::empty()).map_err(io::Error::from)?;
        for comp in components {
            cur = rfs::openat(&cur, comp.as_os_str(), WALK_DIR_FLAGS, Mode::empty())
                .map_err(io::Error::from)?;
        }
        Ok((cur, name))
    }

    /// Confined (parent directory fd, leaf name) for `path`. Every component up to the parent
    /// is a real directory opened with `O_NOFOLLOW`; the leaf name itself is not checked here
    /// and may or may not exist.
    fn locate(&self, path: &Path) -> Result<(OwnedFd, OsString), GuardError> {
        let absolute = self.resolve(path);
        let candidates = self.candidates(&absolute);
        if candidates.is_empty() {
            return Err(GuardError::Outside);
        }
        let mut last = None;
        for (anchor, rel) in candidates {
            match self.walk_to_parent(anchor, &rel) {
                Ok(v) => return Ok(v),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap())
    }

    fn join_symlink_target(&self, original: &Path, link: PathBuf) -> PathBuf {
        if link.is_absolute() {
            return link;
        }
        self.resolve(original)
            .parent()
            .map(|p| p.join(&link))
            .unwrap_or(link)
    }

    /// Resolves `path` to its real (parent directory fd, leaf name), following a leaf symlink
    /// chain (confined at every hop, bounded depth): the actual target a chain of symlinks
    /// leads to, not the symlink entry itself.
    fn resolve_leaf(&self, path: &Path, depth: u8) -> Result<(OwnedFd, OsString), GuardError> {
        if depth > 8 {
            return Err(too_many_symlinks());
        }
        let (dir_fd, name) = self.locate(path)?;
        match rfs::statat(&dir_fd, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) if is_symlink_mode(st.st_mode) => {
                let link = read_link_at(&dir_fd, name.as_os_str())?;
                let target = self.join_symlink_target(path, link);
                self.resolve_leaf(&target, depth + 1)
            }
            _ => Ok((dir_fd, name)),
        }
    }

    fn open_root_or_leaf(&self, path: &Path, leaf_oflags: OFlags) -> Result<OwnedFd, GuardError> {
        let normalized = normalize(&self.resolve(path));
        for (root, fd) in &self.anchors {
            if &normalized == root {
                return rfs::openat(
                    fd,
                    ".",
                    OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| GuardError::Io(e.into()));
            }
        }
        let (dir_fd, name) = self.resolve_leaf(path, 0)?;
        // NONBLOCK: a FIFO (or other special file) opened for reading without it blocks the
        // calling thread until a writer connects, which, run inline in an async worker, would
        // freeze every other call. Opening (and reading, for an ordinary file) is unaffected.
        rfs::openat(
            &dir_fd,
            name.as_os_str(),
            leaf_oflags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| GuardError::Io(e.into()))
    }

    pub fn open_dir(&self, path: &Path) -> Result<OwnedFd, GuardError> {
        self.open_root_or_leaf(path, OFlags::DIRECTORY | OFlags::RDONLY)
    }

    /// Like `open_dir`, but also accepts a plain file (`grep`'s `path` may be either).
    pub fn open_any(&self, path: &Path) -> Result<OwnedFd, GuardError> {
        self.open_root_or_leaf(path, OFlags::RDONLY)
    }

    pub fn open_read(&self, path: &Path) -> Result<File, GuardError> {
        self.open_any(path).map(File::from)
    }

    pub fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, GuardError> {
        use std::io::Read;
        let mut file = self.open_read(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(GuardError::Io)?;
        Ok(bytes)
    }

    /// Opens the directory `dir`, confined when `confine`. When `create` is set, missing
    /// ancestors are created (mode 0755); a symlink met along the way is refused rather than
    /// auto-created through.
    fn open_parent_dir(
        &self,
        dir: &Path,
        confine: bool,
        create: bool,
    ) -> Result<OwnedFd, GuardError> {
        if !confine {
            if create {
                std::fs::create_dir_all(dir).map_err(GuardError::Io)?;
            }
            return rfs::open(
                dir,
                OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| GuardError::Io(e.into()));
        }
        if !create {
            return self.open_dir(dir);
        }
        let normalized = normalize(&self.resolve(dir));
        let (anchor, rel) = self
            .anchors
            .iter()
            .filter_map(|(root, fd)| {
                normalized
                    .strip_prefix(root)
                    .ok()
                    .map(|r| (fd, r.to_path_buf()))
            })
            .next()
            .ok_or(GuardError::Outside)?;
        let mut cur =
            rfs::openat(anchor, ".", WALK_DIR_FLAGS, Mode::empty()).map_err(io::Error::from)?;
        for comp in rel.components() {
            let name = comp.as_os_str();
            cur = match rfs::openat(&cur, name, WALK_DIR_FLAGS, Mode::empty()) {
                Ok(next) => next,
                Err(Errno::NOENT) => {
                    rfs::mkdirat(&cur, name, Mode::from_raw_mode(0o755))
                        .map_err(io::Error::from)?;
                    rfs::openat(&cur, name, WALK_DIR_FLAGS, Mode::empty())
                        .map_err(io::Error::from)?
                }
                Err(e) => return Err(GuardError::Io(io::Error::from(e))),
            };
        }
        Ok(cur)
    }

    /// Like `resolve_leaf`, but for both values of `confine` and with `create_dirs` support, so
    /// a write can auto-create missing parent directories.
    fn resolve_leaf_for_write(
        &self,
        path: &Path,
        confine: bool,
        create_dirs: bool,
        depth: u8,
    ) -> Result<(OwnedFd, OsString), GuardError> {
        if depth > 8 {
            return Err(too_many_symlinks());
        }
        let absolute = self.resolve(path);
        let parent = absolute.parent().ok_or(GuardError::Outside)?;
        let name = absolute.file_name().ok_or(GuardError::Outside)?.to_owned();
        let dir_fd = self.open_parent_dir(parent, confine, create_dirs)?;
        match rfs::statat(&dir_fd, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) if is_symlink_mode(st.st_mode) => {
                let link = read_link_at(&dir_fd, name.as_os_str())?;
                let target = if link.is_absolute() {
                    link
                } else {
                    parent.join(link)
                };
                self.resolve_leaf_for_write(&target, confine, create_dirs, depth + 1)
            }
            _ => Ok((dir_fd, name)),
        }
    }

    /// Writes `content` to `path` atomically: a temporary file in the same directory is
    /// written and fsynced, given the target's existing mode (or 0644 for a new file), then
    /// renamed onto the target. The target is never observed half-written, keeps its original
    /// permissions, and a symlink at the leaf is followed rather than replaced. When
    /// `create_dirs`, missing parent directories are created first.
    pub fn atomic_write(
        &self,
        path: &Path,
        content: &[u8],
        confine: bool,
        create_dirs: bool,
    ) -> Result<(), GuardError> {
        let (dir_fd, name) = self.resolve_leaf_for_write(path, confine, create_dirs, 0)?;
        let existing_mode = rfs::statat(&dir_fd, name.as_os_str(), AtFlags::empty())
            .ok()
            .map(|st| Mode::from_raw_mode(st.st_mode & 0o7777));
        let mode = existing_mode.unwrap_or(Mode::from_raw_mode(0o644));
        let tmp_name = format!(
            ".{}.gakode-tmp-{}",
            name.to_string_lossy(),
            std::process::id()
        );
        let tmp_fd = rfs::openat(
            &dir_fd,
            tmp_name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            mode,
        )
        .map_err(io::Error::from)?;
        let mut tmp_file = File::from(tmp_fd);
        let write_result = tmp_file
            .write_all(content)
            .and_then(|()| tmp_file.sync_all());
        drop(tmp_file);
        if let Err(e) = write_result {
            let _ = rfs::unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
            return Err(GuardError::Io(e));
        }
        if let Err(e) = rfs::renameat(&dir_fd, tmp_name.as_str(), &dir_fd, name.as_os_str()) {
            let _ = rfs::unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
            return Err(GuardError::Io(io::Error::from(e)));
        }
        Ok(())
    }

    fn open_parent(&self, path: &Path, confine: bool) -> Result<(OwnedFd, OsString), GuardError> {
        let absolute = self.resolve(path);
        let parent = absolute.parent().ok_or(GuardError::Outside)?;
        let name = absolute.file_name().ok_or(GuardError::Outside)?.to_owned();
        let dir_fd = self.open_parent_dir(parent, confine, false)?;
        Ok((dir_fd, name))
    }

    /// Moves `from` to `to`, refusing to replace an existing destination (`RENAME_NOREPLACE`,
    /// with a non-atomic `stat`-then-`rename` fallback for filesystems that reject the flag).
    /// Relative paths are resolved against the root for both values of `confine`.
    pub fn rename(&self, from: &Path, to: &Path, confine: bool) -> Result<(), GuardError> {
        let (src_dir, src_name) = self.open_parent(from, confine)?;
        let (dst_dir, dst_name) = self.open_parent(to, confine)?;
        rename_noreplace(&src_dir, &src_name, &dst_dir, &dst_name)
    }
}

fn rename_noreplace(
    src_dir: &OwnedFd,
    src_name: &OsStr,
    dst_dir: &OwnedFd,
    dst_name: &OsStr,
) -> Result<(), GuardError> {
    match rfs::renameat_with(src_dir, src_name, dst_dir, dst_name, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::EXIST) => Err(already_exists()),
        // A filesystem without RENAME_NOREPLACE support falls back to a non-atomic check.
        Err(Errno::INVAL) | Err(Errno::OPNOTSUPP) | Err(Errno::NOSYS) => {
            if rfs::statat(dst_dir, dst_name, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                return Err(already_exists());
            }
            rfs::renameat(src_dir, src_name, dst_dir, dst_name).map_err(io::Error::from)?;
            Ok(())
        }
        Err(e) => Err(GuardError::Io(io::Error::from(e))),
    }
}
