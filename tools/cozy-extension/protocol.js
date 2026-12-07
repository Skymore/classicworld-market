export function allowedURL(url) {
  try {
    const parsed = new URL(url);
    if (parsed.origin !== 'https://cozy.markets' || parsed.hash) return false;
    const path = parsed.pathname;
    if (!(/^\/api\/items(?:\/[0-9]+(?:\/sightings)?)?$/.test(path))) return false;
    const keys = new Set(['page', 'size', 'sort', 'dir', 'within', 'group', 'show', 'shop', 'chart']);
    return [...parsed.searchParams.keys()].every(key => keys.has(key));
  } catch { return false; }
}

// chrome.scripting serializes this function, so it has no module references.
export async function readCozyJSON(url) {
  if (location.origin !== 'https://cozy.markets' ||
      !/^https:\/\/cozy\.markets\/api\/items(?:\/|\?|$)/.test(url)) {
    return {error: 'unexpected_origin'};
  }
  try {
    const response = await fetch(url, {
      credentials: 'same-origin', cache: 'no-cache',
      signal: AbortSignal.timeout(45000),
    });
    const type = response.headers.get('content-type') || '';
    if (response.status !== 200 || !type.includes('json')) {
      return {status: response.status, type};
    }
    const text = await response.text();
    if (text.length > 24 * 1024 * 1024) return {error: 'response_too_large'};
    return {status: 200, type, text};
  } catch {
    return {error: 'page_fetch_failed'};
  }
}
