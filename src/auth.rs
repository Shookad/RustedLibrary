use axum::{
    extract::{ConnectInfo, FromRequestParts, Request, State},
    http::{header, request::Parts, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use base64::Engine;
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use crate::store::{self, User};
use crate::{App, Error};

const SESSION_DAYS: i64 = 30;
const MAX_FAILURES: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(300);

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn scrypt_hash(password: &str, salt: &str, n: u32, r: u32, p: u32) -> Option<Vec<u8>> {
    if !n.is_power_of_two() || n > 1 << 17 || r > 16 || p > 4 {
        return None;
    }
    let params = scrypt::Params::new(n.trailing_zeros() as u8, r, p, 32).ok()?;
    let mut out = vec![0u8; 64];
    scrypt::scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut out).ok()?;
    Some(out)
}

/// Hash in Werkzeug's format, so the database stays readable by Calibre-Web.
pub fn hash_password(password: &str) -> String {
    let salt = random_token()[..16].to_string();
    let h = scrypt_hash(password, &salt, 32768, 8, 1).expect("valid scrypt parameters");
    format!("scrypt:32768:8:1${salt}${}", hex::encode(h))
}

/// Check a Werkzeug hash (`scrypt:n:r:p$salt$hex` or `pbkdf2:sha256:iter$salt$hex`).
pub fn verify_password(stored: &str, password: &str) -> bool {
    let mut parts = stored.splitn(3, '$');
    let (Some(method), Some(salt), Some(want)) = (parts.next(), parts.next(), parts.next()) else { return false };
    let Ok(want) = hex::decode(want) else { return false };
    let m: Vec<&str> = method.split(':').collect();
    let got = match m.as_slice() {
        ["scrypt", n, r, p] => match (n.parse(), r.parse(), p.parse()) {
            (Ok(n), Ok(r), Ok(p)) => scrypt_hash(password, salt, n, r, p),
            _ => None,
        },
        ["pbkdf2", "sha256", iter] => iter.parse().ok().filter(|i| *i <= 5_000_000).map(|i: u32| {
            let mut out = vec![0u8; 32];
            pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt.as_bytes(), i, &mut out);
            out
        }),
        _ => None,
    };
    got.is_some_and(|g| ct_eq(&g, &want))
}

pub fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private() || v.is_loopback() || v.is_link_local() || (o[0] == 100 && (64..128).contains(&o[1]))
        }
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// The peer, or the address the reverse proxy reports when the peer is on a
/// private network. Caddy replaces any client-supplied `X-Forwarded-For`, and
/// the last hop is used, so a remote client cannot pick its own address.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    if !is_private(peer) {
        return peer.to_canonical();
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .next_back()
        .unwrap_or(peer)
        .to_canonical()
}

#[derive(Clone, Copy)]
pub struct ClientIp(pub IpAddr);

/// The signed-in user; handlers take this as an extractor.
impl<S: Send + Sync> FromRequestParts<S> for User {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        parts.extensions.get::<User>().cloned().ok_or_else(|| Error::new(StatusCode::UNAUTHORIZED, "Sign in first"))
    }
}

impl User {
    pub fn require(&self, role: i64) -> Result<(), Error> {
        if self.can(role) {
            Ok(())
        } else {
            Err(Error::new(StatusCode::FORBIDDEN, "Your account is not allowed to do that"))
        }
    }
}

fn locked(app: &App, key: &str) -> bool {
    let mut f = app.failures.lock().unwrap();
    f.retain(|_, v| {
        v.retain(|t| t.elapsed() < FAILURE_WINDOW);
        !v.is_empty()
    });
    f.get(key).is_some_and(|v| v.len() >= MAX_FAILURES)
}

