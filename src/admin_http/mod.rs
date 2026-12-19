// SPDX-License-Identifier: AGPL-3.0-only
//! W923: admin page of the campaign service (`[admin]`).
//!
//! An operator looks at the campaign, its pilots and one pilot's inventory,
//! and switches the campaign's bot fill on or off. Like the steelnet admin
//! page it listens **only on loopback**; the host's admin tool exposes it in
//! the operator's private network (Tailscale, HTTPS). No own TLS code.
//!
//! - Start: without `[admin]` there is no listener. `listen` must be a
//!   loopback address, `token_file` must exist, give nothing to others and
//!   at most read to the group (0640/0600, Unix) and hold one token of 32..256
//!   printable characters; anything else stops the start.
//! - Sign-in: the token once through a form, compared as SHA-256 digests in
//!   constant time. Failed attempts share one bucket (5, then one per 12 s);
//!   an empty bucket answers 429 without looking at the token. Success gives
//!   a random session id in a cookie (`HttpOnly; SameSite=Strict; Path=/`,
//!   `Secure` and the `__Host-` prefix unless `secure_cookie = false` for a
//!   local test over plain HTTP). The server keeps only a digest of the id.
//!   Sessions end after `idle_minutes` without a request (default 30), after
//!   12 h at the latest, on sign-out, and on restart; at most 8 at once.
//! - Every path but `/login` and `/style.css` needs a session: GET/HEAD are
//!   sent to `/login` (303), everything else is 401.
//! - The only write (`POST /bot-fill`) and sign-out need the session's CSRF
//!   token; every POST is refused when the browser says it comes from another
//!   site (`Sec-Fetch-Site` other than `same-origin`/`none`; without it
//!   `Origin: null`, W959 Nachtrag 2). The switch asks for a
//!   confirmation, then writes `campaign_option` and an audit row.
//! - Every answer carries `Content-Security-Policy` (no script, styles only
//!   from this server, no frames, forms only to this server),
//!   `X-Frame-Options: DENY`, `Cache-Control: no-store`,
//!   `Referrer-Policy: same-origin`, `X-Content-Type-Options: nosniff`.
//!   Bodies are limited to 4 KiB. Every value from the database is escaped;
//!   invisible format characters (direction overrides, zero-width) are shown
//!   as `[U+XXXX]`.
//! - Connections (Nachtrag 1, W926): HTTP/1.1, at most 16 at once (more are
//!   closed right away), headers within 10 s, 120 s per connection at most.
//!   Refused sign-ins and refused connections are logged at most once a
//!   minute, with a count.

pub mod html;
#[cfg(test)]
mod tests;

use crate::core_api::admin::{AdminStore, PilotQuery};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as UrlPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use toml::Table;
use uuid::Uuid;

/// Configuration section `[admin]`.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminConfig {
    pub listen: SocketAddr,
    pub token_file: PathBuf,
    pub secure_cookie: bool,
    pub idle_minutes: u64,
}

/// Default idle time of a session.
pub const IDLE_MINUTES_DEFAULT: u64 = 30;
/// A session ends this long after the sign-in at the latest.
pub const SESSION_MAX: Duration = Duration::from_secs(12 * 3600);
/// Most sessions at once (the oldest goes first).
pub const MAX_SESSIONS: usize = 8;
/// Failed sign-ins: burst and one more every this long.
pub const LOGIN_BURST: f64 = 5.0;
pub const LOGIN_REFILL: Duration = Duration::from_secs(12);
/// Largest request body.
pub const BODY_MAX: usize = 4096;
/// Nachtrag 1 (W926): connection limits of the listener. More connections at
/// once are closed right after the accept; the headers of a request must
/// arrive within `HEADER_TIMEOUT` (also while a kept-alive connection waits
/// for its next request); a connection ends after `CONN_TIMEOUT` whatever it
/// does. A flood of silent connections costs at most `MAX_CONNECTIONS` file
/// descriptors for at most `HEADER_TIMEOUT`.
pub const MAX_CONNECTIONS: usize = 16;
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONN_TIMEOUT: Duration = Duration::from_secs(120);
/// Refused sign-ins are logged at most once in this time, with a count.
pub const LOG_EVERY: Duration = Duration::from_secs(60);
/// Token length bounds.
pub const TOKEN_MIN: usize = 32;
pub const TOKEN_MAX: usize = 256;

