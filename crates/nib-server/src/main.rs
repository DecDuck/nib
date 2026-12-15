//! `nib-server`: serve the API (the default), or manage users (`add-user`, `set-password`).
//!
//! Configuration is from the environment (or a `.env` file in the working
//! directory): `DATABASE_URL`, `BIND_ADDR`, `PUBLIC_URL`, `NIB_TABLET_BUNDLE`,
//! `NIB_DEV_UPDATES` (publishing tablet builds, see `updates.rs`), `NIB_AI_CONFIG`
//! (the language models, see `ai.rs`), `OUTLINE_URL` and `OUTLINE_API_KEY`
//! (an Outline wiki to read, see `outline.rs`), `MYSCRIPT_APPLICATION_KEY` and
//! `MYSCRIPT_HMAC_KEY` (handwriting recognition, see `handwriting.rs`).

use std::io::BufRead;
use std::net::SocketAddr;

use nib_server::error::ApiError;
use nib_server::models::Role;
use nib_server::state::AppState;
use nib_server::{MIGRATOR, router, users};
use sqlx::PgPool;
use tokio::net::TcpListener;

const USAGE: &str = "usage:
  nib-server                                   serve the API
  nib-server add-user <email> <name> [--admin] [--if-missing]
                                               add a user (--if-missing: no error if
                                               the email already has an account)
  nib-server set-password <email>              give a user a new password, ending their
                                               password sign-ins (not their devices)
The password is read from NIB_PASSWORD or the first line of stdin.";

fn main() {
    // Before the runtime starts any threads (see `load_dotenv`).
    load_dotenv();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let runtime = tokio::runtime::Runtime::new().expect("failed to start the tokio runtime");
    let result = runtime.block_on(async {
        match args.first().map(String::as_str) {
            None | Some("serve") => serve().await,
            Some("add-user") => add_user(&args[1..]).await,
            Some("set-password") => set_password(&args[1..]).await,
            Some(_) => Err(USAGE.to_string()),
        }
    });
    if let Err(e) = result {
        eprintln!("nib-server: {e}");
        std::process::exit(1);
    }
}

async fn connect() -> Result<PgPool, String> {
    let url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is not set (see .env.example)".to_string())?;
    let db = PgPool::connect(&url).await.map_err(|e| format!("connecting to the database: {e}"))?;
    MIGRATOR.run(&db).await.map_err(|e| format!("migrating the database: {e}"))?;
    Ok(db)
}

async fn serve() -> Result<(), String> {
    let addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_string())
        .parse()
        .map_err(|e| format!("invalid BIND_ADDR: {e}"))?;
    let public_url = std::env::var("PUBLIC_URL").unwrap_or_else(|_| format!("http://{addr}"));
    let mut state = AppState::new(connect().await?, public_url);
    let dev = std::env::var("NIB_DEV_UPDATES").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
    let updates = nib_server::updates::Updates::new(std::env::var_os("NIB_TABLET_BUNDLE").map(Into::into), dev);
    updates.load().await?;
    match updates.current() {
        Some(b) => eprintln!("nib-server: tablet build {} ({} bytes)", b.version, b.size),
        None if dev => eprintln!("nib-server: no tablet build yet; publish one with scripts/tablet/publish.sh"),
        None => {}
    }
    if dev {
        eprintln!("nib-server: NIB_DEV_UPDATES is on: admins can publish tablet builds");
    }
    state.updates = std::sync::Arc::new(updates);
    state.ai = std::sync::Arc::new(nib_server::ai::Ai::from_env()?);
    for warning in &state.ai.skipped {
        eprintln!("nib-server: AI: {warning}");
    }
    let models = state.ai.list();
    if models.is_empty() {
        eprintln!("nib-server: no AI models set up (NIB_AI_CONFIG): the Ask brush can't answer");
    } else {
        eprintln!("nib-server: AI models: {}", models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(", "));
    }
    state.outline = nib_server::outline::Outline::from_env().map(std::sync::Arc::new);
    match &state.outline {
        Some(o) => eprintln!("nib-server: Outline: {}", o.address()),
        None => eprintln!("nib-server: no Outline wiki set up (OUTLINE_URL, OUTLINE_API_KEY)"),
    }
    state.myscript = nib_server::handwriting::MyScript::from_env().map(std::sync::Arc::new);
    match (&state.myscript, state.ai.handwriting()) {
        (Some(m), _) => eprintln!("nib-server: handwriting: MyScript ({})", m.lang()),
        (None, Some(model)) => eprintln!("nib-server: handwriting: {} (no MyScript keys)", model.key),
        (None, None) => eprintln!("nib-server: handwriting: the Ask model, if any (no MyScript keys, no AI handwriting model)"),
    }
    let db = state.db.clone();
    tokio::spawn(async move {
        // Synced contents no file uses any more, hourly.
        let mut hourly = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            hourly.tick().await;
            match nib_server::sync::collect_garbage(&db).await {
                Ok(0) => {}
                Ok(n) => eprintln!("nib-server: sync: deleted {n} unused file contents"),
                Err(e) => eprintln!("nib-server: sync: deleting unused file contents: {e}"),
            }
        }
    });
    let app = router(state);
    let listener = TcpListener::bind(addr).await.map_err(|e| format!("binding {addr}: {e}"))?;
    eprintln!("nib-server listening on http://{addr}{} (spec at {}/openapi.json)", nib_server::BASE, nib_server::BASE);
    axum::serve(listener, app).await.map_err(|e| format!("server error: {e}"))
}

/// From `NIB_PASSWORD`, or the first line of stdin.
fn read_password() -> Result<String, String> {
    if let Ok(p) = std::env::var("NIB_PASSWORD") {
        return Ok(p);
    }
    eprintln!("password:");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

async fn set_password(args: &[String]) -> Result<(), String> {
    let [email] = args else { return Err(USAGE.to_string()) };
    let password = read_password()?;
    let db = connect().await?;
    let id = sqlx::query_scalar!("select id from users where email = $1", email.trim().to_lowercase())
        .fetch_optional(&db)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no user {email}"))?;
    let ended = users::update_password(&db, id, &password, None).await.map_err(|e| format!("{e:?}"))?.unwrap_or(0);
    eprintln!("new password for {email}; {ended} password sign-in(s) ended");
    Ok(())
}

async fn add_user(args: &[String]) -> Result<(), String> {
    let admin = args.iter().any(|a| a == "--admin");
    // The Helm chart's bootstrap admin runs this at every start.
    let if_missing = args.iter().any(|a| a == "--if-missing");
    let rest: Vec<&String> = args.iter().filter(|a| *a != "--admin" && *a != "--if-missing").collect();
    let [email, name] = rest[..] else { return Err(USAGE.to_string()) };
    let password = read_password()?;
    let role = if admin { Role::Admin } else { Role::User };
    match users::create(&connect().await?, email, name, &password, role).await {
        Ok(user) => eprintln!("added {} ({:?})", user.email, user.role),
        Err(ApiError::Conflict(msg)) if if_missing => eprintln!("{msg}: left as it is"),
        Err(e) => return Err(format!("{e:?}")),
    }
    Ok(())
}

/// Set variables from `./.env` that aren't set already. Just `KEY=value`
/// lines; `#` starts a comment.
fn load_dotenv() {
    let Ok(text) = std::fs::read_to_string(".env") else { return };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if std::env::var_os(key).is_none() {
                // SAFETY: only called at the top of `main`, before any other thread exists.
                unsafe { std::env::set_var(key, value.trim()) };
            }
        }
    }
}
