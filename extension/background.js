// Huntwell for Chrome — the background worker.
//
// It keeps one thing: which queued message belongs to which tab ("jobs", in
// session storage so a sleeping worker does not lose them). The panel opens a
// tab for an item; the content script on that tab asks what to fill; when the
// person presses Send, the content script says so and this records it in
// Huntwell. Nothing here clicks Send, or ever sends anything on a site.

import { api, targetUrl } from './lib.js'
import { driveLinkedIn, findOnLinkedIn } from './driver.js'
import { runOnLinkedIn } from './linkedinrun.js'

chrome.runtime.onInstalled.addListener(() => {
  chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {})
})
chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {})

async function jobs() {
  return (await chrome.storage.session.get('jobs')).jobs || {}
}

async function setJob(tabId, item) {
  const all = await jobs()
  if (item) all[tabId] = item
  else delete all[tabId]
  await chrome.storage.session.set({ jobs: all })
}

// LinkedIn sometimes opens the conversation in a new tab: the job goes with it.
chrome.tabs.onCreated.addListener(async (tab) => {
  if (tab.openerTabId == null) return
  const item = (await jobs())[tab.openerTabId]
  if (item?.openedAt && Date.now() - item.openedAt < 120000) await setJob(tab.id, item)
})

chrome.tabs.onRemoved.addListener(async (tabId) => {
  progress((await jobs())[tabId], 'gone')
  setJob(tabId, null)
})

/// Tell any open panel the queue changed.
function changed() {
  chrome.runtime.sendMessage({ type: 'queue-changed' }).catch(() => {})
}

async function open(item) {
  const tab = await tabFor(item)
  await setJob(tab.id, item)
  progress(item, 'filling')
  if (tab.reused) chrome.tabs.sendMessage(tab.id, { type: 'job-set' }).catch(() => {})
  return { ok: true }
}

/// Tabs opened just to read someone's profile (the card's LinkedIn button):
/// result ref → tab id. Outreach started afterwards carries on in that tab
/// when it is still on a person's profile (theirs, when the link is known).
async function views() {
  return (await chrome.storage.session.get('views')).views || {}
}

const profilePath = (url) => {
  try {
    const u = new URL(url)
    const m = /(^|\.)linkedin\.com$/.test(u.hostname) && u.pathname.match(/^\/in\/[^/]+/)
    return m ? decodeURIComponent(m[0]).toLowerCase() : ''
  } catch {
    return ''
  }
}

async function tabFor(item) {
  const id = item.ref ? (await views())[item.ref] : null
  if (id != null) {
    try {
      const tab = await chrome.tabs.get(id)
      const at = profilePath(tab.url || '')
      const want = profilePath(item.linkedin || '')
      if (at && (!want || want === at)) {
        await chrome.tabs.update(id, { active: true })
        if (tab.windowId != null) chrome.windows.update(tab.windowId, { focused: true }).catch(() => {})
        return { id, reused: true }
      }
    } catch {}
  }
  return chrome.tabs.create({ url: targetUrl(item), active: true })
}

/// Run the driver for a tab's job and tell whichever page is there how it went.
async function drive(tabId, item) {
  const state = { tabId }
  const result = await driveLinkedIn(state, item, (note) => progress(item, 'filling', note))
  // LinkedIn may have moved to a new tab: the job is that tab's now.
  const done = { ...item, driving: 0, openedAt: Date.now() }
  if (state.tabId !== tabId) await setJob(tabId, null)
  await setJob(state.tabId, done)
  progress(item, result.ok ? 'ready' : 'stuck', result.blocked || result.failed || '')
  chrome.tabs.sendMessage(state.tabId, { type: 'driven', item: done, result }).catch(() => {})
}

/// Where one person's message stands, for their card in the panel.
function progress(item, stage, note) {
  if (!item?.ref) return
  chrome.runtime.sendMessage({ type: 'progress', ref: item.ref, stage, note: note || '' }).catch(() => {})
}

