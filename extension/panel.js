// Huntwell for Chrome — the side panel: sign in, see the queue, open one.

import { PRESETS, REQUIRED, cleanDomain, getSites, missing, setSite } from './sites.js'
import { api, clearToken, getAuth, normaliseServer, setAuth, SignedOut, targetUrl, DEFAULT_SERVER } from './lib.js'

const $ = (id) => document.getElementById(id)
// A build from the Web Store carries an update_url; one loaded unpacked does
// not. Only that one may be pointed at another server.
const DEV = !('update_url' in chrome.runtime.getManifest())
let items = []
let activeId = null

// ---- sign-in: OAuth authorization code + PKCE through launchWebAuthFlow ----------

function b64url(bytes) {
  return btoa(String.fromCharCode(...new Uint8Array(bytes))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

function randomString(n) {
  return b64url(crypto.getRandomValues(new Uint8Array(n)))
}

async function sha256(text) {
  return crypto.subtle.digest('SHA-256', new TextEncoder().encode(text))
}

/// May the extension talk to this server? Huntwell's own address and this
/// machine are in the manifest; anything else is asked for, once.
async function reach(server) {
  const origins = [server + '/*']
  if (await chrome.permissions.contains({ origins })) return true
  return chrome.permissions.request({ origins })
}

async function signIn() {
  const err = $('signin-error')
  err.hidden = true
  const server = DEV ? normaliseServer($('server').value) : DEFAULT_SERVER
  if (!server) {
    err.textContent = 'Enter your Huntwell address, e.g. https://huntwell.ai'
    err.hidden = false
    return
  }
  const btn = $('signin-btn')
  btn.disabled = true
  try {
    if (!(await reach(server))) throw new Error('Huntwell for Chrome needs permission to reach ' + server)
    const verifier = randomString(48)
    const challenge = b64url(await sha256(verifier))
    const state = randomString(16)
    const redirectUri = chrome.identity.getRedirectURL('cb')
    const q = new URLSearchParams({ redirect_uri: redirectUri, code_challenge: challenge, code_challenge_method: 'S256', state })
    const back = await chrome.identity.launchWebAuthFlow({ url: `${server}/app/extension/authorize?${q}`, interactive: true })
    const got = new URL(back)
    if (got.searchParams.get('state') !== state) throw new Error('That sign-in did not match — try again')
    const code = got.searchParams.get('code')
    if (!code) throw new Error(got.searchParams.get('error') || 'Sign-in was cancelled')
    const res = await fetch(server + '/ext/v1/token', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ code, code_verifier: verifier, redirect_uri: redirectUri }),
    })
    const data = await res.json().catch(() => ({}))
    if (!res.ok || !data.access_token) throw new Error(data.error || 'Huntwell did not sign you in — try again')
    await setAuth(server, data.access_token)
    await show()
  } catch (e) {
    // Closing the sign-in window is not an error worth shouting about.
    const msg = String(e.message || e)
    if (!/did not approve|closed|cancel/i.test(msg)) {
      err.textContent = msg
      err.hidden = false
    }
  } finally {
    btn.disabled = false
  }
}

async function signOut() {
  try {
    await api('/signout', { method: 'POST' })
  } catch {}
  await clearToken()
  const open = sock
  sock = null
  open?.close()
  await show()
}

// ---- the queue ------------------------------------------------------------------

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag)
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class') e.className = v
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v)
    else e.setAttribute(k, v)
  }
  for (const k of kids.flat()) if (k != null && k !== false) e.append(k)
  return e
}

function card(item) {
  const chan = item.channel === 'reddit' ? 'Reddit' : 'LinkedIn'
  const who = item.name || (item.reddit ? 'u/' + item.reddit : '(no name)')
  const sub = [item.title, item.company].filter(Boolean).join(' · ') || (item.channel === 'reddit' && item.name ? 'u/' + item.reddit : '')
  const note =
    item.channel === 'linkedin' && !item.linkedin
      ? 'No profile link — this opens a LinkedIn search. Open the right person, then use “Fill message” on the page.'
      : null
  const busy = (btn, fn) => async () => {
    btn.disabled = true
    try {
      await fn()
    } catch (e) {
      fail(e)
    } finally {
      btn.disabled = false
    }
  }
  const openBtn = el('button', { class: 'btn primary sm' }, `Open & fill on ${chan}`)
  openBtn.addEventListener('click', busy(openBtn, async () => {
    await openItem(item)
    render()
  }))
  const sentBtn = el('button', { class: 'btn sm', title: 'Already sent it? Record it.' }, 'Mark sent')
  sentBtn.addEventListener('click', busy(sentBtn, async () => {
    await api(`/outreach/${item.id}/sent`, { method: 'POST', body: { via: item.channel } })
    await load()
  }))
  const skipBtn = el('button', { class: 'btn ghost sm', title: 'Take it off the queue' }, 'Skip')
  skipBtn.addEventListener('click', busy(skipBtn, async () => {
    await api(`/outreach/${item.id}/unqueue`, { method: 'POST' })
    await load()
  }))
  return el(
    'div',
    { class: 'item' + (item.id === activeId ? ' active' : '') },
    el('div', { class: 'item-head' }, el('div', {}, el('div', { class: 'item-name' }, who), sub && el('div', { class: 'item-sub' }, sub)), el('span', { class: 'chan ' + item.channel }, chan)),
    item.subject && el('div', { class: 'item-subject' }, item.subject),
    el('div', { class: 'item-preview' }, item.message),
    note && el('div', { class: 'item-note' }, note),
    el('div', { class: 'item-actions' }, openBtn, sentBtn, skipBtn),
  )
}

