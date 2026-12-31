//! The limits and sandbox a worker puts on itself as it starts, before it
//! reads a job and while it has no thread but one, and what it reports of
//! them. Each guard either holds or says why not: an operating system
//! without the mechanism, or a kernel that refused it.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(unix)]
mod unix;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a worker enforced on itself: a guard each for its CPU time, its
/// memory, the network, and the files outside its scratch directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posture {
    /// The CPU time a job may use.
    pub cpu: Guard,
    /// The memory a job may use.
    pub memory: Guard,
    /// Whether a job can reach the network, or any socket. The filter that
    /// refuses a socket on Linux refuses with it a process of the job's own
    /// and a signal for any process but the worker: the guard holds for all
    /// three, or for none.
    pub network: Guard,
    /// Whether a job can reach files outside its scratch directory.
    pub files: Guard,
}

/// One guard: what enforces it, or why nothing does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Guard {
    /// Enforced, by a mechanism such as `rlimit`, `seccomp` or `landlock`.
    Enforced {
        /// The mechanism.
        by: String,
    },
    /// Not enforced.
    Unenforced {
        /// Why not.
        why: String,
    },
}

impl Guard {
    #[cfg_attr(not(unix), allow(dead_code))]
    fn by(mechanism: &str) -> Self {
        Self::Enforced {
            by: mechanism.to_string(),
        }
    }

    fn not(why: impl Into<String>) -> Self {
        Self::Unenforced { why: why.into() }
    }

    /// Whether the guard holds.
    pub fn is_enforced(&self) -> bool {
        matches!(self, Self::Enforced { .. })
    }

    /// The guard of a worker in a container, which holds it by `outer`
    /// whatever the worker does: `outer`, and after it the worker's own
    /// mechanism where that holds too, unless it is the same one.
    pub(super) fn within(&self, outer: &str) -> Self {
        match self {
            Self::Enforced { by } if by != outer => Self::Enforced {
                by: format!("{outer}+{by}"),
            },
            _ => Self::Enforced {
                by: outer.to_string(),
            },
        }
    }
}

/// The mechanism, or `none`.
impl fmt::Display for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Enforced { by } => f.write_str(by),
            Self::Unenforced { .. } => f.write_str("none"),
        }
    }
}

/// `cpu rlimit, memory rlimit, network seccomp, files landlock`, with
/// `none` for a guard that does not hold.
impl fmt::Display for Posture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cpu {}, memory {}, network {}, files {}",
            self.cpu, self.memory, self.network, self.files
        )
    }
}

/// Whether a worker's sandbox exists on this system, as far as a host can
/// know before it starts one. The guard of the network and the guard of the
/// files are Linux's: there the kernel is asked for Landlock, with nothing
/// restricted, and this build for a seccomp filter of its CPU, and a no
/// from either is a no. Anywhere else no worker has either guard, whatever
/// it is asked. A yes is no promise: a kernel can still refuse a guard as a
/// worker puts it on, which only the worker's own word says ([`Posture`]).
pub fn sandbox_exists() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// The limits a worker puts on itself, where its operating system has them:
/// each `None` where its job has no such limit.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) cpu_secs: Option<u64>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) memory_bytes: Option<u64>,
}

/// The guard of a limit the worker's job does not have: nothing holds.
#[cfg(unix)]
fn unlimited(what: &str) -> Guard {
    Guard::not(format!("the job has no {what} limit"))
}

/// Puts the limits and the sandbox on this process, and reports what held.
/// The process must have no thread but the caller: a sandbox covers the
/// thread that sets it up and the threads it starts afterwards. `scratch`
/// is the only directory the sandbox leaves it to write, and `readable`
/// the others it may read: an interpreter's own files.
#[cfg(target_os = "linux")]
pub(super) fn isolate(limits: Limits, scratch: &Path, readable: &[PathBuf]) -> Posture {
    unix::no_core_dumps();
    // Failing, it leaves the worker's /proc open to its user's processes,
    // which Landlock closes anyway where the kernel has it.
    let _ = linux::close_to_others();
    let cpu = limits
        .cpu_secs
        .map_or_else(|| unlimited("CPU-time"), unix::limit_cpu);
    let memory = limits
        .memory_bytes
        .map_or_else(|| unlimited("memory"), unix::limit_memory);
    // Landlock before seccomp, which leaves its calls alone anyway.
    let files = linux::confine_files(scratch, readable);
    let network = linux::refuse_calls();
    Posture {
        cpu,
        memory,
        network,
        files,
    }
}

