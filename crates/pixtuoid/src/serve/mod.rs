//! `pixtuoid serve`, the one listener on a network, and `pixtuoid pair`, which
//! lets a device in. A server is the headless pipeline, hook owner or subscriber
//! like any instance, with its scene leaving as [`pixtuoid_core::remote`] lines
//! instead of being painted.

mod announce;
mod device;
mod store;

use std::collections::HashSet;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use pixtuoid_core::remote::{Machine, Os, PairLink, is_host};
use pixtuoid_core::source::claude_code::ClaudeCodeSource;
use pixtuoid_core::state::MAX_FLOORS;
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use rcgen::{CertificateParams, KeyPair};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::ring::default_provider;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;
use tokio_rustls::rustls::{ServerConfig, version::TLS13};

use crate::runtime::pipeline::{Pipeline, SceneSink, spawn_pipeline};
use crate::runtime::{
    ConnectedSources, FALLBACK_DESKS, QuitArms, QuitSignal, RunConfig, format_source_death,
    unseen_deaths,
};
use device::Devices;
use store::{CODE_LIFETIME, Store, spki_pin};

/// In a range [IANA leaves unassigned](https://www.iana.org/assignments/service-names-port-numbers/service-names-port-numbers.csv),
/// and fixed so that a pairing outlives a restart.
pub(crate) const DEFAULT_PORT: u16 = 47_820;

/// Connections at once, a stranger's handshake included.
const MAX_CONNS: usize = 8;

/// Who gets a connection: [`MAX_CONNS`] at once, and from each address one at a
/// time until its hello is answered, so one host's silent connections can't hold
/// every slot (<https://man.openbsd.org/OpenBSD-8.0/sshd_config#PerSourceMaxStartups>). Before
/// TLS a peer is only its address, an IPv4 one while [`lan_peer`] admits no other: a
/// v6 key must choose how many of an address's bits it covers
/// (<https://man.openbsd.org/OpenBSD-8.0/sshd_config#PerSourceNetBlockSize>).
struct Admission {
    slots: Arc<Semaphore>,
    unanswered: Arc<Mutex<HashSet<Ipv4Addr>>>,
}

/// Why [`Admission::admit`] turned a peer away.
#[derive(Debug)]
enum NotAdmitted {
    /// Its address already holds an [`Unanswered`].
    Unanswered,
    /// Every slot is held.
    Full,
}

impl Admission {
    fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_CONNS)),
            unanswered: Arc::default(),
        }
    }

    fn admit(&self, peer: Ipv4Addr) -> Result<Admitted, NotAdmitted> {
        let mut unanswered = self.unanswered.lock().unwrap_or_else(|e| e.into_inner());
        if unanswered.contains(&peer) {
            return Err(NotAdmitted::Unanswered);
        }
        let slot = Arc::clone(&self.slots)
            .try_acquire_owned()
            .map_err(|_| NotAdmitted::Full)?;
        unanswered.insert(peer);
        Ok(Admitted {
            slot,
            hello: Unanswered {
                peer,
                set: Arc::clone(&self.unanswered),
            },
        })
    }
}

/// A connection's place: its slot for as long as it lasts, and its address's
/// turn to say hello until `hello` drops.
struct Admitted {
    slot: OwnedSemaphorePermit,
    hello: Unanswered,
}

/// An address's one unanswered hello, given back on drop.
struct Unanswered {
    peer: Ipv4Addr,
    set: Arc<Mutex<HashSet<Ipv4Addr>>>,
}

impl Drop for Unanswered {
    fn drop(&mut self) {
        let mut set = self.set.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.peer);
    }
}

/// The pause after a failed `accept`, whose usual cause (out of descriptors)
/// would otherwise spin.
const ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// Serve until a quit signal, which the caller re-raises.
///
/// # Errors
///
/// If the port is taken or the pairing state is unreadable.
pub(crate) fn run(cfg: RunConfig, port: u16) -> Result<QuitSignal> {
    let RunConfig {
        socket,
        config_path,
        connected,
        drift,
        ..
    } = cfg;
    // A device's write the quit abandons leaves whole files for the next connect to heal.
    crate::runtime::on_runtime(|rt| {
        rt.block_on(serve(socket, config_path, connected, drift, port))
    })?
}