function render() {
  $('list').replaceChildren(...items.map(card))
  $('empty').hidden = items.length > 0
}

function fail(e) {
  if (e instanceof SignedOut) return show()
  $('app-error').textContent = String(e.message || e)
  $('app-error').hidden = false
}

async function load() {
  $('app-error').hidden = true
  try {
    const r = await api('/queue')
    items = r.items || []
    $('queue-n').textContent = items.length
    $('queue-n').hidden = !items.length
    render()
  } catch (e) {
    fail(e)
  }
}

// ---- people: a plan's results, each one a press away from a queued message --------

let people = []
let peopleTotal = 0
let planId = 0
let plans = []
let canRun = false

const plan = () => plans.find((p) => p.id === planId)

function renderPlan() {
  const p = plan()
  const lists = !!p?.people
  $('q').hidden = !lists
  $('not-people').hidden = !p || lists
  if (!lists) {
    $('people').replaceChildren()
    $('more').hidden = true
    $('people-empty').hidden = true
  }
  $('draft-all').hidden = !lists || !canRun
  $('run').hidden = !p || !canRun
  $('run').disabled = !!p?.running
  $('run').textContent = p?.running ? 'Running…' : 'Run'
}

// ---- draft everyone on the plan (or everyone the filter shows) --------------------
//
// One paid draft each, so it is counted and confirmed first, runs one at a
// time, and stops at the first refusal (out of credit, say) or on Stop.

const BULK_MAX = 200
let bulk = null // { todo: [...], done, running, stop }

function renderBulk() {
  $('bulk').hidden = !bulk
  if (!bulk) return
  const n = bulk.todo.length
  $('bulk-text').textContent = bulk.running ? `Drafting ${Math.min(bulk.done + 1, n)} of ${n}…` : bulk.finished ? `${bulk.done} drafted and queued` : n ? `${n} ${n === 1 ? 'person has' : 'people have'} no message yet` : 'Everyone here has a message'
  $('bulk-go').hidden = bulk.running || bulk.finished || !n
  $('bulk-stop').textContent = bulk.running ? 'Stop' : bulk.finished || !n ? 'Close' : 'Cancel'
}

async function bulkCount() {
  $('app-error').hidden = true
  $('draft-all').disabled = true
  try {
    const todo = []
    for (let offset = 0; todo.length < BULK_MAX; ) {
      const q = new URLSearchParams({ plan_id: planId, q: $('q').value.trim(), offset })
      const r = await api('/people?' + q)
      const page = r.people || []
      todo.push(...page.filter((p) => !p.draft).map((p) => p.ref))
      offset += page.length
      if (!page.length || offset >= (r.total || 0)) break
    }
    bulk = { todo: todo.slice(0, BULK_MAX), done: 0 }
  } catch (e) {
    fail(e)
  }
  $('draft-all').disabled = false
  renderBulk()
}

async function bulkGo() {
  bulk.running = true
  renderBulk()
  for (const ref of bulk.todo) {
    if (bulk.stop) break
    try {
      const r = await api('/draft', { method: 'POST', body: { ref } })
      const shown = people.find((p) => p.ref === ref)
      if (shown) shown.draft = r.draft
      bulk.done++
      renderPeople()
      renderBulk()
    } catch (e) {
      fail(e)
      break
    }
  }
  bulk.running = false
  bulk.finished = true
  renderBulk()
  load()
}

async function runPlan() {
  const p = plan()
  if (!p) return
  $('app-error').hidden = true
  $('run').disabled = true
  try {
    await api(`/plans/${p.id}/run`, { method: 'POST' })
    p.running = true
    renderPlans()
  } catch (e) {
    fail(e)
  }
  renderPlan()
}

function ago(iso) {
  const t = Date.parse(iso)
  if (!t) return ''
  const m = Math.max(0, Math.round((Date.now() - t) / 60000))
  if (m < 1) return 'just now'
  if (m < 60) return `${m}m ago`
  if (m < 60 * 48) return `${Math.round(m / 60)}h ago`
  return `${Math.round(m / 1440)}d ago`
}

/// The plan searching LinkedIn in this browser, or what its last search came
/// to: { planId, note, state: 'on' | 'done' | 'stuck' }. Told by the background worker.
let search = null

