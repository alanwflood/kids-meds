//! Kids Meds: a small LAN-only web app for logging the children's medicine.
//!
//! Server-rendered with askama templates; htmx swaps the feed after each
//! save and Alpine handles the little bits of form state. Everything the app
//! needs (templates, CSS, JS, icons) is compiled into the binary, so the only
//! files on disk are config.toml and the SQLite database in the config dir.

use std::sync::{Arc, Mutex, OnceLock};

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::NaiveDateTime;
use rusqlite::{Connection, params};
use serde::Deserialize;

/// Holds the logged-in user's name. There are no passwords: the app is only
/// reachable on the home network, so the name is just for "logged by".
const USER_COOKIE: &str = "kids_meds_user";
/// Medicines offered in the dropdown; anything else goes in "Other".
const MEDICINES: &[&str] = &["Calpol", "Nurofen", "Zirtek", "Bronchostop"];
/// Format of the form's datetime-local input, and of `given_at` in the database.
/// Times are naive local time as entered on the phone.
const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M";

/// One shared connection is plenty for a household's worth of traffic.
type Db = Arc<Mutex<Connection>>;

// ---------- config ----------

/// Written to config.toml on first run so there is something to edit.
const DEFAULT_CONFIG: &str = r#"# Kids Meds configuration. Restart the app after editing.

port = 3000

[children]
kid1 = "Kid 1"
kid2 = "Kid 2"

# Optional: post each new dose to a Telegram group.
# Remove the # from both lines and fill them in to enable.
[telegram]
# bot_token = "123456789:AA..."
# chat_id = -100123456789
"#;

/// The contents of config.toml.
#[derive(Deserialize)]
struct Config {
    #[serde(default = "default_port")]
    port: u16,
    children: Children,
    #[serde(default)]
    telegram: TelegramConfig,
}

/// The two children's names, as shown on the form and in the feed.
#[derive(Deserialize)]
struct Children {
    kid1: String,
    kid2: String,
}

/// Telegram is only enabled when both values are set.
#[derive(Deserialize, Default)]
struct TelegramConfig {
    bot_token: Option<String>,
    chat_id: Option<i64>,
}

fn default_port() -> u16 {
    3000
}

/// Loaded once at startup; global so templates can reach the children's names.
static CONFIG: OnceLock<Config> = OnceLock::new();
static CHILDREN: OnceLock<[String; 2]> = OnceLock::new();

/// Loads config.toml from the config dir, writing the default one first if it
/// doesn't exist yet.
fn load_config(path: &std::path::Path) -> Config {
    if !path.exists() {
        std::fs::write(path, DEFAULT_CONFIG)
            .unwrap_or_else(|e| panic!("write default config to {}: {e}", path.display()));
        println!(
            "Created {} with default settings; edit it to set the children's names",
            path.display()
        );
    }
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    toml::from_str(&text).unwrap_or_else(|e| panic!("invalid {}:\n{e}", path.display()))
}

/// The children's names, from the [children] section of config.toml.
fn children() -> &'static [String] {
    CHILDREN.get_or_init(|| {
        let c = &CONFIG.get().expect("config loaded").children;
        [c.kid1.trim().to_string(), c.kid2.trim().to_string()]
    })
}

/// Colour class for a child's badge: child-1, child-2, or child-0 for a name
/// that is no longer configured (e.g. old entries after a rename).
fn child_class(name: &str) -> String {
    let n = children()
        .iter()
        .position(|c| c == name)
        .map_or(0, |i| i + 1);
    format!("child-{n}")
}

/// Shared by every request handler.
#[derive(Clone)]
struct AppState {
    db: Db,
    telegram: Option<Telegram>,
}

