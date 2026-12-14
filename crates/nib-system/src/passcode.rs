//! The device passcode: the PIN of the Paper Pro's key store (OP-TEE, PKCS#11),
//! which also guards the key of the encrypted /home.
//!
//! At boot, `homecryptor.service` runs `homekey load`, which waits on
//! `systemd-ask-password --keyname=userpin --id=homekey`. `pincode-rs login`
//! (reMarkable's agent, in /usr/bin) checks a PIN read from stdin (one line,
//! newline included) against the
//! key store and, when it is right, answers that request: the key loads, the
//! disk is mapped and /home mounts. nib does what xochitl does: hands the PIN
//! to pincode-rs. It never stores it.
//!
//! Too many wrong PINs lock the key store; only the PUK (`pincode-rs reset`,
//! which xochitl offers) opens it again.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};

/// What is left before the key store locks (`pincode-rs query
/// remaining-pin-attempts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempts {
    Several,
    /// One more wrong PIN locks it.
    Last,
    /// Locked: only the PUK opens it.
    Locked,
}

/// The answer to a PIN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    Right,
    Wrong(Attempts),
}

pub trait Passcode: Send {
    /// Characters in the passcode; `None` when none is set.
    fn length(&self) -> io::Result<Option<usize>>;

    /// Shortest and longest passcode the key store takes.
    fn limits(&self) -> io::Result<(usize, usize)>;

    fn attempts(&self) -> io::Result<Attempts>;

    /// Check `pin`. A right one also unlocks /home's key, when the boot waits
    /// for it.
    fn login(&mut self, pin: &str) -> io::Result<Checked>;

    /// Replace the passcode `old` with `new`.
    fn change(&mut self, old: &str, new: &str) -> io::Result<Checked>;
}

/// The real key store, through `pincode-rs`.
#[derive(Debug, Clone)]
pub struct PincodeRs {
    program: String,
}

impl Default for PincodeRs {
    fn default() -> Self {
        Self { program: "/usr/bin/pincode-rs".into() }
    }
}

/// Output of a pincode-rs run: success, and its stdout and stderr.
struct Run {
    ok: bool,
    out: String,
    err: String,
}

impl PincodeRs {
    fn run(&self, args: &[&str], stdin: Option<&str>) -> io::Result<Run> {
        let mut child = Command::new(&self.program)
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // One line, newline included, as xochitl sends it: without the
            // newline the key store refuses the right PIN (checked on the
            // tablet with a known passcode, 2026-12-14).
            pipe.write_all(format!("{text}\n").as_bytes())?;
        }
        let out = child.wait_with_output()?;
        let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        Ok(Run { ok: out.status.success(), out: text(&out.stdout), err: text(&out.stderr) })
    }

    fn query(&self, what: &str) -> io::Result<Run> {
        self.run(&["query", what], None)
    }

    /// A failed check: wrong (and what is left), or an error.
    fn refused(&self, run: Run) -> io::Result<Checked> {
        // pincode-rs prints PKCS#11's description of the error, not its name.
        let said = format!("{} {}", run.err, run.out);
        if said.contains("PinLocked") || said.contains("PIN is locked") {
            return Ok(Checked::Wrong(Attempts::Locked));
        }
        if said.contains("PinIncorrect") || said.contains("PIN is incorrect") {
            return Ok(Checked::Wrong(self.attempts()?));
        }
        Err(io::Error::other(if run.err.is_empty() { "pincode-rs failed".to_string() } else { run.err }))
    }
}

/// Valid PIN text: only what the key store's own screens let you type.
fn plain(pin: &str) -> io::Result<()> {
    match !pin.is_empty() && pin.chars().all(|c| c.is_ascii_digit()) {
        true => Ok(()),
        false => Err(io::Error::new(io::ErrorKind::InvalidInput, "a passcode is digits only")),
    }
}

impl Passcode for PincodeRs {
    fn length(&self) -> io::Result<Option<usize>> {
        let run = self.query("current")?;
        if !run.ok {
            return match run.err.contains("PinNotSet") || run.err.contains("Pin has not been set") {
                true => Ok(None),
                false => Err(io::Error::other(run.err)),
            };
        }
        let n: usize = run.out.parse().map_err(|_| io::Error::other(format!("pincode-rs said {:?}", run.out)))?;
        Ok((n > 0).then_some(n))
    }

