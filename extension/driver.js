// Huntwell for Chrome — the LinkedIn driver.
//
// Getting a message into LinkedIn's message box is navigation: find the
// person's Message button, find the box it opens (a window on the profile, or
// the Messaging page, sometimes in a new tab), put the message in. LinkedIn
// changes all of that often, so no fixed script does it. Huntwell's model
// does, with the same three page tools as the Assistant, and what worked is
// kept as a **recipe**:
//
// 1. A saved recipe is replayed first: no model, no credit.
// 2. If there is none, or it no longer works, the model does it from wherever
//    the page now stands, and the steps that got there replace the recipe.
//
// A recipe is only "click the button called X, type into the box called Y",
// run through `pageClick`/`pageType`, so it can do nothing they refuse: it
// cannot press Send. It lives in this browser (chrome.storage.local).
//
// The message itself never goes through the model: it types the placeholder
// {{message}} and the text is put in here.

import { api, owedCalls } from './lib.js'
import { pageClick, pageRead, pageType } from './pagetools.js'
import { allowed } from './sites.js'
import { shine } from './glow.js'

const KEY = 'recipe.linkedin_message'
const MAX_STEPS = 14
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const norm = (s) => (s || '').toLowerCase().replace(/\s+/g, ' ').trim()

/// Nothing here may wait for ever: a tab that never answers, or a server
/// that never does, used to leave "Filling it in…" on screen with no end.
export function within(ms, what, promise) {
  let t
  const late = new Promise((_, no) => (t = setTimeout(() => no(new Error(what + ' took too long')), ms)))
  return Promise.race([promise, late]).finally(() => clearTimeout(t))
}

export async function inTab(tabId, func, args = []) {
  const [r] = await within(20000, 'the page', chrome.scripting.executeScript({ target: { tabId }, func, args }))
  return r?.result
}

/// The interactive lines of a page outline: `[3] button "Message"`.
function elements(outline) {
  const out = []
  for (const line of (outline || '').split('\n')) {
    const m = line.match(/^\[(\d+)\] (link|button|textbox|select|input \S+) "(.*?)"(?: -> \S*)?(?: \(holds: (.*)\))?$/)
    if (m) out.push({ ref: Number(m[1]), kind: m[2], label: m[3], holds: m[4] || '' })
  }
  return out
}