#[tokio::main]
async fn main() {
    // config.toml and the SQLite database both live in the config dir.
    let config_dir =
        std::path::PathBuf::from(std::env::var("CONFIG_DIR").unwrap_or_else(|_| ".".into()));
    std::fs::create_dir_all(&config_dir)
        .unwrap_or_else(|e| panic!("create config dir {}: {e}", config_dir.display()));
    let config = CONFIG.get_or_init(|| load_config(&config_dir.join("config.toml")));
    let db_path = config_dir.join("kids-meds.db");
    let port = config.port;

    // The schema is created on first run; there are no migrations yet.
    let conn = Connection::open(&db_path).expect("open database");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS doses (
            id         INTEGER PRIMARY KEY,
            medicine   TEXT NOT NULL,
            dosage     TEXT NOT NULL,
            child      TEXT NOT NULL,
            given_at   TEXT NOT NULL,
            logged_by  TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (datetime('now'))
        );
        CREATE INDEX IF NOT EXISTS doses_given_at ON doses (given_at DESC);",
    )
    .expect("migrate database");
    let db: Db = Arc::new(Mutex::new(conn));

    println!("Children: {}", children().join(", "));
    let telegram = Telegram::from_config(&config.telegram);
    match &telegram {
        Some(_) => println!("Telegram notifications enabled"),
        None => {
            println!(
                "Telegram notifications disabled (set bot_token and chat_id under [telegram])"
            );
        }
    }

    let app = Router::new()
        .route("/", get(index))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/doses", post(create_dose))
        .route("/feed", get(feed))
        .route("/static/{*file}", get(static_file))
        .route("/manifest.webmanifest", get(manifest))
        .route("/sw.js", get(service_worker))
        .with_state(AppState { db, telegram });

    // Listen on all interfaces so other devices on the LAN can reach it.
    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind");
    println!(
        "Kids Meds listening on http://{addr} (database: {})",
        db_path.display()
    );
    axum::serve(listener, app).await.expect("server");
}

// ---------- templates ----------

/// The name-only sign-in page.
#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    error: Option<String>,
}

/// The main page: the dose form beside the feed.
#[derive(Template)]
#[template(path = "index.html")]
struct IndexTemplate {
    user: String,
    medicines: &'static [&'static str],
    children: &'static [String],
    feed: FeedTemplate,
}

/// The "Last given" summary plus the list of recent doses. Rendered inside
/// the main page, and on its own as the htmx response after a save or refresh.
#[derive(Template)]
#[template(path = "feed.html")]
struct FeedTemplate {
    latest: Vec<ChildLatest>,
    doses: Vec<Dose>,
}

/// The most recent dose of each medicine for one child.
struct ChildLatest {
    child: &'static str,
    doses: Vec<Dose>,
}

impl ChildLatest {
    fn child_class(&self) -> String {
        child_class(self.child)
    }
}

/// One logged dose, as stored in the doses table.
struct Dose {
    medicine: String,
    dosage: String,
    child: String,
    /// Naive local time in `TIME_FORMAT`.
    given_at: String,
    logged_by: String,
}

impl Dose {
    fn child_class(&self) -> String {
        child_class(&self.child)
    }

    /// e.g. "Sat 12 Dec · 14:30". Falls back to the raw value if it won't parse.
    fn given_at_display(&self) -> String {
        NaiveDateTime::parse_from_str(&self.given_at, TIME_FORMAT).map_or_else(
            |_| self.given_at.clone(),
            |t| t.format("%a %-d %b · %H:%M").to_string(),
        )
    }
}

/// Renders a template, turning a render error into a 500.
fn render(t: impl Template) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ---------- auth ----------

/// The signed-in user's name, if the cookie is set.
fn current_user(jar: &CookieJar) -> Option<String> {
    jar.get(USER_COOKIE)
        .map(|c| c.value().trim().to_string())
        .filter(|u| !u.is_empty())
}

async fn login_page(jar: CookieJar) -> Response {
    if current_user(&jar).is_some() {
        return Redirect::to("/").into_response();
    }
    render(LoginTemplate { error: None })
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
}

