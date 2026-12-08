// Pact's service worker: shows notifications the server pushes, and opens
// the dashboard when one is clicked. It caches nothing.

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

self.addEventListener("push", (event) => {
  let message = { title: "Pact", body: "", url: "/", tag: "" };
  try {
    message = { ...message, ...event.data.json() };
  } catch (_) {
    if (event.data) message.body = event.data.text();
  }
  event.waitUntil(
    self.registration.showNotification(message.title, {
      body: message.body,
      tag: message.tag || undefined,
      // A newer message with the same tag replaces the older one; without
      // this, it would do so silently.
      renotify: Boolean(message.tag),
      icon: "/icon-192.png",
      badge: "/badge-96.png",
      data: { url: message.url || "/", action: message.action?.url },
      actions: message.action ? [{ action: "more", title: message.action.title }] : [],
    }),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const data = event.notification.data || {};
  const target = event.action === "more" && data.action ? data.action : data.url;
  const url = new URL(target || "/", self.location.origin).href;
  event.waitUntil(
    (async () => {
      const open = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      for (const client of open) {
        if (new URL(client.url).origin === self.location.origin) {
          await client.focus();
          return client.navigate(url).catch(() => client);
        }
      }
      return self.clients.openWindow(url);
    })(),
  );
});
