//! prowl: a token-lean browser MCP server. Local apps open freely; any other site only
//! after the user allows it.

mod browser;
mod cdp;
mod config;
mod consent;
mod fetch;
mod format;
mod js;
mod keys;
mod mcp;
mod network;
mod process;
mod sites;
mod tools;

#[cfg(test)]
mod e2e;

use std::process::ExitCode;
use std::sync::Arc;

use tokio::sync::Mutex;

use browser::{Browser, Options};
use config::Config;
use sites::Sites;

const HELP: &str = "prowl: token-lean browser MCP server, spoken over stdio by an MCP client.

Usage:
  prowl            serve MCP on stdio
  prowl install    download prowl's browser now, instead of on the first page it opens

prowl drives its own copy of Chrome for Testing. It downloads one checked version on first
use, into PROWL_HOME (default: ~/.prowl).

Settings (environment):
  PROWL_ALLOW           sites always allowed besides local ones, comma separated
  PROWL_HEADED          1 starts with the browser window shown
  PROWL_PROFILE_DIR     browser profile kept between sessions (default: PROWL_HOME/profile)
  PROWL_DOWNLOADS_DIR   where downloads are saved (default: PROWL_HOME/downloads)
  PROWL_UPLOAD_DIR      the only folder act_page upload may read files from (default: the working directory)
  PROWL_HOME            prowl's folder (default: ~/.prowl)

Options:
  --version   print the version
  --help      print this help

https://github.com/RedFoxxo/prowl";

// One thread: prowl waits on stdio and on the browser.
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => serve().await,
        Some("install") => install().await,
        Some("--version" | "-V") => {
            println!("prowl {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!(
                "prowl: unknown command \"{other}\". Usage: prowl (MCP server on stdio) | prowl install | prowl --help"
            );
            ExitCode::FAILURE
        }
    }
}

/// aws-lc-rs: the browser download's TLS prefers post-quantum key exchange (X25519MLKEM768).
fn install_tls() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .expect("no other TLS provider is installed");
    });
}

async fn serve() -> ExitCode {
    install_tls();
    let home = match fetch::home() {
        Ok(home) => home,
        Err(why) => {
            eprintln!("prowl: fatal: {why}");
            return ExitCode::FAILURE;
        }
    };
    let config = Config::load(|name| std::env::var(name).ok(), home);
    let sites = Sites::new(&config.allow);
    for why in sites.dropped() {
        eprintln!("prowl: PROWL_ALLOW entry ignored: {why}");
    }
    let allowed = sites.always().to_vec();
    let browser = Browser::new(
        sites,
        Options {
            profile_dir: Some(config.profile_dir),
            downloads_dir: Some(config.downloads_dir),
            upload_dir: config.upload_dir,
            headed: config.headed,
            args: Vec::new(),
            screen: None,
        },
    );
    let browser = Arc::new(Mutex::new(browser));
    let always = if allowed.is_empty() {
        String::new()
    } else {
        format!("; always allowed: {}", allowed.join(", "))
    };
    eprintln!("prowl: ready on stdio{always}");
    tokio::select! {
        () = mcp::serve(browser.clone()) => {}
        () = stopped() => {}
    }
    // Closing the browser flushes the profile, so logins survive to the next session. A call
    // still running gets a moment to end first.
    let mut browser =
        match tokio::time::timeout(std::time::Duration::from_secs(10), browser.lock()).await {
            Ok(browser) => browser,
            Err(_) => return ExitCode::SUCCESS,
        };
    browser.close().await;
    ExitCode::SUCCESS
}

/// Ctrl+C, or SIGTERM on Unix.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// `prowl install`: installers run it, so the first page does not wait for a download.
async fn install() -> ExitCode {
    install_tls();
    match fetch::chrome().await {
        Ok(program) => {
            println!("{}", program.display());
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("prowl: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tls_prefers_post_quantum_key_exchange() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }
}
