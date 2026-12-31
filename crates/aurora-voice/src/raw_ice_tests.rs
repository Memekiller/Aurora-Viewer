//! A voice server written by hand down to the bytes of its STUN packets: it
//! reads ours with an HMAC-SHA1 and a CRC-32 that are not webrtc-rs's, so an
//! error shared by webrtc-rs's two ends (which the peer of the other tests
//! would accept) shows here. RFC 8489 and RFC 8445.

use super::*;
use crate::test_mode::tests::{FAST, Folder};
use crate::test_mode::{AttemptResult, Phase, TestMode, TestRole, Variant};
use hmac::{Hmac, Mac};

pub(super) const SERVER_UFRAG: &str = "srvU";
pub(super) const SERVER_PWD: &str = "serverPasswordOf24Chars!";
const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const USERNAME: u16 = 0x0006;
const INTEGRITY: u16 = 0x0008;
const XOR_MAPPED: u16 = 0x0020;
pub(super) const PRIORITY: u16 = 0x0024;
const FINGERPRINT: u16 = 0x8028;
const CONTROLLED: u16 = 0x8029;
pub(super) const CONTROLLING: u16 = 0x802a;

fn hmac_sha1(key: &str, data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// CRC-32 (ISO-HDLC), bit by bit, XORed as FINGERPRINT asks.
fn fingerprint(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc ^ 0x5354_554e
}

/// One STUN packet as the wire has it.
#[derive(Clone, Debug)]
pub(super) struct Packet {
    pub kind: u16,
    pub transaction: [u8; 12],
    pub attributes: Vec<(u16, Vec<u8>)>,
    raw: Vec<u8>,
}

impl Packet {
    pub fn read(raw: &[u8]) -> Option<Self> {
        if raw.len() < 20 || raw[0] > 3 || raw[4..8] != COOKIE {
            return None;
        }
        assert_eq!(usize::from(u16::from_be_bytes([raw[2], raw[3]])) + 20, raw.len(), "length field");
        let mut attributes = Vec::new();
        let mut at = 20;
        while at < raw.len() {
            let kind = u16::from_be_bytes([raw[at], raw[at + 1]]);
            let len = usize::from(u16::from_be_bytes([raw[at + 2], raw[at + 3]]));
            attributes.push((kind, raw[at + 4..at + 4 + len].to_vec()));
            at += 4 + len.next_multiple_of(4);
        }
        Some(Self {
            kind: u16::from_be_bytes([raw[0], raw[1]]),
            transaction: raw[8..20].try_into().unwrap(),
            attributes,
            raw: raw.to_vec(),
        })
    }

    pub fn get(&self, kind: u16) -> Option<&[u8]> {
        self.attributes.iter().find(|(k, _)| *k == kind).map(|(_, v)| v.as_slice())
    }

    pub fn username(&self) -> String {
        String::from_utf8(self.get(USERNAME).unwrap_or_default().to_vec()).unwrap()
    }

    /// MESSAGE-INTEGRITY under `password` then FINGERPRINT, the last two
    /// attributes, both right.
    pub fn check(&self, password: &str) {
        let n = self.attributes.len();
        assert_eq!(self.attributes[n - 2].0, INTEGRITY);
        assert_eq!(self.attributes[n - 1].0, FINGERPRINT);
        // each is computed over what precedes it, with the length field
        // counting up to its own end
        let before_fingerprint = self.raw.len() - 8;
        assert_eq!(
            self.attributes[n - 1].1,
            fingerprint(&self.raw[..before_fingerprint]).to_be_bytes(),
            "FINGERPRINT"
        );
        let mut signed = self.raw[..before_fingerprint - 24].to_vec();
        let len = (before_fingerprint - 20) as u16;
        signed[2..4].copy_from_slice(&len.to_be_bytes());
        assert_eq!(self.attributes[n - 2].1, hmac_sha1(password, &signed), "MESSAGE-INTEGRITY");
    }
}

fn write(kind: u16, transaction: [u8; 12], attributes: &[(u16, Vec<u8>)], password: &str) -> Vec<u8> {
    let mut raw = kind.to_be_bytes().to_vec();
    raw.extend([0, 0]);
    raw.extend(COOKIE);
    raw.extend(transaction);
    let push = |raw: &mut Vec<u8>, kind: u16, value: &[u8]| {
        raw.extend(kind.to_be_bytes());
        raw.extend((value.len() as u16).to_be_bytes());
        raw.extend(value);
        raw.resize(raw.len().next_multiple_of(4), 0);
    };
    let set_len = |raw: &mut Vec<u8>, extra: usize| {
        let len = (raw.len() - 20 + extra) as u16;
        raw[2..4].copy_from_slice(&len.to_be_bytes());
    };
    for (kind, value) in attributes {
        push(&mut raw, *kind, value);
    }
    set_len(&mut raw, 24);
    let mac = hmac_sha1(password, &raw);
    push(&mut raw, INTEGRITY, &mac);
    set_len(&mut raw, 8);
    let crc = fingerprint(&raw);
    push(&mut raw, FINGERPRINT, &crc.to_be_bytes());
    raw
}

fn xor_mapped(value: &[u8]) -> std::net::SocketAddr {
    assert_eq!(value[1], 1, "IPv4");
    let port = u16::from_be_bytes([value[2] ^ COOKIE[0], value[3] ^ COOKIE[1]]);
    let ip: [u8; 4] = std::array::from_fn(|i| value[4 + i] ^ COOKIE[i]);
    (ip, port).into()
}

fn sdp_value<'a>(sdp: &'a str, name: &str) -> &'a str {
    sdp.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_default().trim()
}

