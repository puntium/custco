//! `custco --watch-frames`, which prints when a running custco draws each frame and when it
//! reaches the screen, for working out why frames come late or get skipped.
//!
//! Nothing is noted down unless a program is watching. One that asks over custco's socket
//! (see [`crate::ipc::socket`]) is sent a line for every draw and every vblank from then on, until
//! it hangs up, and with no one watching each of those costs one look at an empty list.
//!
//! The lines are JSON objects. Times are in microseconds on the monotonic clock, the one
//! vblanks are stamped with, so they can be set against the times in presentation feedback.

use std::{
    fmt::Write as _,
    io::{BufRead, BufReader, ErrorKind, Write as _},
    os::unix::net::UnixStream,
    time::Duration,
};

use crate::{
    backend::pacing::Landing,
    ipc::socket::{self, Request},
};

/// The programs watching, if any.
#[derive(Debug, Default)]
pub struct FrameLog {
    watchers: Vec<UnixStream>,
}

/// A screen, as a program is told about it when it starts watching.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub name: String,
    pub refresh: Duration,
    /// How drawing for it is timed, as the root compositor. Nested there's none of this:
    /// custco draws when something asks it to, and the host's frame callback only says when
    /// the next frame can go.
    pub pacing: Option<Pacing>,
}

/// What a screen's pacer has learned. See [`crate::backend::pacing`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pacing {
    /// How long is left between a draw finishing and the vblank it's for.
    pub spare: Duration,
    /// The longest recent draw.
    pub draw_peak: Duration,
    /// Whether the screen runs at a variable refresh rate. With it on, the vblank a draw is
    /// for is when its frame is expected on screen, which is as soon as it's ready after a
    /// quiet spell, and a frame is late when it lands noticeably after that rather than a
    /// refresh or more after it.
    pub vrr: bool,
}

/// Something that happened to a frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    Draw(Draw),
    Vblank(Vblank),
}

/// A frame was drawn, or was looked at and found to have nothing new in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Draw {
    pub screen: String,
    pub started: Duration,
    /// How long the draw took on the CPU.
    pub took: Duration,
    /// Whether there was anything new, so that a frame went on its way to the screen.
    pub queued: bool,
    pub plan: Option<Plan>,
}

/// When a draw was meant to happen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub start: Duration,
    /// The vblank the draw was for.
    pub vblank: Duration,
    /// The pacing after this draw was taken into account.
    pub pacing: Pacing,
}

/// A frame reached the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Vblank {
    pub screen: String,
    /// When the hardware says it happened.
    pub time: Duration,
    /// When custco got to hear of it.
    pub seen: Duration,
    /// The hardware's count of vblanks.
    pub sequence: u32,
    /// How the frame did against the vblank it was drawn for, when that's known.
    pub landing: Option<Landing>,
    /// The time left after a draw from here on, which a late frame may have changed.
    pub spare: Duration,
}

impl FrameLog {
    /// Whether anything is watching. Check this before working out anything only a record
    /// needs.
    pub fn is_on(&self) -> bool {
        !self.watchers.is_empty()
    }

    /// Sends the watchers what `make` returns. With no one watching, `make` isn't called.
    pub fn record(&mut self, make: impl FnOnce() -> Record) {
        if self.is_on() {
            self.send(&make().line());
        }
    }

    /// Starts sending `watcher` what happens, after `greeting`.
    pub fn add(&mut self, watcher: UnixStream, greeting: &str) {
        if let Err(error) = watcher.set_nonblocking(true) {
            tracing::debug!(%error, "couldn't start a program watching frames");
            return;
        }
        self.watchers.push(watcher);
        self.send_to_last(greeting);
    }

    fn send(&mut self, line: &str) {
        self.watchers.retain_mut(|watcher| deliver(watcher, line));
    }

    fn send_to_last(&mut self, line: &str) {
        if let Some(mut watcher) = self.watchers.pop() {
            if deliver(&mut watcher, line) {
                self.watchers.push(watcher);
            }
        }
    }
}

