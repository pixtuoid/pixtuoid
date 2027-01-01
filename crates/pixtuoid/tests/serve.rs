//! A real `pixtuoid serve` from the outside: a device pairing through `pair`'s
//! link over TLS pinned to it, the office rebuilt from its lines, what leaves the
//! machine, and the server beside other instances on one hook plane.

#![cfg(feature = "serve")]

use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use pixtuoid_core::harness::host::SandboxEnv;
use pixtuoid_core::harness::tap::Endpoint;
use pixtuoid_core::remote::{
    Answer, Ask, Hello, Outcome, PairLink, RemoteOffice, Reply, SourceState,
};
use pixtuoid_core::state::MAX_FLOORS;
use ring::digest::{SHA256, digest};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader};
use tokio::net::{TcpSocket, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::ring::default_provider;
use tokio_rustls::rustls::crypto::{CryptoProvider, verify_tls13_signature};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::server::ParsedCertificate;
use tokio_rustls::rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme, version::TLS13,
};

/// What every link `pair` prints begins with.
const PAIR_LINK: &str = "https://pixtuoid.dev/pair/";
/// What `pair` says under a link by address.
const MAY_NOT_REACH: &str = "If a device can't reach this address";

const PATIENCE: Duration = Duration::from_secs(30);

/// What the devices here call themselves.
const DEVICE: &str = "iPhone";

/// What a device checks in place of a CA.
#[derive(Debug)]
struct PinnedTo {
    spki: String,
    provider: CryptoProvider,
}

