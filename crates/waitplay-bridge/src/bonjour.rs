// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Bonjour advertising for the phone relay (Open Island's `NWListener.service = NWListener.Service(name:type:)`).
//!
//! While the relay listens, the computer answers mDNS queries for `_vibeplay-watch._tcp` with an instance named after the computer, the
//! port the relay actually bound and this computer's IPv4 addresses, so the iPhone app (`apps/ios`, `NWBrowser`) lists it without anyone
//! typing an address. A small pure-Rust responder (`mdns-sd`, one thread of its own) does it on Windows and macOS alike; nothing needs
//! the Bonjour service or an installer.
//!
//! Advertising is a convenience, never a dependency: [`Advertiser::start`] reports why it could not start and the relay carries on
//! (the phone can still be given `host:port`). Dropping an [`Advertiser`] withdraws the service (goodbye packets) on a thread of its own.

use mdns_sd::{IfKind, IfPredicate, ServiceDaemon, ServiceInfo};
use std::time::Duration;

/// The service type, as the iPhone app browses it (`BonjourDiscovery.serviceType`, `NSBonjourServices` in its `Info.plist`).
pub const SERVICE_TYPE: &str = "_vibeplay-watch._tcp";
/// [`SERVICE_TYPE`] in the form the responder registers (the `local.` domain).
const SERVICE_TYPE_LOCAL: &str = "_vibeplay-watch._tcp.local.";
/// A DNS label is at most 63 bytes; the instance name is one.
const MAX_INSTANCE_BYTES: usize = 63;
const MAX_HOST_LABEL_CHARS: usize = 40;
const FALLBACK_INSTANCE: &str = "Vibe Play";

/// What is announced, before any socket is involved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advert {
    /// The name the phone lists: the computer's name.
    pub instance: String,
    /// The DNS host the service points at (`vibeplay-<name>.local.`); distinct from the computer's own `.local` name so the system's
    /// responder (macOS) never sees a second owner of it.
    pub host: String,
    pub port: u16,
    pub txt: Vec<(String, String)>,
}

/// `WAITPLAY_WATCH_BONJOUR=0` (or `off` / `false`) turns advertising off.
pub fn enabled() -> bool {
    !matches!(std::env::var("WAITPLAY_WATCH_BONJOUR").ok().as_deref().map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// The computer's name for people: `COMPUTERNAME` on Windows.
#[cfg(windows)]
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// The computer's name for people: `ComputerName` on macOS ("Ana's MacBook Pro"), the host name elsewhere.
#[cfg(not(windows))]
pub fn computer_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Some(name) = command_output("scutil", &["--get", "ComputerName"]) {
            return name;
        }
    }
    std::env::var("HOSTNAME").ok().filter(|n| !n.trim().is_empty()).or_else(|| command_output("hostname", &[])).unwrap_or_default()
}

#[cfg(not(windows))]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_string())
}

/// The longest prefix of `s` of at most `max` bytes that ends on a character boundary.
fn clip_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// A stable 16-bit tag of a name (FNV-1a), to tell apart computers whose names have no letters or digits a DNS host name can carry.
fn short_hash(s: &str) -> u16 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    (h ^ (h >> 16)) as u16
}

/// The DNS host name for a computer name: ASCII letters and digits, anything else a single `-`.
fn host_for(computer: &str) -> String {
    let mut label = String::new();
    for c in computer.chars() {
        if c.is_ascii_alphanumeric() {
            label.push(c.to_ascii_lowercase());
        } else if !label.is_empty() && !label.ends_with('-') {
            label.push('-');
        }
    }
    let label = clip_bytes(label.trim_end_matches('-'), MAX_HOST_LABEL_CHARS).trim_end_matches('-').to_string();
    if label.is_empty() {
        format!("vibeplay-host-{:04x}.local.", short_hash(computer))
    } else {
        format!("vibeplay-{}.local.", label)
    }
}

