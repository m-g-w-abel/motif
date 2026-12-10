// The static guest page's service worker (#336, src/lib/weblink.ts): requests under link/ (covers in
// <img src>, fetches) go to the page that made them, which asks the jam's host over iroh.
const BASE = new URL('link/', self.registration.scope).href;
/** How long the page may take to answer. */
const WAIT_MS = 30_000;

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

/** Covers are named by their content, so they never change: kept here, as the HTTP cache keeps them on the LAN
 * (it doesn't for a worker's answers). Without this, the player's cover went over the relay five times a second. */
const ART = 'link-art-v1';
/** Answers on their way, by cache key: a grid asks for many covers at once, some of them twice. */
const coming = new Map();

self.addEventListener('fetch', (e) => {
  if (!e.request.url.startsWith(BASE) || e.request.method !== 'GET') return;
  const path = '/' + e.request.url.slice(BASE.length);
  if (!path.startsWith('/art/')) return e.respondWith(ask(e.clientId, path));
  // The token changes with each join, the cover doesn't.
  const key = new URL(path.replace(/[?&]token=[^&]*/, ''), BASE).href;
  e.respondWith(cached(key, () => ask(e.clientId, path)));
});

async function cached(key, fetch) {
  const cache = await caches.open(ART);
  const hit = await cache.match(key);
  if (hit) return hit;
  if (!coming.has(key)) {
    const answer = fetch().then(async (response) => {
      if (response.ok) await cache.put(key, response.clone());
      return response;
    });
    coming.set(key, answer.finally(() => coming.delete(key)));
  }
  return (await coming.get(key)).clone();
}

async function ask(clientId, path) {
  const client = await self.clients.get(clientId);
  if (!client) return new Response(null, { status: 503 });
  const channel = new MessageChannel();
  const answer = new Promise((resolve) => {
    channel.port1.onmessage = (e) => resolve(e.data);
    setTimeout(() => resolve({ error: 'no answer' }), WAIT_MS);
  });
  client.postMessage({ path, port: channel.port2 }, [channel.port2]);
  const { status, headers, body, error } = await answer;
  if (error) return new Response(null, { status: 502, statusText: error });
  return new Response(body, { status, headers });
}