impl ServerCertVerifier for PinnedTo {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let cert = ParsedCertificate::try_from(end_entity)?;
        let spki = cert.subject_public_key_info();
        let pin: String = digest(&SHA256, spki.as_ref())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        if pin == self.spki {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General(format!(
                "pinned {}, got {pin}",
                self.spki
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        let algorithms = &self.provider.signature_verification_algorithms;
        algorithms.supported_schemes()
    }
}

/// A device's end of one connection, keeping every byte it received.
struct Device {
    stream: AsyncBufReader<TlsStream<TcpStream>>,
    office: RemoteOffice,
    received: String,
}

impl Device {
    async fn connect(link: &PairLink) -> Self {
        Self::connect_from(link, Ipv4Addr::LOCALHOST).await
    }

    /// From `local`, the address the server knows this device by.
    async fn connect_from(link: &PairLink, local: Ipv4Addr) -> Self {
        let tls = handshake(link, local).await;
        let tls = tls.expect("the handshake passes the link's pin");
        Self {
            stream: AsyncBufReader::new(tls),
            office: RemoteOffice::new([4; MAX_FLOORS]),
            received: String::new(),
        }
    }

    /// Leave, and read on to the server's end, which comes only past this
    /// connection's verdict: its address's turn is given back by then.
    async fn leave(mut self) {
        let tls = self.stream.get_mut();
        tls.shutdown().await.expect("a close_notify");
        let mut rest = Vec::new();
        let ended = self.stream.read_to_end(&mut rest);
        let _ = tokio::time::timeout(PATIENCE, ended)
            .await
            .expect("the server ends its side");
    }

    async fn say(&mut self, line: &str) {
        let stream = self.stream.get_mut();
        stream.write_all(line.as_bytes()).await.expect("sent");
        stream.flush().await.expect("sent");
    }

    async fn hello(&mut self, hello: &Hello) -> Reply {
        self.say(&hello.line().expect("it encodes")).await;
        Reply::from_line(self.line().await.as_bytes()).expect("a reply")
    }

    /// Ask, and read past the office lines to the answer.
    async fn ask(&mut self, ask: &Ask) -> Answer {
        self.say(&(serde_json::to_string(ask).expect("it encodes") + "\n"))
            .await;
        let wait = async {
            loop {
                let line = self.line().await;
                assert!(!line.is_empty(), "the stream ended, awaiting an answer");
                if let Some(answer) = Answer::from_line(line.as_bytes()) {
                    return answer;
                }
            }
        };
        tokio::time::timeout(PATIENCE, wait)
            .await
            .expect("an answer in time")
    }

    async fn line(&mut self) -> String {
        let mut line = String::new();
        self.stream.read_line(&mut line).await.expect("it reads");
        self.received.push_str(&line);
        line
    }

    /// Read lines until `repo` is at a desk.
    async fn sees(&mut self, repo: &str) {
        let wait = async {
            loop {
                let line = self.line().await;
                assert!(!line.is_empty(), "the stream ended, awaiting {repo}");
                self.office
                    .apply(line.as_bytes(), SystemTime::now())
                    .expect("a line");
                let cwds = self.office.scene().agents.values();
                if cwds.map(|a| &a.cwd).any(|cwd| cwd.ends_with(repo)) {
                    return;
                }
            }
        };
        tokio::time::timeout(PATIENCE, wait)
            .await
            .unwrap_or_else(|_| panic!("{repo} never reached the device"));
    }
}

/// A handshake from `local` pinned to `link`, which the server answers only for
/// a peer it admitted: a refused one's TCP is closed before any TLS.
async fn handshake(link: &PairLink, local: Ipv4Addr) -> std::io::Result<TlsStream<TcpStream>> {
    let provider = Arc::new(default_provider());
    let verifier = PinnedTo {
        spki: link.spki.clone(),
        provider: default_provider(),
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .expect("TLS 1.3 is on offer")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let socket = TcpSocket::new_v4().expect("a socket");
    socket.bind((local, 0).into()).expect("a local address");
    let tcp = socket
        .connect((Ipv4Addr::LOCALHOST, link.port).into())
        .await
        .expect("the server listens");
    let name = ServerName::try_from("pixtuoid.local").expect("a name");
    let connector = TlsConnector::from(Arc::new(config));
    connector.connect(name, tcp).await
}

/// A HOME of its own, where kimi is connected, and one hook endpoint.
struct World {
    home: tempfile::TempDir,
    env: SandboxEnv,
    endpoint: Endpoint,
}

impl World {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let endpoint = Endpoint::in_dir(home.path(), "hook");
        let mut env = SandboxEnv::new(home.path(), [], None).expect("a sandbox");
        // Where `just coverage` collects a child's profile.
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            env.set("LLVM_PROFILE_FILE", profile);
        }
        let world = Self {
            home,
            env,
            endpoint,
        };
        // The hook path it installs is one nothing here runs.
        let connect = world
            .pixtuoid()
            .args(["connect", "kimi"])
            .env("PIXTUOID_HOOK", env!("CARGO_BIN_EXE_pixtuoid"))
            .output()
            .expect("it runs");
        assert!(connect.status.success(), "{connect:?}");
        world
    }

    fn pixtuoid(&self) -> Command {
        self.env.command(env!("CARGO_BIN_EXE_pixtuoid"))
    }

    fn run(&self, args: &[&str]) -> Output {
        self.pixtuoid().args(args).output().expect("it runs")
    }

    /// Start a long-lived instance, capturing its stdout line by line.
    fn spawn(&self, args: &[&str]) -> Instance {
        let socket = self.endpoint.path().to_str().expect("a UTF-8 path");
        let mut child = self
            .pixtuoid()
            .args(args)
            .args(["--socket", socket])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("it starts");
        let stdout = child.stdout.take().expect("piped");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().expect("not poisoned").push(line);
            }
        });
        Instance { child, lines }
    }

    fn serve(&self) -> (Instance, u16) {
        let server = self.spawn(&["serve", "--port", "0"]);
        let line = server.line_with("listening on");
        let port = line
            .split(';')
            .next()
            .and_then(|addr| addr.rsplit([':', ' ']).next())
            .and_then(|port| port.parse().ok())
            .unwrap_or_else(|| panic!("no port in {line:?}"));
        (server, port)
    }

    fn headless(&self) -> Instance {
        self.spawn(&["run", "--headless"])
    }

    fn pair(&self, port: u16) -> PairLink {
        let args = ["pair", "--host", "127.0.0.1", "--port", &port.to_string()];
        let out = self.run(&args);
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8(out.stdout).expect("UTF-8");
        let consent = "can connect or disconnect agent CLIs here";
        assert!(
            said.contains(consent),
            "pairing says what it allows: {said}"
        );
        assert!(
            said.contains(MAY_NOT_REACH),
            "pairing by address says what to do where it isn't reached: {said}"
        );
        let link: PairLink = said
            .lines()
            .find(|line| line.starts_with(PAIR_LINK))
            .expect("pair prints the link")
            .parse()
            .expect("a link");
        assert!(link.expires > SystemTime::now(), "{link:?}");
        link
    }

    /// Keep starting sessions until `sees` says one landed: an instance taking
    /// the plane over is out of reach for a moment, which a shim shrugs off.
    async fn start_session<F: Future<Output = ()>>(&self, repo: &str, sees: F) {
        let line = format!(
            concat!(
                r#"{{"session_id":"s-{}","hook_event_name":"SessionStart","#,
                r#""cwd":"/canary-parent/{}","client_type":"","#,
                r#""_pixtuoid_source":"kimi"}}"#,
                "\n"
            ),
            repo, repo
        );
        let mut sees = std::pin::pin!(sees);
        let deadline = Instant::now() + PATIENCE;
        loop {
            let _ = self.endpoint.send(line.as_bytes()).await;
            let tick = tokio::time::timeout(Duration::from_millis(500), sees.as_mut());
            if tick.await.is_ok() {
                return;
            }
            assert!(Instant::now() < deadline, "{repo} never landed");
        }
    }
}