/// What to announce for a computer called `computer`, with the relay on `port`. `server_id` is the relay's identity (TXT `id`): the phone
/// that paired with it connects only to a service that announces the same one, however the computer is named.
pub fn describe(computer: &str, port: u16, server_id: &str) -> Advert {
    let cleaned: String = computer.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim();
    let instance = match clip_bytes(cleaned, MAX_INSTANCE_BYTES).trim_end() {
        "" => FALLBACK_INSTANCE,
        name => name,
    };
    Advert {
        instance: instance.to_string(),
        host: host_for(cleaned),
        port,
        txt: vec![
            ("app".to_string(), "vibeplay".to_string()),
            ("v".to_string(), "1".to_string()),
            ("name".to_string(), clip_bytes(instance, 200).to_string()),
            ("id".to_string(), clip_bytes(server_id, 64).to_string()),
        ],
    }
}

/// Interfaces no phone on the network can be reached through: virtual switches of Hyper-V / WSL / VMware / VirtualBox / Docker,
/// tunnels and Apple's peer-to-peer links. Their addresses would only make the phone try dead ends first.
fn is_virtual_interface(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["vethernet", "hyper-v", "wsl", "vmware", "vmnet", "virtualbox", "vbox", "docker", "veth", "virbr", "utun", "awdl", "llw", "anpi", "tailscale", "zerotier"]
        .iter()
        .any(|marker| name.contains(marker))
        || name.starts_with("br-")
        || name.starts_with("bridge")
}

fn service_info(advert: &Advert) -> Result<ServiceInfo, String> {
    // the addresses follow the computer's interfaces (a laptop changing networks keeps being found)
    ServiceInfo::new(SERVICE_TYPE_LOCAL, &advert.instance, &advert.host, "", advert.port, &advert.txt[..])
        .map(ServiceInfo::enable_addr_auto)
        .map_err(|e| e.to_string())
}

/// A registered service. Dropping it withdraws the service and stops the responder.
pub struct Advertiser {
    daemon: Option<ServiceDaemon>,
    fullname: String,
    /// The computer's name as it was read when the announcement started, so a changed id is announced under the same instance name.
    computer: String,
    advert: Advert,
}

impl Advertiser {
    /// Starts answering for `port`. The relay listens on IPv4 only, so only IPv4 addresses are announced, and never loopback.
    pub fn start(port: u16, server_id: &str) -> Result<Advertiser, String> {
        let computer = computer_name();
        let advert = describe(&computer, port, server_id);
        let info = service_info(&advert)?;
        let fullname = info.get_fullname().to_string();
        let daemon = ServiceDaemon::new().map_err(|e| format!("could not start the Bonjour responder: {}", e))?;
        let started = daemon
            .disable_interface(vec![IfKind::IPv6, IfKind::LoopbackV4, IfKind::LoopbackV6, IfKind::Predicate(IfPredicate::new(|intf| is_virtual_interface(&intf.name)))])
            .and_then(|_| daemon.register(info))
            .map_err(|e| format!("could not announce the phone relay on the network: {}", e));
        match started {
            Ok(()) => Ok(Advertiser { daemon: Some(daemon), fullname, computer, advert }),
            Err(e) => {
                let _ = daemon.shutdown();
                Err(e)
            }
        }
    }

    /// The name the phone lists.
    pub fn instance(&self) -> &str {
        &self.advert.instance
    }

