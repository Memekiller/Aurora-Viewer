//! Connection test for a voice server that never answers us (issue #3364).
//! Only a test build uses it.
//!
//! Each failed voice connection moves to the next [`Variant`]: the released
//! viewer's behaviour first, then one change at a time, then all of them. An
//! attempt is a whole new voice session (new sockets, new request to the
//! region, logout at its end). The first variant that joins the channel is
//! kept, for the next starts of the viewer too; after one round without
//! success nothing more is sent until the user asks again.
//!
//! The report is one text file for the user to send. It holds no password,
//! no token, no capability address and none of the user's own addresses:
//! only the kinds of our candidates are named.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;

use crate::wire::{Changes, Stage, Summary, Wire};

const REPORT_FILE: &str = "aurora-voice-test-report.txt";
/// The variant that connected, for the next starts.
const KEPT_FILE: &str = "connected-variant.txt";
/// Earlier starts kept above this one's part of the report.
const MAX_EARLIER: usize = 200_000;
const MAX_ATTEMPTS: usize = 60;
/// Attempts that never got an answer from the region (the variant was not
/// tried) before the round stops.
const MAX_NOT_TRIED: u32 = 3;

/// One way of connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Variant {
    Baseline,
    PlainSocket,
    Trickle,
    SinglePath,
    PeerPriority,
    NetworkInfo,
    NominateEarly,
    ShortCredentials,
    All,
}

impl Variant {
    /// The order of a round.
    pub const ROUND: [Variant; 9] = [
        Variant::Baseline,
        Variant::PlainSocket,
        Variant::Trickle,
        Variant::SinglePath,
        Variant::PeerPriority,
        Variant::NetworkInfo,
        Variant::NominateEarly,
        Variant::ShortCredentials,
        Variant::All,
    ];

    /// Its place in the round, from 1.
    pub fn number(self) -> usize {
        Self::ROUND.iter().position(|v| *v == self).map_or(0, |i| i + 1)
    }

    /// Its name in the report, the settings file and `AURORA_VOICE_TEST`.
    pub fn id(self) -> &'static str {
        match self {
            Variant::Baseline => "baseline",
            Variant::PlainSocket => "plain-socket",
            Variant::Trickle => "trickle",
            Variant::SinglePath => "single-path",
            Variant::PeerPriority => "peer-priority",
            Variant::NetworkInfo => "network-info",
            Variant::NominateEarly => "nominate-early",
            Variant::ShortCredentials => "short-credentials",
            Variant::All => "all",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ROUND.into_iter().find(|v| v.id() == id.trim())
    }

    fn what(self) -> &'static str {
        match self {
            Variant::Baseline => "as the released viewer",
            Variant::PlainSocket => "UDP socket with the system's default options",
            Variant::Trickle => "offer sent at once, our candidates after the answer",
            Variant::SinglePath => "one check per path instead of two",
            Variant::PeerPriority => "peer-reflexive PRIORITY in the checks",
            Variant::NetworkInfo => "GOOG-NETWORK-INFO in the checks",
            Variant::NominateEarly => "USE-CANDIDATE from the first check",
            Variant::ShortCredentials => "ICE username and password of 4 and 24 characters",
            Variant::All => "all the changes together",
        }
    }

    pub(crate) fn changes(self) -> Changes {
        let mut c = Changes::default();
        match self {
            Variant::Baseline => {}
            Variant::PlainSocket => c.plain_socket = true,
            Variant::Trickle => c.trickle = true,
            Variant::SinglePath => c.single_path = true,
            Variant::PeerPriority => c.peer_priority = true,
            Variant::NetworkInfo => c.network_info = true,
            Variant::NominateEarly => c.nominate_early = true,
            Variant::ShortCredentials => c.short_credentials = true,
            Variant::All => {
                return Changes {
                    plain_socket: true,
                    trickle: true,
                    single_path: true,
                    peer_priority: true,
                    network_info: true,
                    nominate_early: true,
                    short_credentials: true,
                };
            }
        }
        c
    }
}

/// How an attempt ended, or that it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptResult {
    Running,
    Connected,
    /// The voice server answered none of our checks.
    NoAnswer,
    /// It answered, and the connection still did not come up.
    Incomplete,
    /// The region gave no voice server, so the variant was not tried.
    NotTried,
    /// Left before the end (teleport, another channel, voice turned off).
    Interrupted,
}

