use std::error::Error;
use std::io::BufRead;
use std::path::Path;

use pact_core::signing_key_from_text;
use pact_server::auth::Role;
use pact_server::{AppState, db, router, web};

const USAGE: &str = "\
usage:
  pact-server serve <db> <config-key> <listen-address> [<dashboard-dir>]
      e.g. serve pact.db config.key 127.0.0.1:8080 target/dx/pact-web/release/web/public
  pact-server add-user <db> <name> <approver|member>     password read from standard input";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["serve", db, key, listen] => serve(Path::new(db), Path::new(key), listen, None),
        ["serve", db, key, listen, web] => {
            serve(Path::new(db), Path::new(key), listen, Some(Path::new(web)))
        }
        ["add-user", db, name, role] => add_user(Path::new(db), name, role),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn serve(
    db_path: &Path,
    key_path: &Path,
    listen: &str,
    dashboard: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    let key_text =
        std::fs::read_to_string(key_path).map_err(|e| format!("{}: {e}", key_path.display()))?;
    let key = signing_key_from_text(&key_text)?;
    let state = AppState::new(db::open(db_path)?, key)?;
    let app = match dashboard {
        Some(dir) => {
            if !dir.join("index.html").exists() {
                return Err(format!("{} has no index.html", dir.display()).into());
            }
            web::with_dashboard(router(state), dir)
        }
        None => router(state),
    };

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(listen).await?;
        println!("listening on {listen}");
        // With each connection's address, for slowing down password guessing.
        let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
        Ok(())
    })
}

fn add_user(db_path: &Path, name: &str, role: &str) -> Result<(), Box<dyn Error>> {
    let role = Role::parse(role).ok_or("role must be approver or member")?;
    let mut password = String::new();
    std::io::stdin().lock().read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    let id = db::add_user(&db::open(db_path)?, name, password, role)?;
    println!("added {name} as {} (id {id})", role.as_str());
    Ok(())
}
