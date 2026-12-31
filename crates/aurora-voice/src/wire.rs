//! Connection test (issue #3364, [`crate::test_mode`]): what one attempt
//! changes in the packets we send, and what it counts of the packets that go
//! and come. Only used in the connection test: an ordinary session has no
//! [`Wire`] and none of this runs.
//!
//! The packets are changed at the socket, below webrtc-rs: a connectivity
//! check is taken apart, one attribute is changed, and it is signed again.
//! Nothing here keeps or reports a password, a username or an address of ours.

use std::collections::HashSet;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Instant;

use parking_lot::Mutex;
use rtc::stun::attributes::{
    ATTR_FINGERPRINT, ATTR_ICE_CONTROLLING, ATTR_MESSAGE_INTEGRITY, ATTR_PRIORITY, ATTR_USE_CANDIDATE, ATTR_USERNAME,
    ATTR_XORMAPPED_ADDRESS, AttrType,
};
use rtc::stun::fingerprint::FINGERPRINT;
use rtc::stun::integrity::MessageIntegrity;
use rtc::stun::message::{Message, Setter};
use webrtc::runtime::{AsyncUdpSocket, RecvMeta, Transmit};

/// GOOG-NETWORK-INFO (libwebrtc, api/transport/stun.h).
const ATTR_GOOG_NETWORK_INFO: AttrType = AttrType(0xC057);
/// Its value: network id 1, network cost 0 (a wired interface).
const NETWORK_INFO: [u8; 4] = [0, 1, 0, 0];
/// Type preferences (RFC 8445 §5.1.2.2), the top byte of a priority.
const PEER_REFLEXIVE: u32 = 110;
const SERVER_REFLEXIVE: u32 = 100;
/// Transactions remembered per direction: 30 s of checks on a few pairs.
const MAX_TRANSACTIONS: usize = 4096;

/// What an attempt does differently from the released viewer. Each one
/// brings Aurora to what a libwebrtc viewer sends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// An ordinary UDP socket, without the options quinn-udp sets.
    pub plain_socket: bool,
    /// The offer goes at once and without candidates; they follow the answer.
    pub trickle: bool,
    /// No second check of the same path for the server-reflexive candidate.
    pub single_path: bool,
    /// PRIORITY of a peer-reflexive candidate (RFC 8445 §7.1.1).
    pub peer_priority: bool,
    /// GOOG-NETWORK-INFO after USERNAME.
    pub network_info: bool,
    /// USE-CANDIDATE from the first check, as libwebrtc's nomination does:
    /// ours has it only once a check was answered.
    pub nominate_early: bool,
    /// ICE username and password of libwebrtc's lengths (4 and 24).
    pub short_credentials: bool,
}

/// How far an attempt went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stage {
    /// Our own setup, or the request to the region.
    #[default]
    Setup,
    /// The voice server's answer is in use: the checks run.
    Checking,
    /// ICE found a working path.
    Path,
    /// The encrypted link (DTLS) is up.
    Link,
    /// The channel is joined.
    Joined,
}

/// What was sent and received, counted at the sockets.
#[derive(Debug, Clone, Default)]
pub(crate) struct Counts {
    /// Connectivity checks to the voice server, and those left out by
    /// [`Changes::single_path`].
    pub checks_sent: u32,
    pub checks_skipped: u32,
    /// Its answers to them.
    pub checks_answered: u32,
    pub errors_received: u32,
    pub last_error: Option<u16>,
    /// Its own checks, how many different ones, and our answers.
    pub server_checks: u32,
    pub server_checks_new: u32,
    pub replies_sent: u32,
    /// The address discovery (STUN servers).
    pub discovery_sent: u32,
    pub discovery_answered: u32,
    /// Anything else: the encrypted link and the sound.
    pub other_sent: u32,
    pub other_received: u32,
    pub send_errors: u32,
    pub receive_errors: u32,
    /// Milliseconds from the first check to the first answer.
    pub first_answer_ms: Option<u128>,
    /// Voice server addresses that sent us something.
    pub heard_from: Vec<SocketAddr>,
}

#[derive(Default)]
struct State {
    counts: Counts,
    first_check: Option<Instant>,
    our_checks: HashSet<[u8; 12]>,
    server_checks: HashSet<[u8; 12]>,
    /// The password of the voice server's answer, to sign a changed check.
    remote_password: Option<String>,
    /// The options of each kind of socket, once each.
    sockets: Vec<String>,
    stage: Stage,
    failure: Option<String>,
    server_candidates: Vec<String>,
    offered: Option<String>,
    offered_late: bool,
}

