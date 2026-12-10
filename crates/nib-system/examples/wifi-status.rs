//! Read-only Wi-Fi check on the tablet: prints NetworkManager's state and the
//! networks in range, without changing anything.
//!
//! cargo build -p nib-system --features networkmanager --example wifi-status --target aarch64-unknown-linux-gnu

fn main() -> std::io::Result<()> {
    use nib_system::Wifi as _;
    let mut wifi = nib_system::NmWifi::connect()?;
    println!("state: {:?}", wifi.state()?);
    for n in wifi.networks()? {
        println!("{:>3}%  {}{}{}  {}", n.strength, if n.secure { "secure " } else { "open   " }, if n.saved { "saved " } else { "      " }, if n.active { "active" } else { "      " }, n.ssid);
    }
    Ok(())
}