/// A plan's Run with its other way to run beside it.
function runSplit(p, main) {
  const caret = el('button', { class: 'btn sm primary caret', type: 'button', 'aria-label': 'More ways to run', 'aria-haspopup': 'menu', 'aria-expanded': 'false' }, '▾')
  const item = el('button', { class: 'pick', type: 'button', role: 'menuitem' }, 'Run on LinkedIn')
  const menu = el('div', { class: 'app-menu', role: 'menu' }, item)
  menu.hidden = true
  const wrap = el('div', { class: 'split run-split' }, main, caret, menu)
  const open = (on) => {
    menu.hidden = !on
    caret.setAttribute('aria-expanded', String(on))
    if (on) document.addEventListener('click', away, true)
    else document.removeEventListener('click', away, true)
  }
  const away = (e) => !wrap.contains(e.target) && open(false)
  wrap.addEventListener('click', (e) => e.stopPropagation())
  wrap.addEventListener('keydown', (e) => e.key === 'Escape' && open(false))
  caret.addEventListener('click', () => open(menu.hidden))
  item.addEventListener('click', () => {
    open(false)
    planAction(p, 'linkedin', caret)
  })
  return wrap
}

/// Run or stop a plan from its card.
async function planAction(p, what, btn) {
  $('app-error').hidden = true
  btn.disabled = true
  try {
    if (what === 'linkedin') {
      const r = await chrome.runtime.sendMessage({ type: 'search-linkedin', planId: p.id })
      if (r?.error) throw new Error(r.error)
    } else {
      if (what === 'stop') chrome.runtime.sendMessage({ type: 'search-stop', planId: p.id }).catch(() => {})
      if (search?.planId === p.id) search = null
      await api(`/plans/${p.id}/${what}`, { method: 'POST' })
    }
    p.running = what !== 'stop'
  } catch (e) {
    fail(e)
  }
  renderPlans()
  renderPlan()
}

/// A plan from a sentence: it appears at once, and is ready to run when its
/// search has been written.
async function createPlan() {
  const brief = $('plan-brief').value.trim()
  if (!brief) return
  $('app-error').hidden = true
  $('plan-create').disabled = true
  try {
    const r = await api('/plans', { method: 'POST', body: { brief } })
    $('plan-brief').value = ''
    planForm(false)
    planId = r.id
    await loadPlans(true)
  } catch (e) {
    fail(e)
  }
  $('plan-create').disabled = false
}

/// The new-plan box is out of the way until asked for.
function planForm(open) {
  $('plan-form').hidden = !open
  $('plan-new').hidden = open || !canRun
  $('plan-new').setAttribute('aria-expanded', String(open))
  if (open) $('plan-brief').focus()
}

chrome.runtime
  .sendMessage({ type: 'search-now' })
  .then((r) => {
    if (!r?.search) return
    search = r.search
    renderPlans()
  })
  .catch(() => {})

let draftWatch = null

/// The plans, the one that ran most recently first (never run: last, by name).
function renderPlans() {
  const order = planOrder()
  $('plan-new').hidden = !canRun || !$('plan-form').hidden
  $('plans').replaceChildren(
    ...order.map((p) => {
      const state = p.drafting ? 'Writing the search…' : p.failed ? 'Could not be written' : p.running ? 'Running…' : p.last_run ? 'Ran ' + ago(p.last_run) : 'Not run yet'
      const mine = search?.planId === p.id && search.note ? search : null
      const sub = [p.people && !p.drafting ? `${p.results} ${p.results === 1 ? 'result' : 'results'}` : '', state].filter(Boolean).join(' · ')
      const act = canRun && !p.drafting && !p.failed ? el('button', { class: 'btn sm' + (p.running ? '' : ' primary'), type: 'button' }, p.running ? 'Stop' : 'Run') : null
      if (act)
        act.addEventListener('click', (e) => {
          e.stopPropagation()
          planAction(p, p.running ? 'stop' : 'run', act)
        })
      const b = el('div', { class: 'item plan' + (p.id === planId ? ' on' : ''), role: 'button', tabindex: '0' }, el('div', { class: 'item-head' }, el('div', {}, el('div', { class: 'item-name' }, p.name), el('div', { class: 'item-sub' }, sub)), act && p.linkedin && !p.running ? runSplit(p, act) : act), mine && el('div', { class: 'plan-note' + (mine.state === 'stuck' ? ' stuck' : ''), 'aria-live': 'polite' }, mine.note))
      b.addEventListener('click', () => pickPlan(p.id, mode !== 'jobs'))
      b.addEventListener('keydown', (e) => e.target === b && e.key === 'Enter' && pickPlan(p.id, mode !== 'jobs'))
      return b
    }),
  )
  $('plans-empty').hidden = plans.length > 0
  // A plan being written changes without a run: looked at until it is done.
  clearTimeout(draftWatch)
  if (plans.some((p) => p.drafting)) draftWatch = setTimeout(() => loadPlans(true), 4000)
}

/// The plans in the order the Plans tab shows them.
function planOrder() {
  return [...plans].sort((a, b) => (Date.parse(b.last_run) || 0) - (Date.parse(a.last_run) || 0) || a.name.localeCompare(b.name))
}