async fn serve(
    socket: Option<PathBuf>,
    config_path: PathBuf,
    connected: std::collections::HashSet<String>,
    drift: crate::doctor::DriftSeen,
    port: u16,
) -> Result<QuitSignal> {
    let store = Store::in_state_dir()?;
    let key = store.key()?;
    let acceptor = tls_acceptor(&key)?;
    // Before the pipeline: a second server fails here, with the hook plane untouched.
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .with_context(|| {
            format!("could not listen on port {port}; is a server already running?")
        })?;
    let mut quit = pin!(QuitArms::arm().signalled());

    let capacities = [FALLBACK_DESKS; MAX_FLOORS];
    let (sink, scene) = SceneSink::latest(capacities);
    let connected = ConnectedSources::new(connected);
    let Pipeline { mut deaths_rx, .. } = spawn_pipeline(
        socket.unwrap_or_else(ClaudeCodeSource::default_socket_path),
        connected.clone(),
        capacities,
        sink,
    );

    let port = listener.local_addr()?.port();
    let mut out = crate::cli_stdout();
    writeln!(out, "{}", greeting(local_host(), port))?;

    let live = connected.clone();
    let rows = {
        let deaths_rx = deaths_rx.clone();
        Arc::new(move || {
            // Out of the watch first: reading files under its read lock holds the writer.
            let deaths = deaths_rx.borrow().clone();
            crate::sources::device_rows(&connected.snapshot(), &deaths, &drift)
        })
    };
    let change = Arc::new(move |who: &str, source: &str, on: bool| {
        crate::sources::device_change(&config_path, &live, who, source, on)
    });
    let machine = Machine::new(&machine_name(), Os::here());
    let _announcement = announce::announce(machine.name(), port, &spki_pin(&key));
    let devices = Devices::new(store, machine, scene, rows, change);
    let admission = Admission::new();
    let mut deaths_seen = 0;
    let mut accept_failing = false;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((tcp, peer)) => {
                    accept_failing = false;
                    let Some(ip) = lan_peer(peer.ip()) else {
                        tracing::debug!(peer = ?peer, "refused a peer outside the LAN");
                        continue;
                    };
                    let admitted = match admission.admit(ip) {
                        Ok(admitted) => admitted,
                        Err(reason) => {
                            tracing::debug!(peer = ?peer, reason = ?reason, "refused a peer");
                            continue;
                        }
                    };
                    let devices = devices.clone();
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        if let Err(error) = devices.serve(tcp, acceptor, admitted).await {
                            tracing::debug!(peer = ?peer, error = ?error, "connection ended");
                        }
                    });
                }
                Err(error) => {
                    if !std::mem::replace(&mut accept_failing, true) {
                        tracing::warn!(error = %error, "accept failing (retrying)");
                    }
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
            Ok(()) = deaths_rx.changed() => {
                let deaths = deaths_rx.borrow_and_update().clone();
                for death in unseen_deaths(&deaths, &mut deaths_seen) {
                    // A full log disk is no reason to end every device's stream.
                    let _ = writeln!(out, "{}", format_source_death(death));
                }
            }
            signal = &mut quit => return Ok(signal),
        }
    }
}

/// What `serve` says once it listens on every interface: the host `pair`
/// defaults to, else why there is none.
fn greeting(host: Result<String>, port: u16) -> String {
    match host {
        Ok(host) => {
            format!("listening on {host}:{port}; `pixtuoid pair --port {port}` lets a device in")
        }
        Err(why) => format!(
            "listening on port {port}; no address a device reaches ({why:#}), so `pixtuoid pair \
             --port {port}` needs --host"
        ),
    }
}