/// Where the test stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Nothing tried yet, or waiting for a voice channel.
    Idle,
    /// The pause before this variant.
    Waiting(Variant),
    Trying(Variant),
    /// Connected with this variant, which is kept.
    Connected(Variant),
    /// The round ended without a connection.
    Failed,
}

/// What the window shows.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub phase: Phase,
    /// The last result of each variant tried since the start.
    pub results: Vec<(Variant, AttemptResult)>,
    /// Only this variant is tried.
    pub forced: Option<Variant>,
}

struct Attempt {
    id: u64,
    variant: Variant,
    at: SystemTime,
    started: Instant,
    seconds: f32,
    result: AttemptResult,
    summary: Summary,
    ended: bool,
}

/// How long an attempt and the pauses last.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub connect: Duration,
    pub first_pause: Duration,
    pub more_each_time: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            // the released viewer's own limit: many round trips of 180 ms
            connect: crate::session::CONNECT_TIMEOUT,
            first_pause: Duration::from_secs(5),
            more_each_time: Duration::from_secs(2),
        }
    }
}

struct Inner {
    forced: Option<Variant>,
    /// The variant of the round to try next.
    next: usize,
    kept: Option<Variant>,
    /// The kept variant connected since the viewer started: a loss after
    /// that is an ordinary one, and does not start a round.
    kept_proven: bool,
    /// The round is over, or stopped.
    stopped: bool,
    not_tried: u32,
    /// Failed attempts of this round, for the pauses.
    failures: u32,
    last_end: Option<Instant>,
    phase: Phase,
    attempts: Vec<Attempt>,
    last_id: u64,
}

impl Inner {
    fn new(forced: Option<Variant>, kept: Option<Variant>) -> Self {
        Self {
            forced,
            next: 0,
            kept,
            kept_proven: false,
            stopped: false,
            not_tried: 0,
            failures: 0,
            last_end: None,
            phase: Phase::Idle,
            attempts: Vec::new(),
            last_id: 0,
        }
    }

    fn variant(&self) -> Option<Variant> {
        if self.stopped {
            return None;
        }
        self.forced.or(self.kept).or_else(|| Variant::ROUND.get(self.next).copied())
    }
}

/// The part a voice session takes in the test.
#[derive(Debug, Clone)]
pub enum TestRole {
    /// The main voice connection: its attempts are the test.
    Main(Arc<TestMode>),
    /// A neighbouring region's: it connects as the main one did.
    Follower(Variant),
}

/// The connection test of this start of the viewer, shared by the voice
/// sessions that follow one another.
pub struct TestMode {
    inner: Mutex<Inner>,
    dir: PathBuf,
    version: String,
    /// The report's part of the earlier starts.
    earlier: String,
    began: SystemTime,
    pub(crate) timing: Timing,
}

impl std::fmt::Debug for TestMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestMode")
            .field("snapshot", &self.snapshot())
            .finish_non_exhaustive()
    }
}

/// An attempt that runs: its end is noted even when it is dropped.
pub(crate) struct Running {
    test: Arc<TestMode>,
    id: u64,
    pub wire: Arc<Wire>,
    interrupted: bool,
}

impl TestMode {
    /// `dir` holds the report and the variant kept; `version` names the
    /// viewer in the report. `forced` tries that variant alone.
    pub fn new(dir: PathBuf, version: String, forced: Option<Variant>) -> Arc<Self> {
        Self::with_timing(dir, version, forced, Timing::default())
    }

    pub(crate) fn with_timing(dir: PathBuf, version: String, forced: Option<Variant>, timing: Timing) -> Arc<Self> {
        let kept = std::fs::read_to_string(dir.join(KEPT_FILE))
            .ok()
            .and_then(|id| Variant::from_id(&id));
        let mut earlier = std::fs::read_to_string(dir.join(REPORT_FILE)).unwrap_or_default();
        if earlier.len() > MAX_EARLIER {
            let cut = earlier.len() - MAX_EARLIER;
            // from the start of a line, which is a character boundary
            let from = earlier
                .bytes()
                .skip(cut)
                .position(|b| b == b'\n')
                .map_or(earlier.len(), |i| cut + i + 1);
            earlier.drain(..from);
        }
        let test = Arc::new(Self {
            inner: Mutex::new(Inner::new(forced, kept)),
            dir,
            version,
            earlier,
            began: SystemTime::now(),
            timing,
        });
        test.write_report();
        test
    }

    /// The folder of the report.
    pub fn folder(&self) -> &Path {
        &self.dir
    }