/// What the client sent to the server of one session.
#[derive(Default)]
pub(super) struct Seen {
    pub offers: Mutex<Vec<String>>,
    /// The client's checks, integrity and fingerprint verified.
    pub checks: Mutex<Vec<Packet>>,
    /// The client's answers to our checks, verified, with the address they
    /// say our check came from.
    pub replies: Mutex<Vec<std::net::SocketAddr>>,
}

/// Has the fake server answer each offer with a UDP socket of its own.
/// It checks the client every 100 ms, and answers the client's checks when
/// `answers` is set.
/// From the offer `sessions` on, the webrtc-rs peer answers instead.
pub(super) fn serve(state: &ServerState, answers: bool, sessions: usize) -> Arc<Seen> {
    let seen = Arc::new(Seen::default());
    let shared = seen.clone();
    *state.answer_with.lock() = Some(Arc::new(move |offer: &str| {
        let mut offers = shared.offers.lock();
        offers.push(offer.to_owned());
        if offers.len() > sessions {
            return None;
        }
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let (ufrag, pwd) = (sdp_value(offer, "a=ice-ufrag:"), sdp_value(offer, "a=ice-pwd:"));
        let client = (ufrag.to_owned(), pwd.to_owned());
        let seen = Arc::downgrade(&shared);
        std::thread::spawn(move || ice_agent(&socket, &client, &seen, answers));
        let hash = vec!["AB"; 32].join(":");
        let common = format!(
            "c=IN IP4 127.0.0.1\r\na=ice-ufrag:{SERVER_UFRAG}\r\na=ice-pwd:{SERVER_PWD}\r\n\
             a=fingerprint:sha-256 {hash}\r\na=setup:active\r\n"
        );
        let candidate = format!("a=candidate:1 1 udp 2015363327 127.0.0.1 {port} typ host\r\na=end-of-candidates\r\n");
        Some(format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\n\
             m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n{common}a=mid:0\r\na=sendrecv\r\na=rtcp-mux\r\n\
             a=rtpmap:111 opus/48000/2\r\n{candidate}\
             m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n{common}a=mid:1\r\na=sctp-port:5000\r\n{candidate}"
        ))
    }));
    seen
}

