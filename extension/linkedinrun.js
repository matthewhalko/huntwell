// Huntwell for Chrome — a search plan run on LinkedIn, in this browser.
//
// The person presses "Run on LinkedIn" on a plan. A tab opens on LinkedIn's
// people search, signed in as them; Huntwell's model says which search to
// open next, this opens it and hands the page back, and the server saves the
// people on it to the plan (`cmd/src/web/ext_linkedin.rs`, which also checks
// that each one really is on the page).
//
// Held here, whatever the model asks for:
// - only LinkedIn's own lists of people (`listOf`), and the profiles of people
//   seen on one (`profileOf`), are opened;
// - nothing is clicked or typed;
// - at most MAX_PAGES lists and MAX_PROFILES profiles a run, one at a time, with a pause between them;
// - a sign-in page, a check or a search limit ends the run there and then.

import { api, owedCalls } from './lib.js'
import { inTab, loaded, sleep, within } from './driver.js'
import { pageRead } from './pagetools.js'
import { shine } from './glow.js'

export const MAX_PAGES = 15
/// LinkedIn tells people who viewed them, and watches how many are viewed.
export const MAX_PROFILES = 25
const MAX_STEPS = 70
const PAUSE = 4000
const START = 'https://www.linkedin.com/search/results/people/'

/// The address, when it is one of LinkedIn's lists of people; else null.
export function listOf(raw) {
  let u
  try {
    u = new URL(String(raw || ''))
  } catch {
    return null
  }
  if (u.protocol !== 'https:' || u.hostname !== 'www.linkedin.com' || u.port || u.username) return null
  const lists = /^\/(search\/results\/(people|companies)|(company|school)\/[^/]+\/people|mynetwork\/invite-connect\/connections)\/?$/
  return lists.test(u.pathname) ? u.href : null
}

const slugOf = (path) => (path.match(/^\/in\/([^/]+)/)?.[1] || '').toLowerCase()

/// The address, when it is the profile (or its contact info) of someone in
/// `seen`: people on a list this run has read, never a link from elsewhere.
export function profileOf(raw, seen) {
  let u
  try {
    u = new URL(String(raw || ''))
  } catch {
    return null
  }
  if (u.protocol !== 'https:' || u.hostname !== 'www.linkedin.com' || u.port || u.username) return null
  if (!/^\/in\/[^/]+(\/overlay\/contact-info)?\/?$/.test(u.pathname)) return null
  return seen.has(slugOf(u.pathname)) ? u.origin + u.pathname : null
}

/// Why LinkedIn will not go on, read from where the tab ended up and what it
/// says; '' when it will.
export function stopped(url, outline = '') {
  let path = ''
  try {
    path = new URL(url).pathname
  } catch {}
  if (/^\/(login|uas|authwall|signup)\b/.test(path)) return 'Sign in to LinkedIn in this browser, then run it again.'
  if (/^\/checkpoint\b/.test(path)) return 'LinkedIn wants to check it is you. Finish that in the tab first.'
  if (/commercial use limit|reached (the|your) (weekly|monthly)[^.\n]{0,40}limit/i.test(outline)) return 'LinkedIn says this account has reached its search limit.'
  return ''
}

/// Results are drawn as the page is scrolled: go down it and come back, then
/// wait (a few seconds at most) until there are people to read.
async function settle() {
  const wait = (ms) => new Promise((r) => setTimeout(r, ms))
  for (let i = 0; i < 12 && !document.querySelector('a[href*="/in/"]'); i++) await wait(500)
  // Contact info is a window over the profile, drawn after it.
  for (let i = 0; i < 10 && location.pathname.includes('/overlay/') && !document.querySelector('[role="dialog"]'); i++) await wait(500)
  for (let i = 1; i <= 4; i++) {
    window.scrollTo(0, (document.documentElement.scrollHeight * i) / 4)
    await wait(350)
  }
  window.scrollTo(0, 0)
}

async function read(tabId) {
  await inTab(tabId, settle).catch(() => {})
  return (await inTab(tabId, pageRead, [true])) || ''
}

class Wall extends Error {}

