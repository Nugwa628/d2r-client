//! tcpip-ui: the realm window without a realm, a TCP/IP game.
//!
//! `d2r-client realm` without `--server` opens character select on the Offline tab (the local `.d2s` characters);
//! the Online tab is off. The left bottom button plays (private) or hosts (public), as the multiplayer toggle beside
//! it says; Join opens the TCP/IP join panel. A hosted game runs a local d2-server ([`server`]) and the window joins
//! it as any other player does: the character's save goes up with the join (`d2_gs::open_game`), the saves the server
//! returns are written over the local file (`crate::open_game`). The server process is the client's one warm
//! `serve-control` ([`server`], protocol [`control`]): started with the window, one `host` per game.
//!
//! Classic lists v96 copies in `1.14d-saves`. With --d2r it lists v105 copies in `d2r-saves`.
//! Both use the executable directory first, then the working directory. Loose saves are ignored.
//! The server data source alone never selects native rules or native saves.
//!
//! The settings (the cog's game settings page): `online.tcpip_public` (the toggle) and `online.tcpip_port` (the
//! public host's port, 4000 by default: `d2_gs::open_game::GAME_PORT`). A private game binds 127.0.0.1 on a free port
//! (port 0: the server picks it and names it in `listening`); a public one binds 0.0.0.0 on the setting's port.

pub(super) mod control;
pub(super) mod server;

use std::net::{Ipv4Addr, SocketAddrV4, ToSocketAddrs as _};
use std::path::PathBuf;
use std::time::Duration;

use server::{HostProofTls, ServerConfig};

/// The settings ids (d2r-options `online`).
pub(super) const PUBLIC_ID: &str = d2r_ui::options::store::online::ids::TCPIP_PUBLIC;
pub(super) const PORT_ID: &str = d2r_ui::options::store::online::ids::TCPIP_PORT;
/// The open-game port (d2-proto `d2_gs::open_game::GAME_PORT`).
pub(super) const DEFAULT_PORT: u16 = d2_gs::open_game::GAME_PORT;
/// How long d2-server may load its data before `ready` (the D2R data load reads the CASC tables).
const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Where the local game server comes from: `--server-exe` / `D2R_TCPIP_SERVER_EXE` (default `d2-server.exe` beside
/// the client), `--server-data` / `D2R_TCPIP_SERVER_DATA` (default `d2r`: the installed D2R game data) and
/// `--server-data-dir` / `D2R_TCPIP_SERVER_DATA_DIR` (default the installed game: `D2R_GAME`, else the default
/// install folder).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Flags {
    pub exe: Option<PathBuf>,
    pub data: Option<String>,
    pub data_dir: Option<PathBuf>,
}

impl Flags {
    /// Takes one of the TCP/IP flags from `it` when `a` names one: Some(Ok) taken, Some(Err) a missing value.
    pub fn take<'a>(&mut self, a: &str, it: &mut impl Iterator<Item = &'a String>) -> Option<Result<(), String>> {
        let mut value = |what: &str| it.next().cloned().ok_or_else(|| format!("{a} needs {what}"));
        Some(match a {
            "--server-exe" => value("a path").map(|v| self.exe = Some(v.into())),
            "--server-data" => value("legacy or d2r").and_then(|v| match v.as_str() {
                "legacy" | "d2r" => {
                    self.data = Some(v);
                    Ok(())
                }
                _ => Err("--server-data is legacy or d2r".into()),
            }),
            "--server-data-dir" => value("a folder").map(|v| self.data_dir = Some(v.into())),
            _ => return None,
        })
    }

    pub fn config(&self) -> ServerConfig {
        let env = |name| std::env::var_os(name).filter(|v| !v.is_empty());
        let exe = self.exe.clone().or_else(|| env("D2R_TCPIP_SERVER_EXE").map(PathBuf::from)).unwrap_or_else(|| {
            let name = if cfg!(windows) { "d2-server.exe" } else { "d2-server" };
            std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(name))).unwrap_or_else(|| name.into())
        });
        let data = self.data.clone().or_else(|| env("D2R_TCPIP_SERVER_DATA").and_then(|v| v.into_string().ok())).unwrap_or_else(|| "d2r".into());
        let data_dir = self.data_dir.clone()
            .or_else(|| env("D2R_TCPIP_SERVER_DATA_DIR").map(PathBuf::from))
            .or_else(|| env("D2R_GAME").map(PathBuf::from))
            .unwrap_or_else(installed_game);
        let realm_proof_tls = if !crate::realm_proof::is_disabled()
            && crate::realm_proof::prepared_login().is_some()
        {
            match crate::realm_proof::EphemeralHostCertFiles::generate() {
                Ok(files) => HostProofTls::Ready(std::sync::Arc::new(files)),
                Err(err) => {
                    eprintln!("tcpip-ui: failed to generate ephemeral TLS identity for serve-control: {err}");
                    HostProofTls::Failed(err)
                }
            }
        } else {
            HostProofTls::Disabled
        };
        ServerConfig { exe, data, data_dir, ready_timeout: READY_TIMEOUT, realm_proof_tls }
    }
}

