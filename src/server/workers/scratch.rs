//! The scratch directories: one directory of the server's own, made when
//! its pool starts and removed when it stops, and inside it one directory
//! for each worker, which is the worker's working and temporary directory
//! and is removed once the worker has stopped. Each is readable by its
//! owner only, and named at random.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tracing::warn;
use uuid::Uuid;

use crate::protocol::bundle::Bundle;

/// The directory the bundle's files go in, inside a worker's scratch
/// directory.
pub(super) const BUNDLE_DIR: &str = "bundle";

/// How many times a directory that cannot be removed is tried: for two
/// seconds in all, with the pause between two tries. What holds one is most
/// often a process on its way out. On Windows that is the interpreter of a
/// virtual environment, which its `python.exe` starts and waits for: it
/// goes a moment after the `python.exe` the server killed, and nothing
/// removes its working directory before it has.
const REMOVAL_TRIES: u32 = 40;
/// The pause between two tries.
const REMOVAL_PAUSE: Duration = Duration::from_millis(50);

/// The server's own directory, holding its workers' scratch directories.
#[derive(Debug)]
pub(super) struct ScratchRoot {
    path: PathBuf,
}

impl ScratchRoot {
    /// A new directory in `parent`.
    pub(super) fn create(parent: &Path) -> io::Result<Self> {
        let path = parent.join(format!("quantforge-jobs-{}", Uuid::new_v4().simple()));
        private_dir(&path)?;
        Ok(Self { path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// A new scratch directory for one worker.
    pub(super) fn new_dir(&self) -> io::Result<PathBuf> {
        let path = self.path.join(Uuid::new_v4().simple().to_string());
        private_dir(&path)?;
        Ok(path)
    }

    /// Removes it, and everything in it.
    pub(super) fn remove(&self) {
        wipe(&self.path);
    }
}

#[cfg(unix)]
fn private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Removes `dir` and everything in it, without following a link a job left
/// there, and even when a job took its owner's rights to a directory away.
/// A directory that cannot be removed is tried again for a while, and left
/// behind with a warning when it still cannot.
pub(super) fn wipe(dir: &Path) {
    if let Err(error) = until_done(REMOVAL_TRIES, REMOVAL_PAUSE, || remove(dir)) {
        warn!(dir = %dir.display(), %error, "a scratch directory could not be removed")
    }
}

/// One try at removing `dir`: one that is not there is removed.
fn remove(dir: &Path) -> io::Result<()> {
    let removed = match fs::remove_dir_all(dir) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            open_up(dir);
            fs::remove_dir_all(dir)
        }
        removed => removed,
    };
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// Tries `step` until it succeeds, `tries` times at most with `pause`
/// between two, and answers with its last try.
fn until_done(
    tries: u32,
    pause: Duration,
    mut step: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let mut left = tries;
    loop {
        match step() {
            Err(_) if left > 1 => {
                left -= 1;
                std::thread::sleep(pause);
            }
            done => return done,
        }
    }
}

/// Gives the owner every right to `dir` and to each directory under it,
/// never through a link: a job runs as its server's user, so it can take
/// them away, and no sandbox here stops it.
#[cfg(unix)]
fn open_up(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        if !fs::symlink_metadata(&next).is_ok_and(|found| found.is_dir()) {
            continue;
        }
        let _ = fs::set_permissions(&next, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(&next) {
            pending.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
}

#[cfg(not(unix))]
fn open_up(_dir: &Path) {}

/// Writes the bundle's files into `bundle/` in the scratch directory `dir`,
/// each at its path in the bundle, which the bundle spec keeps inside it.
/// Every directory and file is made here, new: `bundle/` itself must not
/// be there yet, and a path that meets anything but a directory this call
/// made, a link above all, fails the write. So whatever stands in a
/// scratch directory before its job, nothing of a bundle is ever written
/// through it to another place.
pub(super) fn write_bundle(dir: &Path, bundle: &Bundle) -> io::Result<()> {
    let root = dir.join(BUNDLE_DIR);
    fs::create_dir(&root)?;
    for file in bundle.files() {
        let mut path = root.clone();
        let mut components = file.path().components().peekable();
        while let Some(component) = components.next() {
            path.push(component);
            if components.peek().is_some() {
                directory(&path)?;
            }
        }
        File::create_new(&path)?.write_all(file.contents())?;
    }
    Ok(())
}

/// Makes the directory `path`, or takes the one an earlier file of the same
/// bundle made: what is there must be a directory itself, never a link to
/// one.
fn directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(taken) if taken.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                Ok(())
            } else {
                Err(taken)
            }
        }
        made => made,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::bundle::BundleLimits;

    #[test]
    fn a_root_holds_a_directory_per_worker_and_removing_it_leaves_nothing() {
        let parent = tempfile::tempdir().expect("a directory");
        let root = ScratchRoot::create(parent.path()).expect("a root");
        assert!(root.path().starts_with(parent.path()));
        let first = root.new_dir().expect("a scratch directory");
        let second = root.new_dir().expect("another");
        assert_ne!(first, second);
        assert_eq!(first.parent(), Some(root.path()));
        fs::write(first.join("left"), b"x").expect("a file");
        wipe(&first);
        assert!(!first.exists() && second.exists());
        root.remove();
        assert!(!root.path().exists());
        wipe(&first);
    }

    #[cfg(unix)]
    #[test]
    fn scratch_directories_are_their_owners_only() {
        use std::os::unix::fs::PermissionsExt;
        let parent = tempfile::tempdir().expect("a directory");
        let root = ScratchRoot::create(parent.path()).expect("a root");
        let dir = root.new_dir().expect("a scratch directory");
        for path in [root.path(), dir.as_path()] {
            let mode = fs::metadata(path)
                .expect("its metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "{}", path.display());
        }
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("a mode");
    }

    #[cfg(unix)]
    #[test]
    fn a_scratch_directory_goes_even_where_its_job_took_the_rights_away() {
        let parent = tempfile::tempdir().expect("a directory");
        let dir = parent.path().join("scratch");
        fs::create_dir_all(dir.join("closed/inner")).expect("directories");
        fs::write(dir.join("closed/inner/file"), b"x").expect("a file");
        fs::create_dir(dir.join("read-only")).expect("a directory");
        fs::write(dir.join("read-only/file"), b"x").expect("a file");
        set_mode(&dir.join("closed/inner"), 0o000);
        set_mode(&dir.join("closed"), 0o000);
        set_mode(&dir.join("read-only"), 0o500);
        set_mode(&dir, 0o500);
        wipe(&dir);
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_a_scratch_directory_is_never_followed_to_give_rights() {
        use std::os::unix::fs::PermissionsExt;
        let parent = tempfile::tempdir().expect("a directory");
        let outside = parent.path().join("outside");
        fs::create_dir(&outside).expect("a directory");
        fs::write(outside.join("kept"), b"x").expect("a file");
        let dir = parent.path().join("scratch");
        fs::create_dir_all(dir.join("closed")).expect("directories");
        std::os::unix::fs::symlink(&outside, dir.join("link")).expect("a link");
        set_mode(&outside, 0o500);
        set_mode(&dir.join("closed"), 0o000);
        wipe(&dir);
        assert!(!dir.exists());
        let mode = fs::metadata(&outside)
            .expect("still there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o500);
        assert!(outside.join("kept").exists());
        set_mode(&outside, 0o700);
    }

    #[test]
    fn a_removal_that_fails_is_tried_again_until_it_succeeds_or_its_tries_are_spent() {
        let mut tried = 0;
        let removed = until_done(5, Duration::ZERO, || {
            tried += 1;
            if tried < 3 {
                Err(io::Error::other("held"))
            } else {
                Ok(())
            }
        });
        assert!(removed.is_ok(), "{removed:?}");
        assert_eq!(tried, 3);

        let mut tried = 0;
        let left = until_done(5, Duration::ZERO, || {
            tried += 1;
            Err(io::Error::other(format!("held at try {tried}")))
        });
        assert_eq!(
            left.expect_err("a directory left").to_string(),
            "held at try 5"
        );
        assert_eq!(tried, 5);
    }

    /// What holds a directory lets go a moment later, as a process on its
    /// way out does: here the directory around it, out of which nothing can
    /// be taken until its rights are given back.
    #[cfg(unix)]
    #[test]
    fn a_scratch_directory_that_cannot_go_yet_is_tried_again_until_it_can() {
        let parent = tempfile::tempdir().expect("a directory");
        let around = parent.path().join("around");
        let dir = around.join("scratch");
        fs::create_dir_all(&dir).expect("directories");
        fs::write(dir.join("file"), b"x").expect("a file");
        set_mode(&around, 0o500);
        let let_go = std::thread::scope(|scope| {
            let let_go = scope.spawn(|| {
                std::thread::sleep(3 * REMOVAL_PAUSE);
                set_mode(&around, 0o700);
            });
            wipe(&dir);
            let_go.join()
        });
        assert!(let_go.is_ok(), "the rights were not given back");
        assert!(
            !dir.exists(),
            "a directory that could go a moment later was left"
        );
    }

    #[test]
    fn a_bundle_is_written_file_by_file_under_bundle() {
        let dir = tempfile::tempdir().expect("a directory");
        let bundle = Bundle::from_files(
            [
                (
                    "quantforge.toml",
                    "format = 1\nentry = \"pkg/strategy.py:Hold\"\nengine = \">=0.3.0\"\npython = \"3.12\"\n",
                ),
                ("pkg/strategy.py", "class Hold:\n    pass\n"),
            ],
            &BundleLimits::default(),
        )
        .expect("a bundle");
        write_bundle(dir.path(), &bundle).expect("written");
        let written = |path: &str| fs::read_to_string(dir.path().join(BUNDLE_DIR).join(path));
        assert_eq!(
            written("pkg/strategy.py").expect("the strategy"),
            "class Hold:\n    pass\n"
        );
        assert!(
            written("quantforge.toml")
                .expect("the manifest")
                .starts_with("format = 1")
        );
        assert!(
            write_bundle(dir.path(), &bundle).is_err(),
            "a bundle already there is never written over"
        );
    }

    /// A bundle of two files in one directory and one beside it.
    fn nested() -> Bundle {
        Bundle::from_files(
            [
                (
                    "quantforge.toml",
                    "format = 1\nentry = \"pkg/strategy.py:Hold\"\nengine = \">=0.3.0\"\npython = \"3.12\"\n",
                ),
                ("pkg/strategy.py", "class Hold:\n    pass\n"),
                ("pkg/deep/levels.json", "{}"),
                ("notes.txt", "x"),
            ],
            &BundleLimits::default(),
        )
        .expect("a bundle")
    }

    /// Every file under `dir`, by its path from it, a link named as one and
    /// never followed.
    fn under(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in fs::read_dir(&next).expect("a directory").flatten() {
                let path = entry.path();
                let kind = fs::symlink_metadata(&path).expect("an entry").file_type();
                let named = path.strip_prefix(dir).expect("under it");
                let named = named.to_string_lossy().replace('\\', "/");
                if kind.is_symlink() {
                    found.push(format!("{named} -> a link"));
                } else if kind.is_dir() {
                    pending.push(path);
                } else {
                    found.push(named);
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn a_bundle_lands_under_bundle_and_nowhere_else() {
        let parent = tempfile::tempdir().expect("a directory");
        let scratch = parent.path().join("scratch");
        fs::create_dir(&scratch).expect("a scratch directory");
        fs::write(parent.path().join("beside"), b"kept").expect("a file");
        write_bundle(&scratch, &nested()).expect("written");
        assert_eq!(
            under(parent.path()),
            [
                "beside",
                "scratch/bundle/notes.txt",
                "scratch/bundle/pkg/deep/levels.json",
                "scratch/bundle/pkg/strategy.py",
                "scratch/bundle/quantforge.toml",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_where_a_bundle_goes_fails_the_write_and_nothing_lands_beyond_it() {
        use std::os::unix::fs::symlink;

        // Whatever stands where the bundle's directory goes, the directory
        // is not made new, and the write fails before a file of it is
        // written: a link to a directory outside, a link to nothing, a
        // file, and a directory that was there already.
        for planted in ["a link out", "a link to nothing", "a file", "a directory"] {
            let parent = tempfile::tempdir().expect("a directory");
            let (scratch, outside) = (parent.path().join("scratch"), parent.path().join("outside"));
            fs::create_dir(&scratch).expect("a scratch directory");
            fs::create_dir(&outside).expect("a directory outside it");
            let bundle = scratch.join(BUNDLE_DIR);
            match planted {
                "a link out" => symlink(&outside, &bundle).expect("a link"),
                "a link to nothing" => symlink(outside.join("nowhere"), &bundle).expect("a link"),
                "a file" => fs::write(&bundle, b"in the way").expect("a file"),
                _ => fs::create_dir(&bundle).expect("a directory"),
            }
            let refused = write_bundle(&scratch, &nested()).expect_err("something in the way");
            assert_eq!(
                refused.kind(),
                io::ErrorKind::AlreadyExists,
                "{planted}: {refused}"
            );
            assert_eq!(under(&outside), Vec::<String>::new(), "{planted}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_of_a_bundle_is_made_new_or_was_made_for_it_and_is_never_a_link() {
        use std::os::unix::fs::symlink;

        let parent = tempfile::tempdir().expect("a directory");
        let outside = parent.path().join("outside");
        fs::create_dir(&outside).expect("a directory outside");
        // New, and then the one an earlier file of the same bundle made.
        let made = parent.path().join("pkg");
        directory(&made).expect("a new directory");
        directory(&made).expect("the directory made a moment ago");
        assert!(fs::symlink_metadata(&made).expect("it").is_dir());
        // A link standing there is no directory of the bundle's, wherever
        // it leads; nor is a file.
        let (out, nowhere, file) = (
            parent.path().join("out"),
            parent.path().join("nowhere"),
            parent.path().join("file"),
        );
        symlink(&outside, &out).expect("a link to a directory");
        symlink(parent.path().join("missing"), &nowhere).expect("a link to nothing");
        fs::write(&file, b"in the way").expect("a file");
        for taken in [&out, &nowhere, &file] {
            let refused = directory(taken).expect_err("no directory of a bundle's");
            assert_eq!(
                refused.kind(),
                io::ErrorKind::AlreadyExists,
                "{}: {refused}",
                taken.display()
            );
        }
        assert_eq!(under(&outside), Vec::<String>::new());
        assert!(!parent.path().join("missing").exists());
    }
}