    /// Starts again from the first variant, or tries `forced` alone. The
    /// caller then restarts the voice session.
    pub fn restart(&self, forced: Option<Variant>) {
        {
            let mut inner = self.inner.lock();
            let attempts = std::mem::take(&mut inner.attempts);
            // a user's own click pauses too, after an attempt just made
            let (last_end, last_id) = (inner.last_end, inner.last_id);
            *inner = Inner::new(forced, None);
            inner.attempts = attempts;
            inner.last_end = last_end;
            inner.last_id = last_id;
            inner.failures = 1;
        }
        let _ = std::fs::remove_file(self.dir.join(KEPT_FILE));
        self.write_report();
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.inner.lock();
        let mut results: Vec<(Variant, AttemptResult)> = Vec::new();
        for a in &inner.attempts {
            match results.iter_mut().find(|(v, _)| *v == a.variant) {
                Some((_, result)) => *result = a.result,
                None => results.push((a.variant, a.result)),
            }
        }
        results.sort_by_key(|(v, _)| v.number());
        Snapshot {
            phase: inner.phase,
            results,
            forced: inner.forced,
        }
    }

    /// The variant connected with now: the neighbouring regions' channels
    /// are only joined then, and with it.
    pub fn connected(&self) -> Option<Variant> {
        match self.inner.lock().phase {
            Phase::Connected(v) => Some(v),
            _ => None,
        }
    }

    /// The next variant and the pause before it; None when the round is over.
    pub(crate) fn next(&self) -> Option<(Variant, Duration)> {
        let mut inner = self.inner.lock();
        let Some(variant) = inner.variant() else {
            inner.phase = Phase::Failed;
            return None;
        };
        // no pause after a session that was not a failure: a teleport, a crossing
        let pause = inner.last_end.filter(|_| inner.failures > 0).map_or(Duration::ZERO, |end| {
            let wanted = self.timing.first_pause + self.timing.more_each_time * inner.failures.min(8);
            wanted.saturating_sub(end.elapsed())
        });
        inner.phase = Phase::Waiting(variant);
        Some((variant, pause))
    }

    pub(crate) fn begin(self: &Arc<Self>, variant: Variant) -> Running {
        let wire = Arc::new(Wire::new(variant.changes()));
        let id = {
            let mut inner = self.inner.lock();
            inner.phase = Phase::Trying(variant);
            if inner.attempts.len() >= MAX_ATTEMPTS {
                inner.attempts.remove(0);
            }
            inner.last_id += 1;
            let id = inner.last_id;
            inner.attempts.push(Attempt {
                id,
                variant,
                at: SystemTime::now(),
                started: Instant::now(),
                seconds: 0.0,
                result: AttemptResult::Running,
                summary: Summary::default(),
                ended: false,
            });
            id
        };
        log::info!(
            "voice test: attempt {} of {}: {}",
            variant.number(),
            Variant::ROUND.len(),
            variant.id()
        );
        self.write_report();
        Running {
            test: self.clone(),
            id,
            wire,
            interrupted: false,
        }
    }

    fn keep(&self, variant: Variant) {
        let write = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(self.dir.join(KEPT_FILE), variant.id()));
        if let Err(e) = write {
            log::warn!("voice test: the variant that connected could not be kept: {e}");
        }
    }

    fn write_report(&self) {
        let text = format!("{}{}", self.earlier, self.report());
        let write = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(self.dir.join(REPORT_FILE), text));
        if let Err(e) = write {
            log::warn!("voice test: the report could not be written: {e}");
        }
    }

    /// This start's part of the report.
    fn report(&self) -> String {
        let inner = self.inner.lock();
        let mut s = String::new();
        let _ = writeln!(s, "==== Aurora Viewer voice connection test ====");
        let _ = writeln!(s, "Viewer: {}", self.version);
        let _ = writeln!(s, "System: {} {}", system_name(), std::env::consts::ARCH);
        let _ = writeln!(s, "Started: {}", utc(self.began));
        let _ = writeln!(
            s,
            "No password, login token or address of yours is in this file. The addresses are the voice server's."
        );
        if let Some(v) = inner.forced {
            let _ = writeln!(s, "Only this variant was asked for: {}", v.id());
        }
        // a success stays one after its session ended (a logout, a teleport)
        let _ = match (inner.kept.filter(|_| inner.kept_proven), inner.phase) {
            (Some(v), _) => writeln!(s, "RESULT: CONNECTED with variant {} ({})", v.number(), v.id()),
            (None, Phase::Failed) => writeln!(s, "RESULT: NOT CONNECTED, the test is over"),
            (None, _) => writeln!(s, "RESULT: the test has not finished"),
        };
        for a in &inner.attempts {
            attempt_text(&mut s, a);
        }
        s.push('\n');
        s
    }
}

