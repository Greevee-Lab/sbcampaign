// SPDX-License-Identifier: AGPL-3.0-only
//! W923: tests of the admin page without a database (a fake store with a
//! hostile gamertag). Database tests: `campaign_core::w923_tests`.

use super::*;
use crate::core_api::{
    admin::{AdminOverview, BotFillChange, GarageVt, PilotDetail, PilotList, PilotRow, SidePilots},
    profile::StoreError,
};
use axum::body::{Body, to_bytes};
use axum::http::Request as HttpRequest;
use tower::ServiceExt;

const TOKEN: &str = "w923-test-token-0123456789abcdefghijklmnop";
/// A gamertag that tries to break out of the element and the attribute.
const EVIL: &str = "<script>alert('x')</script>\"><b onmouseover=\"1\">";

#[derive(Default)]
struct Fake {
    fill: Mutex<Option<bool>>,
    who: Mutex<Vec<String>>,
}

fn evil_row() -> PilotRow {
    PilotRow {
        player_id: Uuid::from_u64_pair(0x7E57_0923, 1),
        gamertag: Some(EVIL.into()),
        pilot_name: Some("Pilot\"<i>".into()),
        side: "<hsd>".into(),
        banned: false,
        rating: Some((1500.0, 3)),
        sp_bound: Some(12000),
        vts: 1,
    }
}

impl AdminStore for Fake {
    async fn overview(&self) -> Result<AdminOverview, StoreError> {
        Ok(AdminOverview {
            database: EVIL.into(),
            bot_fill: self.fill.lock().unwrap().unwrap_or(true),
            sides: vec![SidePilots { side: "hsd".into(), pilots: 1 }],
            ..Default::default()
        })
    }
    async fn pilots(&self, q: &PilotQuery) -> Result<PilotList, StoreError> {
        let rows: Vec<PilotRow> = vec![evil_row()]
            .into_iter()
            .filter(|r| crate::campaign_core::admin_view::matches(r, &q.text))
            .collect();
        Ok(PilotList { matched: rows.len(), rows })
    }
    async fn pilot(&self, id: Uuid) -> Result<Option<PilotDetail>, StoreError> {
        Ok((id == evil_row().player_id).then(|| PilotDetail {
            row: evil_row(),
            sp_saved: Some(1),
            account: None,
            suspended: false,
            garage: vec![GarageVt { vt_type: 0, name: Some(EVIL.into()), serial: 7, side: "hsd".into(), sortied: false }],
            vouchers: vec![],
            battles: vec![],
            audit: vec![],
        }))
    }
    async fn set_bot_fill(&self, on: bool, who: &str) -> Result<BotFillChange, StoreError> {
        let mut f = self.fill.lock().unwrap();
        let old = f.unwrap_or(true);
        *f = Some(on);
        self.who.lock().unwrap().push(who.to_owned());
        Ok(BotFillChange { old, new: on })
    }
}

fn app() -> (Router, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let st = Arc::new(AdminState::new(fake.clone(), digest(TOKEN.as_bytes()), true, 30));
    (router(st), fake)
}

async fn send(app: &Router, req: HttpRequest<Body>) -> (StatusCode, HeaderMap, String) {
    let r = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = r.into_parts();
    let body = to_bytes(body, 1 << 20).await.unwrap();
    (parts.status, parts.headers, String::from_utf8_lossy(&body).into_owned())
}

fn get_req(path: &str, cookie: Option<&str>) -> HttpRequest<Body> {
    let mut b = HttpRequest::get(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::empty()).unwrap()
}

fn post_req(path: &str, cookie: Option<&str>, body: &str) -> HttpRequest<Body> {
    let mut b = HttpRequest::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_owned())).unwrap()
}