impl AdminConfig {
    /// `Ok(None)` without `[admin]`.
    pub fn from_root(root: &Table) -> Result<Option<Self>, String> {
        let Some(section) = root.get("admin") else { return Ok(None) };
        let t = section.as_table().ok_or("admin: [admin] must be a table")?;
        for key in t.keys() {
            if !["listen", "token_file", "secure_cookie", "idle_minutes"].contains(&key.as_str()) {
                return Err(format!("admin: unknown key {key}"));
            }
        }
        let listen: SocketAddr = t
            .get("listen")
            .and_then(|v| v.as_str())
            .ok_or("admin: listen is missing (e.g. \"127.0.0.1:47081\")")?
            .parse()
            .map_err(|e| format!("admin: listen: {e}"))?;
        if !listen.ip().is_loopback() {
            return Err(format!("admin: listen must be a loopback address (127.0.0.1 or ::1), not {}", listen.ip()));
        }
        let token_file = PathBuf::from(t.get("token_file").and_then(|v| v.as_str()).ok_or("admin: token_file is missing")?);
        let secure_cookie = match t.get("secure_cookie") {
            None => true,
            Some(v) => v.as_bool().ok_or("admin: secure_cookie must be true or false")?,
        };
        let idle_minutes = match t.get("idle_minutes") {
            None => IDLE_MINUTES_DEFAULT,
            Some(v) => v
                .as_integer()
                .and_then(|m| u64::try_from(m).ok())
                .filter(|m| (1..=720).contains(m))
                .ok_or("admin: idle_minutes must be 1..720")?,
        };
        Ok(Some(Self { listen, token_file, secure_cookie, idle_minutes }))
    }
}

/// Unix permission bits of a token file: nothing for others, the group may
/// only read (0600, 0640, 0400, 0440). The group read is the layout of
/// `/etc/steelcore` (setgid group `steelcore`, written by the deploy user,
/// read by the service), as for the TLS keys there.
#[cfg(any(unix, test))]
pub fn check_token_mode(mode: u32) -> Result<(), String> {
    if mode & 0o037 != 0 {
        return Err(format!("admin: token file is too open (mode {:o}); use chmod 640 or 600", mode & 0o777));
    }
    Ok(())
}

/// Check a token: 32..256 printable ASCII characters without spaces
/// (one trailing newline of the file is not part of it).
pub fn check_token(raw: &str) -> Result<&str, String> {
    let t = raw.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(raw);
    if !(TOKEN_MIN..=TOKEN_MAX).contains(&t.len()) || !t.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!(
            "admin: the token must be {TOKEN_MIN}..{TOKEN_MAX} printable characters without spaces (see deploy/README.md)"
        ));
    }
    Ok(t)
}

/// Read the token file and keep only the digest of the token.
pub fn load_token(path: &Path) -> Result<[u8; 32], String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("admin: token file {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("admin: token file {} is not a file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        check_token_mode(meta.permissions().mode())?;
    }
    let raw = std::fs::read_to_string(path).map_err(|e| format!("admin: token file {}: {e}", path.display()))?;
    Ok(digest(check_token(&raw)?.as_bytes()))
}