/// One attempt, shared by its sockets and its session.
pub(crate) struct Wire {
    pub changes: Changes,
    state: Mutex<State>,
}

/// No derived form: the state holds a password.
impl std::fmt::Debug for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wire").field("changes", &self.changes).finish_non_exhaustive()
    }
}

/// What the report takes from an attempt.
#[derive(Debug, Clone, Default)]
pub(crate) struct Summary {
    pub counts: Counts,
    pub sockets: Vec<String>,
    pub stage: Stage,
    pub failure: Option<String>,
    pub server_candidates: Vec<String>,
    pub offered: Option<String>,
}

/// A STUN message's class, from its type field (RFC 8489 §5).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Request,
    Success,
    Error,
}

fn stun(bytes: &[u8]) -> Option<(Kind, [u8; 12])> {
    if bytes.len() < 20 || bytes[4..8] != [0x21, 0x12, 0xa4, 0x42] {
        return None;
    }
    let kind = match [bytes[0], bytes[1]] {
        [0x00, 0x01] => Kind::Request,
        [0x01, 0x01] => Kind::Success,
        [0x01, 0x11] => Kind::Error,
        _ => return None,
    };
    Some((kind, bytes[8..20].try_into().ok()?))
}

/// The value of an attribute, None when the message is cut short.
fn attribute(bytes: &[u8], wanted: AttrType) -> Option<&[u8]> {
    let mut rest = bytes.get(20..)?;
    while rest.len() >= 4 {
        let kind = u16::from_be_bytes([rest[0], rest[1]]);
        let len = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
        if kind == wanted.0 {
            return rest.get(4..4 + len);
        }
        rest = rest.get(4 + len.next_multiple_of(4)..)?;
    }
    None
}

/// What becomes of a packet about to be sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Sending {
    AsIs,
    /// Not sent, the caller told it was.
    Skip,
    Instead(Vec<u8>),
}

/// A connectivity check with `changes` applied. Without the password of the
/// answer, or for a message that is no check, nothing changes.
fn changed_check(bytes: &[u8], changes: Changes, password: Option<&str>) -> Sending {
    let priority = attribute(bytes, ATTR_PRIORITY)
        .and_then(|v| v.try_into().ok())
        .map(u32::from_be_bytes);
    if changes.single_path && priority.is_some_and(|p| p >> 24 == SERVER_REFLEXIVE) {
        return Sending::Skip;
    }
    if !(changes.peer_priority || changes.network_info || changes.nominate_early) {
        return Sending::AsIs;
    }
    let Some(password) = password else { return Sending::AsIs };
    match sign_again(bytes, changes, password) {
        Ok(raw) => Sending::Instead(raw),
        Err(e) => {
            log::warn!("voice test: a check could not be changed: {e}");
            Sending::AsIs
        }
    }
}

fn sign_again(bytes: &[u8], changes: Changes, password: &str) -> Result<Vec<u8>, String> {
    let mut read = Message::new();
    read.unmarshal_binary(bytes).map_err(|e| e.to_string())?;
    let mut out = Message::new();
    out.transaction_id = read.transaction_id;
    out.typ = read.typ;
    out.write_header();
    for a in &read.attributes.0 {
        match a.typ {
            ATTR_MESSAGE_INTEGRITY | ATTR_FINGERPRINT => {}
            // put back after ICE-CONTROLLING
            ATTR_USE_CANDIDATE if changes.nominate_early => {}
            ATTR_PRIORITY if changes.peer_priority => {
                let own = <[u8; 4]>::try_from(a.value.as_slice()).map_err(|_| "PRIORITY length")?;
                let value = (PEER_REFLEXIVE << 24) | (u32::from_be_bytes(own) & 0x00ff_ffff);
                out.add(ATTR_PRIORITY, &value.to_be_bytes());
            }
            kind => out.add(kind, &a.value),
        }
        if a.typ == ATTR_USERNAME && changes.network_info {
            out.add(ATTR_GOOG_NETWORK_INFO, &NETWORK_INFO);
        }
        if a.typ == ATTR_ICE_CONTROLLING && changes.nominate_early {
            out.add(ATTR_USE_CANDIDATE, &[]);
        }
    }
    let provider = rtc::crypto::default_provider().map_err(|e| e.to_string())?;
    MessageIntegrity::new_short_term_integrity_with_provider(password.to_owned(), provider.crypto())
        .add_to(&mut out)
        .map_err(|e| e.to_string())?;
    FINGERPRINT.add_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out.raw)
}