fn assert_security_headers(h: &HeaderMap) {
    let csp = h.get(header::CONTENT_SECURITY_POLICY).unwrap().to_str().unwrap();
    assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'") && !csp.contains("script-src"), "{csp}");
    assert_eq!(h.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "no-store");
    // W959 Nachtrag 2: under `no-referrer` the browser sends `Origin: null` with the page's own POSTs.
    assert_eq!(h.get(header::REFERRER_POLICY).unwrap(), "same-origin");
    assert_eq!(h.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
}

/// Sign in; returns the cookie for later requests.
async fn sign_in(app: &Router) -> String {
    let (s, h, _) = send(app, post_req("/login", None, &format!("token={TOKEN}"))).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let set = h.get(header::SET_COOKIE).unwrap().to_str().unwrap().to_owned();
    set.split(';').next().unwrap().to_owned()
}

/// The CSRF token in a page.
fn csrf_of(page: &str) -> String {
    let at = page.find("name=\"csrf\" value=\"").expect("csrf field") + "name=\"csrf\" value=\"".len();
    page[at..at + 64].to_owned()
}

// ---- Configuration and start -------------------------------------------------------

fn cfg(body: &str) -> Result<Option<AdminConfig>, String> {
    AdminConfig::from_root(&body.parse::<Table>().unwrap())
}

#[test]
fn config_accepts_only_loopback() {
    assert_eq!(cfg("[campaign]\n").unwrap(), None);
    let ok = cfg("[admin]\nlisten = \"127.0.0.1:47081\"\ntoken_file = \"/etc/steelcore/admin.token\"\n").unwrap().unwrap();
    assert_eq!(ok.listen, "127.0.0.1:47081".parse().unwrap());
    assert!(ok.secure_cookie);
    assert_eq!(ok.idle_minutes, IDLE_MINUTES_DEFAULT);
    assert!(cfg("[admin]\nlisten = \"[::1]:47081\"\ntoken_file = \"t\"\n").unwrap().is_some());
    for bad in ["0.0.0.0:47081", "[::]:47081", "192.168.1.10:47081", "100.64.0.1:47081", "[2001:db8::1]:47081"] {
        let e = cfg(&format!("[admin]\nlisten = \"{bad}\"\ntoken_file = \"t\"\n")).unwrap_err();
        assert!(e.contains("loopback"), "{bad}: {e}");
    }
    assert!(cfg("[admin]\nlisten = \"localhost:47081\"\ntoken_file = \"t\"\n").is_err(), "names are not resolved");
    assert!(cfg("[admin]\nlisten = \"127.0.0.1:47081\"\n").unwrap_err().contains("token_file"));
    assert!(cfg("[admin]\ntoken_file = \"t\"\n").unwrap_err().contains("listen"));
    assert!(cfg("[admin]\nlisten = \"127.0.0.1:1\"\ntoken_file = \"t\"\ntoken = \"x\"\n").unwrap_err().contains("unknown key"));
    assert!(cfg("[admin]\nlisten = \"127.0.0.1:1\"\ntoken_file = \"t\"\nidle_minutes = 0\n").is_err());
    assert!(cfg("[admin]\nlisten = \"127.0.0.1:1\"\ntoken_file = \"t\"\nsecure_cookie = \"no\"\n").is_err());
}

#[test]
fn token_file_rules() {
    for ok in [0o600, 0o400, 0o640, 0o440, 0o100640, 0o700, 0o2640] {
        assert!(check_token_mode(ok).is_ok(), "{ok:o}");
    }
    for open in [0o604, 0o644, 0o660, 0o100644, 0o606, 0o601, 0o650, 0o620, 0o777] {
        assert!(check_token_mode(open).unwrap_err().contains("too open"), "{open:o}");
    }
    assert_eq!(check_token(&format!("{TOKEN}\n")).unwrap(), TOKEN);
    assert_eq!(check_token(&format!("{TOKEN}\r\n")).unwrap(), TOKEN);
    for bad in ["short", "", &format!("{TOKEN} x"), &format!("{TOKEN}\n\n"), &"x".repeat(TOKEN_MAX + 1), &format!("{TOKEN}ä")] {
        assert!(check_token(bad).is_err(), "{bad:?}");
    }
}

fn temp_file(name: &str, content: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sbcampaign-w923-{}-{name}", std::process::id()));
    std::fs::write(&dir, content).unwrap();
    dir
}

#[test]
fn load_token_reads_a_good_file_and_refuses_others() {
    let good = temp_file("good", &format!("{TOKEN}\n"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(load_token(&good).unwrap(), digest(TOKEN.as_bytes()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_token(&good).unwrap_err().contains("too open"));
    }
    std::fs::remove_file(&good).unwrap();
    let short = temp_file("short", "abc\n");
    assert!(load_token(&short).is_err());
    std::fs::remove_file(&short).unwrap();
    assert!(load_token(Path::new("/nonexistent/w923/admin.token")).is_err());
    assert!(load_token(&std::env::temp_dir()).is_err(), "a directory is not a token file");
}

#[tokio::test]
async fn start_refuses_bad_configurations() {
    let fake = Arc::new(Fake::default());
    let run = |toml: String| {
        let fake = fake.clone();
        async move { start(&toml.parse::<Table>().unwrap(), fake, CancellationToken::new()).await.map(|h| h.is_some()) }
    };
    assert!(!run("[campaign]\n".into()).await.unwrap(), "no [admin], no listener");
    assert!(run("[admin]\nlisten = \"0.0.0.0:0\"\ntoken_file = \"x\"\n".into()).await.is_err());
    assert!(run("[admin]\nlisten = \"127.0.0.1:0\"\ntoken_file = \"/nonexistent/w923/admin.token\"\n".into()).await.is_err());
    let short = temp_file("start-short", "abc\n");
    let path = short.to_string_lossy().replace('\\', "/");
    assert!(run(format!("[admin]\nlisten = \"127.0.0.1:0\"\ntoken_file = \"{path}\"\n")).await.is_err());
    std::fs::remove_file(&short).unwrap();
    let good = temp_file("start-good", TOKEN);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o644)).unwrap();
        let path = good.to_string_lossy().replace('\\', "/");
        assert!(run(format!("[admin]\nlisten = \"127.0.0.1:0\"\ntoken_file = \"{path}\"\n")).await.is_err(), "too open");
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let path = good.to_string_lossy().replace('\\', "/");
    let cancel = CancellationToken::new();
    let h = start(&format!("[admin]\nlisten = \"127.0.0.1:0\"\ntoken_file = \"{path}\"\n").parse::<Table>().unwrap(), fake, cancel.clone())
        .await
        .unwrap()
        .expect("listener");
    cancel.cancel();
    h.await.unwrap();
    std::fs::remove_file(&good).unwrap();
}

// ---- Forms -----------------------------------------------------------------------------

#[test]
fn forms_are_parsed_strictly() {
    let f = parse_form("token=a%2Bb+c&csrf=x").unwrap();
    assert_eq!(f["token"], "a+b c");
    assert_eq!(f["csrf"], "x");
    assert!(parse_form("a=1&a=2").is_none(), "a field twice");
    assert!(parse_form("a=%zz").is_none());
    assert!(parse_form("a=%4").is_none());
    assert!(parse_form("a=%ff").is_none(), "not UTF-8");
    assert_eq!(parse_form("").unwrap().len(), 0);
}

#[test]
fn escaping_covers_markup_quotes_and_controls() {
    assert_eq!(html::esc("<a href=\"x\" title='y'>&</a>"), "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;&lt;/a&gt;");
    assert_eq!(html::esc("a\u{0}b\nc\u{1b}"), "a\u{FFFD}b\u{FFFD}c\u{FFFD}");
}

/// Nachtrag 1 (W926): invisible direction and zero-width characters are
/// shown, ordinary letters of any script stay.
#[test]
fn escaping_shows_invisible_format_characters() {
    assert_eq!(
        html::esc("Ace\u{202E}nimdA\u{202C}\u{200B}x\u{2066}y\u{2069}\u{FEFF}\u{E0041}\u{200F}"),
        "Ace[U+202E]nimdA[U+202C][U+200B]x[U+2066]y[U+2069][U+FEFF][U+E0041][U+200F]"
    );
    let plain = "Ünïcödé 名前 Пилот عربى 😀";
    assert_eq!(html::esc(plain), plain);
}

#[tokio::test]
async fn pages_show_invisible_characters_of_the_search() {
    let (app, _) = app();
    let cookie = sign_in(&app).await;
    let (s, _, page) = send(&app, get_req("/pilots?q=a%E2%80%AEb", Some(&cookie))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(page.contains("a[U+202E]b") && !page.contains('\u{202E}'));
}

/// Nachtrag 1 (W926): refused sign-ins are logged once a minute with a count.
#[test]
fn refused_sign_ins_are_logged_once_a_minute() {
    let mut g = LogGate::default();
    let t0 = Instant::now();
    assert_eq!(g.hit(t0), Some(1));
    for i in 1..=50 {
        assert_eq!(g.hit(t0 + Duration::from_millis(i * 100)), None);
    }
    assert_eq!(g.hit(t0 + LOG_EVERY - Duration::from_millis(1)), None);
    assert_eq!(g.hit(t0 + LOG_EVERY), Some(52));
    assert_eq!(g.hit(t0 + LOG_EVERY + Duration::from_secs(1)), None);
    assert_eq!(g.hit(t0 + 3 * LOG_EVERY), Some(2));
}

#[tokio::test]
async fn sign_in_flood_still_answers_429_with_the_gate() {
    let (app, _) = app();
    let mut codes = Vec::new();
    for _ in 0..20 {
        codes.push(send(&app, post_req("/login", None, "token=wrong-wrong-wrong-wrong-wrong-wrong")).await.0);
    }
    assert!(codes[..5].iter().all(|c| *c == StatusCode::UNAUTHORIZED), "{codes:?}");
    assert!(codes[5..].iter().all(|c| *c == StatusCode::TOO_MANY_REQUESTS), "{codes:?}");
}

// ---- Connection limits (Nachtrag 1, W926) ---------------------------------------------

async fn listen(limits: ConnLimits) -> (SocketAddr, CancellationToken, JoinHandle<()>) {
    let (app, _) = app();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let h = tokio::spawn(serve(listener, app, limits, cancel.clone()));
    (addr, cancel, h)
}

/// Whether the server closes the connection within `within` (EOF or reset).
async fn closed_within(s: &mut tokio::net::TcpStream, within: Duration) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 256];
    let end = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(end, s.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => continue, // e.g. a 408 before the close
            Err(_) => return false,
        }
    }
}