/// Stores the name in a long-lived cookie; there is no password to check.
async fn login(jar: CookieJar, Form(form): Form<LoginForm>) -> Response {
    let username = form.username.trim();
    if username.is_empty() {
        return render(LoginTemplate {
            error: Some("Please enter your name.".into()),
        });
    }
    let cookie = Cookie::build((USER_COOKIE, username.to_string()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .permanent()
        .build();
    (jar.add(cookie), Redirect::to("/")).into_response()
}

async fn logout(jar: CookieJar) -> Response {
    let jar = jar.remove(Cookie::build(USER_COOKIE).path("/"));
    (jar, Redirect::to("/login")).into_response()
}

// ---------- pages ----------

/// How far back the "last given" summary looks.
const LATEST_WINDOW_HOURS: i64 = 48;

/// Maps a `SELECT medicine, dosage, child, given_at, logged_by` row.
fn dose_from_row(row: &rusqlite::Row) -> rusqlite::Result<Dose> {
    Ok(Dose {
        medicine: row.get(0)?,
        dosage: row.get(1)?,
        child: row.get(2)?,
        given_at: row.get(3)?,
        logged_by: row.get(4)?,
    })
}

/// Loads everything the feed shows: the latest 100 doses, and for each child
/// the most recent dose of each medicine within `LATEST_WINDOW_HOURS`.
fn load_feed(db: &Db) -> rusqlite::Result<FeedTemplate> {
    let conn = db.lock().unwrap();

    let doses = conn
        .prepare(
            "SELECT medicine, dosage, child, given_at, logged_by
             FROM doses ORDER BY given_at DESC, id DESC LIMIT 100",
        )?
        .query_map([], dose_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    // given_at is stored as naive local time, so compare against the local clock.
    let since = (chrono::Local::now().naive_local() - chrono::Duration::hours(LATEST_WINDOW_HOURS))
        .format(TIME_FORMAT)
        .to_string();
    let mut stmt = conn.prepare(
        "SELECT medicine, dosage, child, given_at, logged_by FROM (
             SELECT *, ROW_NUMBER() OVER (
                 PARTITION BY child, medicine ORDER BY given_at DESC, id DESC
             ) AS rn
             FROM doses WHERE child = ?1 AND given_at >= ?2
         ) WHERE rn = 1 ORDER BY given_at DESC",
    )?;
    let latest = children()
        .iter()
        .map(|child| {
            let doses = stmt
                .query_map(params![child, since], dose_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ChildLatest {
                child: child.as_str(),
                doses,
            })
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(FeedTemplate { latest, doses })
}

/// The main page; sends anyone not signed in to /login.
async fn index(State(AppState { db, .. }): State<AppState>, jar: CookieJar) -> Response {
    let Some(user) = current_user(&jar) else {
        return Redirect::to("/login").into_response();
    };
    match load_feed(&db) {
        Ok(feed) => render(IndexTemplate {
            user,
            medicines: MEDICINES,
            children: children(),
            feed,
        }),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Just the feed, polled by htmx every 30 seconds so other phones' doses appear.
async fn feed(State(AppState { db, .. }): State<AppState>, jar: CookieJar) -> Response {
    if current_user(&jar).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match load_feed(&db) {
        Ok(feed) => render(feed),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The dose form as submitted. Optional fields default to empty so a missing
/// value produces a friendly validation message rather than a 422.
#[derive(Deserialize)]
struct DoseForm {
    medicine: String,
    #[serde(default)]
    other_medicine: String,
    given_at: String,
    dosage: String,
    #[serde(default)]
    child: String,
}

/// Validation failures are swapped into the form's error slot instead of the feed.
fn form_error(msg: &str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert("HX-Retarget", "#form-error".parse().unwrap());
    headers.insert("HX-Reswap", "innerHTML".parse().unwrap());
    (headers, Html(msg.to_string())).into_response()
}

/// Validates and saves a dose, notifies Telegram if enabled, and returns the
/// refreshed feed for htmx to swap in.
async fn create_dose(
    State(AppState { db, telegram }): State<AppState>,
    jar: CookieJar,
    Form(form): Form<DoseForm>,
) -> Response {
    let Some(user) = current_user(&jar) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    let medicine = if form.medicine == "Other" {
        form.other_medicine.trim().to_string()
    } else if MEDICINES.contains(&form.medicine.as_str()) {
        form.medicine.clone()
    } else {
        String::new()
    };
    if medicine.is_empty() {
        return form_error("Please choose a medicine (or type one in for Other).");
    }
    let dosage = form.dosage.trim();
    if dosage.is_empty() {
        return form_error("Please enter a dosage.");
    }
    if !children().contains(&form.child) {
        return form_error("Please choose a child.");
    }
    let Ok(given_at) = NaiveDateTime::parse_from_str(&form.given_at, TIME_FORMAT) else {
        return form_error("Please enter a valid time.");
    };

    let dose = Dose {
        medicine,
        dosage: dosage.to_string(),
        child: form.child,
        given_at: given_at.format(TIME_FORMAT).to_string(),
        logged_by: user,
    };
    let inserted = db.lock().unwrap().execute(
        "INSERT INTO doses (medicine, dosage, child, given_at, logged_by) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![dose.medicine, dose.dosage, dose.child, dose.given_at, dose.logged_by],
    );
    if let Err(e) = inserted {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }

    // Sent in the background so a slow or failing Telegram never blocks saving.
    if let Some(telegram) = telegram {
        let text = format!(
            "💊 {} {} → {} at {} (logged by {})",
            dose.medicine,
            dose.dosage,
            dose.child,
            dose.given_at_display(),
            dose.logged_by
        );
        tokio::spawn(async move { telegram.send(&text).await });
    }

    match load_feed(&db) {
        Ok(feed) => render(feed),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ---------- telegram ----------

/// Posts new doses to a Telegram group via the Bot API.
#[derive(Clone)]
struct Telegram {
    client: reqwest::Client,
    token: String,
    chat_id: i64,
}

impl Telegram {
    /// None unless both `bot_token` and `chat_id` are set.
    fn from_config(config: &TelegramConfig) -> Option<Self> {
        let token = config
            .bot_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())?;
        Some(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("http client"),
            token: token.to_string(),
            chat_id: config.chat_id?,
        })
    }

    /// Sends a plain-text message. Failures are logged, never returned: a
    /// dose is already saved by the time this runs.
    async fn send(&self, text: &str) {
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.token);
        let body = serde_json::json!({ "chat_id": self.chat_id, "text": text });
        match self.client.post(&url).json(&body).send().await {
            Ok(res) if res.status().is_success() => {}
            Ok(res) => {
                let status = res.status();
                let detail = res.text().await.unwrap_or_default();
                eprintln!("Telegram send failed: {status} {detail}");
            }
            // Strip the URL so the bot token never ends up in the logs.
            Err(e) => eprintln!("Telegram send failed: {}", e.without_url()),
        }
    }
}

// ---------- static assets (embedded so the binary is self-contained) ----------

/// Embedded static files, by path under static/.
fn asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    Some(match path {
        "htmx.min.js" => (include_bytes!("../static/htmx.min.js"), "text/javascript"),
        "alpine.min.js" => (include_bytes!("../static/alpine.min.js"), "text/javascript"),
        "open-props.min.css" => (include_bytes!("../static/open-props.min.css"), "text/css"),
        "normalize.min.css" => (include_bytes!("../static/normalize.min.css"), "text/css"),
        "app.css" => (include_bytes!("../static/app.css"), "text/css"),
        "icons/icon.svg" => (include_bytes!("../static/icons/icon.svg"), "image/svg+xml"),
        "icons/icon-192.png" => (include_bytes!("../static/icons/icon-192.png"), "image/png"),
        "icons/icon-512.png" => (include_bytes!("../static/icons/icon-512.png"), "image/png"),
        "icons/apple-touch-icon.png" => (
            include_bytes!("../static/icons/apple-touch-icon.png"),
            "image/png",
        ),
        "manifest.webmanifest" => (
            include_bytes!("../static/manifest.webmanifest"),
            "application/manifest+json",
        ),
        "sw.js" => (include_bytes!("../static/sw.js"), "text/javascript"),
        _ => return None,
    })
}

/// Serves an embedded asset with its content type and the given caching policy.
fn serve_asset(path: &str, cache_control: &'static str) -> Response {
    let Some((body, content_type)) = asset(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, cache_control),
        ],
        body,
    )
        .into_response()
}

/// /static/*: cached for a day; the service worker refreshes them in the background.
async fn static_file(Path(file): Path<String>) -> Response {
    serve_asset(&file, "public, max-age=86400")
}

// The manifest and service worker live at the root so the worker's scope
// covers the whole app, and are never cached so updates reach phones quickly.
async fn manifest() -> Response {
    serve_asset("manifest.webmanifest", "no-cache")
}

async fn service_worker() -> Response {
    serve_asset("sw.js", "no-cache")
}
