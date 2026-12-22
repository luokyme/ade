// Keeps the app shell available offline and shows push notifications from Ade.
const CACHE = "ade-shell-v3";
const SHELL = ["/", "/app.js", "/markdown.js", "/app.css", "/manifest.webmanifest", "/icon-192.png"];

self.addEventListener("install", (event) => {
  event.waitUntil(caches.open(CACHE).then((cache) => cache.addAll(SHELL)).then(() => self.skipWaiting()));
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys().then((keys) => {
      const upgraded = keys.some((key) => key !== CACHE);
      return Promise.all(keys.filter((key) => key !== CACHE).map((key) => caches.delete(key)))
        .then(() => self.clients.claim())
        .then(() => {
          if (!upgraded) return undefined;
          // Reload open pages once so they pick up the new shell immediately.
          return self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((clients) =>
            Promise.all(
              clients.map((client) => {
                if (typeof client.navigate !== "function") return undefined;
                return client.navigate(client.url).catch(() => undefined);
              }),
            ),
          );
        });
    }),
  );
});

// Network first, so a deployed update shows up on the next load.
self.addEventListener("fetch", (event) => {
  const url = new URL(event.request.url);
  if (event.request.method !== "GET" || url.origin !== location.origin || !SHELL.includes(url.pathname)) {
    return;
  }
  event.respondWith(
    fetch(event.request, { cache: "no-store" })
      .then((response) => {
        const copy = response.clone();
        caches.open(CACHE).then((cache) => cache.put(event.request, copy));
        return response;
      })
      .catch(() => caches.match(event.request, { ignoreSearch: true })),
  );
});

self.addEventListener("push", (event) => {
  let data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch (error) {
    data = { title: "Ade", body: event.data ? event.data.text() : "" };
  }
  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((clients) => {
      const watching = clients.some((client) => client.visibilityState === "visible");
      if (watching) return undefined;
      return self.registration.showNotification(data.title || "Ade", {
        body: data.body || "",
        tag: data.session || "ade",
        renotify: true,
        icon: "/icon-192.png",
        badge: "/icon-192.png",
        data: { session: data.session },
      });
    }),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const session = event.notification.data && event.notification.data.session;
  const target = session ? `/?chat=${encodeURIComponent(session)}` : "/";
  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((clients) => {
      for (const client of clients) {
        if ("focus" in client) {
          client.postMessage({ type: "openChat", session });
          return client.focus();
        }
      }
      return self.clients.openWindow(target);
    }),
  );
});