fn ice_agent(socket: &UdpSocket, (ufrag, pwd): &(String, String), seen: &std::sync::Weak<Seen>, answers: bool) {
    socket.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut buf = [0u8; 2048];
    let mut client = None;
    let transaction = *b"server-check";
    let mut last_check = std::time::Instant::now();
    while let Some(seen) = seen.upgrade() {
        if let Some(to) = client
            && last_check.elapsed() >= Duration::from_millis(100)
        {
            last_check = std::time::Instant::now();
            let check = [
                (USERNAME, format!("{ufrag}:{SERVER_UFRAG}").into_bytes()),
                (PRIORITY, 1_853_693_695u32.to_be_bytes().to_vec()),
                (CONTROLLED, vec![7; 8]),
            ];
            let _ = socket.send_to(&write(1, transaction, &check, pwd), to);
        }
        let Ok((len, from)) = socket.recv_from(&mut buf) else { continue };
        let Some(packet) = Packet::read(&buf[..len]) else { continue };
        match packet.kind {
            0x0001 => {
                packet.check(SERVER_PWD);
                assert_eq!(packet.username(), format!("{SERVER_UFRAG}:{ufrag}"));
                client = Some(from);
                if answers {
                    let std::net::IpAddr::V4(ip) = from.ip() else { panic!("IPv4") };
                    let mut mapped = vec![0, 1];
                    mapped.extend(from.port().to_be_bytes().iter().zip(COOKIE).map(|(a, b)| a ^ b));
                    mapped.extend(ip.octets().iter().zip(COOKIE).map(|(a, b)| a ^ b));
                    let reply = write(0x0101, packet.transaction, &[(XOR_MAPPED, mapped)], SERVER_PWD);
                    let _ = socket.send_to(&reply, from);
                }
                seen.checks.lock().push(packet);
            }
            0x0101 => {
                assert_eq!(packet.transaction, transaction);
                // signed with the client's own password (RFC 8445 §7.3)
                packet.check(pwd);
                let mapped = xor_mapped(packet.get(XOR_MAPPED).expect("XOR-MAPPED-ADDRESS"));
                assert_eq!(mapped, socket.local_addr().unwrap());
                seen.replies.lock().push(mapped);
            }
            other => panic!("unexpected STUN message {other:#06x}"),
        }
    }
}

