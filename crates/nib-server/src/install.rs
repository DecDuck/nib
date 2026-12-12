//! Setting a tablet up over USB with one command, no typing on the tablet.
//!
//! A signed-in user asks for an install link (`POST /devices/install`). The
//! link is a device code approved ahead of time, so it lasts as long as one
//! (10 minutes) and works once. They run, on a computer with the tablet
//! plugged in:
//!
//! ```sh
//! curl -fsSL <link> | ssh root@10.11.99.1 sh
//! ```
//!
//! The computer fetches the script (the tablet may have no network of its
//! own) and the tablet runs it. The script writes the tablet's account file,
//! with this server's address and a new device token in it, and installs nib
//! itself when the server has a tablet bundle (`NIB_TABLET_BUNDLE`). The token
//! is made when the link is fetched, so a link that was never used leaves
//! nothing behind.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use oasgen::oasgen;

use crate::auth::CurrentUser;
use crate::devices::{self, CODE_MINUTES};
use crate::error::ApiError;
use crate::models::{InstallLink, InstallRequest};
use crate::state::AppState;

/// The tablet's address over USB.
pub const USB_HOST: &str = "root@10.11.99.1";
/// Where nib lives on the tablet (as `scripts/tablet/deploy.sh` puts it).
const DIR: &str = "/home/root/nib";

/// Make an install link and the commands that run it.
#[oasgen(operation_id = "create_install_link", tags("devices"))]
pub async fn create_install_link(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<InstallRequest>,
) -> Result<Json<InstallLink>, ApiError> {
    let label = req.label.as_deref().map(str::trim).filter(|l| !l.is_empty()).unwrap_or("Paper Pro");
    if label.chars().count() > 64 {
        return Err(ApiError::BadRequest("label must be at most 64 characters".into()));
    }
    let (secret, _) = devices::insert_code(&state.db, label, Some(me.user.id)).await?;
    let url = format!("{}{}/install/{secret}", state.public_url, crate::BASE);
    let pipe = format!("curl -fsSL {url} | ssh {USB_HOST} sh");
    Ok(Json(InstallLink {
        // cmd's pipe passes bytes through untouched; Windows PowerShell 5's doesn't.
        command_windows: format!("cmd /c \"{pipe}\""),
        command: pipe,
        url,
        expires_in: (CODE_MINUTES * 60) as u32,
        installs_nib: state.tablet_bundle.is_some(),
    }))
}

/// The install script for a link, once. Not in the API spec: it is shell, for
/// `sh` on the tablet. A used or expired link gets a 404 (so `curl -f` stops).
pub async fn install_script(State(state): State<AppState>, Path(secret): Path<String>) -> Response {
    let shell = |status: StatusCode, body: String| {
        (status, [(header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8")], body).into_response()
    };
    let redeemed = match devices::redeem(&state.db, &secret).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let Some((token, user, label)) = redeemed else {
        return shell(
            StatusCode::NOT_FOUND,
            "echo 'nib: this install link has expired or was used already: make a new one' >&2\nexit 1\n".into(),
        );
    };
    let bundle = match &state.tablet_bundle {
        Some(path) => match tokio::fs::read(path).await {
            Ok(bytes) => Some(bytes),
            Err(e) => return ApiError::Internal(format!("reading NIB_TABLET_BUNDLE {}: {e}", path.display())).into_response(),
        },
        None => None,
    };
    shell(StatusCode::OK, script(&state.public_url, &token, &user.email, &label, bundle.as_deref()))
}

/// The script: install the bundle (a .tar.gz of what `deploy.sh` copies) if
/// there is one, then write the account file nib reads at startup.
pub fn script(server: &str, token: &str, email: &str, label: &str, bundle: Option<&[u8]>) -> String {
    let mut s = format!(
        "#!/bin/sh\n\
         # nib: set up {label} for {email} on {server}. Runs on the tablet, e.g.\n\
         #   curl -fsSL <install link> | ssh {USB_HOST} sh\n\
         set -eu\n\
         DIR={DIR}\n\
         mkdir -p \"$DIR/data\"\n",
        label = one_line(label),
        email = one_line(email),
        server = one_line(server),
    );
    if let Some(bundle) = bundle {
        // Unpacked beside the old files, then moved over them: renaming works
        // even while the old binary runs ("Text file busy" otherwise).
        s.push_str(
            "echo 'nib: installing'\n\
             tmp=$(mktemp -d \"$DIR/.install.XXXXXX\")\n\
             base64 -d <<'NIB_BUNDLE' | tar -xzf - -C \"$tmp\"\n",
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(bundle);
        // Short lines: some base64 decoders choke on one huge line.
        for chunk in encoded.as_bytes().chunks(76) {
            s.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
            s.push('\n');
        }
        s.push_str(
            "NIB_BUNDLE\n\
             chmod +x \"$tmp\"/* 2>/dev/null || true\n\
             mv -f \"$tmp\"/* \"$DIR\"/\n\
             rmdir \"$tmp\"\n",
        );
    }
    // The account file: only this user can read the token.
    s.push_str(&format!(
        "umask 077\n\
         cat > \"$DIR/data/.account\" <<'NIB_ACCOUNT'\n\
         server={server}\n\
         token={token}\n\
         NIB_ACCOUNT\n\
         echo {done}\n\
         if command -v pgrep >/dev/null && pgrep nib-tablet >/dev/null; then echo 'nib: open Settings > Sync & account on the tablet (or restart nib) to use it'; fi\n",
        server = one_line(server),
        token = one_line(token),
        done = sh_quote(&format!("nib: signed in to {} as {}", one_line(server), one_line(email))),
    ));
    s
}

/// Control characters (newlines above all) out: values go into comments and
/// heredoc lines, which a newline would break out of.
fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// `s` as one single-quoted shell word.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cannot_escape_the_script() {
        let s = script("https://nib.example.com", "nib_abc", "o'neil\n$(reboot)@example.com", "Tab\nlet", None);
        assert!(s.contains("echo 'nib: signed in to https://nib.example.com as o'\\''neil$(reboot)@example.com'"));
        // No line starts with injected text.
        assert!(!s.lines().any(|l| l.starts_with("$(reboot)") || l.starts_with("let")));
        assert!(s.contains("server=https://nib.example.com\ntoken=nib_abc\nNIB_ACCOUNT\n"));
        assert!(!s.contains("NIB_BUNDLE"));
    }

    #[test]
    fn bundle_is_embedded_in_short_lines() {
        let s = script("http://x", "t", "a@b", "l", Some(&[7u8; 200]));
        let body: Vec<&str> = s.lines().skip_while(|l| !l.starts_with("base64 -d")).skip(1).take_while(|l| *l != "NIB_BUNDLE").collect();
        assert!(body.iter().all(|l| l.len() <= 76));
        let decoded = base64::engine::general_purpose::STANDARD.decode(body.concat()).unwrap();
        assert_eq!(decoded, vec![7u8; 200]);
    }
}
