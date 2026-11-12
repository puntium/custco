//! When the command behind a new window was started, which says what the user was looking at
//! when they asked for the window. A program can take a while to get from being started to
//! showing a window, and the layout that's up may have changed by then.
//!
//! The kernel keeps when each process started, as a time since boot in `/proc/<pid>/stat`.
//! Times here are on that same clock, which unlike `Instant`'s goes on counting through a
//! suspend.

use std::time::Duration;

/// How far up from a window's process to look for the command it was started by.
const FURTHEST_ANCESTOR: usize = 32;

/// How long it has been since boot.
pub fn since_boot() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a timespec for the call to fill in, and it outlives the call.
    let failed = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } != 0;
    if failed {
        return Duration::ZERO;
    }
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// When the command that process `pid` is part of was started, as a time since boot.
///
/// A shell with job control, which is any shell at a prompt, puts each command it runs in a
/// process group of its own, led by the command's first process. So when `pid` descends from
/// the leader of its group, the leader is what the user ran, and `pid` may be something it
/// only got round to starting later, as `make run` starts the program once it's built.
/// Programs that custco starts itself are in custco's own group, which says nothing, so those
/// go by their own start.
pub fn command_started(pid: i32) -> Option<Duration> {
    let process = Stat::of(pid)?;
    // SAFETY: getpgrp takes nothing and can't fail.
    let own_group = unsafe { libc::getpgrp() };
    if process.group == pid || process.group == own_group {
        return Some(process.started);
    }

    let mut parent = process.parent;
    for _ in 0..FURTHEST_ANCESTOR {
        if parent <= 1 {
            break;
        }
        let Some(ancestor) = Stat::of(parent) else {
            break;
        };
        if parent == process.group {
            return Some(ancestor.started);
        }
        parent = ancestor.parent;
    }
    Some(process.started)
}

/// What `/proc/<pid>/stat` has of a process that matters here.
#[derive(Debug, PartialEq)]
struct Stat {
    parent: i32,
    group: i32,
    /// When it started, since boot.
    started: Duration,
}

impl Stat {
    fn of(pid: i32) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // SAFETY: sysconf takes a name and returns a number, or -1 for a name it doesn't know.
        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        Self::parse(&stat, u64::try_from(ticks_per_second).ok()?)
    }

    fn parse(stat: &str, ticks_per_second: u64) -> Option<Self> {
        // The second field is the program's name in brackets, and the name can have spaces
        // and brackets of its own, so the fields are counted from the last closing bracket.
        // That makes the first one here the third: state, parent, group and so on.
        let (_, rest) = stat.rsplit_once(')')?;
        let mut fields = rest.split_ascii_whitespace();
        let parent = fields.nth(1)?.parse().ok()?;
        let group = fields.next()?.parse().ok()?;
        // The start time is the 22nd field, which is 17 on from the group, the 5th.
        let ticks: u64 = fields.nth(16)?.parse().ok()?;
        if ticks_per_second == 0 {
            return None;
        }
        let nanos = ticks % ticks_per_second * 1_000_000_000 / ticks_per_second;
        Some(Self {
            parent,
            group,
            started: Duration::new(ticks / ticks_per_second, nanos as u32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_gives_the_parent_the_group_and_the_start() {
        let stat = "4242 (ghostty) S 4100 4242 4242 0 -1 4194304 5120 0 3 0 81 22 0 0 20 0 14 0 \
                    1234567 1073741824 20480 18446744073709551615 1 1 0 0 0 0 0 4096 81923 0 0 0 \
                    17 3 0 0 0 0 0 0 0 0 0 0 0 0 0";
        assert_eq!(
            Stat::parse(stat, 100),
            Some(Stat {
                parent: 4100,
                group: 4242,
                started: Duration::new(12345, 670_000_000),
            })
        );
    }

    #[test]
    fn a_program_name_with_spaces_and_brackets_is_skipped_whole() {
        let stat = "77 (Web Content) (x) R 1 70 70 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 500 0 0";
        assert_eq!(
            Stat::parse(stat, 100),
            Some(Stat {
                parent: 1,
                group: 70,
                started: Duration::from_secs(5),
            })
        );
    }

    #[test]
    fn a_line_that_stops_short_gives_nothing() {
        assert_eq!(Stat::parse("77 (cat) R 1 70 70", 100), None);
        assert_eq!(Stat::parse("", 100), None);
    }

    #[test]
    fn this_process_started_before_now() {
        let pid = std::process::id() as i32;
        let started = command_started(pid).expect("this process has a stat file");
        assert!(started <= since_boot());
    }
}