    fn limits(&self) -> io::Result<(usize, usize)> {
        let run = self.query("limits")?;
        let parsed = run.out.split_once(',').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)));
        parsed.ok_or_else(|| io::Error::other(format!("pincode-rs said {:?} {:?}", run.out, run.err)))
    }

    fn attempts(&self) -> io::Result<Attempts> {
        let run = self.query("remaining-pin-attempts")?;
        parse_attempts(&run.out).ok_or_else(|| io::Error::other(format!("pincode-rs said {:?} {:?}", run.out, run.err)))
    }

    fn login(&mut self, pin: &str) -> io::Result<Checked> {
        plain(pin)?;
        let run = self.run(&["login"], Some(pin))?;
        if run.ok { Ok(Checked::Right) } else { self.refused(run) }
    }

    fn change(&mut self, old: &str, new: &str) -> io::Result<Checked> {
        plain(old)?;
        plain(new)?;
        // The old one on the command line (pincode-rs has no other way), the
        // new one on stdin (checked on the tablet, 2026-12-14).
        let run = self.run(&["change", "--old", old], Some(new))?;
        if run.ok { Ok(Checked::Right) } else { self.refused(run) }
    }
}

/// Where systemd's password requests wait for an agent.
pub const ASK_DIR: &str = "/run/systemd/ask-password";

/// `homekey load`'s request, which holds up the unlock of /home.
pub const HOMEKEY: &str = "homekey";

/// Answer the password requests waiting in `dir` whose `Id=` is `id`, as a
/// systemd password agent does: `+` and the password, one datagram to each
/// request's socket. Returns how many were answered (0: none waiting yet).
///
/// `pincode-rs login` checks a PIN and keeps it in root's user keyring
/// (`userpin`), but at boot that doesn't reach `homekey`, waiting in
/// `systemd-ask-password` inside homecryptor.service, which can't see that
/// keyring (seen on the tablet, 2026-12-14). So nib answers the request
/// itself, after `login` said the PIN is right; homekey then checks it with
/// the key store again and loads the key.
#[cfg(unix)]
pub fn answer_asks(dir: &std::path::Path, id: &str, password: &str) -> io::Result<usize> {
    let mut answered = 0;
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("ask.") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(str::trim);
        if field("Id") != Some(id) {
            continue;
        }
        let Some(socket) = field("Socket") else { continue };
        let reply = format!("+{password}");
        std::os::unix::net::UnixDatagram::unbound()?.send_to(reply.as_bytes(), socket)?;
        answered += 1;
    }
    Ok(answered)
}

fn parse_attempts(said: &str) -> Option<Attempts> {
    match said.trim().to_ascii_lowercase().as_str() {
        "multiple" => Some(Attempts::Several),
        "single" => Some(Attempts::Last),
        "none" | "locked" => Some(Attempts::Locked),
        _ => None,
    }
}

/// An in-memory key store: `pin` (none when empty), locked after
/// [`FakePasscode::TRIES`] wrong ones in a row.
#[derive(Debug, Clone)]
pub struct FakePasscode {
    pub pin: String,
    pub wrong: u32,
}

impl FakePasscode {
    pub const TRIES: u32 = 5;

    pub fn new(pin: &str) -> Self {
        Self { pin: pin.into(), wrong: 0 }
    }

    fn left(&self) -> Attempts {
        match Self::TRIES.saturating_sub(self.wrong) {
            0 => Attempts::Locked,
            1 => Attempts::Last,
            _ => Attempts::Several,
        }
    }

    fn check(&mut self, pin: &str) -> Checked {
        if self.left() == Attempts::Locked {
            return Checked::Wrong(Attempts::Locked);
        }
        if pin == self.pin {
            self.wrong = 0;
            return Checked::Right;
        }
        self.wrong += 1;
        Checked::Wrong(self.left())
    }
}

impl Passcode for FakePasscode {
    fn length(&self) -> io::Result<Option<usize>> {
        Ok((!self.pin.is_empty()).then_some(self.pin.len()))
    }

    fn limits(&self) -> io::Result<(usize, usize)> {
        Ok((4, 128))
    }

    fn attempts(&self) -> io::Result<Attempts> {
        Ok(self.left())
    }

    fn login(&mut self, pin: &str) -> io::Result<Checked> {
        plain(pin)?;
        Ok(self.check(pin))
    }

