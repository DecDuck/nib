//! Finding nib servers on the tablet's network, so nobody types an address:
//! the mDNS (Bonjour) service a server advertises with `NIB_MDNS` set
//! (nib-server's `discovery.rs`), with its address in a `url` TXT record.

use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};

use crate::cloud;

/// What nib-server advertises.
const SERVICE: &str = "_nib._tcp.local.";
const URL_KEY: &str = "url";
/// How long one look lasts.
const LOOK: Duration = Duration::from_secs(5);

/// Look for servers for a few seconds on a thread of its own. Each address
/// found comes once on the receiver (as [`cloud::normalize_server`] gives
/// it), which closes when the look is over.
pub fn look() -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("nib-discover".into()).spawn(move || {
        let daemon = match ServiceDaemon::new() {
            Ok(d) => d,
            Err(e) => return eprintln!("nib-tablet: mDNS: {e}"),
        };
        let events = match daemon.browse(SERVICE) {
            Ok(r) => r,
            Err(e) => return eprintln!("nib-tablet: mDNS: {e}"),
        };
        let end = Instant::now() + LOOK;
        let mut seen = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Ok(event) = events.recv_timeout(left) else { break };
            let ServiceEvent::ServiceResolved(service) = event else { continue };
            let Some(url) = service.get_property_val_str(URL_KEY).and_then(cloud::normalize_server) else { continue };
            if !seen.contains(&url) {
                seen.push(url.clone());
                if tx.send(url).is_err() {
                    break;
                }
            }
        }
        let _ = daemon.shutdown();
    });
    if let Err(e) = spawned {
        eprintln!("nib-tablet: mDNS: {e}");
    }
    rx
}