async fn get_login(addr: SocketAddr) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /login HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await.unwrap().unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn silent_connections_are_limited_and_closed() {
    let limits = ConnLimits { max_connections: 2, header_timeout: Duration::from_millis(400), conn_timeout: Duration::from_secs(30) };
    let (addr, cancel, h) = listen(limits).await;
    // Two silent connections fill the limit.
    let mut a = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut b = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // A third is closed at once, unanswered.
    let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
    assert!(closed_within(&mut c, Duration::from_millis(300)).await, "over the limit: closed");
    // The header timeout closes the silent ones ...
    assert!(closed_within(&mut a, Duration::from_secs(3)).await, "silent a closed");
    assert!(closed_within(&mut b, Duration::from_secs(3)).await, "silent b closed");
    // ... and the page answers again.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let page = get_login(addr).await;
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    // A connection that sends half a header is closed too.
    {
        use tokio::io::AsyncWriteExt;
        let mut d = tokio::net::TcpStream::connect(addr).await.unwrap();
        d.write_all(b"GET /login HTTP/1.1\r\nHost: 127").await.unwrap();
        assert!(closed_within(&mut d, Duration::from_secs(3)).await, "slow header closed");
    }
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), h).await.unwrap().unwrap();
}

#[tokio::test]
async fn connections_end_after_the_time_limit() {
    use tokio::io::AsyncWriteExt;
    // Header timeout long, connection limit short: a kept-alive connection
    // that sent one request and then idles ends with the time limit.
    let limits = ConnLimits { max_connections: 4, header_timeout: Duration::from_secs(30), conn_timeout: Duration::from_millis(500) };
    let (addr, cancel, h) = listen(limits).await;
    let mut a = tokio::net::TcpStream::connect(addr).await.unwrap();
    a.write_all(b"GET /login HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await.unwrap();
    let started = std::time::Instant::now();
    assert!(closed_within(&mut a, Duration::from_secs(3)).await, "closed by the time limit");
    assert!(started.elapsed() >= Duration::from_millis(300), "not before the limit");
    // Cancelling ends the loop and open connections.
    let mut b = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel.cancel();
    assert!(closed_within(&mut b, Duration::from_secs(3)).await, "closed on cancel");
    tokio::time::timeout(Duration::from_secs(5), h).await.unwrap().unwrap();
}

// ---- Sign-in, sessions, CSRF ---------------------------------------------------------------

#[tokio::test]
async fn every_path_needs_a_session() {
    let (app, _) = app();
    let id = evil_row().player_id;
    for path in ["/", "/pilots", "/pilots?q=x", &format!("/pilot/{id}"), "/pilot/nope", "/bot-fill", "/logout", "/nope", "/admin"] {
        let (s, h, body) = send(&app, get_req(path, None)).await;
        assert_eq!(s, StatusCode::SEE_OTHER, "GET {path}");
        assert_eq!(h.get(header::LOCATION).unwrap(), "/login");
        assert!(body.is_empty());
        assert_security_headers(&h);
        // A made-up session cookie is no session.
        let fake = format!("__Host-steelcore_admin={}", "ab".repeat(32));
        let (s, _, _) = send(&app, get_req(path, Some(&fake))).await;
        assert_eq!(s, StatusCode::SEE_OTHER, "GET {path} with a made-up cookie");
    }
    for path in ["/", "/bot-fill", "/logout", "/pilots", "/nope"] {
        let (s, h, body) = send(&app, post_req(path, None, "value=off&confirm=yes")).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "POST {path}");
        assert!(!body.contains(EVIL) && !body.contains("&lt;script"));
        assert_security_headers(&h);
    }
    let (s, h, body) = send(&app, get_req("/login", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("type=\"password\""));
    assert_security_headers(&h);
    let (s, h, _) = send(&app, get_req("/style.css", None)).await;
    assert_eq!((s, h.get(header::CONTENT_TYPE).unwrap().to_str().unwrap()), (StatusCode::OK, "text/css; charset=utf-8"));
}

#[tokio::test]
async fn sign_in_cookie_and_sign_out() {
    let (app, _) = app();
    let (_, h, _) = send(&app, post_req("/login", None, &format!("token={TOKEN}"))).await;
    let set = h.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    for part in ["__Host-steelcore_admin=", "; Path=/", "; HttpOnly", "; SameSite=Strict", "; Secure", "; Max-Age=1800"] {
        assert!(set.contains(part), "{part} in {set}");
    }
    assert!(!set.contains("Domain"));
    let cookie = sign_in(&app).await;
    let (s, _, page) = send(&app, get_req("/", Some(&cookie))).await;
    assert_eq!(s, StatusCode::OK);
    let csrf = csrf_of(&page);
    // The login page sends a signed-in browser home.
    assert_eq!(send(&app, get_req("/login", Some(&cookie))).await.0, StatusCode::SEE_OTHER);
    // Sign-out needs the form token.
    assert_eq!(send(&app, post_req("/logout", Some(&cookie), "")).await.0, StatusCode::FORBIDDEN);
    let (s, h, _) = send(&app, post_req("/logout", Some(&cookie), &format!("csrf={csrf}"))).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(h.get(header::SET_COOKIE).unwrap().to_str().unwrap().contains("Max-Age=0"));
    assert_eq!(send(&app, get_req("/", Some(&cookie))).await.0, StatusCode::SEE_OTHER, "session gone");
    // Plain HTTP test setting: no Secure, no __Host- prefix.
    let st = Arc::new(AdminState::new(Arc::new(Fake::default()), digest(TOKEN.as_bytes()), false, 5));
    let (_, h, _) = send(&router(st), post_req("/login", None, &format!("token={TOKEN}"))).await;
    let set = h.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(set.starts_with("steelcore_admin=") && !set.contains("Secure") && set.contains("Max-Age=300"), "{set}");
}

#[tokio::test]
async fn wrong_token_and_rate_limit() {
    let (app, _) = app();
    for wrong in ["token=nope", "token=", "", &format!("token={TOKEN}x")] {
        let (s, h, body) = send(&app, post_req("/login", None, wrong)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{wrong}");
        assert!(h.get(header::SET_COOKIE).is_none());
        assert!(body.contains("Wrong token"));
    }
    // Fifth failure empties the bucket ...
    assert_eq!(send(&app, post_req("/login", None, "token=nope")).await.0, StatusCode::UNAUTHORIZED);
    // ... after which even the right token is not looked at.
    let (s, h, _) = send(&app, post_req("/login", None, &format!("token={TOKEN}"))).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert!(h.get(header::SET_COOKIE).is_none());
    // A successful sign-in costs nothing.
    let (app, _) = self::app();
    for _ in 0..10 {
        sign_in(&app).await;
    }
    // Cross-site sign-in posts are refused.
    let req = HttpRequest::post("/login").header("sec-fetch-site", "cross-site").body(Body::from(format!("token={TOKEN}"))).unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);
    // Bodies above 4 KiB are refused.
    let big = format!("token={}", "a".repeat(BODY_MAX + 10));
    assert_eq!(send(&app, post_req("/login", None, &big)).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn sessions_are_limited() {
    let (app, _) = app();
    let first = sign_in(&app).await;
    for _ in 0..MAX_SESSIONS {
        sign_in(&app).await;
    }
    assert_eq!(send(&app, get_req("/", Some(&first))).await.0, StatusCode::SEE_OTHER, "oldest session dropped");
}

#[tokio::test]
async fn bot_fill_needs_csrf_and_confirmation() {
    let (app, fake) = app();
    let cookie = sign_in(&app).await;
    let (_, _, page) = send(&app, get_req("/", Some(&cookie))).await;
    assert!(page.contains("class=\"on\">ON"));
    let csrf = csrf_of(&page);
    // Missing, wrong or foreign form token: refused, nothing written.
    for body in ["value=off&confirm=yes".to_owned(), format!("value=off&confirm=yes&csrf={}", "0".repeat(64)), format!("csrf={csrf}&csrf={csrf}&value=off&confirm=yes")] {
        let (s, _, _) = send(&app, post_req("/bot-fill", Some(&cookie), &body)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    }
    let other = sign_in(&app).await;
    let (_, _, other_page) = send(&app, get_req("/", Some(&other))).await;
    let other_csrf = csrf_of(&other_page);
    assert_ne!(other_csrf, csrf);
    let body = format!("value=off&confirm=yes&csrf={other_csrf}");
    assert_eq!(send(&app, post_req("/bot-fill", Some(&cookie), &body)).await.0, StatusCode::FORBIDDEN, "token of another session");
    let req = HttpRequest::post("/bot-fill")
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "same-site")
        .body(Body::from(format!("value=off&confirm=yes&csrf={csrf}")))
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN, "cross-site with the right token");
    let req = HttpRequest::post("/bot-fill")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "null")
        .body(Body::from(format!("value=off&confirm=yes&csrf={csrf}")))
        .unwrap();
    assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN, "Origin null");
    assert!(fake.who.lock().unwrap().is_empty());
    // Unknown value.
    assert_eq!(send(&app, post_req("/bot-fill", Some(&cookie), &format!("value=maybe&csrf={csrf}"))).await.0, StatusCode::BAD_REQUEST);
    // First the confirmation page, still nothing written.
    let (s, _, confirm) = send(&app, post_req("/bot-fill", Some(&cookie), &format!("value=off&csrf={csrf}"))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(confirm.contains("name=\"confirm\" value=\"yes\"") && confirm.contains("OFF"));
    assert!(fake.who.lock().unwrap().is_empty());
    // Confirmed: written once, with the session as author, and shown.
    let req = HttpRequest::post("/bot-fill")
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "same-origin")
        .body(Body::from(format!("value=off&confirm=yes&csrf={csrf}")))
        .unwrap();
    let (s, h, _) = send(&app, req).await;
    assert_eq!((s, h.get(header::LOCATION).unwrap().to_str().unwrap()), (StatusCode::SEE_OTHER, "/"));
    assert_eq!(*fake.fill.lock().unwrap(), Some(false));
    let who = fake.who.lock().unwrap().clone();
    assert_eq!(who.len(), 1);
    assert!(who[0].starts_with("admin session 1 ("), "{}", who[0]);
    assert!(!who[0].contains(&csrf) && !who[0].contains(cookie.split('=').nth(1).unwrap()));
    let (_, _, page) = send(&app, get_req("/", Some(&cookie))).await;
    assert!(page.contains("Bot fill is now OFF (was ON)") && page.contains("class=\"off\">OFF"));
    let (_, _, page) = send(&app, get_req("/", Some(&cookie))).await;
    assert!(!page.contains("Bot fill is now"), "the message is shown once");
}

