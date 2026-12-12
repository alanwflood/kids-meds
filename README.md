# Kids Meds

A small web app for logging the children's medicine doses, for use on a home
network. Anyone on the network signs in with just a name, logs a dose, and
everyone sees it in a shared feed. It can also post each dose to a Telegram
group.

- **Log a dose:** child, medicine (Calpol, Nurofen, Zirtek, Bronchostop or
  Other), time (defaults to now) and dosage.
- **Last given:** for each child, the most recent dose of each medicine in the
  past 48 hours, with a live "2h 15m ago".
- **Feed:** the latest 100 doses with who logged them. Refreshes every 30
  seconds so doses logged on another phone appear.
- **Telegram:** optional message to a group for every new dose.
- **Installable:** has a web app manifest and service worker, so it can be
  added to a phone's home screen.

> [!WARNING]
> There are no passwords. Only run this on a network you trust, and never
> expose the port to the internet.

## Quick start (Docker)

1. Edit `compose.yaml`: set `TZ` (e.g. `Europe/Dublin`) and set `PUID`/`PGID`
   to the output of `id -u` and `id -g`.
2. Start it:
   ```sh
   docker compose up -d --build
   ```
3. On first start a default `./config/config.toml` is created. Edit it (see
   [Configuration](#configuration)), then:
   ```sh
   docker compose restart
   ```
4. Open `http://<server-ip>:3000` on any device on the network.

Logs: `docker compose logs -f`.

### Container conventions

The image follows [linuxserver.io](https://www.linuxserver.io/) conventions:

| Setting          | Purpose                                                                                                      |
| ---------------- | ------------------------------------------------------------------------------------------------------------ |
| `/config` volume | Holds `config.toml` and `kids-meds.db`. Back up this folder.                                                 |
| `PUID` / `PGID`  | The app runs as user `abc` with these IDs (default 911), so files in `/config` are owned by you on the host. |
| `TZ`             | Timezone, e.g. `Europe/Dublin`. Used for the 48-hour "Last given" window.                                    |
| `UMASK`          | Optional file-creation mask.                                                                                 |
| Port `3000`      | The web UI. Must match `port` in `config.toml`.                                                              |

`CONFIG_DIR` can change the `/config` location, either at build time
(`--build-arg CONFIG_DIR=/somewhere`) or at runtime (`-e CONFIG_DIR=...`).

Without Compose:

```sh
docker build -t kids-meds .
docker run -d --name kids-meds --restart unless-stopped \
  -e PUID=1000 -e PGID=1000 -e TZ=Europe/Dublin \
  -p 3000:3000 -v "$PWD/config:/config" kids-meds
```

## Configuration

All settings live in `config.toml` in the config dir. Restart the app after
editing. See [`config.example.toml`](config.example.toml).

```toml
port = 3000

[children]
kid1 = "John"
kid2 = "Jane"

# Optional: leave out to disable Telegram.
[telegram]
bot_token = "123456789:AA..."
chat_id = -100123456789
```

| Key                  | Default   | Notes                                                |
| -------------------- | --------- | ---------------------------------------------------- |
| `port`               | `3000`    | Port to listen on (all interfaces).                  |
| `children.kid1`      | `"Kid 1"` | Shown first, with a pink badge.                      |
| `children.kid2`      | `"Kid 2"` | Shown second, with a cyan badge.                     |
| `telegram.bot_token` | unset     | Telegram is only enabled when both values are set.   |
| `telegram.chat_id`   | unset     | The group's numeric ID (usually starts with `-100`). |

Doses are stored with the child's name. If you rename a child, their older
doses stay in the feed with a grey badge.

`config.toml` contains the bot token. It is ignored by git and Docker builds;
keep it that way.

### Telegram setup

1. In Telegram, message **@BotFather**, send `/newbot` and follow the prompts.
   Copy the token it gives you into `bot_token`.
2. Add the bot to your family group, then send a message in the group that
   mentions it, e.g. `hello @YourBotName`.
3. Open `https://api.telegram.org/bot<TOKEN>/getUpdates` in a browser and copy
   the `"chat":{"id":...}` number (including the minus sign) into `chat_id`.
4. Restart the app. The log should say `Telegram notifications enabled`.

Messages look like:

> 💊 Calpol 5ml → Jane at Sat 12 Dec · 14:30 (logged by Alan)

A failed send is logged and never blocks saving the dose. If the token leaks,
send `/revoke` to @BotFather for a new one.

## Running without Docker

Needs a recent stable Rust toolchain.

```sh
cargo run --release
```

`config.toml` and `kids-meds.db` are read from and written to the current
directory. Set `CONFIG_DIR` to use another folder:

```sh
CONFIG_DIR=./config cargo run --release
```

## Installing on a phone

- **iPhone:** Safari → Share → Add to Home Screen.
- **Android:** Chrome menu → Add to Home screen.

Over plain `http://` it installs as a home-screen shortcut that opens
full-screen. Browsers only enable the service worker over HTTPS, so the
offline page and asset caching need HTTPS (for example via Caddy or
`tailscale serve`). The app works the same either way.

The service worker only caches static files. Pages and the feed always come
from the server, so "last given" times are never stale.

## How it works

- **Server:** Rust with [axum](https://github.com/tokio-rs/axum), HTML
  templates via [askama](https://github.com/askama-rs/askama), SQLite via
  [rusqlite](https://github.com/rusqlite/rusqlite).
- **Frontend:** [htmx](https://htmx.org/) posts the form and swaps in the
  re-rendered feed; [Alpine.js](https://alpinejs.dev/) handles form state and
  the live "ago" times; [Open Props](https://open-props.style/) for CSS tokens.
- **Single binary:** templates, CSS, JS and icons are compiled in. No internet
  access is needed, apart from Telegram.
- **Times** are stored as the local time entered on the phone
  (`YYYY-MM-DDTHH:MM`), with no timezone conversion.

### Project layout

```
src/main.rs              All server code: config, routes, database, Telegram
templates/               askama templates (base, login, index, feed fragment)
static/                  CSS, vendored htmx/Alpine/Open Props, icons, PWA files
docker/entrypoint.sh     PUID/PGID/UMASK handling, then drops to user abc
Dockerfile               Multi-stage build on Debian trixie
compose.yaml             Example Compose service
config.example.toml      Annotated example config
```

### Changing the medicine list

Edit `MEDICINES` in `src/main.rs` and rebuild.