struct Instance {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Instance {
    fn line_with(&self, needle: &str) -> String {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let lines = self.lines.lock().expect("not poisoned");
            if let Some(line) = lines.iter().find(|l| l.contains(needle)) {
                return line.clone();
            }
            drop(lines);
            assert!(Instant::now() < deadline, "no line with {needle:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn said(&self, needle: &str) -> bool {
        let lines = self.lines.lock().expect("not poisoned");
        lines.iter().any(|l| l.contains(needle))
    }

    async fn says(&self, needle: &str) {
        while !self.said(needle) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_pairs_and_reads_an_office_that_names_only_the_repo() {
    let world = World::new();
    let (_server, port) = world.serve();
    let link = world.pair(port);

    let mut device = Device::connect(&link).await;
    let Reply::Paired { token } = device.hello(&Hello::pair(&link.code, DEVICE)).await else {
        panic!("a fresh code pairs");
    };
    world
        .start_session("canary-repo", device.sees("canary-repo"))
        .await;
    assert!(device.received.contains("canary-repo"));
    let os = serde_json::to_string(&pixtuoid_core::remote::Os::here()).expect("an OS");
    assert!(
        device.received.contains(&format!("\"os\":{os}")),
        "a line names the machine: {}",
        device.received
    );
    for private in ["canary-parent", "s-canary-repo", "client_type"] {
        assert!(
            !device.received.contains(private),
            "{private} left the machine: {}",
            device.received
        );
    }

    let spent = Hello::pair(&link.code, DEVICE);
    assert_eq!(
        Device::connect(&link).await.hello(&spent).await,
        Reply::Refused
    );

    let resume = Hello::Resume { token };
    let mut again = Device::connect(&link).await;
    assert_eq!(again.hello(&resume).await, Reply::Resumed);
    again.sees("canary-repo").await;

    let mut ended = String::new();
    let stale = device.stream.read_to_string(&mut ended);
    tokio::time::timeout(PATIENCE, stale)
        .await
        .expect("a device's new connection ends its old one")
        .expect("with a clean close");

    let reset = world.run(&["pair", "--reset"]);
    assert!(reset.status.success(), "{reset:?}");
    assert_eq!(
        Device::connect(&link).await.hello(&resume).await,
        Reply::Refused,
        "a running server reads a reset made beside it"
    );
}

/// The owner lists the paired devices by name and forgets one by the id the
/// list gives it, beside a running server; a second forget of that id says so.
#[tokio::test(flavor = "multi_thread")]
async fn pair_lists_the_paired_devices_and_forgets_one_by_its_listed_id() {
    let world = World::new();
    let (_server, port) = world.serve();
    let paired = async |name: &str| {
        let link = world.pair(port);
        let hello = Hello::pair(&link.code, name);
        let Reply::Paired { token } = Device::connect(&link).await.hello(&hello).await else {
            panic!("a fresh code pairs {name}");
        };
        (link, Hello::Resume { token })
    };
    let said = |out: Output| {
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).expect("UTF-8")
    };
    let none = said(world.run(&["pair", "--list"]));
    assert_eq!(none.trim_end(), "no device is paired");
    let (link, phone) = paired("iPhone").await;
    let (_, tablet) = paired("iPad").await;

    let listed = said(world.run(&["pair", "--list"]));
    let rows: Vec<_> = listed.lines().collect();
    let [phone_row, tablet_row] = rows[..] else {
        panic!("one row a device: {listed}");
    };
    let named = phone_row.ends_with("iPhone") && tablet_row.ends_with("iPad");
    assert!(named, "{listed}");
    let id = (phone_row.split_whitespace().next()).expect("a row leads with its id");

    let forgot = said(world.run(&["pair", "--forget", id]));
    assert!(forgot.contains("iPhone") && forgot.contains(id), "{forgot}");
    let forgotten = Device::connect(&link).await.hello(&phone).await;
    assert_eq!(forgotten, Reply::Refused);
    let kept = Device::connect(&link).await.hello(&tablet).await;
    assert_eq!(kept, Reply::Resumed);
    let listed = said(world.run(&["pair", "--list"]));
    assert_eq!(listed.lines().count(), 1, "{listed}");

    let again = world.run(&["pair", "--forget", id]);
    let refused = String::from_utf8_lossy(&again.stderr);
    assert!(!again.status.success(), "{again:?}");
    assert!(refused.contains("no paired device has the id"), "{refused}");
}

/// The device connects a flag-only CLI, which the live gate and the config both
/// then hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_connects_a_cli_over_pinned_tls() {
    let world = World::new();
    // Copilot counts as detected by the dir pixtuoid watches.
    let home = std::path::Path::new(world.env.var_os("HOME").expect("a sandboxed home"));
    std::fs::create_dir_all(home.join(".copilot/session-state")).expect("its dir");
    let (_server, port) = world.serve();
    let link = world.pair(port);
    let mut device = Device::connect(&link).await;
    let reply = device.hello(&Hello::pair(&link.code, DEVICE)).await;
    assert!(matches!(reply, Reply::Paired { .. }), "{reply:?}");

    let connect = Ask::Change {
        source: "copilot".into(),
        on: true,
    };
    let Answer::Changed(changed) = device.ask(&connect).await else {
        panic!("a server knows this ask");
    };
    assert_eq!(changed.outcome(), Outcome::Connected);
    assert_eq!(
        changed.line("Copilot CLI"),
        "\u{2713} Copilot CLI connected"
    );

    let Answer::Sources { rows } = device.ask(&Ask::Sources).await else {
        panic!("a server knows this ask");
    };
    let copilot = rows.iter().find(|row| row.id() == "copilot");
    assert_eq!(copilot.map(|row| row.state()), Some(SourceState::Connected));
    let listed = world.run(&["sources", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    let copilot = listed
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == "copilot"));
    assert_eq!(copilot.map(|row| &row["connected"]), Some(&true.into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_lists_the_agent_clis_with_no_path_and_keeps_its_stream() {
    let world = World::new();
    let (_server, port) = world.serve();
    let link = world.pair(port);
    let mut device = Device::connect(&link).await;
    let reply = device.hello(&Hello::pair(&link.code, DEVICE)).await;
    assert!(matches!(reply, Reply::Paired { .. }), "{reply:?}");

    let Answer::Sources { rows } = device.ask(&Ask::Sources).await else {
        panic!("a server knows this ask");
    };
    let kimi = rows.iter().find(|row| row.id() == "kimi");
    let kimi = kimi.expect("every registered source has a row");
    assert_eq!(kimi.display_name(), "Kimi Code CLI");
    assert_eq!(kimi.state(), SourceState::Connected);

    world.start_session("canary", device.sees("canary")).await;
    let home = world.home.path().to_str().expect("a UTF-8 path");
    assert!(!device.received.contains(home), "{}", device.received);
}

/// No TUI is needed: the server owns the plane alone, and either instance can
/// leave without the other losing it.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_shares_the_hook_plane_in_either_order_and_survives_either_exit() {
    let world = World::new();
    let (server, port) = world.serve();
    let link = world.pair(port);
    let mut device = Device::connect(&link).await;
    let Reply::Paired { token } = device.hello(&Hello::pair(&link.code, DEVICE)).await else {
        panic!("a fresh code pairs");
    };
    world.start_session("alone", device.sees("alone")).await;

    let late_tui = world.headless();
    world.start_session("beside", late_tui.says("beside")).await;
    device.sees("beside").await;

    drop(server);
    world
        .start_session("took-over", late_tui.says("took-over"))
        .await;

    let (_server, port) = world.serve();
    let link = PairLink { port, ..link };
    let mut device = Device::connect(&link).await;
    let resume = Hello::Resume { token };
    assert_eq!(device.hello(&resume).await, Reply::Resumed);
    world
        .start_session("subscribed", device.sees("subscribed"))
        .await;

    drop(late_tui);
    world
        .start_session("owner-again", device.sees("owner-again"))
        .await;
}

/// An address's second connection while its first says no hello is closed
/// unanswered, and its turn comes back when the first leaves.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_says_one_hello_at_a_time() {
    let world = World::new();
    let (_server, port) = world.serve();
    let link = world.pair(port);

    let silent = Device::connect(&link).await;
    let refused = handshake(&link, Ipv4Addr::LOCALHOST).await;
    assert!(
        refused.is_err(),
        "a second unanswered hello got a slot: {refused:?}"
    );

    silent.leave().await;
    let hello = Hello::pair(&link.code, DEVICE);
    let reply = Device::connect(&link).await.hello(&hello).await;
    assert!(matches!(reply, Reply::Paired { .. }), "{reply:?}");
}

/// Each peer takes its own address's turn, so another address pairs beside a
/// silent one. Linux makes all of loopback's /8 local
/// (<https://github.com/torvalds/linux/blob/v7.3/net/ipv4/fib_frontend.c#L1181-L1187>).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn another_address_pairs_beside_a_silent_one() {
    let world = World::new();
    let (_server, port) = world.serve();
    let link = world.pair(port);

    let _silent = Device::connect(&link).await;
    let hello = Hello::pair(&link.code, DEVICE);
    let device = Device::connect_from(&link, Ipv4Addr::new(127, 0, 0, 2));
    let reply = device.await.hello(&hello).await;
    assert!(matches!(reply, Reply::Paired { .. }), "{reply:?}");
    // Still held, so the pairing came beside it, not past its hello deadline.
    let again = handshake(&link, Ipv4Addr::LOCALHOST).await;
    assert!(
        again.is_err(),
        "the silent address's turn was free: {again:?}"
    );
}

#[test]
fn a_second_server_on_a_port_says_so_and_leaves() {
    let world = World::new();
    let (_first, port) = world.serve();
    let socket = world.endpoint.path().to_str().expect("a UTF-8 path");
    let second = world.run(&["serve", "--port", &port.to_string(), "--socket", socket]);
    assert!(!second.status.success());
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("already running"), "{stderr}");
}

/// Whatever this machine's network, the greeting never says 0.0.0.0 and agrees
/// with `pair`'s default: its host, or the port alone when `pair` finds none. It
/// reads the real network because only running `serve` and `pair` shows they share `local_host`.
#[test]
fn the_greeting_names_the_host_pair_defaults_to() {
    let world = World::new();
    let (server, port) = world.serve();
    let greeting = server.line_with("listening on");
    assert!(!greeting.contains("0.0.0.0"), "{greeting}");
    let pair = format!("`pixtuoid pair --port {port}`");
    assert!(greeting.contains(&pair), "{greeting}");
    let paired = world.run(&["pair", "--port", &port.to_string()]);
    let greeted = if paired.status.success() {
        let said = String::from_utf8_lossy(&paired.stdout);
        let link: PairLink = said
            .lines()
            .find(|line| line.starts_with(PAIR_LINK))
            .expect("pair prints the link")
            .parse()
            .expect("a link");
        format!("listening on {}:{port};", link.host)
    } else {
        format!("listening on port {port};")
    };
    assert!(greeting.starts_with(&greeted), "{greeting} / {paired:?}");
}

/// A name was the owner's own choice.
#[test]
fn a_link_by_name_says_nothing_of_reaching_it() {
    let world = World::new();
    let out = world.run(&["pair", "--host", "studio.local"]);
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8(out.stdout).expect("UTF-8");
    assert!(said.contains(PAIR_LINK), "premise: it paired: {said}");
    assert!(!said.contains(MAY_NOT_REACH), "{said}");
}

/// The App pairs from the QR, and the owner reads how long its code lasts.
#[test]
fn pair_prints_a_qr_of_its_link_and_the_minutes_it_lasts() {
    let world = World::new();
    let out = world.run(&["pair", "--host", "studio.local"]);
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8(out.stdout).expect("UTF-8");
    let link = said
        .lines()
        .find(|line| line.starts_with(PAIR_LINK))
        .expect("pair prints the link");
    assert_eq!(scanned(&said).as_deref(), Some(link), "{said}");

    let minutes: u64 = said
        .split("Scan within ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|minutes| minutes.parse().ok())
        .unwrap_or_else(|| panic!("no minute count in {said}"));
    let link: PairLink = link.parse().expect("a link");
    let said_left = Duration::from_secs(minutes * 60);
    let left = link.expires.duration_since(SystemTime::now());
    let left = left.expect("an unexpired code");
    let lasts = format!("{left:?} left, said {minutes} minutes");
    assert!(left <= said_left && said_left - left < PATIENCE, "{lasts}");
}

/// What a camera reads off the QR in `said`: each glyph's filled half in the
/// light foreground its color codes set, the rest on their dark background.
fn scanned(said: &str) -> Option<String> {
    let rows: Vec<Vec<char>> = said
        .lines()
        .filter(|line| line.contains('\u{1b}'))
        .map(|line| {
            let mut cells = Vec::new();
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                if c == '\u{1b}' {
                    chars.by_ref().find(|&c| c == 'm');
                } else {
                    cells.push(c);
                }
            }
            cells
        })
        .collect();
    let width = rows.first()?.len();
    let height = rows.len() * 2;
    let light = |x: usize, y: usize| match rows[y / 2].get(x) {
        Some('\u{2588}') => true,
        Some('\u{2580}') => y.is_multiple_of(2),
        Some('\u{2584}') => !y.is_multiple_of(2),
        _ => false,
    };
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
        if light(x, y) { u8::MAX } else { 0 }
    });
    let grids = image.detect_grids();
    let (_, content) = grids.first()?.decode().ok()?;
    Some(content)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_cant_go_in_a_link_leaves_the_printed_code_good() {
    let world = World::new();
    let (_server, port) = world.serve();
    let link = world.pair(port);

    let refused = world.run(&["pair", "--host", "evil.example/path"]);
    assert!(!refused.status.success());

    let reply = Device::connect(&link)
        .await
        .hello(&Hello::pair(&link.code, DEVICE))
        .await;
    assert!(matches!(reply, Reply::Paired { .. }), "{reply:?}");
}
