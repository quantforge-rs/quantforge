//! A job stopped at one of the server's limits on each job: the failure
//! says so in words, and names the limit with the server's value of it.

use super::*;
use crate::protocol::Limit;

// A job stopped at a limit is told its own, which its failure names with
// the server's value, or that its process had one where the job has none.
#[test]
fn a_job_stopped_at_a_limit_names_it_where_the_server_set_one() {
    let cpu_only = WorkerLimits {
        cpu_secs: Some(2),
        ..WorkerLimits::NONE
    };
    let (cpu, memory, wall) = (
        Limit::JOB_CPU_SECS,
        Limit::JOB_MEMORY_MIB,
        Limit::JOB_WALL_SECS,
    );
    for (failure, message, limit) in [
        (
            cpu_only.out_of_cpu(),
            "used the 2 s of CPU time it may use",
            Some((cpu, 2)),
        ),
        (
            cpu_only.out_of_memory(),
            "needed more memory than its process may use",
            None,
        ),
        (
            WorkerLimits::NONE.out_of_cpu(),
            "used all the CPU time its process may use",
            None,
        ),
        (
            WorkerLimits::default().out_of_memory(),
            "needed more than the 4096 MiB of memory it may use",
            Some((memory, 4096)),
        ),
        (
            WorkerLimits::out_of_time(1800),
            "ran for the 1800 s of wall-clock time it may run",
            Some((wall, 1800)),
        ),
    ] {
        assert_eq!(failure.code, ErrorCode::InvalidRequest, "{message}");
        assert_eq!(
            failure.message,
            format!("the job {message}, and was stopped")
        );
        assert_eq!(
            failure.limit,
            limit.map(|(name, value)| Limit::new(name, value))
        );
    }
    // A worker names no limit of the server's: what it says of one is dropped.
    let named = ErrorBody {
        limit: Some(Limit::new(cpu, 1)),
        ..cpu_only.out_of_memory()
    };
    let Ok(WorkerOutcome::Failed(kept)) = said(named) else {
        panic!("a failure");
    };
    assert_eq!(kept.limit, None);
}
