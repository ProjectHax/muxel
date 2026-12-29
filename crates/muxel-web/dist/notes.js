// Shows notifications on phones, where a page can't. It keeps nothing and fetches nothing.
addEventListener("install", () => skipWaiting());
addEventListener("activate", (event) => event.waitUntil(clients.claim()));
addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil(
    clients.matchAll({ type: "window" }).then(async ([page]) => {
      if (!page) return clients.openWindow("/");
      await page.focus();
      page.postMessage(event.notification.data);
    }),
  );
});
