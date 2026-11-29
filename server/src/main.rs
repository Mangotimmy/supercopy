//! `supercopy-license` entry point.
//!
//! ```text
//! supercopy-license [serve]                          run the HTTP server
//! supercopy-license gen-key --product <id> [--out d] create a product key pair
//! supercopy-license admin …                          manage products and licences (see --help)
//! supercopy-license --help | --version
//! ```
//!
//! TLS is intentionally absent: terminate it with a reverse proxy (see the
//! Docker/Caddy deployment in `server/docker-compose.yml`).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use supercopy_license::config::Config;
use supercopy_license::http;
use supercopy_license::keystore::Keystore;
use supercopy_license::{shutdown, sign, util, AppState, VERSION};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("serve") => serve(),
        Some("gen-key") => gen_key(&args[1..]),
        Some("admin") => admin(&args[1..]),
        Some("healthcheck") => healthcheck(),
        Some("--help") | Some("-h") | Some("help") => {
            print_help();
            0
        }
        Some("--version") | Some("-V") => {
            println!("supercopy-license {}", VERSION);
            0
        }
        Some(other) => {
            eprintln!("supercopy-license: unknown command '{}'", other);
            eprintln!("run `supercopy-license --help` for usage");
            2
        }
    };
    ExitCode::from(code)
}

/// Container healthcheck: a tiny HTTP GET against `/healthz` on the local
/// listener, so the slim runtime image needs neither curl nor wget.
fn healthcheck() -> u8 {
    let listen = std::env::var("LICENSE_LISTEN")
        .unwrap_or_else(|_| supercopy_license::config::DEFAULT_LISTEN.to_string());
    let port = listen
        .rsplit(':')
        .next()
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(8080);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return 1;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let request = b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    if stream.write_all(request).is_err() {
        return 1;
    }
    let mut buffer = [0u8; 64];
    match stream.read(&mut buffer) {
        Ok(read) if read >= 12 => {
            let head = String::from_utf8_lossy(&buffer[..read]);
            if head.starts_with("HTTP/1.1 200") {
                0
            } else {
                1
            }
        }
        _ => 1,
    }
}

fn serve() -> u8 {
    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("supercopy-license: configuration error: {}", error);
            eprintln!("see server/README.md for the required environment variables");
            return 2;
        }
    };

    let state = match AppState::bootstrap(cfg.clone()) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("supercopy-license: startup failed: {}", error);
            return 1;
        }
    };

    let listener = match TcpListener::bind(cfg.listen.as_str()) {
        Ok(listener) => listener,
        Err(error) => {
            state
                .log
                .error(&format!("could not listen on '{}': {}", cfg.listen, error));
            return 1;
        }
    };
    let mut server_config = http::ServerConfig::from_config(&cfg);
    let tls_enabled = if let (Some(cert), Some(key)) = (&cfg.tls_cert_path, &cfg.tls_key_path) {
        server_config = match server_config.with_tls_pem(cert, key) {
            Ok(c) => c,
            Err(error) => {
                state.log.error(&format!("TLS configuration failed: {}", error));
                return 1;
            }
        };
        true
    } else {
        false
    };
    let mut server = match http::start(listener, state.clone(), server_config) {
        Ok(server) => server,
        Err(error) => {
            state
                .log
                .error(&format!("could not start the HTTP server: {}", error));
            return 1;
        }
    };

    if tls_enabled {
        state.log.info(&format!(
            "listening on https://{} (native rustls TLS enabled; Admin Web UI at /admin)",
            server.addr()
        ));
    } else {
        state.log.info(&format!(
            "listening on http://{} (plain HTTP/1.1 — set LICENSE_TLS_CERT & LICENSE_TLS_KEY for native HTTPS; Admin Web UI at /admin)",
            server.addr()
        ));
    }
    state.log.info(&format!(
        "rate limits: {} activate/refresh per minute per IP, {} per hour per email",
        cfg.rate_ip_per_min, cfg.rate_email_per_hour
    ));

    let flag = Arc::new(AtomicBool::new(false));
    if let Err(error) = shutdown::install(flag.clone()) {
        state.log.warn(&format!(
            "could not install the shutdown handler ({}); Ctrl-C will terminate without draining",
            error
        ));
    }

    while !flag.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
    }
    state.log.info("shutdown requested; draining connections");
    server.stop();
    state.log.info("shutdown complete");
    0
}

