//! Linux focus glue: core's `pid_parent` for the ancestor walk; window
//! ownership and activation ride ONE channel per environment — sway's IPC
//! when `$SWAYSOCK` is present (`swaymsg`), hyprland's when
//! `$HYPRLAND_INSTANCE_SIGNATURE` is (`hyprctl`), niri's when `$NIRI_SOCKET`
//! is (`niri msg`), else the X11/EWMH
//! `_NET_ACTIVE_WINDOW` protocol (the wmctrl mechanism) via x11rb — which
//! covers i3 too (X11-native; `$I3SOCK` deliberately does NOT route to
//! `swaymsg`). The walk exists because the agent process owns no surface —
//! its terminal emulator does. GNOME Wayland forbids focus-steal by design —
//! every channel simply fails there → the caller's silent no-op, per the ONE
//! failure rule.

use super::ProcessTable;
use crate::install::io::child_output;

const SWAY_ENV: &str = "SWAYSOCK";
const HYPRLAND_ENV: &str = "HYPRLAND_INSTANCE_SIGNATURE";
const NIRI_ENV: &str = "NIRI_SOCKET";

/// Which pid-addressable focus channel this environment implies. Read ONCE so
/// `focusable`, `activate_os` and doctor's verdict can't diverge — a compositor
/// added to one but missed in another would report a pid focusable, then
/// silently no-op on activate.
pub(crate) enum LinuxFocusChannel {
    Sway,
    Hyprland,
    Niri,
    X11,
}

impl LinuxFocusChannel {
    /// The compositor IPC doctor names as the backend; `None` for EWMH, whose
    /// verdict doctor must still weigh against a Wayland session.
    pub(crate) fn ipc_backend(&self) -> Option<&'static str> {
        match self {
            Self::Sway => Some("sway IPC (swaymsg)"),
            Self::Hyprland => Some("hyprland IPC (hyprctl)"),
            Self::Niri => Some("niri IPC (niri msg)"),
            Self::X11 => None,
        }
    }
}

/// EMPTY (or whitespace-only) counts as UNSET, NOT bare presence: systemd user
/// units and non-forwarded ssh sessions routinely leave an exported-but-blank
/// `SWAYSOCK` behind, and reading that as "sway is running" routes both halves
/// to `swaymsg` on a host where EWMH would have worked.
pub(crate) fn detect_channel() -> LinuxFocusChannel {
    let set = |name| pixtuoid_core::platform::path_env(name).is_some();
    if set(SWAY_ENV) {
        LinuxFocusChannel::Sway
    } else if set(HYPRLAND_ENV) {
        LinuxFocusChannel::Hyprland
    } else if set(NIRI_ENV) {
        LinuxFocusChannel::Niri
    } else {
        LinuxFocusChannel::X11
    }
}

pub(crate) struct OsProcessTable;

impl ProcessTable for OsProcessTable {
    fn ppid(&self, pid: i32) -> Option<i32> {
        pixtuoid_core::source::pid_parent(pid)
    }

    fn focusable(&self, pid: i32) -> bool {
        match detect_channel() {
            LinuxFocusChannel::Sway => tree_lists_pid("swaymsg", &["-t", "get_tree"], pid),
            LinuxFocusChannel::Hyprland => tree_lists_pid("hyprctl", &["clients", "-j"], pid),
            LinuxFocusChannel::Niri => niri_window_id(pid).is_some(),
            LinuxFocusChannel::X11 => x11_window_of(pid).is_some(),
        }
    }
}

/// The id of a niri window `pid` owns, from `niri msg -j windows`. niri's
/// `focus-window` addresses a window by id only, so both halves ride this one
/// lookup.
fn niri_window_id(pid: i32) -> Option<u64> {
    let out = child_output("niri", &["msg", "-j", "windows"])?;
    let windows = serde_json::from_slice::<serde_json::Value>(&out.stdout).ok()?;
    niri_window_of(&windows, i64::from(pid))
}