/// `ip`'s v4 address if it is in a local range: private, link-local or loopback.
/// Only a range can be judged before TLS, so this keeps out the internet and a
/// tailnet's [`100.64/10`](https://tailscale.com/kb/1015/100.x-addresses); within
/// the ranges, pairing is the gate. Bound to IPv4 only, so there is no v6 peer to
/// judge.
fn lan_peer(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(v4) => (on_a_local_network(v4) || v4.is_loopback()).then_some(v4),
        IpAddr::V6(_) => None,
    }
}

/// Whether `ip` is in a private or link-local range.
fn on_a_local_network(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

/// What this machine's owner named it, the name a device shows: the OS's own
/// (macOS's ComputerName, Linux's pretty hostname, Windows' DNS host name), else
/// the hostname, as <https://man7.org/linux/man-pages/man5/machine-info.5.html#OPTIONS>
/// has an application fall back.
fn machine_name() -> String {
    whoami::devicename()
        .or_else(|_| whoami::hostname())
        .unwrap_or_default()
}

/// A cert minted from `key` per run: its dates and name mean nothing to a device
/// that checks only the pin.
fn tls_acceptor(key: &KeyPair) -> Result<TlsAcceptor> {
    let cert = CertificateParams::new(["pixtuoid.local".to_owned()])?.self_signed(key)?;
    let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// What `pixtuoid pair` does.
pub(crate) enum Pairing {
    /// Print the QR that pairs a device reaching this machine at `host:port`.
    Link { host: Option<String>, port: u16 },
    /// List every paired device.
    List,
    /// Forget the paired device with this [`store::Hashed::short`] id.
    Forget(String),
    /// Forget every paired device.
    Reset,
}

/// Do what `pairing` says.
///
/// # Errors
///
/// If a host can't go in a link, no one device has the id to forget, or the
/// pairing state is unreadable.
pub(crate) fn pair(pairing: Pairing) -> Result<()> {
    let store = Store::in_state_dir()?;
    let mut out = crate::cli_stdout();
    match pairing {
        Pairing::Link { host, port } => print_link(&store, &mut out, host, port)?,
        Pairing::List => {
            let devices = store.devices()?;
            if devices.is_empty() {
                writeln!(out, "no device is paired")?;
            }
            for device in devices {
                writeln!(out, "{}", listed(&device)?)?;
            }
        }
        Pairing::Forget(id) => {
            let forgotten = store.forget(&id)?;
            writeln!(out, "{} ({id}) is forgotten", forgotten.name)?;
        }
        Pairing::Reset => {
            store.reset()?;
            writeln!(out, "every device is forgotten")?;
        }
    }
    Ok(())
}

/// `device`'s `--list` row: its id first, as `--forget` takes it, and its
/// name, the one column of no fixed width, last.
fn listed(device: &store::Paired) -> Result<String> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the owner reads when a device paired in their own zone, which no test asserts on"
    )]
    let paired_at = jiff::Timestamp::try_from(device.paired_at)
        .context("a device's pairing time is past the calendar")?
        .to_zoned_datetime(jiff::tz::TimeZone::system());
    let at = paired_at.strftime("%Y-%m-%d %H:%M");
    Ok(format!("{}  {at}  {}", device.hash.short(), device.name))
}

/// Print the QR and link that pair a device reaching this machine at
/// `host:port`, minting a code.
fn print_link(store: &Store, out: &mut impl Write, host: Option<String>, port: u16) -> Result<()> {
    let host = match host {
        Some(host) => host,
        None => local_host()
            .context("pass --host: the name or IPv4 address a device reaches this machine at")?,
    };
    // Before the code: a typo mustn't cost the owner a code they already printed.
    anyhow::ensure!(is_host(&host), "--host takes a hostname or an IPv4 address");
    let by_address = host.parse::<Ipv4Addr>().is_ok();
    let issued = store.issue_code(SystemTime::now())?;
    let link = PairLink {
        host,
        port,
        spki: spki_pin(&store.key()?),
        code: issued.code,
        expires: issued.expires,
    }
    .to_string();
    let minutes = CODE_LIFETIME.as_secs() / 60;
    writeln!(out, "{}", qr(&link)?)?;
    writeln!(out, "Scan within {minutes} minutes, or enter:\n{link}")?;
    if by_address {
        writeln!(out, "{ADDRESS_MAY_NOT_REACH}")?;
    }
    writeln!(out, "{CONSENT}")?;
    Ok(())
}