/// The default install folder of the game's data (`--server-data-dir`, `D2R_TCPIP_SERVER_DATA_DIR` and `D2R_GAME`
/// all take precedence). Only Windows has one; elsewhere the path is empty and [`NO_DATA_DIR`] is the error.
#[cfg(windows)]
fn installed_game() -> PathBuf {
    PathBuf::from(r"C:\Program Files (x86)\Diablo II Resurrected")
}

#[cfg(not(windows))]
fn installed_game() -> PathBuf {
    PathBuf::new()
}

/// Why a server without a game data folder cannot start (not Windows: no default install folder to fall back on).
#[cfg(not(windows))]
pub(super) const NO_DATA_DIR: &str =
    "No game data folder. Set D2R_GAME to the installed Diablo II Resurrected folder, or pass --server-data-dir DIR";

/// The host's choices from the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HostChoice {
    pub public: bool,
    pub port: u16,
}

impl HostChoice {
    pub fn read(store: &d2r_ui::options::store::Store) -> Self {
        let port = u16::try_from(store.get_i64(PORT_ID)).ok().filter(|&p| p != 0).unwrap_or(DEFAULT_PORT);
        Self { public: store.get_bool(PUBLIC_ID), port }
    }
}

/// The server's bind address: a private game on loopback port 0 (the server binds a free port and names it in
/// `listening`, so no other program can take it in between), a public one on every interface on the chosen port.
pub(super) fn bind(choice: HostChoice) -> SocketAddrV4 {
    if choice.public { SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, choice.port) } else { SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0) }
}

/// A loopback port no one listens on now (the live tests' bind).
#[cfg(test)]
pub(super) fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port())
}

/// A typed join address: `host` or `host:port` (IPv4 or a name; the game ticket is IPv4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct JoinAddress {
    pub host: String,
    pub port: u16,
}

/// Why a typed address is not one (AUTHORED English: the installed texts name no address error).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AddressError {
    Empty,
    BadPort(String),
    BadHost(String),
}

impl AddressError {
    pub fn message(&self) -> String {
        match self {
            Self::Empty => "Type the host's address.".into(),
            Self::BadPort(p) => format!("{p} is not a port (1 to 65535)."),
            Self::BadHost(h) => format!("{h} is not an address."),
        }
    }
}

/// Parses `host[:port]`; the port defaults to [`DEFAULT_PORT`]. An IPv6 address is refused (the game ticket and
/// the classic TCP/IP game are IPv4).
pub(super) fn parse_address(text: &str) -> Result<JoinAddress, AddressError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(AddressError::Empty);
    }
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (text, None),
    };
    let port = match port {
        None => DEFAULT_PORT,
        Some(p) => p.trim().parse::<u16>().ok().filter(|&p| p != 0).ok_or_else(|| AddressError::BadPort(p.into()))?,
    };
    let host = host.trim();
    let valid = !host.is_empty() && host.len() <= 253 && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !valid {
        return Err(AddressError::BadHost(host.into()));
    }
    Ok(JoinAddress { host: host.into(), port })
}

impl JoinAddress {
    /// The first IPv4 address of the host.
    pub fn resolve(&self) -> std::io::Result<SocketAddrV4> {
        if let Ok(ip) = self.host.parse::<Ipv4Addr>() {
            return Ok(SocketAddrV4::new(ip, self.port));
        }
        (self.host.as_str(), self.port).to_socket_addrs()?
            .find_map(|a| match a {
                std::net::SocketAddr::V4(v4) => Some(v4),
                std::net::SocketAddr::V6(_) => None,
            })
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{} has no IPv4 address", self.host)))
    }
}

