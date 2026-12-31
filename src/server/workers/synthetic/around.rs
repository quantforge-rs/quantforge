//! What a worker finds around itself as it starts, before its own sandbox
//! closes `/proc` and `/sys` to it: the network interfaces it has up, whether
//! its root is read-only, the user it runs as, the capabilities it holds
//! and whether it can gain any, and the limits it was started under, which
//! are its container's where it runs in one. The tests of the container
//! profile hold a container to them. Each is `null` where the system does
//! not say.

use serde_json::Value;

/// What this process finds around itself now.
#[cfg(target_os = "linux")]
pub(super) fn now() -> Value {
    use rustix::process::{Resource, getgid, getrlimit, getuid};
    use serde_json::json;

    let cpu = getrlimit(Resource::Cpu);
    json!({
        "interfaces_up": interfaces_up(),
        "root_read_only": root_read_only(),
        "user": getuid().as_raw(),
        "group": getgid().as_raw(),
        "capabilities": status("CapEff"),
        "no_new_privileges": status("NoNewPrivs"),
        "cpu_limit": [cpu.current, cpu.maximum],
        "memory_max": limit("memory.max"),
        "swap_max": limit("memory.swap.max"),
        "pids_max": limit("pids.max"),
    })
}

#[cfg(not(target_os = "linux"))]
pub(super) fn now() -> Value {
    Value::Null
}

/// The network interfaces of this process's network namespace that are
/// up, in order: a kernel gives every namespace the devices of the tunnels
/// it has loaded, each of them down and leading nowhere.
#[cfg(target_os = "linux")]
fn interfaces_up() -> Option<Vec<String>> {
    /// `IFF_UP`, the first of an interface's flags.
    const UP: u64 = 1;
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .ok()?
        .flatten()
        .filter(|entry| {
            std::fs::read_to_string(entry.path().join("flags"))
                .ok()
                .and_then(|flags| {
                    u64::from_str_radix(flags.trim().trim_start_matches("0x"), 16).ok()
                })
                .is_some_and(|flags| flags & UP != 0)
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Some(names)
}

/// Whether the root of this process's mount namespace is mounted
/// read-only, as its line of the mount table says: the mount point is the
/// fifth field, and its options the sixth.
#[cfg(target_os = "linux")]
fn root_read_only() -> Option<bool> {
    let table = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    table.lines().find_map(|line| {
        let mut fields = line.split(' ').skip(4);
        let (point, options) = (fields.next()?, fields.next()?);
        (point == "/").then(|| options.split(',').any(|option| option == "ro"))
    })
}

/// A line of this process's status, by its name: its value as written.
#[cfg(target_os = "linux")]
fn status(name: &str) -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == name).then(|| value.trim().to_string())
    })
}

/// A limit of this process's control group, as its file says it: a number,
/// or `max`. A system on the first version of control groups has no such
/// file.
#[cfg(target_os = "linux")]
fn limit(file: &str) -> Option<String> {
    let path = std::path::Path::new("/sys/fs/cgroup").join(file);
    Some(std::fs::read_to_string(path).ok()?.trim().to_string())
}