/// Said when a link pairs by IPv4, which [`local_host`] can't know a device
/// reaches: a VPN can take the default route
/// (<https://github.com/OpenVPN/openvpn/blob/v2.6.14/doc/man-sections/vpn-network-options.rst#L305-L307>),
/// and WSL2's address is its own
/// (<https://learn.microsoft.com/en-us/windows/wsl/networking#accessing-a-wsl-2-distribution-from-your-local-area-network-lan>).
const ADDRESS_MAY_NOT_REACH: &str = "If a device can't reach this address, as under a VPN or \
                                     WSL2's default NAT, pass --host with one it can.";

/// What pairing lets a device do, said where the owner pairs it.
const CONSENT: &str = "A paired device sees your agents and can connect or disconnect \
                       agent CLIs here; `pixtuoid pair --list` shows each device and \
                       `--forget <id>` forgets one.";

/// `link` as a QR in dark-on-light whatever the terminal's theme, the polarity
/// scanners expect. Level L: it is read off a screen, with nothing to damage it,
/// and every level higher makes it taller.
fn qr(link: &str) -> Result<String> {
    let rows = QrCode::with_error_correction_level(link, EcLevel::L)?
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .build();
    Ok(rows
        .lines()
        .map(|row| format!("\u{1b}[97;40m{row}\u{1b}[0m"))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// `pair`'s default host and `serve`'s greeting: this Mac's "local (Bonjour)
/// host name"
/// (<https://github.com/apple-oss-distributions/configd/blob/configd-1405.120.5/scutil.tproj/scutil.8#L196>).
#[cfg(target_os = "macos")]
fn local_host() -> Result<String> {
    use crate::install::io::{SHORT_RUN_LIMIT, output_within};
    let mut scutil = std::process::Command::new("/usr/sbin/scutil");
    scutil.args(["--get", "LocalHostName"]);
    let out = output_within(scutil, SHORT_RUN_LIMIT)
        .context("could not ask scutil for this Mac's name")?
        .context("scutil never gave this Mac's name")?;
    anyhow::ensure!(out.status.success(), "this Mac has no local name");
    Ok(format!(
        "{}.local",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

/// `pair`'s default host and `serve`'s greeting: the default route's private or
/// link-local IPv4, which a device on that network reaches with no name service
/// to answer for this machine. It is the source address of a datagram to
/// TEST-NET-1, which no route but the default covers ("These blocks are not for
/// local use",
/// <https://www.rfc-editor.org/rfc/rfc5737#section-4>).
#[cfg(not(target_os = "macos"))]
fn local_host() -> Result<String> {
    const TEST_NET_1: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    let source = source_toward(TEST_NET_1).context("no default route")?;
    // Winsock may leave the address unset until I/O, which reads as 0.0.0.0
    // (`getsockname`) and fails the range check like any other non-LAN address.
    match source {
        IpAddr::V4(ip) if on_a_local_network(ip) => Ok(ip.to_string()),
        _ => anyhow::bail!("the default route has no local-network address"),
    }
}

/// The address this machine would send to `target` from. A UDP `connect` sends
/// nothing; it sets "the address to which datagrams are sent by default"
/// (<https://man7.org/linux/man-pages/man2/connect.2.html#DESCRIPTION>).
#[cfg(any(test, not(target_os = "macos")))]
fn source_toward(target: Ipv4Addr) -> std::io::Result<IpAddr> {
    let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe.connect((target, 1))?;
    Ok(probe.local_addr()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pairing state is a file anyone with the user's rights can edit: a
    /// time past jiff's calendar is an error to report, not a panic.
    #[test]
    fn a_pairing_time_past_the_calendar_is_an_error() {
        const PAST_YEAR_9999_SECS: u64 = 400_000_000_000;
        let device = store::Paired {
            hash: store::Hashed::of("token"),
            name: "iPhone".to_owned(),
            paired_at: SystemTime::UNIX_EPOCH + Duration::from_secs(PAST_YEAR_9999_SECS),
        };
        assert!(listed(&device).is_err());
    }

    #[test]
    fn only_the_local_network_is_served() {
        for ip in [
            "10.0.0.2",
            "172.16.0.2",
            "192.168.1.2",
            "169.254.0.2",
            "127.0.0.1",
        ] {
            let ip: Ipv4Addr = ip.parse().expect("an IP");
            assert_eq!(lan_peer(ip.into()), Some(ip), "{ip}");
        }
        for ip in [
            "100.64.0.1",
            "100.127.255.254",
            "172.32.0.2",
            "8.8.8.8",
            "::1",
            "fe80::1",
            "fd00::1",
        ] {
            assert_eq!(lan_peer(ip.parse().expect("an IP")), None, "{ip}");
        }
    }

    /// The cap holds across addresses, and a slot given back is one for the
    /// address the cap turned away.
    #[test]
    fn every_address_shares_the_cap() {
        let mut addresses = (1..=u8::MAX).map(|n| Ipv4Addr::new(10, 0, 0, n));
        let admission = Admission::new();
        let mut held: Vec<Admitted> = addresses
            .by_ref()
            .take(MAX_CONNS)
            .map(|peer| admission.admit(peer).expect("a slot"))
            .collect();
        let late = addresses.next().expect("an address past the cap");
        assert!(matches!(admission.admit(late), Err(NotAdmitted::Full)));
        held.pop();
        assert!(admission.admit(late).is_ok());
    }

    /// A default host is one a device on the same network can be sent to: no
    /// loopback, which `lan_peer` still serves.
    #[test]
    fn a_default_host_is_private_or_link_local() {
        for ip in ["10.0.0.2", "172.16.0.2", "192.168.1.2", "169.254.0.2"] {
            assert!(on_a_local_network(ip.parse().expect("an IP")), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "100.64.0.1",
            "172.32.0.2",
            "8.8.8.8",
        ] {
            assert!(!on_a_local_network(ip.parse().expect("an IP")), "{ip}");
        }
    }

    /// With no host to give, the greeting says why, and gives the port alone.
    #[test]
    fn a_greeting_with_no_host_says_why() {
        let why = "the default route has no local-network address";
        let greeting = greeting(Err(anyhow::anyhow!(why)), DEFAULT_PORT);
        let port_alone = format!("listening on port {DEFAULT_PORT};");
        assert!(greeting.starts_with(&port_alone), "{greeting}");
        assert!(greeting.contains(why), "{greeting}");
    }

    /// With a host, the greeting names it beside the port.
    #[test]
    fn a_greeting_names_its_host() {
        let greeting = greeting(Ok("10.0.0.2".into()), DEFAULT_PORT);
        let greeted = format!("listening on 10.0.0.2:{DEFAULT_PORT};");
        assert!(greeting.starts_with(&greeted), "{greeting}");
    }

    /// Every runner routes to loopback, and only the `connect` turns the
    /// probe's 0.0.0.0 into loopback's address.
    #[test]
    fn a_probe_names_the_source_its_route_gives() {
        let source = source_toward(Ipv4Addr::LOCALHOST).expect("loopback routes");
        assert_eq!(source, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn the_acceptor_takes_the_stored_key() {
        tls_acceptor(&KeyPair::generate().expect("a key")).expect("it builds");
    }

    /// A QR has to be on screen whole to scan.
    #[test]
    fn a_long_hosts_qr_fits_a_laptops_terminal() {
        const LAPTOP_TERMINAL_ROWS: usize = 40;
        let link = PairLink {
            host: "a-rather-long-macbook-name.local".into(),
            port: DEFAULT_PORT,
            spki: "AB".repeat(32),
            code: "CD".repeat(32),
            expires: SystemTime::now() + CODE_LIFETIME,
        };
        let qr = qr(&link.to_string()).expect("it encodes");
        let rows = qr.lines().count();
        assert!(rows <= LAPTOP_TERMINAL_ROWS, "{rows}");
    }
}