/// niri lists windows as a flat array whose `pid` is the client's (null for a
/// client niri can't attribute). Several windows of one pid (a single-instance
/// terminal) resolve to the first: focus is app-level by design.
fn niri_window_of(windows: &serde_json::Value, pid: i64) -> Option<u64> {
    windows
        .as_array()?
        .iter()
        .find(|w| w.get("pid").and_then(serde_json::Value::as_i64) == Some(pid))?
        .get("id")?
        .as_u64()
}

/// Whether the compositor's JSON tree lists a node with `"pid": <pid>`. Full
/// serde parse + recursive scan rather than a substring match: both tools vary
/// pretty-vs-compact output by tty.
fn tree_lists_pid(cmd: &str, args: &[&str], pid: i32) -> bool {
    child_output(cmd, args)
        .and_then(|out| serde_json::from_slice::<serde_json::Value>(&out.stdout).ok())
        .is_some_and(|tree| json_tree_has_pid(&tree, i64::from(pid)))
}

fn json_tree_has_pid(v: &serde_json::Value, pid: i64) -> bool {
    match v {
        serde_json::Value::Object(m) => {
            m.get("pid").and_then(serde_json::Value::as_i64) == Some(pid)
                || m.values().any(|c| json_tree_has_pid(c, pid))
        }
        serde_json::Value::Array(a) => a.iter().any(|c| json_tree_has_pid(c, pid)),
        _ => false,
    }
}

/// Find an X11 window whose `_NET_WM_PID` matches, via x11rb.
fn x11_window_of(pid: i32) -> Option<u32> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let net_client_list = conn
        .intern_atom(false, b"_NET_CLIENT_LIST")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let net_wm_pid = conn
        .intern_atom(false, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let clients = conn
        .get_property(false, root, net_client_list, AtomEnum::WINDOW, 0, u32::MAX)
        .ok()?
        .reply()
        .ok()?;
    for win in clients.value32()? {
        if let Ok(Ok(prop)) = conn
            .get_property(false, win, net_wm_pid, AtomEnum::CARDINAL, 0, 1)
            .map(|c| c.reply())
            && prop.value32().and_then(|mut v| v.next()) == Some(pid as u32)
        {
            return Some(win);
        }
    }
    None
}

/// Activate `pid`'s window on the same channel `focusable` matched it on.
pub(crate) fn activate_os(pid: i32) -> bool {
    match detect_channel() {
        LinuxFocusChannel::Sway => {
            let criteria = format!("[pid={pid}] focus");
            dispatched("swaymsg", &[criteria.as_str()])
        }
        LinuxFocusChannel::Hyprland => dispatched("hyprctl", &["dispatch", &hyprland_focus(pid)]),
        LinuxFocusChannel::Niri => niri_window_id(pid).is_some_and(|id| {
            let id = id.to_string();
            dispatched("niri", &["msg", "action", "focus-window", "--id", &id])
        }),
        LinuxFocusChannel::X11 => x11_activate(pid).unwrap_or(false),
    }
}

/// The Lua `hyprctl dispatch` evaluates
/// (<https://github.com/hyprwm/hyprland-wiki/blob/b557374bff4633fb168f961483529440020d1de3/content/configuring/core/advanced-configuration/using-hyprctl.md#dispatch>)
/// to focus `pid`'s window: the `focus({ window })` dispatcher
/// (<https://github.com/hyprwm/hyprland-wiki/blob/b557374bff4633fb168f961483529440020d1de3/content/configuring/core/dispatchers.md?plain=1#L66>)
/// with a `pid:` selector
/// (<https://github.com/hyprwm/hyprland-wiki/blob/b557374bff4633fb168f961483529440020d1de3/content/configuring/selectors.md#window-selector>).
fn hyprland_focus(pid: i32) -> String {
    format!("hl.dsp.focus({{ window = \"pid:{pid}\" }})")
}

/// Run a compositor IPC command, and report whether it succeeded.
fn dispatched(cmd: &str, args: &[&str]) -> bool {
    child_output(cmd, args).is_some_and(|out| out.status.success())
}

