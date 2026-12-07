// EitaaBun's transport imports node-fetch. Use Bun's native TLS client
// with a bounded request lifetime so a stalled poll can be retried.
export default function request(url: string, options: RequestInit) {
  return fetch(url, {...options, redirect: "error", signal: AbortSignal.timeout(20000)});
}