/// The People tab's plan picker: the chosen plan on the button, all of them in its list.
function renderPick() {
  const p = plan()
  $('plan-name').textContent = p?.name || ''
  $('plan-name').title = p?.name || ''
  $('plan-n').textContent = p?.people ? String(p.results) : ''
  $('plan-list').replaceChildren(
    ...planOrder().map((o) => {
      const b = el('button', { class: 'pick-item' + (o.id === planId ? ' on' : ''), role: 'option', title: o.name, 'aria-selected': String(o.id === planId) }, el('span', { class: 'pick-name' }, o.name), o.people ? el('span', { class: 'pick-n' }, String(o.results)) : null)
      b.addEventListener('click', () => {
        $('plan-list').hidden = true
        $('plan-btn').setAttribute('aria-expanded', 'false')
        pickPlan(o.id, false)
      })
      return b
    }),
  )
}

/// Choose a plan: the People tab's dropdown follows, with a clean filter.
function pickPlan(id, go) {
  planId = id
  chrome.storage.local.set({ plan: planId })
  renderPick()
  $('q').value = ''
  if (!bulk?.running) bulk = null
  renderBulk()
  renderPlans()
  if (go) tab('people')
  loadPeople()
}

// ---- Settings: which mailbox outreach is sent from ------------------------------------
//
// Someone signed in to several Google or Microsoft accounts gets whichever is
// first unless the compose link names one: Gmail's `authuser` and Outlook's
// `login_hint` both take the address. Kept in this browser only.

async function asSender(which, url) {
  const { sendAs } = await chrome.storage.local.get('sendAs')
  if (!sendAs) return url
  // Added to the end as it is: re-writing the link through URL would turn the
  // message's %20s into "+", which the server's links deliberately avoid.
  return `${url}${url.includes('?') ? '&' : '?'}${which === 'gmail' ? 'authuser' : 'login_hint'}=${encodeURIComponent(sendAs)}`
}

async function saveSendAs() {
  const v = $('send-as').value.trim().toLowerCase()
  $('send-as-error').hidden = true
  if (v && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(v)) {
    $('send-as-error').textContent = 'Enter an email address, or leave it empty'
    $('send-as-error').hidden = false
    return
  }
  await chrome.storage.local.set({ sendAs: v })
  $('send-as').value = v
  $('send-as-save').textContent = 'Saved'
  setTimeout(() => ($('send-as-save').textContent = 'Save'), 1500)
}

// ---- Settings: where the assistant may work (sites.js holds the rules) ---------------

async function renderSites() {
  const on = await getSites()
  const row = (name, domains, removable) => {
    const box = el('input', { type: 'checkbox' })
    box.checked = domains.every((d) => on.includes(d))
    box.addEventListener('change', async () => {
      $('site-error').hidden = true
      box.disabled = true
      // One at a time: Chrome asks about each, and a refusal stops there.
      for (const d of domains) if (!(await setSite(d, box.checked))) break
      renderSites()
    })
    const kids = [box, el('span', { class: 'site-name' }, name, name === domains.join(', ') ? null : el('span', { class: 'site-sub' }, domains.join(', ')))]
    if (removable) {
      const x = el('button', { class: 'btn sm ghost', type: 'button', 'aria-label': 'Remove ' + name }, 'Remove')
      x.addEventListener('click', async (e) => {
        e.preventDefault()
        const { extraSites = [] } = await chrome.storage.local.get('extraSites')
        await setSite(domains[0], false)
        await chrome.storage.local.set({ extraSites: extraSites.filter((d) => d !== domains[0]) })
        renderSites()
      })
      kids.push(x)
    }
    return el('label', { class: 'site' }, ...kids)
  }
  const { extraSites = [] } = await chrome.storage.local.get('extraSites')
  $('sites').replaceChildren(...PRESETS.map((p) => row(p.name, p.domains, false)), ...extraSites.map((d) => row(d, [d], true)))
}

async function addSite() {
  const d = cleanDomain($('site-new').value)
  $('site-error').hidden = true
  if (!d) {
    $('site-error').textContent = 'Enter a site name, like example.com'
    $('site-error').hidden = false
    return
  }
  if (PRESETS.some((p) => p.domains.includes(d)) || !(await setSite(d, true))) return renderSites()
  const { extraSites = [] } = await chrome.storage.local.get('extraSites')
  if (!extraSites.includes(d)) await chrome.storage.local.set({ extraSites: [...extraSites, d] })
  $('site-new').value = ''
  renderSites()
}

// ---- mode: what this browser's panel is for -------------------------------------------
//
// Sales (drafting and sending outreach: People, Queue) or Job search (Apply).
// Kept with this browser (`chrome.storage.local` `mode`), chosen in Settings.
// It only decides which tabs show: nothing on the server knows of it.

let mode = 'sales'

function paintMode() {
  const jobs = mode === 'jobs'
  $('tab-people').hidden = jobs
  $('tab-queue').hidden = jobs
  $('tab-apply').hidden = !jobs
  $('mode-sales').setAttribute('aria-checked', String(!jobs))
  $('mode-jobs').setAttribute('aria-checked', String(jobs))
  $('foot').textContent = jobs ? 'Huntwell fills it in. You press Submit — always.' : 'Huntwell fills it in. You press Send — always.'
}

async function setMode(next) {
  mode = next === 'jobs' ? 'jobs' : 'sales'
  await chrome.storage.local.set({ mode })
  paintMode()
}