impl Wire {
    pub fn new(changes: Changes) -> Self {
        Self {
            changes,
            state: Mutex::default(),
        }
    }

    /// The answer's password (SDP `a=ice-pwd`) and its candidates, the voice
    /// server's own public addresses.
    pub fn answered(&self, sdp: &str) {
        let mut state = self.state.lock();
        state.remote_password = sdp.lines().find_map(|l| l.trim_end().strip_prefix("a=ice-pwd:")).map(str::to_owned);
        for candidate in sdp.lines().filter_map(|l| l.trim_end().strip_prefix("a=candidate:")) {
            // foundation component protocol priority address port typ type
            let f: Vec<&str> = candidate.split_whitespace().collect();
            if let [_, _, protocol, _, address, port, _, kind, ..] = f[..] {
                let text = format!("{} {kind} {address}:{port}", protocol.to_ascii_lowercase());
                if !state.server_candidates.contains(&text) {
                    state.server_candidates.push(text);
                }
            }
        }
    }

    /// The kinds of our candidates, never their addresses.
    pub fn offered(&self, kinds: String, late: bool) {
        let mut state = self.state.lock();
        state.offered = Some(kinds);
        state.offered_late = late;
    }

    pub fn reached(&self, stage: Stage) {
        let mut state = self.state.lock();
        state.stage = state.stage.max(stage);
    }

    /// Why the attempt could not reach the voice server's answer. The text
    /// is the viewer's own: no address, no reply body.
    pub fn failed(&self, why: String) {
        self.state.lock().failure.get_or_insert(why);
    }

    pub fn summary(&self) -> Summary {
        let state = self.state.lock();
        Summary {
            counts: state.counts.clone(),
            sockets: state.sockets.clone(),
            stage: state.stage,
            failure: state.failure.clone(),
            server_candidates: state.server_candidates.clone(),
            offered: state
                .offered
                .as_ref()
                .map(|kinds| format!("{kinds}{}", if state.offered_late { " (sent after the answer)" } else { "" })),
        }
    }

    fn opened(&self, options: String) {
        let mut state = self.state.lock();
        if !state.sockets.contains(&options) {
            state.sockets.push(options);
        }
    }

    /// Whether the packet goes as it is.
    pub fn sending(&self, bytes: &[u8]) -> Sending {
        // a check names its user, an address discovery does not
        if !matches!(stun(bytes), Some((Kind::Request, _))) || attribute(bytes, ATTR_USERNAME).is_none() {
            return Sending::AsIs;
        }
        changed_check(bytes, self.changes, self.state.lock().remote_password.as_deref())
    }

    pub fn skipped(&self) {
        self.state.lock().counts.checks_skipped += 1;
    }

    pub fn sent(&self, bytes: &[u8], ok: bool) {
        let mut guard = self.state.lock();
        let state = &mut *guard;
        let c = &mut state.counts;
        if !ok {
            c.send_errors += 1;
            return;
        }
        match stun(bytes) {
            Some((Kind::Request, id)) if attribute(bytes, ATTR_USERNAME).is_some() => {
                c.checks_sent += 1;
                state.first_check.get_or_insert_with(Instant::now);
                if state.our_checks.len() < MAX_TRANSACTIONS {
                    state.our_checks.insert(id);
                }
            }
            Some((Kind::Request, _)) => c.discovery_sent += 1,
            Some(_) => c.replies_sent += 1,
            None => c.other_sent += 1,
        }
    }

    pub fn received(&self, bytes: &[u8], from: SocketAddr) {
        let mut guard = self.state.lock();
        let state = &mut *guard;
        let c = &mut state.counts;
        let mut from_voice = true;
        match stun(bytes) {
            Some((Kind::Request, id)) => {
                c.server_checks += 1;
                if state.server_checks.len() < MAX_TRANSACTIONS && state.server_checks.insert(id) {
                    c.server_checks_new += 1;
                }
            }
            Some((kind, id)) if state.our_checks.contains(&id) => {
                if kind == Kind::Success {
                    c.checks_answered += 1;
                } else {
                    c.errors_received += 1;
                    // ERROR-CODE: class in the third byte, number in the fourth
                    c.last_error = match attribute(bytes, AttrType(0x0009)) {
                        Some([_, _, class, number, ..]) => Some(u16::from(class & 7) * 100 + u16::from(*number)),
                        _ => c.last_error,
                    };
                }
                if let Some(first) = state.first_check {
                    c.first_answer_ms.get_or_insert(first.elapsed().as_millis());
                }
            }
            Some(_) => {
                if attribute(bytes, ATTR_XORMAPPED_ADDRESS).is_some() {
                    c.discovery_answered += 1;
                }
                from_voice = false;
            }
            None => c.other_received += 1,
        }
        if from_voice && c.heard_from.len() < 8 && !c.heard_from.contains(&from) {
            c.heard_from.push(from);
        }
    }

