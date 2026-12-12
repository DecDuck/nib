//! Telling tablets on the same network where nib is, so nobody types the
//! address: mDNS (Bonjour) service `_nib._tcp`, with `PUBLIC_URL` in a `url`
//! TXT record. The tablet's Settings > Sync & account lists what it finds
//! (`nib-tablet/src/discover.rs`).
//!
//! Off unless `NIB_MDNS` is set: it only helps a server on the tablet's own
//! network (at home, on a NAS), and multicast goes nowhere from a cluster or
//! a Docker bridge network.

use mdns_sd::{ServiceDaemon, ServiceInfo};

/// The service type; the tablet looks for the same.
pub const SERVICE: &str = "_nib._tcp.local.";
/// The TXT key with the address people (and tablets) reach nib at.
pub const URL_KEY: &str = "url";

/// Advertise `public_url` until the returned daemon is dropped. `port` is the
/// server's own (the SRV record's); tablets use the `url`.
pub fn advertise(public_url: &str, port: u16) -> Result<ServiceDaemon, String> {
    let daemon = ServiceDaemon::new().map_err(|e| format!("mDNS: {e}"))?;
    let shown = public_url.split_once("://").map_or(public_url, |(_, rest)| rest);
    // A host name of letters, digits and dashes, unique enough on one network.
    let host: String = shown.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let info = ServiceInfo::new(
        SERVICE,
        &format!("nib on {shown}"),
        &format!("nib-{host}.local."),
        (),
        port,
        &[(URL_KEY, public_url)][..],
    )
    .map_err(|e| format!("mDNS: {e}"))?
    .enable_addr_auto();
    daemon.register(info).map_err(|e| format!("mDNS: {e}"))?;
    Ok(daemon)
}