/// After a send, the next person queued for the same site opens in the same
/// tab (unless switched off in the panel). It only opens and fills, like any
/// other: the person still reads it and presses Send. A pause first, so the
/// site has finished sending before the page is left.
async function next(tabId, channel) {
  const { autoNext } = await chrome.storage.local.get('autoNext')
  if (autoNext === false) return
  const item = ((await api('/queue')).items || []).find((i) => i.channel === channel)
  if (!item) return
  await new Promise((r) => setTimeout(r, 2500))
  await setJob(tabId, item)
  await chrome.tabs.update(tabId, { url: targetUrl(item) })
}

/// The plan searching LinkedIn in this browser now (one at a time), and what
/// the last one came to. In session storage for a panel opened meanwhile.
let searching = null // { planId, executionId, halt }

async function tellSearch(planId, note, state) {
  const search = { planId, note, state }
  await chrome.storage.session.set({ search })
  chrome.runtime.sendMessage({ type: 'search', ...search }).catch(() => {})
}

async function searchLinkedIn(planId) {
  if (searching) return { error: 'another plan is already searching LinkedIn in this browser' }
  const me = (searching = { planId, halt: false })
  try {
    me.executionId = (await api(`/plans/${planId}/linkedin`, { method: 'POST' })).id
  } catch (e) {
    searching = null
    throw e
  }
  await tellSearch(planId, 'Opening LinkedIn…', 'on')
  ;(async () => {
    let note = ''
    let state = 'done'
    try {
      const r = await runOnLinkedIn(planId, me.executionId, (n) => tellSearch(planId, n, 'on'), () => me.halt)
      if (!r.ended) {
        const bits = []
        if (r.found) bits.push(`${r.found} added`)
        if (r.looking_up) bits.push(`${r.looking_up} sent for lookup`)
        else if (r.waiting) bits.push(`${r.waiting} waiting for the next run`)
        note = r.note || r.error || (bits.length ? '' : 'Nobody new found on LinkedIn')
        if (r.note || r.error) state = 'stuck'
        note = [note, bits.join(' · ')].filter(Boolean).join(' ')
      }
    } catch (e) {
      note = e.message || String(e)
      state = 'stuck'
    }
    searching = null
    tellSearch(planId, note, state)
  })()
  return { ok: true }
}