/// A label with the person's name taken out, so "Message Brent" learnt on one
/// profile is "Message {first}" on the next.
function general(label, item) {
  let s = label
  const full = (item.name || '').trim()
  const first = full.split(/\s+/)[0] || ''
  const esc = (t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  if (full.length > 2) s = s.replace(new RegExp(esc(full), 'ig'), '{name}')
  if (first.length > 2) s = s.replace(new RegExp('\\b' + esc(first) + '\\b', 'ig'), '{first}')
  return s
}

function specific(label, item) {
  const full = (item.name || '').trim()
  return label.replaceAll('{name}', full).replaceAll('{first}', full.split(/\s+/)[0] || '')
}

function fillIn(text, item) {
  return String(text ?? '').replaceAll('{{message}}', item.message || '').replaceAll('{{subject}}', item.subject || '')
}

/// Is the message in a box on the page now?
async function filled(tabId, item) {
  const want = norm(item.message).slice(0, 30)
  if (!want) return false
  try {
    return elements(await inTab(tabId, pageRead)).some((e) => norm(e.holds).includes(want))
  } catch {
    return false
  }
}

/// Run the saved steps. False as soon as one cannot be done.
async function replay(state, item, recipe) {
  for (const step of recipe.steps) {
    if (step.tool === 'type_text' && String(step.text).includes('{{subject}}') && !item.subject) continue
    const label = norm(specific(step.label, item))
    let el = null
    for (let tries = 0; tries < 9 && !el; tries++) {
      let outline = ''
      try {
        outline = await inTab(state.tabId, pageRead)
      } catch {}
      el = elements(outline).find((e) => e.kind === step.kind && norm(e.label) === label)
      if (!el) await sleep(800)
    }
    if (!el) {
      if (step.optional) continue
      return false
    }
    const r = step.tool === 'click' ? await inTab(state.tabId, pageClick, [el.ref]) : await inTab(state.tabId, pageType, [el.ref, fillIn(step.text, item)])
    if (!r?.ok) return false
    await sleep(step.tool === 'click' ? 1500 : 300)
  }
  return filled(state.tabId, item)
}

/// The model does it, from wherever the page stands. Returns what it did.
async function learn(state, item, say) {
  return work(state, item, say, 'linkedin_message', `Put my message in LinkedIn's message box for ${item.name || 'the person whose profile is open'}${item.company ? ' (' + item.company + ')' : ''}. ${item.subject ? 'There is a subject: use {{subject}} if the message window has a subject line.' : 'There is no subject: leave any subject line empty.'} The tab may already be partway there.`)
}

export function loaded(tabId) {
  return new Promise((done) => {
    const end = () => {
      chrome.tabs.onUpdated.removeListener(on)
      clearTimeout(t)
      setTimeout(done, 1200)
    }
    const on = (id, info) => id === tabId && info.status === 'complete' && end()
    const t = setTimeout(end, 20000)
    chrome.tabs.onUpdated.addListener(on)
  })
}

/// One job for the model in the tab: the loop, the page tools, what it did.
/// Addresses can be opened only on a job that searches (`roam`), and only on LinkedIn.
async function work(state, item, say, task, ask, roam = false) {
  const messages = [{ role: 'user', text: ask }]
  const steps = []
  let last = []
  let verdict = ''
  for (let i = 0; i < MAX_STEPS; i++) {
    const r = await within(90000, 'Huntwell', api('/assistant/step', { method: 'POST', body: { messages, sites: ['linkedin.com'], task } }))
    messages.push(...r.messages)
    const said = r.messages.filter((m) => m.role === 'assistant')
    const owed = owedCalls(r.messages, ['read_page', 'open_url', 'click', 'type_text'])
    let typed = false
    for (const c of owed) {
      const a = c.args || {}
      let res
      try {
        if (c.name === 'read_page') {
          const outline = (await inTab(state.tabId, pageRead)) || ''
          last = elements(outline)
          res = { content: outline || 'the page gave nothing back' }
        } else if (c.name === 'open_url') {
          if (!roam) res = { content: 'stay on this page: use the buttons on it', error: true }
          else if (!allowed(String(a.url || ''), ['linkedin.com'])) res = { content: 'only linkedin.com addresses', error: true }
          else {
            const wait = loaded(state.tabId)
            await chrome.tabs.update(state.tabId, { url: String(a.url) })
            await wait
            res = { content: 'opened ' + a.url }
          }
        } else {
          const el = last.find((e) => e.ref === Number(a.ref))
          const out = c.name === 'click' ? await inTab(state.tabId, pageClick, [a.ref]) : await inTab(state.tabId, pageType, [a.ref, fillIn(a.text, item)])
          if (out?.ok && el) {
            steps.push({ tool: c.name === 'click' ? 'click' : 'type_text', kind: el.kind, label: general(el.label, item), ...(c.name === 'type_text' ? { text: String(a.text ?? ''), optional: String(a.text).includes('{{subject}}') } : {}) })
            say(c.name === 'click' ? 'Opening the message window…' : 'Filling your message in…')
          }
          if (out?.ok && c.name === 'type_text' && String(a.text).includes('{{message}}')) typed = true
          res = out?.ok ? { content: out.ok } : { content: out?.error || 'that did nothing', error: true }
          // A click is always followed by a look at what it opened, so the
          // look comes back with the click: one model call fewer per click.
          if (out?.ok && c.name === 'click') {
            await sleep(1200)
            const outline = (await inTab(state.tabId, pageRead).catch(() => '')) || ''
            if (outline) {
              last = elements(outline)
              res = { content: out.ok + '\n\nThe page now (refs are new):\n' + outline }
            }
          }
        }
      } catch (e) {
        res = { content: 'the page could not be reached (' + String(e.message || e).slice(0, 100) + '). It may still be loading: read it again.', error: true }
        await sleep(1200)
      }
      messages.push({ role: 'tool', id: c.id, name: c.name, content: res.content, error: !!res.error })
    }
    // Older outlines are most of the size; the server keeps only the newest anyway.
    let pages = 0
    for (let k = messages.length - 1; k >= 0; k--) {
      const m = messages[k]
      const page = m.role === 'tool' && !m.error && (m.name === 'read_page' || (m.name === 'click' && m.content.includes('\nPAGE ')))
      if (page && ++pages > 2) m.content = m.content.split('\n')[0] + '\n(an earlier page)'
    }
    // The message is typed: whether it is in the box is checked here in code
    // anyway, so the model is not asked once more just to say DONE.
    if (typed && (await filled(state.tabId, item))) {
      verdict = 'DONE'
      break
    }
    if (r.done && !owed.length) {
      verdict = (said[said.length - 1]?.text || '').trim()
      break
    }
  }
  return { steps, verdict }
}

/// Get `item`'s message into LinkedIn's message box in the tab. Answers
/// `{ ok, how }`, `{ blocked }` (LinkedIn will not allow it: why) or `{ failed }`.
/// `state.tabId` follows LinkedIn into a new tab if it opens one.
export async function driveLinkedIn(state, item, say = () => {}) {
  const follow = (tab) => {
    if (tab.openerTabId === state.tabId) state.tabId = tab.id
  }
  chrome.tabs.onCreated.addListener(follow)
  const dim = shine(() => state.tabId)
  try {
    if (await filled(state.tabId, item)) return { ok: true, how: 'already' }
    const saved = (await chrome.storage.local.get(KEY))[KEY]
    if (saved?.steps?.length) {
      say('Opening the message window…')
      if (await replay(state, item, saved)) return { ok: true, how: 'recipe' }
      // It no longer works: forget it, and work it out again below.
      await chrome.storage.local.remove(KEY)
      say('LinkedIn has changed. Working out the steps again…')
    } else {
      say('Working out how to message them…')
    }
    const { steps, verdict } = await learn(state, item, say)
    if (await filled(state.tabId, item)) {
      // What was clicked and typed, in order, is the recipe. A run that began
      // partway (a window already open) is not the whole way there, so it is
      // only kept when it began with a click.
      if (steps.length && steps[0].tool === 'click' && steps.some((s) => s.tool === 'type_text')) {
        await chrome.storage.local.set({ [KEY]: { steps: steps.slice(0, 8), learned: Date.now() } })
      }
      return { ok: true, how: 'model' }
    }
    const why = verdict.replace(/^BLOCKED:?\s*/i, '').replace(/\s+/g, ' ').slice(0, 200)
    if (/^BLOCKED/i.test(verdict) && why) return { blocked: why }
    return { failed: why && !/^DONE/i.test(verdict) ? why : 'The message box could not be found.' }
  } catch (e) {
    return { failed: String(e.message || e).slice(0, 200) }
  } finally {
    chrome.tabs.onCreated.removeListener(follow)
    dim()
  }
}

/// The link Huntwell holds is dead: search LinkedIn for the person and open
/// their profile. Answers `{ found: url }` or `{ missing: why }`. Whether the
/// tab really ended on a profile is checked here, not taken from the model;
/// and the person still confirms it is them before anything is written.
export async function findOnLinkedIn(state, item, say = () => {}) {
  const dim = shine(() => state.tabId)
  try {
    const words = [item.name, item.company].filter(Boolean).join(' ')
    if (!item.name) return { missing: 'There is no name to search for.' }
    say('Looking for them on LinkedIn…')
    const wait = loaded(state.tabId)
    await chrome.tabs.update(state.tabId, { url: 'https://www.linkedin.com/search/results/people/?keywords=' + encodeURIComponent(words) })
    await wait
    const who = [item.name, item.title, item.company].filter(Boolean).join(', ')
    const { verdict } = await work(state, item, say, 'linkedin_find', `Find this person's LinkedIn profile and open it: ${who}.`, true)
    const tab = await chrome.tabs.get(state.tabId)
    let path = ''
    try {
      path = new URL(tab.url || '').pathname
    } catch {}
    if (/^FOUND/i.test(verdict) && /^\/in\/[^/]+/.test(path) && allowed(tab.url, ['linkedin.com'])) return { found: tab.url }
    const why = verdict.replace(/^NOT FOUND:?\s*/i, '').replace(/\s+/g, ' ').slice(0, 200)
    return { missing: /^NOT FOUND/i.test(verdict) && why ? why : 'They could not be found on LinkedIn.' }
  } catch (e) {
    return { missing: String(e.message || e).slice(0, 200) }
  } finally {
    dim()
  }
}