/// Puts the limits on this process, and reports what held: a CPU-time
/// limit only.
#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn isolate(limits: Limits, _scratch: &Path, _readable: &[PathBuf]) -> Posture {
    unix::no_core_dumps();
    let os = std::env::consts::OS;
    Posture {
        cpu: limits
            .cpu_secs
            .map_or_else(|| unlimited("CPU-time"), unix::limit_cpu),
        memory: Guard::not(format!("{os} enforces no address-space limit")),
        network: Guard::not(format!("the process profile has no network guard on {os}")),
        files: Guard::not(format!("the process profile has no file guard on {os}")),
    }
}

/// Reports that nothing holds: the process profile has no guard here but
/// the wall clock, which the server keeps.
#[cfg(not(unix))]
pub(super) fn isolate(_limits: Limits, _scratch: &Path, _readable: &[PathBuf]) -> Posture {
    let not = |what: &str| {
        Guard::not(format!(
            "the process profile has no {what} on {}",
            std::env::consts::OS
        ))
    };
    Posture {
        cpu: not("CPU-time limit"),
        memory: not("memory limit"),
        network: not("network guard"),
        files: not("file guard"),
    }
}

/// The directory that lists this process's descriptors, each by its number.
#[cfg(unix)]
pub(super) const LISTED: &str = if cfg!(target_os = "linux") {
    "/proc/self/fd"
} else {
    "/dev/fd"
};

/// The descriptors open in this process, but the one that lists them, which
/// is known by its number: a descriptor the process was given on the same
/// directory is listed like any other.
#[cfg(unix)]
pub(super) fn descriptors() -> Option<Vec<u64>> {
    use rustix::fs::{CWD, Dir, Mode, OFlags, openat};
    use std::os::fd::AsRawFd;

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let listing = openat(CWD, LISTED, flags, Mode::empty()).ok()?;
    let itself = u64::try_from(listing.as_raw_fd()).ok()?;
    let mut entries = Dir::new(listing).ok()?;
    let mut open = Vec::new();
    while let Some(entry) = entries.read() {
        let entry = entry.ok()?;
        let number = entry
            .file_name()
            .to_str()
            .ok()
            .and_then(|name| name.parse::<u64>().ok());
        if let Some(number) = number.filter(|&number| number != itself) {
            open.push(number);
        }
    }
    open.sort_unstable();
    Some(open)
}

#[cfg(not(unix))]
pub(super) fn descriptors() -> Option<Vec<u64>> {
    None
}

/// Closes this process to the other processes of its user on Linux: none
/// can attach to it or read its memory or environment, so a worker cannot
/// read the database URL or credentials a server holds. Elsewhere it does
/// nothing. A server calls it before it starts its workers.
pub fn protect_server() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::close_to_others().map_err(io::Error::from)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_posture_reads_as_each_mechanism_or_none() {
        let posture = Posture {
            cpu: Guard::by("rlimit"),
            memory: Guard::not("not here"),
            network: Guard::by("seccomp"),
            files: Guard::not("no Landlock"),
        };
        assert_eq!(
            posture.to_string(),
            "cpu rlimit, memory none, network seccomp, files none"
        );
        assert!(posture.cpu.is_enforced());
        assert!(!posture.files.is_enforced());
    }

    #[cfg(unix)]
    #[test]
    fn a_descriptor_on_the_listed_directory_is_listed_like_any_other() {
        use std::os::fd::AsRawFd;

        let held = std::fs::File::open(LISTED).expect("the listed directory");
        let number = u64::try_from(held.as_raw_fd()).expect("a descriptor");
        let open = descriptors().expect("a listing");
        assert!(open.contains(&number), "{open:?} leaves out {number}");
        assert!(open.starts_with(&[0, 1, 2]), "{open:?}");
    }

    #[test]
    fn a_posture_travels_as_tagged_json() {
        let posture = Posture {
            cpu: Guard::by("rlimit"),
            memory: Guard::by("rlimit"),
            network: Guard::by("seccomp"),
            files: Guard::not("this kernel has no Landlock"),
        };
        let json = serde_json::to_string(&posture).expect("json");
        assert_eq!(
            json,
            r#"{"cpu":{"state":"enforced","by":"rlimit"},"memory":{"state":"enforced","by":"rlimit"},"network":{"state":"enforced","by":"seccomp"},"files":{"state":"unenforced","why":"this kernel has no Landlock"}}"#
        );
        assert_eq!(
            serde_json::from_str::<Posture>(&json).expect("a posture"),
            posture
        );
    }
}