    pub fn receive_failed(&self) {
        self.state.lock().counts.receive_errors += 1;
    }

    /// The socket for `std`, as the attempt wants it; its options are read
    /// back from the system for the report.
    pub fn wrap(
        &self,
        std: std::net::UdpSocket,
        usual: impl FnOnce(std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>>,
    ) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        let probe = std.try_clone()?;
        let socket: Arc<dyn AsyncUdpSocket> = if self.changes.plain_socket {
            std.set_nonblocking(true)?;
            // proxy-guard: the socket webrtc bound, wrapped; the viewer checks voice_allowed.
            Arc::new(PlainUdp(tokio::net::UdpSocket::from_std(std)?))
        } else {
            usual(std)?
        };
        let family = match probe.local_addr()?.ip() {
            IpAddr::V4(_) => "IPv4",
            IpAddr::V6(_) => "IPv6",
        };
        self.opened(format!("{family} {}", socket_options(&probe)));
        Ok(socket)
    }
}

/// A UDP socket with the system's defaults, as libwebrtc's: no path MTU
/// probing (IP_MTU_DISCOVER), no control message with a packet, one packet
/// per call.
#[derive(Debug)]
struct PlainUdp(tokio::net::UdpSocket);

impl AsyncUdpSocket for PlainUdp {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }

    fn poll_send(&self, cx: &mut Context<'_>, tx: &Transmit<'_>) -> Poll<io::Result<usize>> {
        self.0.poll_send_to(cx, tx.contents, tx.destination)
    }

    fn poll_recv(&self, cx: &mut Context<'_>, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta]) -> Poll<io::Result<usize>> {
        let (Some(buf), Some(meta)) = (bufs.first_mut(), meta.first_mut()) else {
            return Poll::Ready(Ok(0));
        };
        let mut read = tokio::io::ReadBuf::new(buf);
        let from = ready!(self.0.poll_recv_from(cx, &mut read))?;
        let len = read.filled().len();
        *meta = RecvMeta::default();
        meta.addr = from;
        meta.len = len;
        meta.stride = len.max(1);
        Poll::Ready(Ok(1))
    }
}

/// The options that reach the packets' IP header, as the system has them.
#[cfg(target_os = "linux")]
fn socket_options(socket: &std::net::UdpSocket) -> String {
    use std::os::fd::AsRawFd;
    let read = |level: libc::c_int, name: libc::c_int| -> Option<libc::c_int> {
        let mut value: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: the descriptor is open for as long as `socket` is borrowed,
        // and the system writes at most `len` bytes, the size of `value`.
        let result = unsafe { libc::getsockopt(socket.as_raw_fd(), level, name, (&raw mut value).cast(), &raw mut len) };
        (result == 0).then_some(value)
    };
    let v4 = socket.local_addr().is_ok_and(|a| a.is_ipv4());
    let (level, mtu, tos, ttl) = if v4 {
        (libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, libc::IP_TOS, libc::IP_TTL)
    } else {
        (
            libc::IPPROTO_IPV6,
            libc::IPV6_MTU_DISCOVER,
            libc::IPV6_TCLASS,
            libc::IPV6_UNICAST_HOPS,
        )
    };
    let number = |v: Option<libc::c_int>| v.map_or("?".to_owned(), |v| v.to_string());
    let mtu = match read(level, mtu) {
        Some(0) => "off".to_owned(),
        Some(1) => "system default".to_owned(),
        Some(2) => "on".to_owned(),
        Some(3) => "probe".to_owned(),
        other => number(other),
    };
    format!(
        "path MTU discovery {mtu}, TOS {}, TTL {}",
        number(read(level, tos)),
        number(read(level, ttl))
    )
}