fn connect(url: String, test: Option<TestRole>) -> VoiceSession {
    let (sink, _tap) = PcmSink::loopback(48_000);
    let params = VoiceConnectParams {
        signaling_cap_url: Some(url.clone()),
        provision_cap_url: url,
        agent_id: Uuid::from_u128(0x42),
        voice_server_type: "webrtc".into(),
        channel: ChannelKind::Local { parcel_local_id: None },
        grid: "agni".into(),
        stun_servers: Some(vec![]),
        test,
    };
    let http = VoiceHttp::of_one_session(reqwest::Client::builder().no_proxy().build().unwrap());
    VoiceSession::connect(http, params, sink)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

const USE_CANDIDATE: u16 = 0x0025;
/// GOOG-NETWORK-INFO.
const NETWORK_INFO: u16 = 0xc057;

/// The checks we send and the answers we give to the server's checks, byte
/// by byte (issue #3364): in an ordinary session, then with each variant of
/// the connection test.
pub(super) fn check_stun_packets() {
    let runtime = runtime();
    for variant in std::iter::once(None).chain(Variant::ROUND.map(Some)) {
        let state = Arc::new(ServerState::default());
        let seen = serve(&state, true, usize::MAX);
        let url = start_fake_server(runtime.handle().clone(), state.clone(), Uuid::nil());
        let session = connect(url, variant.map(TestRole::Follower));
        wait_for("checks and replies", Duration::from_secs(10), || {
            !seen.checks.lock().is_empty() && seen.replies.lock().len() >= 2
        });
        let offer = seen.offers.lock()[0].clone();
        // the first check can leave before the answer's password is known
        let check = seen.checks.lock().last().unwrap().clone();
        assert!(check.get(CONTROLLING).is_some());
        if std::env::var_os("AURORA_VOICE_PRINT_OFFER").is_some() && variant.is_none() {
            eprintln!("{offer}\n{check:x?}");
        }
        let changes = variant.map(Variant::changes).unwrap_or_default();
        let priority = u32::from_be_bytes(check.get(PRIORITY).unwrap().try_into().unwrap());
        assert_eq!(priority >> 24, if changes.peer_priority { 110 } else { 126 }, "{variant:?}");
        assert_eq!(check.get(NETWORK_INFO).is_some(), changes.network_info, "{variant:?}");
        if changes.nominate_early {
            assert!(check.get(USE_CANDIDATE).is_some(), "{variant:?}");
        }
        assert_eq!(offer.contains("a=candidate:"), !changes.trickle, "{variant:?}");
        assert_eq!(offer.contains("a=ice-options:trickle"), changes.trickle, "{variant:?}");
        let lengths = (sdp_value(&offer, "a=ice-ufrag:").len(), sdp_value(&offer, "a=ice-pwd:").len());
        assert_eq!(lengths, if changes.short_credentials { (4, 24) } else { (16, 32) }, "{variant:?}");
        if changes.trickle {
            wait_for("late candidates, then their end", Duration::from_secs(10), || {
                state.ice.lock().len() >= 2
            });
            let ice = state.ice.lock();
            assert!(ice[0].has("candidates") && ice[ice.len() - 1].get("candidate").has("completed"));
        }
        drop(session);
        wait_for("logout", Duration::from_secs(10), || !state.logouts.lock().is_empty());
    }
}

/// Each variant, tried alone, joins the channel of an ordinary peer.
pub(super) fn check_each_variant() {
    let runtime = runtime();
    for variant in Variant::ROUND {
        let state = Arc::new(ServerState::default());
        let url = start_fake_server(runtime.handle().clone(), state.clone(), Uuid::from_u128(0x43));
        let folder = Folder::new();
        let test = TestMode::new(folder.0.clone(), "test".into(), Some(variant));
        let session = connect(url, Some(TestRole::Main(test.clone())));
        wait_for(variant.id(), Duration::from_secs(20), || test.connected() == Some(variant));
        assert_eq!(session.status(), crate::VoiceStatus::Connected);
        assert!(folder.report().contains("RESULT: CONNECTED"));
        #[cfg(target_os = "linux")]
        {
            let plain = variant.changes().plain_socket;
            let options = if plain {
                "path MTU discovery system default"
            } else {
                "path MTU discovery probe"
            };
            assert!(folder.report().contains(options), "{}", folder.report());
        }
        drop(session);
        wait_for("logout", Duration::from_secs(10), || !state.logouts.lock().is_empty());
        for pc in state.peers.lock().drain(..).collect::<Vec<_>>() {
            let _ = runtime.block_on(pc.close());
        }
    }
}

/// A voice server that never answers, as in issue #3364, for the first two
/// attempts: the third connects and is kept.
pub(super) fn check_round() {
    let runtime = runtime();
    let state = Arc::new(ServerState::default());
    let seen = serve(&state, false, 2);
    let url = start_fake_server(runtime.handle().clone(), state.clone(), Uuid::from_u128(0x43));
    let folder = Folder::new();
    let test = TestMode::with_timing(folder.0.clone(), "test".into(), None, FAST);
    let session = connect(url.clone(), Some(TestRole::Main(test.clone())));
    wait_for("the third variant", Duration::from_secs(30), || test.connected().is_some());
    let snapshot = test.snapshot();
    assert_eq!(snapshot.phase, Phase::Connected(Variant::ROUND[2]));
    assert_eq!(
        snapshot.results,
        [
            (Variant::ROUND[0], AttemptResult::NoAnswer),
            (Variant::ROUND[1], AttemptResult::NoAnswer),
            (Variant::ROUND[2], AttemptResult::Connected),
        ]
    );
    // each attempt had a session of its own, left before the next
    assert_eq!(state.logouts.lock().len(), 2);
    let offers = seen.offers.lock().clone();
    assert_eq!(offers.len(), 3);
    let ufrags: std::collections::HashSet<_> = offers.iter().map(|o| sdp_value(o, "a=ice-ufrag:")).collect();
    assert_eq!(ufrags.len(), 3);

    let report = folder.report();
    if std::env::var_os("AURORA_VOICE_PRINT_OFFER").is_some() {
        eprintln!("{report}");
    }
    // a few checks a second for each path, no flood
    let sent = report.split("Our checks: ").nth(1).and_then(|r| r.split(' ').next()).unwrap();
    assert!((3..=60).contains(&sent.parse::<u32>().unwrap()), "{report}");
    // the server's checks: one transaction sent again and again
    assert!(report.contains(" received, 1 different ones, "), "{report}");
    assert!(report.contains("0 answered, 0 refused"), "{report}");
    let mut secrets = vec![SERVER_PWD, "test-viewer-session", url.as_str(), "/cap/"];
    for offer in &offers {
        secrets.push(sdp_value(offer, "a=ice-ufrag:"));
        secrets.push(sdp_value(offer, "a=ice-pwd:"));
        // our own address and port, as the candidates have them
        if let Some(port) = offer
            .lines()
            .find(|l| l.starts_with("a=candidate:"))
            .and_then(|l| l.split(' ').nth(5))
        {
            secrets.push(port);
        }
    }
    for secret in secrets {
        assert!(!secret.is_empty() && !report.contains(secret), "{secret} in\n{report}");
    }
    drop(session);
    wait_for("logout", Duration::from_secs(10), || state.logouts.lock().len() == 3);
    for pc in state.peers.lock().drain(..).collect::<Vec<_>>() {
        let _ = runtime.block_on(pc.close());
    }
}