    fn change(&mut self, old: &str, new: &str) -> io::Result<Checked> {
        plain(old)?;
        plain(new)?;
        let checked = self.check(old);
        if checked == Checked::Right {
            self.pin = new.into();
        }
        Ok(checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_from_pincode_rs() {
        assert_eq!(parse_attempts("multiple\n"), Some(Attempts::Several));
        assert_eq!(parse_attempts("Single"), Some(Attempts::Last));
        assert_eq!(parse_attempts("none"), Some(Attempts::Locked));
        assert_eq!(parse_attempts(""), None);
    }

    #[test]
    fn the_fake_locks_after_wrong_tries() {
        let mut p = FakePasscode::new("1234");
        assert_eq!(p.length().unwrap(), Some(4));
        assert_eq!(p.login("1111").unwrap(), Checked::Wrong(Attempts::Several));
        assert_eq!(p.login("1234").unwrap(), Checked::Right, "a right one resets the count");
        for _ in 0..FakePasscode::TRIES - 1 {
            p.login("0000").unwrap();
        }
        assert_eq!(p.attempts().unwrap(), Attempts::Last);
        assert_eq!(p.login("0000").unwrap(), Checked::Wrong(Attempts::Locked));
        assert_eq!(p.login("1234").unwrap(), Checked::Wrong(Attempts::Locked), "locked stays locked");
        assert!(p.login("12a4").is_err(), "digits only");
    }

    #[test]
    fn the_fake_changes_only_with_the_old_one() {
        let mut p = FakePasscode::new("1234");
        assert_eq!(p.change("9999", "5678").unwrap(), Checked::Wrong(Attempts::Several));
        assert_eq!(p.change("1234", "567890").unwrap(), Checked::Right);
        assert_eq!(p.length().unwrap(), Some(6));
        assert_eq!(p.login("567890").unwrap(), Checked::Right);
    }

    #[cfg(unix)]
    #[test]
    fn answers_only_its_request() {
        use std::os::unix::net::UnixDatagram;
        let dir = std::env::temp_dir().join(format!("nib-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ask = |n: &str, id: &str| {
            let sock = dir.join(format!("sck.{n}"));
            let rx = UnixDatagram::bind(&sock).unwrap();
            rx.set_read_timeout(Some(std::time::Duration::from_millis(200))).unwrap();
            let file = format!("[Ask]\nPID=1\nSocket={}\nAcceptCached=1\nEcho=0\nNotAfter=0\nSilent=0\nId={id}\n", sock.display());
            std::fs::write(dir.join(format!("ask.{n}")), file).unwrap();
            rx
        };
        let home = ask("1", HOMEKEY);
        let other = ask("2", "cryptsetup:swap");
        assert_eq!(answer_asks(&dir, HOMEKEY, "12345678").unwrap(), 1);
        let mut buf = [0u8; 64];
        let n = home.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"+12345678");
        assert!(other.recv(&mut buf).is_err(), "another request is left alone");
        assert_eq!(answer_asks(&dir.join("missing"), HOMEKEY, "1").unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stand-in pincode-rs: a script answering like the real one, which
    /// takes a PIN only with its newline.
    #[cfg(unix)]
    #[test]
    fn pincode_rs_answers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("nib-pincode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("pincode-rs");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             'query current') echo 4 ;;\n\
             'query limits') echo 4,128 ;;\n\
             'query remaining-pin-attempts') echo multiple ;;\n\
             'login ') [ \"$(cat; echo x)\" = '1234\nx' ] && exit 0; echo 'Login err: Function::Login: PKCS11 error: The specified PIN is incorrect, i.e., does not match' >&2; exit 1 ;;\n\
             'change --old') [ \"$3\" = 1234 ] || { echo 'Login err: PinIncorrect' >&2; exit 1; }; [ \"$(cat; echo x)\" = '5678\nx' ] ;;\n\
             esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut p = PincodeRs { program: script.to_string_lossy().into() };
        assert_eq!(p.length().unwrap(), Some(4));
        assert_eq!(p.limits().unwrap(), (4, 128));
        assert_eq!(p.login("1234").unwrap(), Checked::Right);
        assert_eq!(p.login("4321").unwrap(), Checked::Wrong(Attempts::Several));
        assert_eq!(p.change("1234", "5678").unwrap(), Checked::Right, "the new one goes on stdin");
        assert_eq!(p.change("0000", "5678").unwrap(), Checked::Wrong(Attempts::Several));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