#[cfg(not(target_os = "linux"))]
fn socket_options(_: &std::net::UdpSocket) -> String {
    "options not read on this system".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(priority: u32) -> Vec<u8> {
        let mut m = Message::new();
        m.typ = rtc::stun::message::BINDING_REQUEST;
        m.transaction_id.0 = [9; 12];
        m.write_header();
        m.add(ATTR_USERNAME, b"srvU:mine");
        m.add(AttrType(0x802a), &[1; 8]);
        m.add(ATTR_PRIORITY, &priority.to_be_bytes());
        let provider = rtc::crypto::default_provider().unwrap();
        MessageIntegrity::new_short_term_integrity_with_provider("secret".into(), provider.crypto())
            .add_to(&mut m)
            .unwrap();
        FINGERPRINT.add_to(&mut m).unwrap();
        m.raw
    }

    const HOST: u32 = 2_130_706_431;
    const SRFLX: u32 = 1_694_498_815;

    #[test]
    fn signing_an_unchanged_check_again_gives_the_same_bytes() {
        let bytes = check(HOST);
        assert_eq!(sign_again(&bytes, Changes::default(), "secret").unwrap(), bytes);
    }

    #[test]
    fn each_change_touches_its_own_attribute() {
        let bytes = check(HOST);
        assert_eq!(changed_check(&bytes, Changes::default(), Some("secret")), Sending::AsIs);
        let peer = Changes {
            peer_priority: true,
            ..Default::default()
        };
        let Sending::Instead(out) = changed_check(&bytes, peer, Some("secret")) else {
            panic!()
        };
        assert_eq!(attribute(&out, ATTR_PRIORITY).unwrap(), (0x6eff_ffffu32).to_be_bytes());
        assert_eq!(attribute(&out, ATTR_GOOG_NETWORK_INFO), None);
        assert_eq!(out[8..20], bytes[8..20], "same transaction");
        let network = Changes {
            network_info: true,
            ..Default::default()
        };
        let Sending::Instead(out) = changed_check(&bytes, network, Some("secret")) else {
            panic!()
        };
        assert_eq!(attribute(&out, ATTR_PRIORITY), attribute(&bytes, ATTR_PRIORITY));
        assert_eq!(attribute(&out, ATTR_GOOG_NETWORK_INFO).unwrap(), NETWORK_INFO);
        let early = Changes {
            nominate_early: true,
            ..Default::default()
        };
        assert_eq!(attribute(&bytes, ATTR_USE_CANDIDATE), None);
        let Sending::Instead(out) = changed_check(&bytes, early, Some("secret")) else {
            panic!()
        };
        assert_eq!(attribute(&out, ATTR_USE_CANDIDATE), Some(&[][..]));
        assert_eq!(out.len(), bytes.len() + 4);
        assert_eq!(sign_again(&out, early, "secret").unwrap(), out, "never twice");
        // before the answer there is no password to sign with
        assert_eq!(changed_check(&bytes, network, None), Sending::AsIs);
    }

    #[test]
    fn a_single_path_leaves_out_the_second_check_only() {
        let single = Changes {
            single_path: true,
            ..Default::default()
        };
        assert_eq!(changed_check(&check(SRFLX), single, None), Sending::Skip);
        assert_eq!(changed_check(&check(HOST), single, None), Sending::AsIs);
    }

    #[test]
    fn the_counts_tell_a_repeated_server_check_from_a_new_one() {
        let wire = Wire::new(Changes::default());
        let server: SocketAddr = "192.0.2.1:9000".parse().unwrap();
        let ours = check(HOST);
        wire.sent(&ours, true);
        wire.received(&ours, server);
        wire.received(&ours, server);
        let mut answer = ours.clone();
        answer[..2].copy_from_slice(&[1, 1]);
        wire.received(&answer, server);
        wire.received(&[0x80; 40], server);
        let c = wire.summary().counts;
        assert_eq!((c.checks_sent, c.server_checks, c.server_checks_new), (1, 2, 1));
        assert_eq!((c.checks_answered, c.other_received), (1, 1));
        assert_eq!(c.heard_from, [server]);
        // a truncated message is no reason to panic
        for len in 0..ours.len() {
            wire.received(&ours[..len], server);
            let _ = wire.sending(&ours[..len]);
        }
    }

    #[test]
    fn the_debug_form_has_no_password() {
        let wire = Wire::new(Changes::default());
        wire.answered("a=ice-pwd:hunter2\r\na=candidate:1 1 UDP 5 192.0.2.1 9000 typ host\r\n");
        assert!(!format!("{wire:?} {:?}", wire.summary()).contains("hunter2"));
        assert_eq!(wire.summary().server_candidates, ["udp host 192.0.2.1:9000"]);
    }
}