fn digest(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

/// Constant-time comparison of two digests.
pub fn same_digest(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut d = 0u8;
    for i in 0..32 {
        d |= a[i] ^ b[i];
    }
    std::hint::black_box(d) == 0
}

fn random_hex() -> String {
    let mut b = [0u8; 32];
    getrandom::getrandom(&mut b).expect("OS random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---- Sessions and the sign-in limit ------------------------------------------

#[derive(Debug, Clone)]
struct Session {
    csrf: String,
    /// Shown in audit rows: number of the sign-in since the start and its time.
    label: String,
    /// Number of the sign-in (the oldest session goes first).
    n: u64,
    created: Instant,
    seen: Instant,
    flash: Option<String>,
}

#[derive(Default)]
struct Sessions {
    map: HashMap<[u8; 32], Session>,
    signed_in: u64,
}

impl Sessions {
    fn purge(&mut self, now: Instant, idle: Duration) {
        self.map.retain(|_, s| now.duration_since(s.seen) < idle && now.duration_since(s.created) < SESSION_MAX);
    }
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn take(&mut self, now: Instant) -> bool {
        let refill = now.duration_since(self.at).as_secs_f64() / LOGIN_REFILL.as_secs_f64();
        self.tokens = (self.tokens + refill).min(LOGIN_BURST);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
    fn refund(&mut self) {
        self.tokens = (self.tokens + 1.0).min(LOGIN_BURST);
    }
}

/// Nachtrag 1 (W926): refused sign-ins (wrong token, 429) are logged at most
/// once per `LOG_EVERY`; the message counts the refusals since the last one,
/// so a loop of attempts cannot flood the journal (and trip its rate limit
/// for the whole unit).
#[derive(Default)]
struct LogGate {
    last: Option<Instant>,
    /// Refusals not yet in a message.
    pending: u64,
}

impl LogGate {
    /// Count one refusal; `Some(n)` = log now, n refusals since the last message.
    fn hit(&mut self, now: Instant) -> Option<u64> {
        self.pending += 1;
        if self.last.is_some_and(|t| now.duration_since(t) < LOG_EVERY) {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.pending))
    }
}

/// State of the admin page.
pub struct AdminState<S> {
    store: Arc<S>,
    token: [u8; 32],
    secure_cookie: bool,
    idle: Duration,
    sessions: Mutex<Sessions>,
    login: Mutex<Bucket>,
    refused_log: Mutex<LogGate>,
}

impl<S> AdminState<S> {
    pub fn new(store: Arc<S>, token_digest: [u8; 32], secure_cookie: bool, idle_minutes: u64) -> Self {
        Self {
            store,
            token: token_digest,
            secure_cookie,
            idle: Duration::from_secs(idle_minutes * 60),
            sessions: Mutex::new(Sessions::default()),
            login: Mutex::new(Bucket { tokens: LOGIN_BURST, at: Instant::now() }),
            refused_log: Mutex::new(LogGate::default()),
        }
    }

    /// Log a refused sign-in through the gate (`LogGate`).
    fn log_refused(&self) {
        if let Some(n) = self.refused_log.lock().unwrap().hit(Instant::now()) {
            let _ = systemd_log!(4, "admin: {} refused sign-in(s) (wrong token or too many attempts) since the last message", n);
        }
    }

    fn cookie_name(&self) -> &'static str {
        if self.secure_cookie { "__Host-steelcore_admin" } else { "steelcore_admin" }
    }

    /// The session of a request (refreshes its idle time).
    fn session(&self, headers: &HeaderMap) -> Option<([u8; 32], Session)> {
        let id = cookie(headers, self.cookie_name())?;
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let key = digest(id.as_bytes());
        let now = Instant::now();
        let mut s = self.sessions.lock().unwrap();
        s.purge(now, self.idle);
        let sess = s.map.get_mut(&key)?;
        sess.seen = now;
        Some((key, sess.clone()))
    }

    fn take_flash(&self, key: &[u8; 32]) -> Option<String> {
        self.sessions.lock().unwrap().map.get_mut(key).and_then(|s| s.flash.take())
    }

    fn set_flash(&self, key: &[u8; 32], text: String) {
        if let Some(s) = self.sessions.lock().unwrap().map.get_mut(key) {
            s.flash = Some(text);
        }
    }

    /// New session: returns the cookie value.
    fn sign_in(&self) -> String {
        let id = random_hex();
        let now = Instant::now();
        let mut s = self.sessions.lock().unwrap();
        s.purge(now, self.idle);
        while s.map.len() >= MAX_SESSIONS {
            let Some(oldest) = s.map.iter().min_by_key(|(_, v)| v.n).map(|(k, _)| *k) else { break };
            s.map.remove(&oldest);
        }
        s.signed_in += 1;
        let n = s.signed_in;
        let label = format!("admin session {} ({})", s.signed_in, chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"));
        s.map.insert(digest(id.as_bytes()), Session { csrf: random_hex(), label, n, created: now, seen: now, flash: None });
        id
    }

    fn sign_out(&self, key: &[u8; 32]) {
        self.sessions.lock().unwrap().map.remove(key);
    }

    fn set_cookie(&self, value: &str, max_age: u64) -> HeaderValue {
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}",
            self.cookie_name()
        ))
        .expect("cookie header")
    }
}

