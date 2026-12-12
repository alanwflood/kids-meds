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

const USER_COOKIE: &str = "kids_meds_user";
const MEDICINES: &[&str] = &["Calpol", "Nurofen", "Zirtek", "Bronchostop"];
const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M";

type Db = Arc<Mutex<Connection>>;

static CHILDREN: OnceLock<[String; 2]> = OnceLock::new();

/// The children's names, from the KID1 and KID2 environment variables.
fn children() -> &'static [String] {
    CHILDREN.get_or_init(|| {
        let kid = |key, default: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| {
                    eprintln!("{key} is not set, using \"{default}\"");
                    default.into()
                })
        };
        [kid("KID1", "Kid 1"), kid("KID2", "Kid 2")]
    })
}

/// Colour class for a child's badge: child-1, child-2, or child-0 for a name
/// that is no longer configured (e.g. old entries after a rename).
fn child_class(name: &str) -> String {
    let n = children().iter().position(|c| c == name).map_or(0, |i| i + 1);
    format!("child-{n}")
}

#[derive(Clone)]
struct AppState {
    db: Db,
    telegram: Option<Telegram>,
}

#[tokio::main]
async fn main() {
    let db_path = std::env::var("DATABASE_PATH").unwrap_or_else(|_| "kids-meds.db".into());
    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".into());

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
    let telegram = Telegram::from_env();
    match &telegram {
        Some(_) => println!("Telegram notifications enabled"),
        None => println!("Telegram notifications disabled (set TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID)"),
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

    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind");
    println!("Kids Meds listening on http://{addr} (database: {db_path})");
    axum::serve(listener, app).await.expect("server");
}

// ---------- templates ----------

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    error: Option<String>,
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexTemplate {
    user: String,
    medicines: &'static [&'static str],
    children: &'static [String],
    feed: FeedTemplate,
}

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

struct Dose {
    medicine: String,
    dosage: String,
    child: String,
    given_at: String,
    logged_by: String,
}

impl Dose {
    fn child_class(&self) -> String {
        child_class(&self.child)
    }

    fn given_at_display(&self) -> String {
        NaiveDateTime::parse_from_str(&self.given_at, TIME_FORMAT)
            .map(|t| t.format("%a %-d %b · %H:%M").to_string())
            .unwrap_or_else(|_| self.given_at.clone())
    }
}

fn render(t: impl Template) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ---------- auth ----------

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

fn dose_from_row(row: &rusqlite::Row) -> rusqlite::Result<Dose> {
    Ok(Dose {
        medicine: row.get(0)?,
        dosage: row.get(1)?,
        child: row.get(2)?,
        given_at: row.get(3)?,
        logged_by: row.get(4)?,
    })
}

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
    let since = (chrono::Local::now().naive_local()
        - chrono::Duration::hours(LATEST_WINDOW_HOURS))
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
            Ok(ChildLatest { child: child.as_str(), doses })
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(FeedTemplate { latest, doses })
}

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

async fn feed(State(AppState { db, .. }): State<AppState>, jar: CookieJar) -> Response {
    if current_user(&jar).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match load_feed(&db) {
        Ok(feed) => render(feed),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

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

#[derive(Clone)]
struct Telegram {
    client: reqwest::Client,
    token: String,
    chat_id: String,
}

impl Telegram {
    fn from_env() -> Option<Self> {
        let var = |k| std::env::var(k).ok().filter(|v: &String| !v.trim().is_empty());
        Some(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("http client"),
            token: var("TELEGRAM_BOT_TOKEN")?,
            chat_id: var("TELEGRAM_CHAT_ID")?,
        })
    }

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
        "icons/apple-touch-icon.png" => {
            (include_bytes!("../static/icons/apple-touch-icon.png"), "image/png")
        }
        "manifest.webmanifest" => (
            include_bytes!("../static/manifest.webmanifest"),
            "application/manifest+json",
        ),
        "sw.js" => (include_bytes!("../static/sw.js"), "text/javascript"),
        _ => return None,
    })
}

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