impl Running {
    /// The channel is joined: the round is won.
    pub fn joined(&self) {
        self.wire.reached(Stage::Joined);
        let kept = {
            let mut inner = self.test.inner.lock();
            let latest = inner.last_id == self.id;
            let Some(a) = inner.attempts.iter_mut().find(|a| a.id == self.id) else {
                return;
            };
            if !latest || a.result == AttemptResult::Connected {
                return;
            }
            a.result = AttemptResult::Connected;
            a.seconds = a.started.elapsed().as_secs_f32();
            a.summary = self.wire.summary();
            let variant = a.variant;
            inner.phase = Phase::Connected(variant);
            inner.failures = 0;
            inner.not_tried = 0;
            inner.kept = Some(variant);
            inner.kept_proven = true;
            // a variant tried alone is no choice for the next starts
            inner.forced.is_none().then_some(variant)
        };
        if let Some(variant) = kept {
            log::info!("voice test: connected with {}", variant.id());
            self.test.keep(variant);
        }
        self.test.write_report();
    }

    /// The session was asked to end: the variant is not judged.
    pub fn interrupted(&mut self) {
        self.interrupted = true;
    }

    fn end(&self) {
        let summary = self.wire.summary();
        let mut forget = false;
        {
            let mut guard = self.test.inner.lock();
            let inner = &mut *guard;
            inner.last_end = Some(Instant::now());
            // the session that replaced this one may already be connecting
            if inner.last_id == self.id {
                inner.phase = Phase::Idle;
            }
            let Some(a) = inner.attempts.iter_mut().find(|a| a.id == self.id) else {
                return;
            };
            a.ended = true;
            let connected = a.result == AttemptResult::Connected;
            if !connected {
                a.seconds = a.started.elapsed().as_secs_f32();
                a.result = if self.interrupted {
                    AttemptResult::Interrupted
                } else if summary.stage == Stage::Setup {
                    AttemptResult::NotTried
                } else if summary.counts.checks_answered == 0 {
                    AttemptResult::NoAnswer
                } else {
                    AttemptResult::Incomplete
                };
            }
            a.summary = summary;
            match a.result {
                AttemptResult::NotTried => {
                    inner.failures += 1;
                    inner.not_tried += 1;
                    inner.stopped = inner.not_tried >= MAX_NOT_TRIED;
                }
                AttemptResult::NoAnswer | AttemptResult::Incomplete => {
                    inner.failures += 1;
                    inner.not_tried = 0;
                    if inner.forced.is_some() {
                        inner.stopped = !inner.kept_proven;
                    } else if inner.kept.is_none() {
                        inner.next += 1;
                    } else if !inner.kept_proven {
                        // what connected at an earlier start does not any more
                        inner.kept = None;
                        inner.next = 0;
                        forget = true;
                    }
                }
                _ => {}
            }
        }
        if forget {
            let _ = std::fs::remove_file(self.test.dir.join(KEPT_FILE));
        }
        self.test.write_report();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end();
    }
}