/// Value of a cookie (first match).
fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// The browser says the request comes from another site.
///
/// W959 Nachtrag 2: `Sec-Fetch-Site` first, the browser sets it itself (a
/// page cannot): only `same-origin` and `none` (typed or bookmarked) are
/// this page; `same-site`, `cross-site` and any other value are refused.
/// `Origin: null` counts only without `Sec-Fetch-Site`: a browser sends it
/// for its own form POST as well whenever the referrer policy hides the
/// origin (Fetch, "append a request Origin header"), so with
/// `Sec-Fetch-Site: same-origin` it is no sign of another site. Neither
/// header is compared with `Host`, so the HTTPS proxy in front of the
/// loopback listener changes nothing. The session cookie (`SameSite=Strict`)
/// and the form token (CSRF, or the admin token at sign-in) are checked as
/// before.
fn cross_site(headers: &HeaderMap) -> bool {
    match headers.get("sec-fetch-site") {
        Some(site) => !matches!(site.as_bytes(), b"same-origin" | b"none"),
        None => headers.get(header::ORIGIN).is_some_and(|v| v.as_bytes() == b"null"),
    }
}

/// Percent-decode a form or query value (`+` = space). None if malformed.
pub fn pct_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let h = b.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Fields of an `application/x-www-form-urlencoded` body or a query string.
/// A field named twice, or a malformed one, makes the whole form invalid.
pub fn parse_form(s: &str) -> Option<HashMap<String, String>> {
    let mut m = HashMap::new();
    for pair in s.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if m.insert(pct_decode(k)?, pct_decode(v)?).is_some() {
            return None;
        }
    }
    Some(m)
}

fn form_of(body: &Bytes) -> Option<HashMap<String, String>> {
    parse_form(std::str::from_utf8(body).ok()?)
}

fn csrf_ok(sess: &Session, form: &HashMap<String, String>) -> bool {
    form.get("csrf").is_some_and(|c| same_digest(&digest(c.as_bytes()), &digest(sess.csrf.as_bytes())))
}

// ---- Responses -----------------------------------------------------------------

fn html(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

fn see_other(to: &'static str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
}

fn unauthorized(method: &Method) -> Response {
    if method == Method::GET || method == Method::HEAD {
        see_other("/login")
    } else {
        html(StatusCode::UNAUTHORIZED, html::message("Not signed in", "Sign in first."))
    }
}

fn forbidden(text: &str) -> Response {
    html(StatusCode::FORBIDDEN, html::message("Refused", text))
}

fn store_error(e: impl std::fmt::Display) -> Response {
    let _ = systemd_log!(3, "admin: storage: {}", e);
    html(StatusCode::SERVICE_UNAVAILABLE, html::message("Unavailable", "The campaign data cannot be read right now."))
}

/// Security headers on every answer.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'self'; img-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // W959 Nachtrag 2: `same-origin`, not `no-referrer`: under `no-referrer`
    // the browser sends `Origin: null` with the page's own POSTs. Other sites
    // still get no referrer.
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    r
}

// ---- Handlers --------------------------------------------------------------------

type St<S> = State<Arc<AdminState<S>>>;

async fn style() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], html::STYLE).into_response()
}

async fn login_page<S: AdminStore>(State(st): St<S>, headers: HeaderMap) -> Response {
    if st.session(&headers).is_some() {
        return see_other("/");
    }
    html(StatusCode::OK, html::login(None))
}