/// A POST as a browser sends it: form body, the session cookie, and the
/// fetch metadata headers (`None` = header not sent).
fn browser_post(path: &str, cookie: Option<&str>, body: &str, site: Option<&str>, origin: Option<&str>) -> HttpRequest<Body> {
    let mut b = HttpRequest::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(s) = site {
        b = b.header("sec-fetch-site", s);
    }
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    b.body(Body::from(body.to_owned())).unwrap()
}

/// W959 Nachtrag 2: the page's own forms as a real browser posts them under
/// the earlier `Referrer-Policy: no-referrer` (`Sec-Fetch-Site: same-origin`,
/// `Origin: null`) are accepted: sign-in, bot fill, sign-out. Other sites
/// (`same-site`, `cross-site`, an unknown value; with or without `Origin`)
/// and `Origin: null` without `Sec-Fetch-Site` are refused, nothing written.
#[tokio::test]
async fn browser_posts_with_fetch_metadata() {
    let (app, fake) = app();
    let foreign: [(Option<&str>, Option<&str>); 9] = [
        (Some("cross-site"), None),
        (Some("cross-site"), Some("null")),
        (Some("cross-site"), Some("https://evil.example")),
        (Some("same-site"), None),
        (Some("same-site"), Some("null")),
        (Some("same-site"), Some("https://other.example.ts.net")),
        (Some("Same-Origin "), None),
        (None, Some("null")),
        (Some("cross-site"), Some("https://admin.example.ts.net")),
    ];
    // Sign-in.
    for (site, origin) in foreign {
        let (s, h, _) = send(&app, browser_post("/login", None, &format!("token={TOKEN}"), site, origin)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "login {site:?} {origin:?}");
        assert!(h.get(header::SET_COOKIE).is_none());
    }
    let (s, h, _) = send(&app, browser_post("/login", None, &format!("token={TOKEN}"), Some("same-origin"), Some("null"))).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "browser sign-in, Origin null");
    assert_security_headers(&h);
    let cookie = h.get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_owned();
    // The origin of the proxy's name is no problem either (nothing compares it with Host).
    let (s, _, _) = send(&app, browser_post("/login", None, &format!("token={TOKEN}"), Some("same-origin"), Some("https://admin.example.ts.net"))).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "browser sign-in, own origin");
    let (_, _, page) = send(&app, get_req("/", Some(&cookie))).await;
    let csrf = csrf_of(&page);

    // Bot fill.
    let fill = format!("value=off&confirm=yes&csrf={csrf}");
    for (site, origin) in foreign {
        let (s, _, _) = send(&app, browser_post("/bot-fill", Some(&cookie), &fill, site, origin)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "bot-fill {site:?} {origin:?}");
    }
    assert!(fake.who.lock().unwrap().is_empty(), "nothing written");
    let (s, _, confirm) = send(&app, browser_post("/bot-fill", Some(&cookie), &format!("value=off&csrf={csrf}"), Some("same-origin"), Some("null"))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(confirm.contains("name=\"confirm\" value=\"yes\""));
    let (s, h, _) = send(&app, browser_post("/bot-fill", Some(&cookie), &fill, Some("same-origin"), Some("null"))).await;
    assert_eq!((s, h.get(header::LOCATION).unwrap().to_str().unwrap()), (StatusCode::SEE_OTHER, "/"));
    assert_eq!(*fake.fill.lock().unwrap(), Some(false));
    assert_eq!(fake.who.lock().unwrap().len(), 1);
    // The form token is still needed with the right fetch metadata.
    let (s, _, _) = send(&app, browser_post("/bot-fill", Some(&cookie), "value=on&confirm=yes", Some("same-origin"), Some("null"))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "no form token");

    // Review: `Sec-Fetch-Site: none` (typed, bookmark) is this page, the form
    // token is still needed.
    let (s, _, _) = send(&app, browser_post("/bot-fill", Some(&cookie), &format!("value=on&csrf={csrf}"), Some("none"), None)).await;
    assert_eq!(s, StatusCode::OK, "Sec-Fetch-Site none: confirmation page");
    let (s, _, _) = send(&app, browser_post("/bot-fill", Some(&cookie), "value=on&confirm=yes", Some("none"), None)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "Sec-Fetch-Site none without form token");
    // Review: without Sec-Fetch-Site (an old browser, a script) a foreign
    // Origin is not compared, the form token decides: without it 403 for
    // bot fill and sign-out; sign-in without the admin token is 401.
    for path in ["/bot-fill", "/logout"] {
        let (s, _, _) = send(&app, browser_post(path, Some(&cookie), "value=on&confirm=yes", None, Some("https://evil.example"))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}: foreign origin, no token");
    }
    let (s, h, _) = send(&app, browser_post("/login", None, "token=", None, Some("https://evil.example"))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "sign-in: foreign origin, no token");
    assert!(h.get(header::SET_COOKIE).is_none());
    let (s, _, _) = send(&app, browser_post("/login", None, &format!("token={TOKEN}"), Some("none"), None)).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "sign-in with Sec-Fetch-Site none");
    assert_eq!(*fake.fill.lock().unwrap(), Some(false), "nothing written by these");
    assert_eq!(fake.who.lock().unwrap().len(), 1);

    // Sign-out.
    for (site, origin) in foreign {
        let (s, _, _) = send(&app, browser_post("/logout", Some(&cookie), &format!("csrf={csrf}"), site, origin)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "logout {site:?} {origin:?}");
    }
    assert_eq!(send(&app, get_req("/", Some(&cookie))).await.0, StatusCode::OK, "still signed in");
    let (s, h, _) = send(&app, browser_post("/logout", Some(&cookie), &format!("csrf={csrf}"), Some("same-origin"), Some("null"))).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(h.get(header::SET_COOKIE).unwrap().to_str().unwrap().contains("Max-Age=0"));
    assert_eq!(send(&app, get_req("/", Some(&cookie))).await.0, StatusCode::SEE_OTHER, "session gone");
}

