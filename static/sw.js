// Caches only the static shell (scripts, styles, icons). Pages and the feed
// always come from the network: a stale "last given" time for a medicine
// would be worse than no answer at all.
const CACHE = "kids-meds-v1";
const ASSETS = [
  "/static/htmx.min.js",
  "/static/alpine.min.js",
  "/static/open-props.min.css",
  "/static/normalize.min.css",
  "/static/app.css",
  "/static/icons/icon.svg",
  "/static/icons/icon-192.png",
];

const OFFLINE_PAGE = `<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Offline · Kids Meds</title>
<link rel="stylesheet" href="/static/open-props.min.css">
<link rel="stylesheet" href="/static/normalize.min.css">
<link rel="stylesheet" href="/static/app.css">
</head><body><main class="login">
<h1>Kids Meds</h1>
<p>Can't reach the server. Check you're on the home Wi-Fi, then try again.</p>
<button type="submit" onclick="location.reload()">Retry</button>
</main></body></html>`;

self.addEventListener("install", (event) => {
  event.waitUntil(caches.open(CACHE).then((cache) => cache.addAll(ASSETS)));
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const { request } = event;
  if (request.method !== "GET") return;

  if (request.mode === "navigate") {
    event.respondWith(
      fetch(request).catch(() =>
        new Response(OFFLINE_PAGE, { headers: { "Content-Type": "text/html; charset=utf-8" } }),
      ),
    );
    return;
  }

  // Static assets: serve from cache straight away, refresh it in the background.
  if (new URL(request.url).pathname.startsWith("/static/")) {
    event.respondWith(
      caches.open(CACHE).then(async (cache) => {
        const cached = await cache.match(request);
        const network = fetch(request)
          .then((res) => {
            if (res.ok) cache.put(request, res.clone());
            return res;
          })
          .catch(() => cached);
        return cached || network;
      }),
    );
  }
});