async fn login_post<S: AdminStore>(State(st): St<S>, headers: HeaderMap, body: Bytes) -> Response {
    if cross_site(&headers) {
        return forbidden("Cross-site request.");
    }
    if !st.login.lock().unwrap().take(Instant::now()) {
        st.log_refused();
        return html(StatusCode::TOO_MANY_REQUESTS, html::login(Some("Too many failed attempts. Wait a minute.")));
    }
    let token = form_of(&body).and_then(|mut f| f.remove("token")).unwrap_or_default();
    if !same_digest(&digest(token.as_bytes()), &st.token) {
        st.log_refused();
        return html(StatusCode::UNAUTHORIZED, html::login(Some("Wrong token.")));
    }
    st.login.lock().unwrap().refund();
    let id = st.sign_in();
    let _ = systemd_log!(5, "admin: signed in");
    let mut r = see_other("/");
    r.headers_mut().insert(header::SET_COOKIE, st.set_cookie(&id, st.idle.as_secs()));
    r
}

async fn logout<S: AdminStore>(State(st): St<S>, method: Method, headers: HeaderMap, body: Bytes) -> Response {
    let Some((key, sess)) = st.session(&headers) else { return unauthorized(&method) };
    if cross_site(&headers) || !form_of(&body).is_some_and(|f| csrf_ok(&sess, &f)) {
        return forbidden("Missing or wrong form token.");
    }
    st.sign_out(&key);
    let mut r = see_other("/login");
    r.headers_mut().insert(header::SET_COOKIE, st.set_cookie("", 0));
    r
}

async fn overview<S: AdminStore>(State(st): St<S>, method: Method, headers: HeaderMap) -> Response {
    let Some((key, sess)) = st.session(&headers) else { return unauthorized(&method) };
    match st.store.overview().await {
        Ok(o) => html(StatusCode::OK, html::overview(&o, &sess.csrf, st.take_flash(&key).as_deref())),
        Err(e) => store_error(e),
    }
}

async fn pilots<S: AdminStore>(State(st): St<S>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    let Some((_, sess)) = st.session(&headers) else { return unauthorized(&method) };
    let Some(mut f) = parse_form(uri.query().unwrap_or("")) else {
        return html(StatusCode::BAD_REQUEST, html::message("Bad request", "Malformed search."));
    };
    let text: String = f.remove("q").unwrap_or_default().chars().take(32).collect();
    let side = f.remove("side").filter(|s| crate::campaign_core::admin_view::SIDES.contains(&s.as_str()));
    let q = PilotQuery { text, side };
    match st.store.pilots(&q).await {
        Ok(list) => html(StatusCode::OK, html::pilots(&list, &q, &sess.csrf)),
        Err(e) => store_error(e),
    }
}

async fn pilot<S: AdminStore>(State(st): St<S>, method: Method, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let Some((_, sess)) = st.session(&headers) else { return unauthorized(&method) };
    let Ok(player) = Uuid::parse_str(&id) else {
        return html(StatusCode::NOT_FOUND, html::message("Not found", "No such pilot."));
    };
    match st.store.pilot(player).await {
        Ok(Some(d)) => html(StatusCode::OK, html::pilot(&d, &sess.csrf)),
        Ok(None) => html(StatusCode::NOT_FOUND, html::message("Not found", "No such pilot in this campaign.")),
        Err(e) => store_error(e),
    }
}

async fn bot_fill<S: AdminStore>(State(st): St<S>, method: Method, headers: HeaderMap, body: Bytes) -> Response {
    let Some((key, sess)) = st.session(&headers) else { return unauthorized(&method) };
    let form = form_of(&body);
    if cross_site(&headers) || !form.as_ref().is_some_and(|f| csrf_ok(&sess, f)) {
        let _ = systemd_log!(4, "admin: bot fill change refused (form token)");
        return forbidden("Missing or wrong form token.");
    }
    let form = form.unwrap_or_default();
    let on = match form.get("value").map(String::as_str) {
        Some("on") => true,
        Some("off") => false,
        _ => return html(StatusCode::BAD_REQUEST, html::message("Bad request", "Unknown value.")),
    };
    if form.get("confirm").map(String::as_str) != Some("yes") {
        return html(StatusCode::OK, html::confirm_bot_fill(on, &sess.csrf));
    }
    match st.store.set_bot_fill(on, &sess.label).await {
        Ok(c) => {
            let word = |b: bool| if b { "ON" } else { "OFF" };
            let _ = systemd_log!(5, "admin: {}: bot fill {} -> {}", sess.label, word(c.old), word(c.new));
            st.set_flash(&key, format!("Bot fill is now {} (was {}). Applies to the next bot plan request.", word(c.new), word(c.old)));
            see_other("/")
        }
        Err(e) => store_error(e),
    }
}