function tab(which) {
  $('settings-view').hidden = which !== 'settings'
  $('tab-apply').classList.toggle('on', which === 'apply')
  $('apply-view').hidden = which !== 'apply'
  // The other modules of the panel (apply.js) draw their own tab when told.
  document.dispatchEvent(new CustomEvent('hw-tab', { detail: which }))
  if (which === 'settings') {
    paintMode()
    renderSites()
    chrome.storage.local.get(['sendAs', 'autoFind']).then(({ sendAs, autoFind }) => {
      $('send-as').value = sendAs || ''
      $('auto-find').checked = autoFind === true
    })
  }
  $('tab-plans').classList.toggle('on', which === 'plans')
  $('plans-view').hidden = which !== 'plans'
  $('tab-ask').classList.toggle('on', which === 'ask')
  $('ask-view').hidden = which !== 'ask'
  $('tab-people').classList.toggle('on', which === 'people')
  $('tab-queue').classList.toggle('on', which === 'queue')
  $('people-view').hidden = which !== 'people'
  $('queue-view').hidden = which !== 'queue'
}

async function openItem(item) {
  activeId = item.id
  const r = await chrome.runtime.sendMessage({ type: 'open', item })
  if (r?.error) throw new Error(r.error)
}

/// Where each person's message stands while LinkedIn is being worked on:
/// result ref → { stage, note }. Told by the background worker as it goes.
const working = new Map()
const STAGES = {
  checking: 'Checking their profile…',
  drafting: 'Writing your message…',
  filling: 'Filling it in on LinkedIn…',
  ready: 'Ready on LinkedIn. Read it, then press Send.',
}
const BUSY = ['checking', 'drafting', 'filling']

/// "Added today", "Added 3 days ago", "Added Nov 12", with the year once it is another one.
function addedOn(iso) {
  const d = new Date(iso)
  if (!iso || isNaN(d)) return ''
  const now = new Date()
  const days = Math.round((new Date(now.getFullYear(), now.getMonth(), now.getDate()) - new Date(d.getFullYear(), d.getMonth(), d.getDate())) / 86400000)
  if (days <= 0) return 'Added today'
  if (days === 1) return 'Added yesterday'
  if (days < 7) return `Added ${days} days ago`
  return 'Added ' + d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', ...(d.getFullYear() !== now.getFullYear() ? { year: 'numeric' } : {}) })
}

