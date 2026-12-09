// The static guest page's service worker (#336, src/lib/weblink.ts): requests under link/ (covers in
// <img src>, fetches) go to the page that made them, which asks the jam's host over iroh.
const BASE = new URL('link/', self.registration.scope).href;
/** How long the page may take to answer. */
const WAIT_MS = 30_000;

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

self.addEventListener('fetch', (e) => {
  if (!e.request.url.startsWith(BASE) || e.request.method !== 'GET') return;
  e.respondWith(ask(e.clientId, '/' + e.request.url.slice(BASE.length)));
});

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