fn x11_activate(pid: i32) -> Option<bool> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};
    let win = x11_window_of(pid)?;
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let net_active = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    // Source indication 2 = a pager/direct user action (the wmctrl value).
    let ev = ClientMessageEvent::new(32, win, net_active, [2, 0, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    )
    .ok()?
    // `check` waits for the server's answer: a server drops what a client had
    // sent when it hung up
    // (<https://gitlab.freedesktop.org/xorg/xserver/-/blob/xorg-server-21.1.13/os/connection.c#L600-L603>).
    .check()
    .ok()?;
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::focus::{click, focus_slot};

    /// The compositor of this test answers only once `gate` is there, or after
    /// two seconds, so a click that waits for it fails here rather than hangs.
    #[test]
    fn a_click_returns_before_the_compositor_answers_it() {
        let dir = tempfile::tempdir().expect("a dir");
        let (log, gate) = (dir.path().join("log"), dir.path().join("gate"));
        let me = i32::try_from(std::process::id()).expect("a pid");
        let swaymsg = format!(
            "#!/bin/sh\necho \"$*\" >> \"$LOG\"\n[ \"$1\" = -t ] || exit 0\n\
             n=0; while [ ! -e \"$GATE\" ] && [ $n -lt 100 ]; do sleep 0.02; n=$((n+1)); done\n\
             echo '{{\"pid\": {me}}}'\n",
        );
        let path = crate::install::tests::fake_on_path(dir.path(), &[("swaymsg", &swaymsg, "")]);
        let env = [
            ("PATH", Some(path)),
            (SWAY_ENV, Some("/run/sway.sock".into())),
            ("LOG", Some(log.clone().into())),
            ("GATE", Some(gate.clone().into())),
        ];
        let asked = || std::fs::read_to_string(&log).unwrap_or_default();
        let raise = format!("[pid={me}] focus");
        temp_env::with_vars(env, || {
            crate::runtime::on_runtime(|rt| {
                let _in_rt = rt.enter();
                let id = pixtuoid_core::source::PidIdentity::new(me, None);
                let slot = crate::focus::tests::slot("dsh", "ses_a", Some(id));
                focus_slot(&pixtuoid_core::SceneState::uniform(1), &slot);
                assert!(!asked().contains(&raise), "the click waited: {}", asked());
                std::fs::write(&gate, "").expect("the gate opens");
                let deadline = std::time::Instant::now() + crate::install::io::SHORT_RUN_LIMIT;
                while !asked().contains(&raise) {
                    assert!(std::time::Instant::now() < deadline, "{}", asked());
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            })
            .expect("a runtime");
        });
    }

    /// The compositor answers the first click only once `gate` is there, or after
    /// two seconds.
    #[test]
    fn a_click_a_newer_one_overtook_raises_nothing() {
        let dir = tempfile::tempdir().expect("a dir");
        let at = |name: &str| dir.path().join(name);
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("another process");
        let [me, other_pid] =
            [std::process::id(), other.id()].map(|p| i32::try_from(p).expect("a pid"));
        let swaymsg = format!(
            "#!/bin/sh\necho \"$*\" >> \"$DIR/log\"\n[ \"$1\" = -t ] || exit 0\n\
             if mkdir \"$DIR/first\" 2>/dev/null; then n=0\n\
             while [ ! -e \"$DIR/gate\" ] && [ $n -lt 100 ]; do sleep 0.02; n=$((n+1)); done; fi\n\
             echo '[{{\"pid\": {me}}}, {{\"pid\": {other_pid}}}]'\n",
        );
        let path = crate::install::tests::fake_on_path(dir.path(), &[("swaymsg", &swaymsg, "")]);
        let env = [
            ("PATH", Some(path)),
            (SWAY_ENV, Some("/run/sway.sock".into())),
            ("DIR", Some(dir.path().into())),
        ];
        temp_env::with_vars(env, || {
            crate::runtime::on_runtime(|rt| {
                let _in_rt = rt.enter();
                let click_on = |pid| {
                    let id = pixtuoid_core::source::PidIdentity::new(pid, None);
                    let slot = crate::focus::tests::slot("dsh", "ses_a", Some(id));
                    click(&pixtuoid_core::SceneState::uniform(1), &slot)
                };
                let older = click_on(me);
                let deadline = std::time::Instant::now() + crate::install::io::SHORT_RUN_LIMIT;
                while !at("first").exists() {
                    assert!(std::time::Instant::now() < deadline, "the first click asks");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                rt.block_on(click_on(other_pid)).expect("the newer click");
                std::fs::write(at("gate"), "").expect("the gate opens");
                rt.block_on(older).expect("the older click");
            })
            .expect("a runtime");
        });
        let _ = other.kill();
        let _ = other.wait();
        let asked = std::fs::read_to_string(at("log")).expect("a log");
        let raised: Vec<&str> = asked.lines().filter(|l| l.ends_with("focus")).collect();
        assert_eq!(raised, [format!("[pid={other_pid}] focus")]);
    }

    #[test]
    fn a_compositor_that_never_answers_owns_no_window() {
        let dir = tempfile::tempdir().expect("a dir");
        let hung = [("swaymsg", "#!/bin/sh\nexec sleep 10\n", "")];
        let path = crate::install::tests::fake_on_path(dir.path(), &hung);
        let env = [("PATH", Some(path)), (SWAY_ENV, Some("s".into()))];
        let began = std::time::Instant::now();
        temp_env::with_vars(env, || assert!(!OsProcessTable.focusable(1)));
        assert!(began.elapsed() < std::time::Duration::from_secs(10));
    }

    const X11_PID: i32 = 4242;
    const X11_WINDOW: u32 = 7;

    /// An X server with one window, [`X11_WINDOW`], of [`X11_PID`]. For each of
    /// `clients` clients, it returns the windows whose activation it read. Like
    /// the real one it drops what a client had sent when it hung up, so an event
    /// counts only once the same client's next request is there.
    fn x11_server(listener: &std::net::TcpListener, clients: usize) -> Vec<Vec<u32>> {
        use std::io::{Read, Write};
        use x11rb::protocol::xproto::{self, InputFocus, Screen, Setup};
        use x11rb::x11_utils::{Serialize, TryParse};
        let serve = || {
            let (mut client, _) = listener.accept().expect("a client");
            client.read_exact(&mut [0; 12]).expect("a setup request");
            let mut setup = Setup {
                status: 1,
                protocol_major_version: 11,
                resource_id_mask: 0xFFFF,
                maximum_request_length: u16::MAX,
                roots: vec![Screen::default()],
                ..Setup::default()
            };
            setup.length = u16::try_from((setup.serialize().len() - 8) / 4).expect("a length");
            client.write_all(&setup.serialize()).expect("the setup");
            let (mut unread, mut read) = (None, Vec::new());
            for sequence in 1.. {
                let mut head = [0; 4];
                if client.read_exact(&mut head).is_err() {
                    break;
                }
                read.extend(unread.take());
                let words = u16::from_ne_bytes([head[2], head[3]]);
                let mut body = vec![0; usize::from(words) * 4 - head.len()];
                client.read_exact(&mut body).expect("a request");
                let mut reply = match head[0] {
                    xproto::INTERN_ATOM_REQUEST => xproto::InternAtomReply {
                        sequence,
                        length: 0,
                        atom: sequence.into(),
                    }
                    .serialize()
                    .to_vec(),
                    xproto::GET_PROPERTY_REQUEST => {
                        let of = u32::from_ne_bytes([body[0], body[1], body[2], body[3]]);
                        let value = if of == X11_WINDOW {
                            X11_PID as u32
                        } else {
                            X11_WINDOW
                        };
                        xproto::GetPropertyReply {
                            format: 32,
                            sequence,
                            length: 1,
                            value_len: 1,
                            value: value.to_ne_bytes().to_vec(),
                            ..Default::default()
                        }
                        .serialize()
                    }
                    xproto::GET_INPUT_FOCUS_REQUEST => xproto::GetInputFocusReply {
                        revert_to: InputFocus::NONE,
                        sequence,
                        length: 0,
                        focus: 0,
                    }
                    .serialize()
                    .to_vec(),
                    xproto::SEND_EVENT_REQUEST => {
                        let (event, _) = xproto::ClientMessageEvent::try_parse(&body[8..])
                            .expect("a client message");
                        unread = Some(event.window);
                        continue;
                    }
                    other => panic!("request {other}"),
                };
                reply.resize(reply.len().max(32), 0);
                client.write_all(&reply).expect("a reply");
            }
            read
        };
        std::iter::repeat_with(serve).take(clients).collect()
    }

    #[test]
    fn an_x11_click_stays_until_the_server_has_read_it() {
        // Display `n` of a host is its port 6000 + n
        // (<https://github.com/psychon/x11rb/blob/v0.13.2/x11rb-protocol/src/parse_display/connect_instruction.rs#L25>).
        const FIRST_DISPLAY_PORT: u16 = 6000;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let server = std::thread::spawn(move || x11_server(&listener, 2));
        let env = [
            (
                "DISPLAY",
                format!("127.0.0.1:{}", port - FIRST_DISPLAY_PORT),
            ),
            ("XAUTHORITY", "/dev/null".into()),
        ]
        .map(|(var, value)| (var, Some(value)));
        temp_env::with_vars(env, || assert_eq!(x11_activate(X11_PID), Some(true)));
        let read = server.join().expect("the server");
        assert_eq!(read, [vec![], vec![X11_WINDOW]]);
    }

    /// `niri msg -j windows` on niri 26.04, recorded with titles blanked and
    /// fields no lookup reads dropped; the last window is the null-pid shape.
    const NIRI_WINDOWS: &str = r#"[
        {"id":4,"title":"t","app_id":"org.telegram.desktop","pid":14707,"workspace_id":7,"is_focused":false},
        {"id":15,"title":"t","app_id":"kitty","pid":165907,"workspace_id":2,"is_focused":false},
        {"id":18,"title":"t","app_id":"kitty","pid":222335,"workspace_id":2,"is_focused":true},
        {"id":21,"title":"t","app_id":"xwayland-satellite","pid":null,"workspace_id":2,"is_focused":false}
    ]"#;

    #[test]
    fn niri_window_of_maps_a_terminal_pid_to_its_window_id() {
        let windows: serde_json::Value = serde_json::from_str(NIRI_WINDOWS).unwrap();
        assert_eq!(niri_window_of(&windows, 222_335), Some(18));
        assert_eq!(niri_window_of(&windows, 165_907), Some(15));
    }

    #[test]
    fn niri_window_of_misses_a_pid_no_window_owns() {
        let windows: serde_json::Value = serde_json::from_str(NIRI_WINDOWS).unwrap();
        assert_eq!(niri_window_of(&windows, 4242), None);
        assert_eq!(niri_window_of(&serde_json::json!({"Err": "x"}), 4242), None);
    }

    #[test]
    fn hyprland_is_asked_in_lua_for_the_pids_window() {
        assert_eq!(
            hyprland_focus(4242),
            r#"hl.dsp.focus({ window = "pid:4242" })"#
        );
    }

    #[test]
    fn a_niri_socket_alone_routes_focus_to_niri() {
        let only_niri = [
            (SWAY_ENV, None),
            (HYPRLAND_ENV, None),
            (NIRI_ENV, Some("/run/user/1000/niri.wayland-1.2169.sock")),
        ];
        temp_env::with_vars(only_niri, || {
            assert!(matches!(detect_channel(), LinuxFocusChannel::Niri));
        });
        let blank_niri = [
            (SWAY_ENV, None),
            (HYPRLAND_ENV, None),
            (NIRI_ENV, Some(" ")),
        ];
        temp_env::with_vars(blank_niri, || {
            assert!(
                matches!(detect_channel(), LinuxFocusChannel::X11),
                "a blank NIRI_SOCKET is a leftover"
            );
        });
    }
}