function personCard(p) {
  const d = p.draft
  const w = working.get(p.ref)
  const sub = [p.title, p.company].filter(Boolean).join(' · ') || p.email
  const act = (label, cls, fn, working) => {
    const b = el('button', { class: 'btn sm ' + cls }, label)
    b.addEventListener('click', async () => {
      b.disabled = true
      if (working) b.textContent = working
      $('app-error').hidden = true
      try {
        await fn()
      } catch (e) {
        fail(e)
      }
      renderPeople()
    })
    return b
  }
  const took = (r) => {
    p.draft = r.draft
    load()
  }
  // One press per app: the message is written if there is none yet (one
  // draft serves all three, so a second app reuses it), then handed to that
  // app with its subject. Nothing is sent: the person presses Send there.
  const live = d && !d.sent ? d : null
  const ready = async (queue) => {
    let cur = p.draft && !p.draft.sent ? p.draft : null
    if (!cur || (queue && !cur.queued)) {
      const r = cur ? await api(`/outreach/${cur.id}/queue`, { method: 'POST' }) : await api('/draft', { method: 'POST', body: { ref: p.ref, queue } })
      p.draft = cur = r.draft
      load()
    }
    return cur
  }
  // A button with a one-item menu on its right edge.
  const split = (main, label, fn) => {
    const caret = el('button', { class: 'btn sm caret', title: label, 'aria-haspopup': 'menu' }, '▾')
    const item = el('button', { class: 'pick', role: 'menuitem' }, label)
    const menu = el('div', { class: 'app-menu', role: 'menu' }, item)
    menu.hidden = true
    const wrap = el('div', { class: 'split' }, main, caret, menu)
    const shut = (e) => {
      if (e && wrap.contains(e.target)) return
      menu.hidden = true
      document.removeEventListener('click', shut, true)
    }
    caret.addEventListener('click', () => {
      menu.hidden = !menu.hidden
      if (!menu.hidden) document.addEventListener('click', shut, true)
    })
    item.addEventListener('click', async () => {
      shut()
      $('app-error').hidden = true
      try {
        await fn()
      } catch (e) {
        fail(e)
      }
      renderPeople()
    })
    return wrap
  }
  const app = (id, label, fn, tip) => {
    const b = el('button', { class: 'btn sm app', title: tip || (live ? `Open in ${label}` : `Draft and open in ${label}`) })
    b.append(appIcon(id), label)
    b.addEventListener('click', async () => {
      b.disabled = true
      if (!live && id !== 'linkedin') b.lastChild.textContent = 'Drafting…'
      $('app-error').hidden = true
      try {
        await fn()
      } catch (e) {
        fail(e)
      }
      renderPeople()
    })
    return b
  }
  const mailTo = (which, label) => async () => {
    const cur = await ready(false)
    if (!cur[which]) throw new Error(`This message is too long for a ${label} link. Open it in Huntwell's Outreach to copy it.`)
    await chrome.tabs.create({ url: await asSender(which, cur[which]) })
  }
  const sentBtn = live && act('Mark sent', 'ghost', async () => {
    await api(`/outreach/${d.id}/sent`, { method: 'POST', body: { via: d.queued ? 'linkedin' : 'email' } })
    d.sent = true
    d.queued = false
    load()
  })
  return el(
    'div',
    { class: 'item' + (w ? ' work-' + (BUSY.includes(w.stage) ? 'busy' : w.stage) : '') },
    el('div', { class: 'item-head' }, el('div', {}, el('div', { class: 'item-name' }, p.name || '(no name)'), sub && el('div', { class: 'item-sub' }, sub), addedOn(p.added) && el('div', { class: 'item-added', title: new Date(p.added).toLocaleString() }, addedOn(p.added))), d && el('span', { class: 'state' }, d.sent ? 'Sent' : d.queued ? 'Queued' : 'Drafted')),
    w && el('div', { class: 'work' }, STAGES[w.stage] || w.note || 'Waiting for you on LinkedIn'),
    live && live.item.subject && el('div', { class: 'item-subject' }, live.item.subject),
    live && el('div', { class: 'item-preview' }, live.item.message),
    el(
      'div',
      { class: 'item-actions' },
      // No message yet: their page is checked before one is written (and paid
      // for). The draft arrives by the stream once the profile is real.
      // LinkedIn is two things: the button opens their profile to read, and
      // its menu starts the outreach (in that same tab when it is still open).
      split(
        app('linkedin', 'LinkedIn', async () => {
          const r = await chrome.runtime.sendMessage({ type: 'view-person', person: { ref: p.ref, name: p.name, company: p.company, linkedin: p.linkedin } })
          if (r?.error) throw new Error(r.error)
        }, p.linkedin ? 'Open their LinkedIn profile' : 'Find them on LinkedIn'),
        live ? 'Fill message' : 'Draft outreach',
        async () => {
          if (live) return openItem({ ...(await ready(true)).item, ref: p.ref })
          working.set(p.ref, { stage: 'checking' })
          const r = await chrome.runtime.sendMessage({ type: 'open-person', person: { ref: p.ref, name: p.name, title: p.title, company: p.company, linkedin: p.linkedin } })
          if (r?.error) throw new Error(r.error)
        },
      ),
      p.email && app('gmail', 'Gmail', mailTo('gmail', 'Gmail')),
      p.email && app('outlook', 'Outlook', mailTo('outlook', 'Outlook')),
      sentBtn,
    ),
  )
}

/// The three apps' marks, drawn here (no image is fetched): LinkedIn's "in"
/// tile, Gmail's envelope M, Outlook's O tile on an envelope.
function appIcon(id) {
  const NS = 'http://www.w3.org/2000/svg'
  const svg = document.createElementNS(NS, 'svg')
  svg.setAttribute('viewBox', '0 0 24 24')
  svg.setAttribute('class', 'app-icon')
  svg.setAttribute('aria-hidden', 'true')
  const add = (tag, attrs) => {
    const n = document.createElementNS(NS, tag)
    for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v)
    svg.append(n)
    return n
  }
  if (id === 'linkedin') {
    add('rect', { x: 2, y: 2, width: 20, height: 20, rx: 4, fill: '#0a66c2' })
    add('rect', { x: 6, y: 10, width: 2.6, height: 8, fill: '#fff' })
    add('circle', { cx: 7.3, cy: 7, r: 1.6, fill: '#fff' })
    add('path', { d: 'M11 10h2.5v1.2c.5-.9 1.5-1.5 2.8-1.5 2.1 0 3 1.3 3 3.6V18h-2.6v-4.2c0-1.1-.4-1.8-1.4-1.8s-1.7.7-1.7 1.9V18H11z', fill: '#fff' })
  } else if (id === 'gmail') {
    add('rect', { x: 2, y: 5, width: 20, height: 14, rx: 2, fill: '#fff', stroke: '#d0d0d0', 'stroke-width': 0.6 })
    add('path', { d: 'M3.5 18V7.6L12 13.6l8.5-6V18', fill: 'none', stroke: '#ea4335', 'stroke-width': 2.4, 'stroke-linejoin': 'round', 'stroke-linecap': 'round' })
  } else {
    add('rect', { x: 8, y: 5, width: 14, height: 14, rx: 1.5, fill: '#28a8ea' })
    add('path', { d: 'M8.5 7.5 15 12l6.5-4.5', fill: 'none', stroke: '#fff', 'stroke-width': 1.3 })
    add('rect', { x: 2, y: 7, width: 11, height: 11, rx: 1.5, fill: '#0f6cbd' })
    add('ellipse', { cx: 7.5, cy: 12.5, rx: 2.6, ry: 3, fill: 'none', stroke: '#fff', 'stroke-width': 1.6 })
  }
  return svg
}

