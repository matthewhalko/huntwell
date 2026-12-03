// Shared by the side panel and the background worker: where Huntwell is, the
// extension's key, and calls to /ext/v1 with it. The key lives in
// chrome.storage.local, which only this extension can read.

export const DEFAULT_SERVER = 'https://huntwell.ai'

export async function getAuth() {
  const { server, token } = await chrome.storage.local.get(['server', 'token'])
  return { server: server || DEFAULT_SERVER, token: token || '' }
}

export async function setAuth(server, token) {
  await chrome.storage.local.set({ server, token })
}

export async function clearToken() {
  await chrome.storage.local.remove('token')
}

/// "huntwell.example.com/" → "https://huntwell.example.com"; null when it is not
/// an address. http only for this machine (a dev server).
export function normaliseServer(raw) {
  let s = (raw || '').trim()
  if (!s) return null
  if (!/^https?:\/\//i.test(s)) s = 'https://' + s
  let u
  try {
    u = new URL(s)
  } catch {
    return null
  }
  const local = u.hostname === 'localhost' || u.hostname === '127.0.0.1'
  if (u.protocol !== 'https:' && !local) return null
  return u.origin
}

/// What a LinkedIn link points at: a person ('profile'), an organisation
/// ('company'), or something else ('other'); '' for no link.
export function linkedinKind(url) {
  if (!url) return ''
  let path = ''
  try {
    path = new URL(url).pathname
  } catch {
    return ''
  }
  if (/^\/(in|pub)\//.test(path)) return 'profile'
  if (/^\/(company|school|showcase)\/[^/]+/.test(path)) return 'company'
  return 'other'
}

/// The People page of a company link, or null when the link is not a company's.
export function companyPeopleUrl(url, name) {
  if (linkedinKind(url) !== 'company') return null
  const u = new URL(url)
  const [, kind, slug] = u.pathname.split('/')
  const q = name ? '?keywords=' + encodeURIComponent(name) : ''
  return `https://www.linkedin.com/${kind}/${slug}/people/${q}`
}

export class SignedOut extends Error {}

/// A call to the extension API. A 401 means the key was revoked or expired:
/// it is forgotten, and the caller shows the sign-in again.
export async function api(path, { method = 'GET', body } = {}) {
  const { server, token } = await getAuth()
  if (!token) throw new SignedOut('Sign in to Huntwell')
  const send = () =>
    fetch(server + '/ext/v1' + path, {
      method,
      headers: { Authorization: 'Bearer ' + token, ...(body ? { 'Content-Type': 'application/json' } : {}) },
      body: body ? JSON.stringify(body) : undefined,
    })
  // The server could not be reached at all (it is restarting, or the network
  // dropped): the browser's own words for that are "Failed to fetch". A read
  // is tried once more after a moment; a write is not, since it may have landed.
  let res
  try {
    res = await send()
  } catch {
    if (method !== 'GET') throw new Error(`Couldn't reach Huntwell (${new URL(server).host}). Try again in a moment.`)
    await new Promise((r) => setTimeout(r, 2000))
    try {
      res = await send()
    } catch {
      throw new Error(`Couldn't reach Huntwell (${new URL(server).host}). Try again in a moment.`)
    }
  }
  let data = {}
  try {
    data = await res.json()
  } catch {}
  if (res.status === 401) {
    await clearToken()
    throw new SignedOut(data.error || 'Signed out — sign in to Huntwell again')
  }
  if (!res.ok) throw new Error(data.error || `Huntwell answered ${res.status}`)
  return data
}

/// Where a queued item opens: the person's LinkedIn profile (or a people
/// search when there is none), or Reddit's compose page addressed to them.
export function targetUrl(item) {
  if (item.channel === 'reddit') {
    const q = new URLSearchParams({ to: item.reddit, subject: item.subject || '' })
    return `https://www.reddit.com/message/compose/?${q}`
  }
  // A company's (or school's) page: its People list, narrowed to the person
  // when a name is known, is where the right contact is found.
  const people = companyPeopleUrl(item.linkedin, item.name)
  if (people) return people
  if (item.linkedin) return item.linkedin
  const words = [item.name, item.company].filter(Boolean).join(' ')
  return `https://www.linkedin.com/search/results/people/?keywords=${encodeURIComponent(words)}`
}

/// The browser calls in a step's messages that nothing has answered yet. Read
/// by position (a call is answered by a tool message after it, before the
/// model speaks again), never by id across the conversation: a provider that
/// numbers its calls afresh each turn made every later call look answered.
export function owedCalls(msgs, names) {
  const owed = []
  msgs.forEach((m, i) => {
    if (m.role !== 'assistant') return
    const answered = new Set()
    for (let k = i + 1; k < msgs.length && msgs[k].role === 'tool'; k++) answered.add(msgs[k].id)
    for (const c of m.calls || []) if (names.includes(c.name) && !answered.has(c.id)) owed.push(c)
  })
  return owed
}