    /// Announces a different server id under the same name and port (the responder re-announces a service registered again).
    pub fn set_server_id(&mut self, server_id: &str) -> Result<(), String> {
        let daemon = self.daemon.as_ref().ok_or_else(|| "the Bonjour responder is not running".to_string())?;
        let advert = describe(&self.computer, self.advert.port, server_id);
        let info = service_info(&advert)?;
        daemon.register(info).map_err(|e| format!("could not announce the phone relay on the network: {}", e))?;
        self.advert = advert;
        Ok(())
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let Some(daemon) = self.daemon.take() else { return };
        let fullname = std::mem::take(&mut self.fullname);
        // the goodbye is best effort and may wait for the responder's thread: not on the caller's
        let _ = std::thread::Builder::new().name("vibeplay-bonjour-stop".into()).spawn(move || {
            if let Ok(done) = daemon.unregister(&fullname) {
                let _ = done.recv_timeout(Duration::from_millis(500));
            }
            let _ = daemon.shutdown();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn the_server_id_is_announced_in_the_txt_record_whatever_the_computer_is_called() {
        for name in ["Ana's MacBook Pro", "DESKTOP-9F2K", "مكتبي", ""] {
            let a = describe(name, 3151, ID);
            assert_eq!(a.txt.iter().filter(|(k, _)| k == "id").map(|(_, v)| v.as_str()).collect::<Vec<_>>(), vec![ID], "{name:?}");
            assert!(service_info(&a).is_ok());
        }
        assert_ne!(describe("A", 1, ID).txt, describe("A", 1, "ffffffffffffffffffffffffffffffff").txt, "another id is another record");
    }

    #[test]
    fn the_phone_lists_the_computer_by_its_name_and_the_host_is_a_plain_dns_label() {
        let a = describe("Ana's MacBook Pro", 3151, ID);
        assert_eq!((a.instance.as_str(), a.host.as_str(), a.port), ("Ana's MacBook Pro", "vibeplay-ana-s-macbook-pro.local.", 3151));
        assert!(a.txt.contains(&("app".to_string(), "vibeplay".to_string())));
        assert!(service_info(&a).is_ok());
        // Windows names are upper case and may have no spaces at all
        assert_eq!(describe("DESKTOP-9F2K", 1, ID).host, "vibeplay-desktop-9f2k.local.");
    }

    #[test]
    fn names_a_dns_label_cannot_carry_still_give_a_valid_unique_host() {
        let arabic = describe("مكتبي", 3151, ID);
        assert_eq!(arabic.instance, "مكتبي", "the phone shows the name as typed");
        assert!(arabic.host.starts_with("vibeplay-host-") && arabic.host.ends_with(".local."), "{}", arabic.host);
        assert_ne!(arabic.host, describe("حاسوبي", 3151, ID).host, "two such computers do not share a host name");
        assert!(service_info(&arabic).is_ok());

        let blank = describe("  \u{7}\n ", 3151, ID);
        assert_eq!(blank.instance, "Vibe Play");
        assert!(blank.host.starts_with("vibeplay-host-"));
        assert!(service_info(&blank).is_ok());
    }

    #[test]
    fn long_names_are_cut_on_a_character_boundary_to_one_dns_label() {
        let name = "é".repeat(100);
        let a = describe(&name, 3151, ID);
        assert!(a.instance.len() <= MAX_INSTANCE_BYTES && a.instance.chars().all(|c| c == 'é'), "{}", a.instance.len());
        let long = describe(&"a".repeat(100), 3151, ID);
        assert!(long.host.len() <= "vibeplay-.local.".len() + MAX_HOST_LABEL_CHARS);
        assert!(service_info(&long).is_ok());
        // an instance name with a dot or backslash is escaped by the responder, not rejected
        assert!(service_info(&describe(r"my.pc\home", 3151, ID)).is_ok());
    }

    #[test]
    fn only_interfaces_a_phone_can_reach_are_announced() {
        for virtual_one in ["vEthernet (WSL (Hyper-V firewall))", "VMware Network Adapter VMnet8", "docker0", "utun3", "awdl0", "bridge100", "br-1a2b3c"] {
            assert!(is_virtual_interface(virtual_one), "{virtual_one}");
        }
        for real in ["Wi-Fi", "Ethernet", "Ethernet 2", "en0", "en1", "eth0", "wlan0"] {
            assert!(!is_virtual_interface(real), "{real}");
        }
    }

    #[test]
    fn advertising_can_be_switched_off() {
        // one test owns the variable
        std::env::remove_var("WAITPLAY_WATCH_BONJOUR");
        assert!(enabled());
        for off in ["0", "off", "FALSE", " no "] {
            std::env::set_var("WAITPLAY_WATCH_BONJOUR", off);
            assert!(!enabled(), "{off:?}");
        }
        std::env::set_var("WAITPLAY_WATCH_BONJOUR", "1");
        assert!(enabled());
        std::env::remove_var("WAITPLAY_WATCH_BONJOUR");
    }
}