/// Sends a line, and returns whether the watcher is still there to send more to. One that has
/// hung up, or isn't reading fast enough to have room for the line, is let go rather than
/// waited for: custco has frames to draw.
fn deliver(watcher: &mut UnixStream, line: &str) -> bool {
    matches!(watcher.write(line.as_bytes()), Ok(sent) if sent == line.len())
}

/// The line a program is sent first, saying what it's watching.
pub fn greeting(session: bool, now: Duration, screens: &[Screen]) -> String {
    let backend = if session { "session" } else { "nested" };
    let mut line = format!(
        "{{\"event\":\"watching\",\"backend\":\"{backend}\",\"now_us\":{},\"screens\":[",
        now.as_micros()
    );
    for (index, screen) in screens.iter().enumerate() {
        if index > 0 {
            line.push(',');
        }
        let _ = write!(
            line,
            "{{\"screen\":{},\"refresh_us\":{}",
            quoted(&screen.name),
            screen.refresh.as_micros()
        );
        if let Some(pacing) = screen.pacing {
            write_pacing(&mut line, pacing);
        }
        line.push('}');
    }
    line.push_str("]}\n");
    line
}

impl Record {
    /// The record as it's sent, with its line break.
    pub fn line(&self) -> String {
        let mut line = String::with_capacity(256);
        match self {
            Self::Draw(draw) => {
                let _ = write!(
                    line,
                    "{{\"event\":\"draw\",\"screen\":{},\"started_us\":{},\"took_us\":{},\
                     \"queued\":{}",
                    quoted(&draw.screen),
                    draw.started.as_micros(),
                    draw.took.as_micros(),
                    draw.queued,
                );
                if let Some(plan) = draw.plan {
                    let _ = write!(
                        line,
                        ",\"planned_us\":{},\"for_vblank_us\":{}",
                        plan.start.as_micros(),
                        plan.vblank.as_micros(),
                    );
                    write_pacing(&mut line, plan.pacing);
                }
            }
            Self::Vblank(vblank) => {
                let _ = write!(
                    line,
                    "{{\"event\":\"vblank\",\"screen\":{},\"time_us\":{},\"seen_us\":{},\
                     \"sequence\":{},\"spare_us\":{}",
                    quoted(&vblank.screen),
                    vblank.time.as_micros(),
                    vblank.seen.as_micros(),
                    vblank.sequence,
                    vblank.spare.as_micros(),
                );
                if let Some(landing) = vblank.landing {
                    let _ = write!(
                        line,
                        ",\"frame_for_us\":{},\"late\":{},\"to_plan\":{}",
                        landing.target.as_micros(),
                        landing.late,
                        landing.to_plan,
                    );
                }
            }
        }
        line.push_str("}\n");
        line
    }
}

fn write_pacing(line: &mut String, pacing: Pacing) {
    let _ = write!(
        line,
        ",\"spare_us\":{},\"draw_peak_us\":{},\"vrr\":{}",
        pacing.spare.as_micros(),
        pacing.draw_peak.as_micros(),
        pacing.vrr,
    );
}