fn gen_key(args: &[String]) -> u8 {
    let mut product: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--product" => {
                index += 1;
                product = args.get(index).cloned();
            }
            "--out" => {
                index += 1;
                out_dir = args.get(index).cloned();
            }
            other => {
                eprintln!("gen-key: unexpected argument '{}'", other);
                return 2;
            }
        }
        index += 1;
    }

    let Some(product) = product else {
        eprintln!("gen-key: --product <id> is required");
        return 2;
    };
    if !util::valid_product_id(&product) {
        eprintln!(
            "gen-key: invalid product id '{}' (lowercase letters, digits, '.', '_' or '-')",
            product
        );
        return 2;
    }
    let dir = out_dir
        .or_else(|| std::env::var("LICENSE_KEY_DIR").ok())
        .unwrap_or_else(|| "keys".to_string());

    let keystore = match Keystore::new(&dir) {
        Ok(keystore) => keystore,
        Err(error) => {
            eprintln!("gen-key: cannot open key directory '{}': {}", dir, error);
            return 1;
        }
    };
    let generated = match sign::generate_key() {
        Ok(generated) => generated,
        Err(error) => {
            eprintln!("gen-key: key generation failed: {}", error);
            return 1;
        }
    };
    if let Err(error) = keystore.write_key(&product, &generated) {
        eprintln!("gen-key: cannot write the key pair: {}", error);
        return 1;
    }

    println!("product: {}", product);
    println!("algorithm: {}", sign::ALGORITHM);
    println!("key_id: {}", generated.key_id);
    println!(
        "private_key: {}",
        keystore.private_path(&product, &generated.key_id).display()
    );
    println!(
        "public_key_file: {}",
        keystore.public_path(&product, &generated.key_id).display()
    );
    println!("public_key: {}", generated.public_key_b64);
    println!(
        "public_key_fingerprint: {}",
        sign::public_key_fingerprint(&generated.public_key_b64)
    );
    println!("public_key_pem:");
    print!("{}", generated.public_pem);
    println!();
    println!(
        "# Embed public_key_pem (or the base64url public_key) in the {} app.",
        product
    );
    println!("# The private key file must never be committed or shipped.");
    0
}