function renderPeople() {
  $('people').replaceChildren(...people.map(personCard))
  $('people-empty').hidden = people.length > 0
  $('more').hidden = people.length >= peopleTotal
}

async function loadPeople(more = false) {
  renderPlan()
  if (!plan()?.people) return
  $('app-error').hidden = true
  try {
    const q = new URLSearchParams({ plan_id: planId, q: $('q').value.trim(), offset: more ? people.length : 0 })
    const r = await api('/people?' + q)
    people = more ? people.concat(r.people || []) : r.people || []
    peopleTotal = r.total || 0
    renderPeople()
  } catch (e) {
    fail(e)
  }
}

async function loadPlans(quiet = false) {
  try {
    const r = await api('/plans')
    plans = r.plans || []
    canRun = !!r.can_run
    const saved = (await chrome.storage.local.get('plan')).plan
    planId = plans.some((p) => p.id === planId) ? planId : plans.some((p) => p.id === saved) ? saved : plans[0]?.id || 0
    renderPick()
    $('plan').hidden = !plans.length
    renderPlans()
    if (!plans.length) renderPeople()
    // Told by the stream: the cards are redrawn; the people list is the stream handler's.
    if (quiet) return renderPlan()
    await loadPeople()
  } catch (e) {
    fail(e)
  }
}

async function show() {
  const { server, token } = await getAuth()
  $('server').value = server || DEFAULT_SERVER
  $('server-field').hidden = !DEV
  $('signin').hidden = !!token
  if (!token) {
    $('me').hidden = true
    $('me-menu').hidden = true
  }
  $('app').hidden = !token
  if (!token) return
  // An earlier build gave back the extension's own access to Huntwell and
  // LinkedIn (see sites.js). Chrome only gives it back at the person's click.
  const lost = await missing([server + '/*', ...REQUIRED])
  $('access').hidden = !lost.length
  if (lost.length) {
    $('access-allow').onclick = async () => {
      if (await chrome.permissions.request({ origins: lost }).catch(() => false)) location.reload()
    }
    return
  }
  try {
    const me = await api('/me')
    $('who').textContent = me.name || me.email
    $('where').textContent = [me.workspace, me.name ? me.email : ''].filter(Boolean).join(' · ')
    paint(me.theme)
    chrome.storage.local.set({ theme: me.theme || '' })
    const words = (me.name || me.email || '?').trim().split(/\s+/)
    $('me').hidden = false
    $('me').textContent = ((words[0][0] || '') + (words.length > 1 ? words[words.length - 1][0] : '')).toUpperCase()
  } catch (e) {
    if (e instanceof SignedOut) return show()
  }
  mode = (await chrome.storage.local.get('mode')).mode === 'jobs' ? 'jobs' : 'sales'
  paintMode()
  if (mode === 'jobs') tab('apply')
  await Promise.all([load(), loadPlans()])
  live()
}

// ---- the person's theme, as in the app ----------------------------------------------
//
// The app's ids (`PALETTES` in UI/web/src/theme.tsx): a named theme is light or
// dark underneath plus a palette. Unknown or none: follow the system.

const DARK_PALETTES = ['midnight', 'nebula', 'abyss', 'ember', 'terminal']
const LIGHT_PALETTES = ['ocean', 'forest', 'sunset', 'grape', 'rose', 'slate']

function paint(theme) {
  const root = document.documentElement
  const palette = DARK_PALETTES.includes(theme) || LIGHT_PALETTES.includes(theme) ? theme : ''
  const base = theme === 'dark' || DARK_PALETTES.includes(theme) ? 'dark' : theme === 'light' || palette ? 'light' : ''
  if (base) root.dataset.theme = base
  else delete root.dataset.theme
  if (palette) root.dataset.palette = palette
  else delete root.dataset.palette
}
// The last theme seen, before the server answers, so the panel does not flash.
chrome.storage.local.get('theme').then(({ theme }) => theme && paint(theme))

async function refreshMe() {
  try {
    const me = await api('/me')
    paint(me.theme)
    chrome.storage.local.set({ theme: me.theme || '' })
  } catch {}
}

// ---- kept up to date by the server (there is no Refresh) --------------------------
//
// One WebSocket to /ext/v1/stream. The key goes as the first frame (a browser
// cannot put a header on a WebSocket, and a key in a URL would be logged); the
// server then says what changed and the panel fetches it. A dropped stream is
// reopened, and everything is read again when it comes back.

let sock = null
let again = null

