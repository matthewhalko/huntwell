// Where the assistant may work. The person chooses the sites (Settings, in the
// account menu); nothing else is open to it.
//
// Two locks, both needed:
// - Chrome's own: the extension holds host permission only for the chosen
//   sites (asked for one at a time, given back when a site is switched off), so
//   on any other page `chrome.scripting` simply fails.
// - Ours: every tool checks the tab's address against the list first, because
//   two sites (LinkedIn, Reddit) are in the manifest for the queue and Chrome
//   would let the assistant onto them whether or not it is switched on there.
//
// The assistant also only ever touches the one tab a conversation began in.

export const PRESETS = [
  { id: 'linkedin', name: 'LinkedIn', domains: ['linkedin.com'] },
  { id: 'gmail', name: 'Gmail', domains: ['mail.google.com'] },
  { id: 'outlook', name: 'Outlook', domains: ['outlook.office.com', 'outlook.live.com'] },
  { id: 'reddit', name: 'Reddit', domains: ['reddit.com'] },
]

/// "https://www.Example.com/path" → "example.com"; null when it is not a site name.
export function cleanDomain(raw) {
  let s = String(raw || '').trim().toLowerCase()
  if (!s) return null
  s = s.replace(/^[a-z]+:\/\//, '').split(/[/?#:]/)[0].replace(/^www\./, '').replace(/^\*\./, '')
  // A real name with a dot in it; never a bare suffix like "com" or "co.uk".
  if (!/^(?=.{4,100}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,}$/.test(s)) return null
  if (['co.uk', 'com.au', 'co.jp', 'com.br', 'co.in', 'github.io'].includes(s)) return null
  return s
}

/// The domains the person has switched on. LinkedIn until they choose.
export async function getSites() {
  const { sites } = await chrome.storage.local.get('sites')
  return Array.isArray(sites) ? sites.filter((d) => cleanDomain(d) === d) : ['linkedin.com']
}

export function originsFor(domain) {
  return [`https://${domain}/*`, `https://*.${domain}/*`]
}

/// Is this address on one of the chosen sites? https only; the domain itself or a subdomain of it.
export function allowed(url, sites) {
  let u
  try {
    u = new URL(url)
  } catch {
    return false
  }
  if (u.protocol !== 'https:') return false
  const host = u.hostname.toLowerCase()
  return sites.some((d) => host === d || host.endsWith('.' + d))
}

/// Switch a site on (Chrome asks the person) or off (the permission is given back).
export async function setSite(domain, on) {
  const sites = await getSites()
  const origins = originsFor(domain)
  if (on) {
    if (!(await chrome.permissions.request({ origins }))) return false
    if (!sites.includes(domain)) sites.push(domain)
  } else {
    // What the manifest itself needs (the queue's sites) is never given back:
    // Chrome would take the content scripts' access with it. The list is what
    // keeps the assistant off those.
    if (!MANIFEST_SITES.includes(domain)) await chrome.permissions.remove({ origins }).catch(() => {})
    const i = sites.indexOf(domain)
    if (i >= 0) sites.splice(i, 1)
  }
  await chrome.storage.local.set({ sites })
  return true
}

// There was a `dropWideAccess` here that gave back `https://*/*` on load (an
// earlier build had asked for every site at once). Do not bring it back:
// Chrome takes that to cover the manifest's own hosts too, so it quietly took
// away the extension's access to Huntwell, LinkedIn and Reddit. Every call
// from the panel then failed ("Failed to fetch") and nothing could be filled.
// The list (`allowed`) is what keeps the assistant to the chosen sites.

/// The hosts the manifest itself asks for, as they should be held.
export const REQUIRED = ['https://www.linkedin.com/*', 'https://www.reddit.com/*']
const MANIFEST_SITES = ['linkedin.com', 'reddit.com']

/// Which of `origins` the extension does not hold now.
export async function missing(origins) {
  const out = []
  for (const o of origins) if (!(await chrome.permissions.contains({ origins: [o] }).catch(() => true))) out.push(o)
  return out
}