/// Check a name and password, limiting attempts per account and address.
pub async fn check_login(app: &App, name: &str, password: &str, ip: IpAddr) -> Result<User, Error> {
    let bad = || Error::new(StatusCode::UNAUTHORIZED, "Wrong username or password");
    let key = format!("{}|{ip}", name.to_lowercase());
    if locked(app, &key) {
        return Err(Error::new(StatusCode::TOO_MANY_REQUESTS, "Too many failed attempts; try again in 5 minutes"));
    }
    let n = name.to_string();
    let found = app
        .db(move |c| {
            Ok(c.query_row("SELECT * FROM users WHERE name = ?", [n], |r| Ok((store::row_user(r)?, r.get::<_, String>("password")?)))
                .optional()?)
        })
        .await?;
    // Basic auth sends the password with every request; remember good ones briefly.
    let cache_key = found.as_ref().map(|(_, h)| sha256_hex(&format!("{h}\0{password}")));
    let cached = cache_key.as_ref().is_some_and(|k| {
        app.login_cache.lock().unwrap().get(k).is_some_and(|t: &Instant| t.elapsed() < Duration::from_secs(600))
    });
    let ok = cached || {
        let _permit = app.hash_slots.acquire().await.map_err(|_| bad())?;
        // Hash even for unknown names so timing does not reveal which exist.
        let hash = found.as_ref().map(|(_, h)| h.clone()).unwrap_or_else(|| app.dummy_hash.clone());
        let pw = password.to_string();
        let exists = found.is_some();
        tokio::task::spawn_blocking(move || verify_password(&hash, &pw) && exists).await.unwrap_or(false)
    };
    match found {
        Some((user, _)) if ok => {
            if user.default_password && !is_private(ip) {
                return Err(Error::new(
                    StatusCode::FORBIDDEN,
                    "This account still has the default password. Change it from your home network first.",
                ));
            }
            app.failures.lock().unwrap().remove(&key);
            let mut cache = app.login_cache.lock().unwrap();
            cache.retain(|_, t| t.elapsed() < Duration::from_secs(600));
            cache.insert(cache_key.unwrap(), Instant::now());
            Ok(user)
        }
        _ => {
            app.failures.lock().unwrap().entry(key).or_default().push(Instant::now());
            Err(bad())
        }
    }
}

/// Create a session and return its `Set-Cookie` value.
pub async fn start_session(app: &App, user_id: i64, headers: &HeaderMap) -> Result<String, Error> {
    let token = random_token();
    let hash = sha256_hex(&token);
    app.db(move |c| {
        c.execute("DELETE FROM sessions WHERE expires < ?", [store::now()])?;
        c.execute(
            "INSERT INTO sessions (token_hash, user_id, expires) VALUES (?, ?, ?)",
            params![hash, user_id, store::now() + SESSION_DAYS * 86400],
        )?;
        Ok(())
    })
    .await?;
    let https = headers.get("x-forwarded-proto").is_some_and(|v| v == "https");
    Ok(format!(
        "rl_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        SESSION_DAYS * 86400,
        if https { "; Secure" } else { "" }
    ))
}

pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix("rl_session=").map(str::to_string))
}

fn is_public(method: &Method, path: &str) -> bool {
    path.starts_with("/static/")
        || path.starts_with("/kosync/") // has its own credentials
        || matches!(path, "/login" | "/healthz" | "/api/version" | "/api/login" | "/api/setup" | "/favicon.ico")
            && (method == Method::GET || path.starts_with("/api/"))
}

enum Found {
    Cookie(User),
    Header(User),
}

async fn identify(app: &App, headers: &HeaderMap, ip: IpAddr) -> Result<Option<Found>, Error> {
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    let key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .or_else(|| auth.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|k| !k.is_empty());
    if let Some(k) = key {
        let h = sha256_hex(k);
        let u = app
            .db(move |c| Ok(c.query_row("SELECT * FROM users WHERE api_key_hash = ?", [h], store::row_user).optional()?))
            .await?;
        return Ok(u.map(Found::Header));
    }
    if let Some(b64) = auth.strip_prefix("Basic ") {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64.trim()).unwrap_or_default();
        let raw = String::from_utf8_lossy(&raw).to_string();
        let Some((n, p)) = raw.split_once(':') else { return Ok(None) };
        return check_login(app, n, p, ip).await.map(|u| Some(Found::Header(u)));
    }
    if let Some(tok) = session_cookie(headers) {
        let h = sha256_hex(&tok);
        let u = app
            .db(move |c| {
                Ok(c.query_row(
                    "SELECT u.* FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ? AND s.expires > ?",
                    params![h, store::now()],
                    store::row_user,
                )
                .optional()?)
            })
            .await?;
        return Ok(u.map(Found::Cookie));
    }
    Ok(None)
}