async function live() {
  clearTimeout(again)
  if (sock && sock.readyState <= 1) return
  const { server, token } = await getAuth()
  if (!token) return
  let ws
  try {
    ws = new WebSocket(server.replace(/^http/, 'ws') + '/ext/v1/stream')
  } catch {
    return
  }
  sock = ws
  let opened = false
  ws.onopen = () => ws.send(JSON.stringify({ token }))
  ws.onmessage = (e) => {
    let m = {}
    try {
      m = JSON.parse(e.data)
    } catch {}
    if (m.type === 'hello') {
      // Back after a drop: anything may have changed meanwhile.
      if (opened || sock !== ws) return
      opened = true
      if (live.dropped) {
        load()
        loadPlans()
      }
      live.dropped = false
    } else if (m.type === 'changed') {
      const what = m.what || []
      if (what.includes('queue') || what.includes('drafts')) load()
      if (what.includes('plans')) loadPlans(true)
      if (what.includes('me')) refreshMe()
      // The cards carry each person's draft; a bulk run keeps its own up to date.
      if ((what.includes('drafts') || what.includes('plans')) && !bulk?.running && !$('people-view').hidden) loadPeople()
    } else if (m.type === 'closed') {
      clearToken().then(show)
    }
  }
  ws.onclose = () => {
    if (sock !== ws) return
    sock = null
    live.dropped = true
    if (!$('app').hidden) again = setTimeout(live, 4000)
  }
}

$('signin-btn').addEventListener('click', signIn)
$('server').addEventListener('keydown', (e) => e.key === 'Enter' && signIn())
$('signout').addEventListener('click', signOut)
$('me').addEventListener('click', (e) => {
  e.stopPropagation()
  const open = $('me-menu').hidden
  $('me-menu').hidden = !open
  $('me').setAttribute('aria-expanded', String(open))
})
document.addEventListener('click', (e) => {
  if ($('me-menu').hidden || $('me-menu').contains(e.target)) return
  $('me-menu').hidden = true
  $('me').setAttribute('aria-expanded', 'false')
})
$('tab-ask').addEventListener('click', () => tab('ask'))
$('open-settings').addEventListener('click', () => {
  $('me-menu').hidden = true
  tab('settings')
})
$('site-add').addEventListener('click', addSite)
$('auto-find').addEventListener('change', () => chrome.storage.local.set({ autoFind: $('auto-find').checked }))
$('send-as-save').addEventListener('click', saveSendAs)
$('send-as').addEventListener('keydown', (e) => e.key === 'Enter' && saveSendAs())
$('site-new').addEventListener('keydown', (e) => e.key === 'Enter' && addSite())
$('tab-people').addEventListener('click', () => tab('people'))
$('tab-queue').addEventListener('click', () => tab('queue'))
$('tab-apply').addEventListener('click', () => tab('apply'))
$('plan-create').addEventListener('click', createPlan)
$('plan-new').addEventListener('click', () => planForm(true))
$('plan-cancel').addEventListener('click', () => planForm(false))
$('mode-sales').addEventListener('click', () => setMode('sales'))
$('mode-jobs').addEventListener('click', () => setMode('jobs'))
const pickOpen = (open) => {
  $('plan-list').hidden = !open
  $('plan-btn').setAttribute('aria-expanded', String(open))
}
$('plan-btn').addEventListener('click', (e) => {
  e.stopPropagation()
  pickOpen($('plan-list').hidden)
})
document.addEventListener('click', (e) => !$('plan-list').hidden && !$('plan-list').contains(e.target) && pickOpen(false))
document.addEventListener('keydown', (e) => e.key === 'Escape' && pickOpen(false))
$('tab-plans').addEventListener('click', () => tab('plans'))
$('new-plan').addEventListener('click', async () => {
  const { server } = await getAuth()
  chrome.tabs.create({ url: server + '/app' })
})
let typing
$('q').addEventListener('input', () => {
  clearTimeout(typing)
  typing = setTimeout(() => loadPeople(), 300)
})
$('more').addEventListener('click', () => loadPeople(true))
$('run').addEventListener('click', runPlan)
$('draft-all').addEventListener('click', bulkCount)
$('bulk-go').addEventListener('click', bulkGo)
$('bulk-stop').addEventListener('click', () => {
  if (bulk?.running) bulk.stop = true
  else bulk = null
  renderBulk()
})
chrome.storage.local.get('autoNext').then(({ autoNext }) => ($('auto-next').checked = autoNext !== false))
$('auto-next').addEventListener('change', () => chrome.storage.local.set({ autoNext: $('auto-next').checked }))
$('open-plan').addEventListener('click', async () => {
  const { server } = await getAuth()
  chrome.tabs.create({ url: `${server}/app/plans/${planId}` })
})

$('open-outreach').addEventListener('click', async () => {
  const { server } = await getAuth()
  chrome.tabs.create({ url: server + '/app/outreach' })
})
// The wordmark goes home, as it does in the app.
$('home').addEventListener('click', async (e) => {
  e.preventDefault()
  const { server } = await getAuth()
  chrome.tabs.create({ url: server + '/app' })
})
chrome.runtime.onMessage.addListener((msg) => {
  if (msg?.type === 'progress' && msg.ref) {
    if (msg.stage === 'gone') working.delete(msg.ref)
    else working.set(msg.ref, { stage: msg.stage, note: msg.note })
    renderPeople()
    return
  }
  if (msg?.type === 'search') {
    search = { planId: msg.planId, note: msg.note, state: msg.state }
    if (msg.state === 'on') renderPlans()
    else loadPlans(true)
    return
  }
  if (msg?.type === 'queue-changed') {
    load()
    loadPeople()
  }
})
document.addEventListener('visibilitychange', () => document.visibilityState === 'visible' && !$('app').hidden && live())
show()