async function handle(msg, sender) {
  const tabId = sender.tab?.id
  switch (msg.type) {
    case 'search-linkedin':
      return searchLinkedIn(Number(msg.planId))
    case 'search-stop':
      if (searching?.planId === Number(msg.planId)) searching.halt = true
      return { ok: true }
    // A panel opening: what is going on here, and nothing if the worker that
    // was doing it is gone.
    case 'search-now': {
      const { search } = await chrome.storage.session.get('search')
      return { search: search && (search.state !== 'on' || searching) ? search : null }
    }
    case 'open':
      return open(msg.item)
    // A content script asking what, if anything, it should fill on its tab.
    case 'job':
      return { item: tabId != null ? (await jobs())[tabId] || null : null }
    case 'sent': {
      await api(`/outreach/${Number(msg.id)}/sent`, { method: 'POST', body: { via: msg.via } })
      if (tabId != null) progress((await jobs())[tabId], 'gone')
      if (tabId != null) await setJob(tabId, null)
      changed()
      if (tabId != null) next(tabId, msg.via).catch(() => {})
      return { ok: true }
    }
    case 'skip': {
      await api(`/outreach/${Number(msg.id)}/unqueue`, { method: 'POST' })
      if (tabId != null) await setJob(tabId, null)
      changed()
      return { ok: true }
    }
    // A content script saying where its tab's message stands.
    case 'stage': {
      const job = tabId != null ? (await jobs())[tabId] : null
      progress(job, String(msg.stage || ''), String(msg.note || '').slice(0, 120))
      return { ok: true }
    }
    // The link Huntwell holds is dead: have the model search LinkedIn for the
    // person and open their profile. The job then has no link (so the profile
    // asks "is this them?" before anything is written or filled).
    case 'find': {
      const job = tabId != null ? (await jobs())[tabId] : null
      if (!job) return { error: 'nothing to find for this tab' }
      if (job.driving && Date.now() - job.driving < 120000) return { ok: true }
      const item = { ...job, driving: Date.now(), finding: true }
      await setJob(tabId, item)
      progress(item, 'checking', 'Looking for them on LinkedIn…')
      ;(async () => {
        const state = { tabId }
        const result = await findOnLinkedIn(state, item, (note) => progress(item, 'checking', note))
        const done = { ...job, driving: 0, finding: false, linkedin: '', lost: result.found ? '' : result.missing }
        await setJob(tabId, done)
        progress(item, result.found ? 'waiting' : 'stuck', result.found ? 'Check it is them on LinkedIn' : result.missing)
        chrome.tabs.sendMessage(tabId, { type: 'found', item: done, result }).catch(() => {})
      })()
      return { ok: true }
    }
    // The page script, on the person's real profile with a written message:
    // get it into LinkedIn's message box (driver.js: a saved recipe, else the
    // model). Answered at once; the result goes to the tab when it is done,
    // since the page script that asked may be gone by then (LinkedIn navigates).
    case 'drive': {
      const job = tabId != null ? (await jobs())[tabId] : null
      if (!job || job.pending) return { error: 'nothing to fill for this tab' }
      if (job.driving && Date.now() - job.driving < 120000) return { ok: true }
      const item = { ...job, driving: Date.now(), openedAt: Date.now() }
      await setJob(tabId, item)
      drive(tabId, item)
      return { ok: true }
    }
    // The panel's LinkedIn button for someone with no message yet: their page
    // is opened first, and the message is written only once the page turns
    // out to be a person's profile (`draft-now`, from the content script).
    case 'open-person': {
      const person = { ...msg.person, channel: 'linkedin', pending: true }
      const tab = await tabFor(person)
      await setJob(tab.id, person)
      progress(person, 'checking')
      if (tab.reused) chrome.tabs.sendMessage(tab.id, { type: 'job-set' }).catch(() => {})
      return { ok: true }
    }
    // Just look: their profile (or the search for them) in a tab, with no job,
    // so nothing is checked, written or filled until outreach is asked for.
    case 'view-person': {
      const tab = await chrome.tabs.create({ url: targetUrl({ ...msg.person, channel: 'linkedin' }), active: true })
      if (msg.person.ref) await chrome.storage.session.set({ views: { ...(await views()), [msg.person.ref]: tab.id } })
      return { ok: true }
    }
    case 'draft-now': {
      const job = tabId != null ? (await jobs())[tabId] : null
      if (!job?.pending) return { error: 'nothing to write for this tab' }
      progress(job, 'drafting')
      let r
      try {
        r = await api('/draft', { method: 'POST', body: { ref: job.ref, queue: true } })
      } catch (e) {
        progress(job, 'stuck', e.message || String(e))
        throw e
      }
      const item = { ...r.draft.item, ref: job.ref, openedAt: job.openedAt }
      await setJob(tabId, item)
      changed()
      return { item }
    }
    // Their Message button is about to be pressed for this item: the Messaging
    // page it leads to is a conversation with them.
    case 'opened': {
      const item = tabId != null ? (await jobs())[tabId] : null
      if (item && !item.pending && item.id === Number(msg.id)) await setJob(tabId, { ...item, openedAt: Date.now() })
      return { ok: true }
    }
    // The banner was closed: leave the item queued, forget the tab.
    case 'done':
      if (tabId != null) await setJob(tabId, null)
      return { ok: true }
    default:
      return { error: 'unknown message' }
  }
}

chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  // Only this extension's own pages and content scripts.
  if (sender.id !== chrome.runtime.id) return false
  handle(msg, sender)
    .then(reply)
    .catch((e) => reply({ error: e.message || String(e) }))
  return true
})