/// Admin command-line UI for the licence backend.
///
/// Everything an operator needs day to day without hand-writing `curl`: list products, issue,
/// list, revoke, re-seat and erase licences. All calls go through the same `/v1/admin/*` HTTP API
/// the server exposes, so the CLI and any future web panel share one code path and one token.
fn admin(args: &[String]) -> u8 {
    const USAGE: &str = "\
USAGE:
    supercopy-license admin products list
    supercopy-license admin products create <id> [--display-name <name>] [--max-devices <n>] [--tier <tier>]
    supercopy-license admin keys list [--product <id>] [--email <address>]
    supercopy-license admin keys issue --product <id> --email <address> [--tier <tier>] [--max-devices <n>]
    supercopy-license admin keys revoke <license_uuid> [--reason <text>]
    supercopy-license admin keys reseat <license_uuid> [--device-uuid <uuid>]
    supercopy-license admin keys erase  <license_uuid>
    supercopy-license admin releases add --product <id> --version <v> --url <url> --sha256 <hex>
                                       [--channel stable|beta] [--notes-url <url>] [--min-version <v>]
    supercopy-license admin status

Server and credentials come from the same environment variables as `serve`:
    LICENSE_URL          base URL of the running server (default http://127.0.0.1:8080)
    LICENSE_ADMIN_TOKEN  bearer token (required)";

    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        println!("{USAGE}");
        return if args.is_empty() { 2 } else { 0 };
    }

    let token = match std::env::var("LICENSE_ADMIN_TOKEN") {
        Ok(value) if value.trim().len() >= 16 => value,
        _ => {
            eprintln!("admin: LICENSE_ADMIN_TOKEN is required and must be at least 16 characters");
            return 2;
        }
    };
    let base = std::env::var("LICENSE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8080".to_string());
    let base = base.trim_end_matches('/').to_string();

    // Parse `--flag value` pairs shared by most subcommands.
    let mut positional: Vec<String> = Vec::new();
    let mut flags: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if let Some(name) = arg.strip_prefix("--") {
            let value = args.get(index + 1).cloned().unwrap_or_default();
            flags.insert(name.to_string(), value);
            index += 2;
        } else {
            positional.push(arg.clone());
            index += 1;
        }
    }

    let flag = |name: &str| -> Option<&str> { flags.get(name).map(String::as_str) };
    let required = |name: &str| -> Result<&str, u8> {
        match flag(name) {
            Some(value) if !value.trim().is_empty() => Ok(value),
            _ => {
                eprintln!("admin: --{name} is required");
                Err(2)
            }
        }
    };

    // Dispatch on `<resource> <action>`; `status` needs no action.
    let (resource, action) = match (positional.first(), positional.get(1)) {
        (Some(r), Some(a)) => (r.as_str(), a.as_str()),
        (Some(r), None) if r == "status" => ("status", "status"),
        _ => {
            println!("{USAGE}");
            return 2;
        }
    };

    let (method, path, body): (&str, String, String) = match (resource, action) {
        ("status", _) => ("GET", "/healthz".to_string(), String::new()),
        ("products", "list") => ("GET", "/v1/admin/products".to_string(), String::new()),
        ("products", "create") => {
            let product = match positional.get(2) {
                Some(value) => value.clone(),
                None => {
                    eprintln!("admin: products create <id> — the product id is required");
                    return 2;
                }
            };
            (
                "POST",
                "/v1/admin/products".to_string(),
                format!(
                    "{{\"product\":\"{}\",\"display_name\":\"{}\",\"max_devices\":{},\"tier_default\":\"{}\"}}",
                    product,
                    flag("display-name").unwrap_or(&product),
                    flag("max-devices").unwrap_or("1"),
                    flag("tier").unwrap_or("pro")
                ),
            )
        }
        ("keys", "list") => {
            let mut query = String::new();
            if let Some(product) = flag("product") {
                query.push_str(&format!("?product={product}"));
            }
            if let Some(email) = flag("email") {
                query.push_str(if query.is_empty() { "?" } else { "&" });
                query.push_str(&format!("email={email}"));
            }
            ("GET", format!("/v1/admin/keys{query}"), String::new())
        }
        ("keys", "issue") => {
            let product = match required("product") {
                Ok(value) => value,
                Err(code) => return code,
            };
            let email = match required("email") {
                Ok(value) => value,
                Err(code) => return code,
            };
            (
                "POST",
                "/v1/admin/keys".to_string(),
                format!(
                    "{{\"product\":\"{}\",\"email\":\"{}\",\"tier\":\"{}\",\"max_devices\":{}}}",
                    product,
                    email,
                    flag("tier").unwrap_or("pro"),
                    flag("max-devices").unwrap_or("1")
                ),
            )
        }
        ("keys", action @ ("revoke" | "reseat" | "erase")) => {
            let uuid = match positional.get(2) {
                Some(value) => value.clone(),
                None => {
                    eprintln!("admin: keys {action} <license_uuid> — the uuid is required");
                    return 2;
                }
            };
            let path = format!("/v1/admin/keys/{action}");
            let body = match action {
                "revoke" => format!(
                    "{{\"product\":\"{}\",\"license_uuid\":\"{}\",\"reason\":\"{}\"}}",
                    flag("product").unwrap_or("supercopy"),
                    uuid,
                    flag("reason").unwrap_or("revoked by admin")
                ),
                "reseat" => format!(
                    "{{\"product\":\"{}\",\"license_uuid\":\"{}\"{}}}",
                    flag("product").unwrap_or("supercopy"),
                    uuid,
                    match flag("device-uuid") {
                        Some(device) => format!(",\"device_uuid\":\"{device}\""),
                        None => String::new(),
                    }
                ),
                _ => format!(
                    "{{\"product\":\"{}\",\"license_uuid\":\"{}\"}}",
                    flag("product").unwrap_or("supercopy"),
                    uuid
                ),
            };
            ("POST", path, body)
        }
        ("releases", "add") => {
            let (product, version, url, sha) = match (
                required("product"),
                required("version"),
                required("url"),
                required("sha256"),
            ) {
                (Ok(p), Ok(v), Ok(u), Ok(s)) => (p, v, u, s),
                _ => return 2,
            };
            (
                "POST",
                "/v1/admin/releases".to_string(),
                format!(
                    "{{\"product\":\"{}\",\"version\":\"{}\",\"url\":\"{}\",\"sha256\":\"{}\",\"channel\":\"{}\"{}{}}}",
                    product,
                    version,
                    url,
                    sha,
                    flag("channel").unwrap_or("stable"),
                    match flag("size") {
                        Some(size) => format!(",\"size\":{size}"),
                        None => String::new(),
                    },
                    match flag("notes-url") {
                        Some(notes) => format!(",\"notes_url\":\"{notes}\""),
                        None => String::new(),
                    }
                ),
            )
        }
        _ => {
            println!("{USAGE}");
            return 2;
        }
    };

    let full = format!("{base}{path}");
    match util::http_request(&full, method, &body, Some(&token)) {
        Ok(response) => {
            // Print the server's JSON verbatim (pretty-printed when it is one line of JSON) so the
            // operator sees the licence uuid to send to the customer.
            match serde_json::from_str::<serde_json::Value>(&response) {
                Ok(value) => match serde_json::to_string_pretty(&value) {
                    Ok(pretty) => println!("{pretty}"),
                    Err(_) => println!("{response}"),
                },
                Err(_) => println!("{response}"),
            }
            0
        }
        Err(error) => {
            eprintln!("admin: {error}");
            1
        }
    }
}