fn attempt_text(s: &mut String, a: &Attempt) {
    let c = &a.summary.counts;
    let result = match a.result {
        AttemptResult::Running => "running",
        AttemptResult::Connected => "CONNECTED",
        AttemptResult::NoAnswer => "FAILED: the voice server answered none of our checks",
        AttemptResult::Incomplete => "FAILED: the voice server answered, but the connection did not come up",
        AttemptResult::NotTried => "NOT TRIED: the region gave no voice server",
        AttemptResult::Interrupted => "INTERRUPTED before the end",
    };
    let _ = writeln!(
        s,
        "\n-- Variant {} of {}: {} ({})",
        a.variant.number(),
        Variant::ROUND.len(),
        a.variant.id(),
        a.variant.what()
    );
    let _ = writeln!(s, "   Time: {}", utc(a.at));
    let _ = writeln!(s, "   Result: {result} (after {:.1} s)", a.seconds);
    if a.result == AttemptResult::Running {
        return;
    }
    if a.result == AttemptResult::Connected {
        let _ = writeln!(
            s,
            "   {}",
            if a.ended {
                "Later ended"
            } else {
                "Still connected at the last update"
            }
        );
    }
    if let Some(why) = &a.summary.failure {
        let _ = writeln!(s, "   Reason: {why}");
    }
    let stage = match a.summary.stage {
        Stage::Setup => "no voice server yet",
        Stage::Checking => "checks sent to the voice server",
        Stage::Path => "a path to the voice server works",
        Stage::Link => "encrypted link up",
        Stage::Joined => "voice channel joined",
    };
    let _ = writeln!(s, "   Got as far as: {stage}");
    let list = |l: &[String]| if l.is_empty() { "none".to_owned() } else { l.join("; ") };
    let _ = writeln!(s, "   Voice server: {}", list(&a.summary.server_candidates));
    let heard: Vec<String> = c.heard_from.iter().map(ToString::to_string).collect();
    let _ = writeln!(s, "   Packets received from: {}", list(&heard));
    let _ = writeln!(s, "   Socket options: {}", list(&a.summary.sockets));
    let _ = writeln!(s, "   Our candidates: {}", a.summary.offered.as_deref().unwrap_or("none"));
    let _ = writeln!(
        s,
        "   Our checks: {} sent, {} answered, {} refused{}{}",
        c.checks_sent,
        c.checks_answered,
        c.errors_received,
        c.last_error.map_or(String::new(), |e| format!(" (error {e})")),
        if c.checks_skipped > 0 {
            format!(", {} second checks left out", c.checks_skipped)
        } else {
            String::new()
        },
    );
    if let Some(ms) = c.first_answer_ms {
        let _ = writeln!(s, "   First answer after: {ms} ms");
    }
    let _ = writeln!(
        s,
        "   The server's checks: {} received, {} different ones, {} answers sent",
        c.server_checks, c.server_checks_new, c.replies_sent
    );
    let _ = writeln!(
        s,
        "   Address discovery: {} sent, {} answered",
        c.discovery_sent, c.discovery_answered
    );
    let _ = writeln!(
        s,
        "   Other packets: {} sent, {} received; errors: {} sending, {} receiving",
        c.other_sent, c.other_received, c.send_errors, c.receive_errors
    );
}

/// The distribution's name (os-release), or the system's.
fn system_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| {
            let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
            Some(name.trim_matches('"').to_owned())
        })
        .unwrap_or_else(|| std::env::consts::OS.to_owned())
}