#[tokio::test]
async fn pages_escape_foreign_text() {
    let (app, _) = app();
    let cookie = sign_in(&app).await;
    let id = evil_row().player_id;
    for path in ["/".to_owned(), "/pilots".to_owned(), "/pilots?q=script".to_owned(), format!("/pilot/{id}")] {
        let (s, _, page) = send(&app, get_req(&path, Some(&cookie))).await;
        assert_eq!(s, StatusCode::OK, "{path}");
        assert!(!page.contains("<script") && !page.contains("<b ") && !page.contains("<i>") && !page.contains("<hsd>"), "{path}: {page}");
        assert!(page.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;&quot;&gt;&lt;b onmouseover=&quot;1&quot;&gt;"), "{path}");
    }
    // The search text is echoed escaped.
    let (_, _, page) = send(&app, get_req("/pilots?q=%22%3E%3Cscript%3E", Some(&cookie))).await;
    assert!(page.contains("value=\"&quot;&gt;&lt;script&gt;\"") && !page.contains("<script"));
    // Unknown side filter is ignored, malformed query refused, unknown pilot 404.
    assert_eq!(send(&app, get_req("/pilots?side=%3Cx%3E", Some(&cookie))).await.0, StatusCode::OK);
    assert_eq!(send(&app, get_req("/pilots?q=%zz", Some(&cookie))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, get_req(&format!("/pilot/{}", Uuid::nil()), Some(&cookie))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&app, get_req("/pilot/%3Cscript%3E", Some(&cookie))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&app, get_req("/nope", Some(&cookie))).await.0, StatusCode::NOT_FOUND);
}