/// `text` as a JSON string.
fn quoted(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(quoted, "\\u{:04x}", c as u32);
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// Asks the custco that this was run inside to say what it does with frames, and prints it
/// for as long as that custco runs or until the output is closed.
pub fn watch() -> Result<(), String> {
    let stream = socket::connect(Request::Frames)?;
    let mut lines = BufReader::new(stream);
    let mut first = String::new();
    // A custco from before this was added sends its windows whatever it's asked.
    let greeted = lines.read_line(&mut first).is_ok() && first.starts_with('{');
    if !greeted {
        return Err(
            "the custco this is run inside can't say when it draws frames. It's from before \
             --watch-frames was added."
                .into(),
        );
    }

    let mut out = std::io::stdout().lock();
    let copied = out
        .write_all(first.as_bytes())
        .and_then(|()| std::io::copy(&mut lines, &mut out))
        .and_then(|_| out.flush());
    match copied {
        // Whatever was reading the output has had enough.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(format!("couldn't pass on what custco sent: {error}")),
        Ok(()) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn us(us: u64) -> Duration {
        Duration::from_micros(us)
    }

    fn a_draw() -> Record {
        Record::Draw(Draw {
            screen: "eDP-1".into(),
            started: us(1_000_100),
            took: us(480),
            queued: true,
            plan: Some(Plan {
                start: us(1_000_000),
                vblank: us(1_002_000),
                pacing: Pacing {
                    spare: us(1_500),
                    draw_peak: us(500),
                    vrr: false,
                },
            }),
        })
    }

    #[test]
    fn a_draw_is_a_line_of_json() {
        assert_eq!(
            a_draw().line(),
            "{\"event\":\"draw\",\"screen\":\"eDP-1\",\"started_us\":1000100,\"took_us\":480,\
             \"queued\":true,\"planned_us\":1000000,\"for_vblank_us\":1002000,\
             \"spare_us\":1500,\"draw_peak_us\":500,\"vrr\":false}\n"
        );
    }

    #[test]
    fn a_draw_with_no_plan_leaves_the_plan_out() {
        let record = Record::Draw(Draw {
            screen: "X".into(),
            started: us(5),
            took: us(7),
            queued: false,
            plan: None,
        });
        assert_eq!(
            record.line(),
            "{\"event\":\"draw\",\"screen\":\"X\",\"started_us\":5,\"took_us\":7,\
             \"queued\":false}\n"
        );
    }

    #[test]
    fn a_vblank_says_how_its_frame_did() {
        let record = Record::Vblank(Vblank {
            screen: "eDP-1".into(),
            time: us(1_010_300),
            seen: us(1_010_050),
            sequence: 42,
            landing: Some(Landing {
                target: us(1_002_000),
                late: true,
                to_plan: true,
            }),
            spare: us(3_000),
        });
        assert_eq!(
            record.line(),
            "{\"event\":\"vblank\",\"screen\":\"eDP-1\",\"time_us\":1010300,\
             \"seen_us\":1010050,\"sequence\":42,\"spare_us\":3000,\
             \"frame_for_us\":1002000,\"late\":true,\"to_plan\":true}\n"
        );
    }

    #[test]
    fn the_greeting_lists_the_screens() {
        let screens = [
            Screen {
                name: "eDP-1".into(),
                refresh: us(8_333),
                pacing: Some(Pacing {
                    spare: us(1_500),
                    draw_peak: us(400),
                    vrr: true,
                }),
            },
            Screen {
                name: "X".into(),
                refresh: us(16_667),
                pacing: None,
            },
        ];
        assert_eq!(
            greeting(true, us(99), &screens),
            "{\"event\":\"watching\",\"backend\":\"session\",\"now_us\":99,\"screens\":[\
             {\"screen\":\"eDP-1\",\"refresh_us\":8333,\"spare_us\":1500,\"draw_peak_us\":400,\
             \"vrr\":true},\
             {\"screen\":\"X\",\"refresh_us\":16667}]}\n"
        );
    }

    #[test]
    fn a_screens_name_cant_break_out_of_its_string() {
        assert_eq!(quoted("a\"b\\c\nd"), "\"a\\\"b\\\\c\\u000ad\"");
    }

    #[test]
    fn nothing_is_made_with_no_one_watching() {
        let mut log = FrameLog::default();
        assert!(!log.is_on());
        log.record(|| unreachable!("no one is watching"));
    }

    #[test]
    fn a_watcher_is_sent_the_greeting_and_then_what_happens() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut log = FrameLog::default();
        log.add(ours, "hello\n");
        assert!(log.is_on());
        log.record(a_draw);

        let expected = format!("hello\n{}", a_draw().line());
        let mut got = vec![0; expected.len()];
        theirs.read_exact(&mut got).unwrap();
        assert_eq!(String::from_utf8(got).unwrap(), expected);
    }

    #[test]
    fn a_watcher_that_hangs_up_is_let_go() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut log = FrameLog::default();
        log.add(ours, "hello\n");
        drop(theirs);
        log.record(a_draw);
        assert!(!log.is_on());
    }

    #[test]
    fn a_watcher_that_doesnt_read_is_let_go_rather_than_waited_for() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let mut log = FrameLog::default();
        log.add(ours, "hello\n");
        for _ in 0..100_000 {
            log.record(a_draw);
            if !log.is_on() {
                return;
            }
        }
        panic!("kept sending to a program that never read");
    }
}