async fn fallback<S: AdminStore>(State(st): St<S>, method: Method, headers: HeaderMap) -> Response {
    if st.session(&headers).is_none() {
        return unauthorized(&method);
    }
    html(StatusCode::NOT_FOUND, html::message("Not found", "No such page."))
}

/// The router of the admin page.
pub fn router<S: AdminStore>(state: Arc<AdminState<S>>) -> Router {
    Router::new()
        .route("/", get(overview::<S>))
        .route("/login", get(login_page::<S>).post(login_post::<S>))
        .route("/logout", post(logout::<S>))
        .route("/pilots", get(pilots::<S>))
        .route("/pilot/{id}", get(pilot::<S>))
        .route("/bot-fill", post(bot_fill::<S>))
        .route("/style.css", get(style))
        .fallback(fallback::<S>)
        .method_not_allowed_fallback(fallback::<S>)
        .layer(DefaultBodyLimit::max(BODY_MAX))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// Start the admin page if `[admin]` is configured.
pub async fn start<S: AdminStore>(
    root: &Table,
    store: Arc<S>,
    cancel: CancellationToken,
) -> Result<Option<JoinHandle<()>>, Box<dyn std::error::Error>> {
    let Some(cfg) = AdminConfig::from_root(root)? else { return Ok(None) };
    let token = load_token(&cfg.token_file)?;
    let listener = TcpListener::bind(cfg.listen).await?;
    let _ = systemd_log!(6, "admin page on http://{} (loopback only)", cfg.listen);
    let app = router(Arc::new(AdminState::new(store, token, cfg.secure_cookie, cfg.idle_minutes)));
    Ok(Some(tokio::spawn(serve(listener, app, ConnLimits::default(), cancel))))
}

/// Limits of the admin listener (`MAX_CONNECTIONS`, `HEADER_TIMEOUT`,
/// `CONN_TIMEOUT`); tests use smaller ones.
#[derive(Debug, Clone, Copy)]
pub struct ConnLimits {
    pub max_connections: usize,
    pub header_timeout: Duration,
    pub conn_timeout: Duration,
}

impl Default for ConnLimits {
    fn default() -> Self {
        Self { max_connections: MAX_CONNECTIONS, header_timeout: HEADER_TIMEOUT, conn_timeout: CONN_TIMEOUT }
    }
}

/// Accept loop of the admin page (Nachtrag 1, W926): HTTP/1.1 only, at most
/// `max_connections` at once (more are closed at once), header timeout
/// through hyper's timer, a hard time limit per connection. Ends on `cancel`,
/// open connections with it.
pub async fn serve(listener: TcpListener, app: Router, limits: ConnLimits, cancel: CancellationToken) {
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    let mut full_log = LogGate::default();
    loop {
        let tcp = tokio::select! {
            _ = cancel.cancelled() => break,
            r = listener.accept() => match r {
                Ok((tcp, _peer)) => tcp,
                Err(e) => {
                    let _ = systemd_log!(4, "admin page: accept failed: {}", e);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(tcp);
            if let Some(n) = full_log.hit(Instant::now()) {
                let _ = systemd_log!(4, "admin page: {} connection(s) refused, limit of {} reached", n, limits.max_connections);
            }
            continue;
        };
        let svc = TowerToHyperService::new(app.clone());
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut builder = hyper::server::conn::http1::Builder::new();
            builder.timer(TokioTimer::new()).header_read_timeout(limits.header_timeout);
            let conn = builder.serve_connection(TokioIo::new(tcp), svc);
            tokio::select! {
                _ = tokio::time::timeout(limits.conn_timeout, conn) => {}
                _ = cancel.cancelled() => {}
            }
        });
    }
}