/// `2026-12-30 18:04:05 UTC` (days to civil date, Howard Hinnant's method).
fn utc(at: SystemTime) -> String {
    let secs = at.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, day_secs) = (secs / 86_400, secs % 86_400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        day_secs / 3600,
        day_secs / 60 % 60,
        day_secs % 60
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const FAST: Timing = Timing {
        connect: Duration::from_millis(1500),
        first_pause: Duration::from_millis(20),
        more_each_time: Duration::from_millis(5),
    };

    /// A folder of its own, removed at the end.
    pub(crate) struct Folder(pub PathBuf);
    impl Folder {
        pub(crate) fn new() -> Self {
            Self(std::env::temp_dir().join(format!("aurora-voice-test-{}", uuid::Uuid::new_v4())))
        }
        pub(crate) fn report(&self) -> String {
            std::fs::read_to_string(self.0.join(REPORT_FILE)).unwrap()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn start(folder: &Folder, forced: Option<Variant>) -> Arc<TestMode> {
        TestMode::with_timing(folder.0.clone(), "1.2.3".into(), forced, FAST)
    }

    /// One attempt that reached the voice server and got no answer.
    fn fail(test: &Arc<TestMode>) -> Variant {
        let (variant, _) = test.next().expect("a variant to try");
        let running = test.begin(variant);
        running.wire.reached(Stage::Checking);
        variant
    }

    #[test]
    fn a_round_tries_each_variant_once_then_stops() {
        let folder = Folder::new();
        let test = start(&folder, None);
        let tried: Vec<Variant> = (0..Variant::ROUND.len()).map(|_| fail(&test)).collect();
        assert_eq!(tried, Variant::ROUND);
        assert_eq!(test.next(), None);
        assert_eq!(test.next(), None, "a new session does not start it again");
        assert_eq!(test.snapshot().phase, Phase::Failed);
        assert!(test.snapshot().results.iter().all(|(_, r)| *r == AttemptResult::NoAnswer));
        test.restart(None);
        assert_eq!(test.next().unwrap().0, Variant::Baseline);
    }

    #[test]
    fn each_variant_changes_one_thing_and_the_last_all() {
        let all = Variant::All.changes();
        for v in Variant::ROUND {
            let c = v.changes();
            let on = |c: Changes| {
                [
                    c.plain_socket,
                    c.trickle,
                    c.single_path,
                    c.peer_priority,
                    c.network_info,
                    c.nominate_early,
                    c.short_credentials,
                ]
                .into_iter()
                .filter(|b| *b)
                .count()
            };
            let expected = match v {
                Variant::Baseline => 0,
                Variant::All => on(all),
                _ => 1,
            };
            assert_eq!(on(c), expected, "{v:?}");
            assert_eq!(Variant::from_id(v.id()), Some(v));
        }
        assert_eq!(all, {
            let mut sum = Changes::default();
            for c in Variant::ROUND.map(Variant::changes) {
                sum.plain_socket |= c.plain_socket;
                sum.trickle |= c.trickle;
                sum.single_path |= c.single_path;
                sum.peer_priority |= c.peer_priority;
                sum.network_info |= c.network_info;
                sum.nominate_early |= c.nominate_early;
                sum.short_credentials |= c.short_credentials;
            }
            sum
        });
    }

    #[test]
    fn the_first_success_is_kept_for_this_start_and_the_next() {
        let folder = Folder::new();
        let test = start(&folder, None);
        fail(&test);
        let (variant, _) = test.next().unwrap();
        let running = test.begin(variant);
        running.joined();
        assert_eq!(test.connected(), Some(Variant::PlainSocket));
        drop(running);
        // the report sent after a logout says so at the top
        let result = "RESULT: CONNECTED with variant 2 (plain-socket)";
        assert!(folder.report().contains(result), "{}", folder.report());
        // a loss later on is an ordinary reconnection, whatever its number
        for _ in 0..3 {
            assert_eq!(fail(&test), Variant::PlainSocket);
        }
        let next = start(&folder, None);
        assert_eq!(fail(&next), Variant::PlainSocket);
        assert_eq!(fail(&next), Variant::Baseline, "it no longer connects: a new round");
        let report = folder.report();
        assert_eq!(report.matches(result).count(), 1, "{report}");
        assert!(report.contains("RESULT: the test has not finished"), "the second start");
        assert_eq!(report.matches("==== Aurora Viewer").count(), 2, "the earlier start stays");
    }

    #[test]
    fn a_variant_not_tried_is_tried_again_then_the_round_stops() {
        let folder = Folder::new();
        let test = start(&folder, None);
        for _ in 0..MAX_NOT_TRIED {
            let (variant, _) = test.next().unwrap();
            assert_eq!(variant, Variant::Baseline);
            test.begin(variant).wire.failed("HTTP 500".into());
        }
        assert_eq!(test.next(), None);
        assert!(folder.report().contains("Reason: HTTP 500"));
    }

    #[test]
    fn an_interrupted_attempt_is_made_again() {
        let folder = Folder::new();
        let test = start(&folder, None);
        fail(&test);
        let (variant, _) = test.next().unwrap();
        let mut running = test.begin(variant);
        running.wire.reached(Stage::Checking);
        running.interrupted();
        drop(running);
        assert_eq!(test.next().unwrap().0, variant);
    }

    #[test]
    fn a_forced_variant_is_tried_alone_and_not_kept() {
        let folder = Folder::new();
        let test = start(&folder, Some(Variant::Trickle));
        let (variant, _) = test.next().unwrap();
        assert_eq!(variant, Variant::Trickle);
        test.begin(variant).joined();
        assert_eq!(start(&folder, None).next().unwrap().0, Variant::Baseline);
        let test = start(&folder, Some(Variant::Trickle));
        assert_eq!(fail(&test), Variant::Trickle);
        assert_eq!(test.next(), None);
    }

    #[test]
    fn the_pauses_grow() {
        let folder = Folder::new();
        let test = TestMode::with_timing(folder.0.clone(), String::new(), None, Timing::default());
        assert_eq!(test.next().unwrap().1, Duration::ZERO);
        let mut last = Duration::ZERO;
        for _ in 0..4 {
            fail(&test);
            let pause = test.next().unwrap().1;
            assert!(pause > last && pause <= Duration::from_secs(21), "{pause:?}");
            last = pause;
        }
        test.restart(None);
        assert!(test.next().unwrap().1 > Duration::from_secs(4), "a click does not skip the pause");
    }

    #[test]
    fn dates() {
        let at = |s| utc(SystemTime::UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(at(1_709_210_096), "2024-02-29 12:34:56 UTC");
        assert_eq!(at(1_798_761_599), "2026-12-31 23:59:59 UTC");
    }
}