/// Run plan `id` as run `executionId`. `say(note)` tells the panel how it
/// goes; `halted()` is asked before each step. Answers what the server said
/// when it was finished, with `note` when LinkedIn or Huntwell cut it short.
export async function runOnLinkedIn(id, executionId, say = () => {}, halted = () => false) {
  let outcome = 'done'
  let note = ''
  let tabId = null
  let dim = () => {}
  try {
    const tab = await chrome.tabs.create({ url: START, active: true })
    tabId = tab.id
    dim = shine(() => tabId, async () => new URL((await chrome.tabs.get(tabId)).url).hostname.endsWith('linkedin.com'))
    say('Opening LinkedIn…')
    await loaded(tabId)
    const at = async () => (await chrome.tabs.get(tabId)).url || ''
    const wall = stopped(await at())
    if (wall) throw new Wall(wall)

    const messages = [{ role: 'user', text: 'Run my search plan on LinkedIn.' }]
    let pages = 0
    let profiles = 0
    let over = 0
    const seen = new Set()
    for (let i = 0; i < MAX_STEPS; i++) {
      if (halted()) return { ended: true }
      const r = await within(120000, 'Huntwell', api('/assistant/step', { method: 'POST', body: { messages, sites: ['linkedin.com'], task: 'linkedin_people', execution_id: executionId } }))
      messages.push(...r.messages)
      const saved = r.messages.filter((m) => m.role === 'tool' && m.name === 'save_people' && !m.error).pop()
      const soFar = saved?.content.match(/(\d+) of about \d+ so far/)
      if (soFar) say(`Searching LinkedIn… ${soFar[1]} found`)
      if (r.done) {
        const last = (r.messages.filter((m) => m.role === 'assistant').pop()?.text || '').trim()
        if (/^BLOCKED/i.test(last)) throw new Wall(last.replace(/^BLOCKED:?\s*/i, '').replace(/\s+/g, ' ').slice(0, 200) || 'LinkedIn would not go on.')
        break
      }
      let full = false
      for (const c of owedCalls(r.messages, ['read_page', 'open_url'])) {
        let content
        let error = false
        const list = c.name === 'open_url' ? listOf(c.args?.url) : null
        const url = c.name === 'open_url' ? list || profileOf(c.args?.url, seen) : await at()
        if (c.name === 'open_url' && !url) {
          content = 'only LinkedIn people searches, company People pages and the profiles of people on them are opened here'
          error = true
        } else if (c.name === 'open_url' && (list ? pages >= MAX_PAGES : profiles >= MAX_PROFILES)) {
          const left = list ? profiles < MAX_PROFILES : pages < MAX_PAGES
          content = `that is every ${list ? 'search page' : 'profile'} this run may open: ` + (left ? `open no more ${list ? 'searches' : 'profiles'}` : 'finish with DONE')
          error = true
          full = !left || ++over > 1
        } else {
          if (c.name === 'open_url') {
            if (pages + profiles) await sleep(PAUSE)
            if (list) pages++
            else profiles++
            if (halted()) return { ended: true }
            const ready = loaded(tabId)
            await chrome.tabs.update(tabId, { url })
            await ready
          }
          const here = await at()
          // Where the tab is is checked before it is read: the person may
          // have taken it somewhere of their own.
          const before = stopped(here)
          if (before) throw new Wall(before)
          const path = new URL(here).pathname
          const person = !!slugOf(path)
          if (c.name === 'open_url' && !list && /^\/404\b/.test(path)) {
            messages.push({ role: 'tool', id: c.id, name: c.name, content: 'that profile is not there any more', error: true })
            continue
          }
          if (!listOf(here) && !(person && (profiles || seen.has(slugOf(path))))) throw new Wall('The LinkedIn tab was taken to another page.')
          const outline = await read(tabId)
          if (!person) for (const m of outline.matchAll(/linkedin\.com\/in\/([^/?\s"]+)/gi)) seen.add(m[1].toLowerCase())
          const after = stopped(here, outline)
          if (after) throw new Wall(after)
          content = (c.name === 'open_url' ? 'opened ' + url + '\n\n' : '') + (outline || 'the page gave nothing back')
        }
        messages.push({ role: 'tool', id: c.id, name: c.name, content, error })
      }
      // Pages already saved from are only weight: the newest two stay whole.
      let whole = 0
      for (let k = messages.length - 1; k >= 0; k--) {
        const m = messages[k]
        if (m.role === 'tool' && !m.error && /(^|\n)PAGE /.test(m.content) && ++whole > 2) m.content = m.content.split('\n')[0] + '\n(an earlier page)'
      }
      // Told once that there are no more pages; the next answer is the last.
      if (full && i < MAX_STEPS - 2) i = MAX_STEPS - 2
    }
  } catch (e) {
    const why = String(e.message || e).slice(0, 200)
    if (/this run has ended/.test(why)) return { ended: true }
    outcome = e instanceof Wall ? 'blocked' : 'failed'
    note = /No tab with id/i.test(why) ? 'The LinkedIn tab was closed.' : why
  } finally {
    dim()
  }
  const r = await api(`/plans/${id}/linkedin/finish`, { method: 'POST', body: { execution_id: executionId, outcome, note } })
  return { ...r, note }
}
