// Huntwell for Chrome — the assistant: the person says what they want, and
// Huntwell's model works on the tab they have open. The model is called on the
// server (billed to the workspace's credits); the four browser tools below run
// here, in that tab. The conversation lives in this panel and goes with each
// step.
//
// The assistant never sends: `click` refuses anything that reads as Send, Post,
// Pay or the like, and `type_text` never presses Enter. The person does those.

import { api, owedCalls, SignedOut } from './lib.js'
import { pageClick, pageRead, pageType } from './pagetools.js'
import { allowed, getSites } from './sites.js'
import { shine } from './glow.js'

const $ = (id) => document.getElementById(id)
const MAX_STEPS = 30
const BROWSER = ['read_page', 'open_url', 'click', 'type_text']

let messages = []
let running = false
let stop = false
let tabId = null
let sites = []


// ---- the tools, from the panel's side -------------------------------------------

async function inTab(func, args = []) {
  const [r] = await chrome.scripting.executeScript({ target: { tabId }, func, args })
  return r?.result
}

function loaded(id) {
  return new Promise((done) => {
    const end = () => {
      chrome.tabs.onUpdated.removeListener(on)
      clearTimeout(t)
      setTimeout(done, 900)
    }
    const on = (tid, info) => tid === id && info.status === 'complete' && end()
    const t = setTimeout(end, 20000)
    chrome.tabs.onUpdated.addListener(on)
  })
}

const CLOSED = 'that site is not one the person has allowed you on. Do not try to reach it another way; tell them.'

/// The one tab this conversation works in, and only while it is on an allowed site.
async function tabAllowed() {
  try {
    const tab = await chrome.tabs.get(tabId)
    return allowed(tab.url || tab.pendingUrl || '', sites)
  } catch {
    return false
  }
}

async function runTool(call) {
  const a = call.args || {}
  try {
    // Checked before every tool, not once: a click or a redirect can have
    // carried the tab somewhere else since the last one.
    if (call.name !== 'open_url' && !(await tabAllowed())) return { content: 'the tab is on a site you are not allowed on (or was closed). ' + CLOSED, error: true }
    switch (call.name) {
      case 'read_page':
        return { content: (await inTab(pageRead)) || 'the page gave nothing back' }
      case 'open_url': {
        let u
        try {
          u = new URL(String(a.url))
        } catch {}
        if (!u || !allowed(u.href, sites)) return { content: CLOSED, error: true }
        const wait = loaded(tabId)
        await chrome.tabs.update(tabId, { url: u.href })
        await wait
        // A redirect may have left the allowed sites: say so rather than read it.
        if (!(await tabAllowed())) return { content: 'that address led to a site you are not allowed on. ' + CLOSED, error: true }
        return { content: 'opened ' + u.href }
      }
      case 'click': {
        const r = await inTab(pageClick, [a.ref])
        if (r?.ok) await new Promise((d) => setTimeout(d, 900))
        return r?.ok ? { content: r.ok } : { content: r?.error || 'the click did nothing', error: true }
      }
      case 'type_text': {
        const r = await inTab(pageType, [a.ref, String(a.text ?? '')])
        return r?.ok ? { content: r.ok } : { content: r?.error || 'nothing was typed', error: true }
      }
    }
  } catch (e) {
    // Chrome's own pages and the Web Store cannot be read by any extension.
    return { content: 'this page cannot be read or changed by the extension (' + String(e.message || e).slice(0, 120) + ')', error: true }
  }
  return { content: 'no such tool', error: true }
}

/// Older page outlines are reduced to their first line: they are most of a
/// conversation's size, and the server only sends the newest ones on anyway.
function shrink() {
  let pages = 0
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i]
    if (m.role !== 'tool' || m.name !== 'read_page' || m.error) continue
    if (++pages > 2 && m.content.length > 400) m.content = m.content.split('\n')[0] + '\n(an earlier page; read it again if you need it)'
  }
}

// ---- the conversation -----------------------------------------------------------

function line(cls, text) {
  const d = document.createElement('div')
  d.className = 'msg ' + cls
  d.textContent = text
  $('chat').append(d)
  d.scrollIntoView({ block: 'end' })
}

function doing(call) {
  const a = call.args || {}
  const host = (u) => {
    try {
      const x = new URL(u)
      return x.host + (x.pathname.length > 1 ? x.pathname.slice(0, 40) : '')
    } catch {
      return ''
    }
  }
  return (
    {
      read_page: 'Reading the page',
      open_url: 'Opening ' + host(a.url),
      click: 'Clicking',
      type_text: 'Typing',
      list_plans: 'Looking at your plans',
      search_people: 'Looking through people',
      draft_outreach: 'Drafting a message',
    }[call.name] || call.name
  )
}

function show(added) {
  for (const m of added) {
    if (m.role !== 'assistant') continue
    if (m.text?.trim()) line('ai', m.text.trim())
    for (const c of m.calls || []) line('step', doing(c))
  }
}

function busy(on) {
  running = on
  $('ask-send').hidden = on
  $('ask-stop').hidden = !on
  $('ask').disabled = on
}

async function ask() {
  const text = $('ask').value.trim()
  if (!text || running) return
  $('ask-error').hidden = true
  // It works in the tab that is open now, and only if that tab is on a site
  // the person has allowed (Settings). A conversation keeps to its first tab.
  sites = await getSites()
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true })
  if (tabId == null || !messages.length) tabId = tab?.id ?? null
  if (tabId == null || !(await tabAllowed())) {
    let host = ''
    try {
      host = new URL(tab?.url || '').hostname
    } catch {}
    $('ask-error').textContent = sites.length
      ? `The assistant isn't allowed on ${host || 'this page'}. It may work on: ${sites.join(', ')}. Change that in Settings (your initials, top right).`
      : 'The assistant has no sites yet. Allow one in Settings (your initials, top right).'
    $('ask-error').hidden = false
    return
  }
  $('ask').value = ''
  $('chat-empty').hidden = true
  line('me', text)
  const before = messages.length
  messages.push({ role: 'user', text })
  busy(true)
  stop = false
  const dim = shine(() => tabId, tabAllowed)
  try {
    for (let step = 0; step < MAX_STEPS; step++) {
      shrink()
      const r = await api('/assistant/step', { method: 'POST', body: { messages, sites } })
      messages.push(...r.messages)
      show(r.messages)
      const owed = owedCalls(r.messages, BROWSER)
      for (const c of owed) {
        const res = stop ? { content: 'the person stopped you', error: true } : await runTool(c)
        messages.push({ role: 'tool', id: c.id, name: c.name, content: res.content, error: !!res.error })
      }
      if (stop) {
        line('step', 'Stopped')
        break
      }
      if (r.done && !owed.length) break
      if (step === MAX_STEPS - 1) line('step', 'That was a lot of steps, so I stopped. Say "continue" to go on.')
    }
  } catch (e) {
    if (e instanceof SignedOut) return location.reload()
    // Nothing was answered: take the question back so it can be asked again.
    if (messages.length === before + 1) {
      messages.pop()
      $('ask').value = text
    }
    $('ask-error').textContent = String(e.message || e)
    $('ask-error').hidden = false
  } finally {
    dim()
    busy(false)
  }
}

$('ask-send').addEventListener('click', ask)
$('ask').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    ask()
  }
})
$('ask-stop').addEventListener('click', () => (stop = true))
$('ask-new').addEventListener('click', () => {
  if (running) return
  messages = []
  $('chat').replaceChildren()
  $('chat-empty').hidden = false
  $('ask-error').hidden = true
})