/// Only the local Play / Host wait has a server status. Leave Join, realm and in-game waits alone.
pub(super) fn host_status(front: &super::Frontend, state: super::JoinModal) -> Option<&str> {
    (state == super::JoinModal::Wait && front.screen == super::Screen::Select
        && front.select.tcpip.is_some() && front.tcpip_join.is_none()
        && matches!(front.private_play, Some(super::PrivatePlay::Starting(_)))
        && !front.status.is_empty()).then_some(front.status.as_str())
}

/// Reuse the installed confirmation frame and wrap its prompt to the font. There is no cancel command for a host.
pub(super) fn draw_host_status(ui: &mut super::Ui<'_>, frame: &d2r_ui::frontend::tree::Tree, text: &str) {
    use d2r_ui::frontend::{tree, walk, wrapped_text};
    use d2r_ui::text::{HAlign, VAlign};
    walk(ui, frame, [0., 0.], &["Confirm", "Dismiss"], |ui, _, node| {
        if node.name != "Prompt" {
            return false;
        }
        let style = node.style("style").align(HAlign::Center, VAlign::Center);
        let rect = tree::rect(ui, node, [0., 0.]);
        let prompt = ui.assets.text(text);
        wrapped_text(ui, &prompt, &style, rect);
        true
    });
    if ui.input.pressed {
        ui.consumed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_host_status_only_replaces_the_character_select_wait() {
        use crate::realm_ui::{Frontend, JoinModal, PrivatePlay, Reply, Screen};
        let mut f = Frontend::tcpip(false, 4000);
        f.screen = Screen::Select;
        f.private_play = Some(PrivatePlay::Starting("Hero".into()));
        f.reply(Reply::Status("Loading (1 s)".into()));
        assert_eq!(host_status(&f, JoinModal::Wait), Some("Loading (1 s)"));
        assert_eq!(host_status(&f, JoinModal::CannotConnect), None);
        f.screen = Screen::InGame;
        assert_eq!(host_status(&f, JoinModal::Wait), None);
        f.screen = Screen::Select;
        f.select.tcpip = None;
        assert_eq!(host_status(&f, JoinModal::Wait), None);
    }

    #[test]
    fn join_addresses_take_an_optional_port() {
        let at = |h: &str, port| Ok(JoinAddress { host: h.into(), port });
        assert_eq!(parse_address("203.0.113.20"), at("203.0.113.20", 4000));
        assert_eq!(parse_address(" 203.0.113.20:4100 "), at("203.0.113.20", 4100));
        assert_eq!(parse_address("my-host.lan:6112"), at("my-host.lan", 6112));
        assert_eq!(parse_address(""), Err(AddressError::Empty));
        assert_eq!(parse_address("host:0"), Err(AddressError::BadPort("0".into())));
        assert_eq!(parse_address("host:70000"), Err(AddressError::BadPort("70000".into())));
        assert_eq!(parse_address("host:"), Err(AddressError::BadPort("".into())));
        assert_eq!(parse_address(":4000"), Err(AddressError::BadHost("".into())));
        assert_eq!(parse_address("a b"), Err(AddressError::BadHost("a b".into())));
        assert!(matches!(parse_address("::1"), Err(_)), "no IPv6");
        assert_eq!(parse_address("127.0.0.1:4001").unwrap().resolve().unwrap(), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4001));
        assert_eq!(parse_address("localhost").unwrap().resolve().unwrap().port(), 4000);
    }

    #[test]
    fn private_binds_a_free_loopback_port_and_public_the_setting() {
        let port = free_port().unwrap();
        assert_ne!(port, 0);
        // the port is free: it binds again
        drop(std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
        assert_eq!(bind(HostChoice { public: false, port: 4000 }), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
        assert_eq!(bind(HostChoice { public: true, port: 4100 }), SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4100));
    }

    #[test]
    fn flags_name_the_server_and_its_data() {
        let args: Vec<String> = ["--server-exe", "x/d2-server.exe", "--server-data", "legacy", "--server-data-dir", "D:/D2"].map(String::from).into();
        let mut flags = Flags::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            assert_eq!(flags.take(a, &mut it), Some(Ok(())));
        }
        let c = flags.config();
        assert_eq!((c.exe, c.data.as_str(), c.data_dir), (PathBuf::from("x/d2-server.exe"), "legacy", PathBuf::from("D:/D2")));
        let bad: Vec<String> = ["--server-data", "classic"].map(String::from).into();
        let mut it = bad.iter();
        assert!(matches!(Flags::default().take(it.next().unwrap(), &mut it), Some(Err(_))));
        assert_eq!(Flags::default().take("--server", &mut [].iter()), None);
    }
}