/// Every route needs a signed-in user unless `is_public` lists it.
pub async fn gate(State(app): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, mut req: Request, next: Next) -> Response {
    let ip = client_ip(peer.ip(), req.headers());
    req.extensions_mut().insert(ClientIp(ip));
    let path = req.uri().path().to_string();
    let found = match identify(&app, req.headers(), ip).await {
        Ok(f) => f,
        Err(e) if is_public(req.method(), &path) => {
            tracing::debug!("ignoring bad credentials on public path: {}", e.1);
            None
        }
        Err(e) if e.0 == StatusCode::UNAUTHORIZED && path.starts_with("/opds") => return opds_challenge(),
        Err(e) => return e.into_response(),
    };
    let read_only = matches!(*req.method(), Method::GET | Method::HEAD);
    match found {
        // Browsers cannot add this header cross-site without CORS, which is never granted.
        Some(Found::Cookie(_)) if !read_only && !req.headers().contains_key("x-requested-with") => {
            return Error::new(StatusCode::FORBIDDEN, "Missing X-Requested-With header").into_response();
        }
        Some(Found::Cookie(u)) | Some(Found::Header(u)) => {
            req.extensions_mut().insert(u);
        }
        None if is_public(req.method(), &path) => {}
        None if path.starts_with("/opds") => return opds_challenge(),
        None if path == "/" || path.starts_with("/read/") => return Redirect::to("/login").into_response(),
        None => return Error::new(StatusCode::UNAUTHORIZED, "Sign in first").into_response(),
    }
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("x-content-type-options", header::HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", header::HeaderValue::from_static("same-origin"));
    h.insert("x-frame-options", header::HeaderValue::from_static("SAMEORIGIN"));
    resp
}

fn opds_challenge() -> Response {
    (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Basic realm=\"RustedLibrary\", charset=\"UTF-8\"")], "Sign in").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trip_and_formats() {
        let h = hash_password("correct horse");
        assert!(h.starts_with("scrypt:32768:8:1$"));
        assert!(verify_password(&h, "correct horse"));
        assert!(!verify_password(&h, "wrong"));
        // Produced by werkzeug.security.generate_password_hash-compatible hashlib calls.
        let py = "pbkdf2:sha256:1000$abc$".to_string() + &{
            let mut o = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<Sha256>(b"pw", b"abc", 1000, &mut o);
            hex::encode(o)
        };
        assert!(verify_password(&py, "pw"));
        for junk in ["", "plain", "scrypt:3:8:1$a$00", "scrypt:x$a$b", "md5$a$b"] {
            assert!(!verify_password(junk, "pw"));
        }
    }

    #[test]
    fn forwarded_for_only_from_private_peer() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "192.168.1.1, 8.8.8.8".parse().unwrap());
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(client_ip(ip("172.18.0.1"), &h), ip("8.8.8.8"));
        assert_eq!(client_ip(ip("9.9.9.9"), &h), ip("9.9.9.9"));
        assert!(is_private(ip("100.76.1.1")) && is_private(ip("::ffff:10.0.0.1")) && !is_private(ip("8.8.8.8")));
    }

    #[test]
    fn public_paths() {
        assert!(is_public(&Method::POST, "/api/login") && is_public(&Method::GET, "/static/app.js"));
        for p in ["/", "/api/books", "/opds", "/api/users", "/read/1", "/api/login/x"] {
            assert!(!is_public(&Method::GET, p), "{p}");
        }
    }
}