fn print_help() {    println!("supercopy-license {}", VERSION);
    println!();
    println!("USAGE:");
    println!("    supercopy-license [serve]");
    println!("    supercopy-license gen-key --product <id> [--out <dir>]");
    println!("    supercopy-license healthcheck");
    println!("    supercopy-license --help | --version");
    println!();
    println!("COMMANDS:");
    println!("    serve        Run the licence server (default). Configuration is env-only.");
    println!("    gen-key      Create one product key pair (private 0600, public PEM) and print");
    println!("                 the public key to embed in that product's app build.");
    println!("    healthcheck  GET /healthz on 127.0.0.1:<LICENSE_LISTEN port>; exit 0 on 200.");
    println!();
    println!("ENVIRONMENT (serve):");
    println!("    LICENSE_LISTEN              host:port, default 127.0.0.1:8080");
    println!("    LICENSE_DATA_DIR            JSONL store directory, default ./data");
    println!("    LICENSE_KEY_DIR             signing key directory, default ./keys");
    println!("    LICENSE_ADMIN_TOKEN         required, >= 16 chars, bearer token for /v1/admin/*");
    println!("    LICENSE_EMAIL_PEPPER        required, >= 16 chars, pepper for email hashing");
    println!("    LICENSE_LOG_LEVEL           error|warn|info|debug, default info");
    println!("    LICENSE_TRUST_PROXY         1 to trust X-Forwarded-For from a reverse proxy");
    println!("    LICENSE_ADMIN_IP_ALLOWLIST  comma-separated IPs allowed to call /v1/admin/*");
    println!("    LICENSE_RATE_IP_PER_MIN     default 10");
    println!("    LICENSE_RATE_EMAIL_PER_HOUR default 5");
    println!();
    println!("TLS: this process speaks plain HTTP/1.1. Put Caddy/nginx in front of it.");
}
