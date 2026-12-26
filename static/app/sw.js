"use strict";
// Only shows a page of its own while Layra cannot be reached. No data is kept on the device.
const CACHE = "layra-{version}";
self.addEventListener("install", (e) => {
  self.skipWaiting();
  e.waitUntil(caches.open(CACHE).then((c) => c.add(new Request("/offline", { cache: "reload" }))));
});
self.addEventListener("activate", (e) => {
  e.waitUntil(caches.keys().then((all) => Promise.all(all.filter((k) => k !== CACHE).map((k) => caches.delete(k)))).then(() => self.clients.claim()));
});
self.addEventListener("fetch", (e) => {
  if (e.request.mode !== "navigate" || !["/", "/login"].includes(new URL(e.request.url).pathname)) return;
  const offline = () => caches.match("/offline").then((r) => r || Response.error());
  // 502 to 504: the web server in front answers, Layra behind it does not
  e.respondWith(fetch(e.request).then((r) => (r.status >= 502 && r.status <= 504 ? offline() : r), offline));
});
