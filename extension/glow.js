// Huntwell for Chrome — showing which tab the model is working in.
//
// While Huntwell's model reads, clicks or types in a tab, the page wears a lit
// frame (`pageGlow`) and the tab sits in a "Huntwell" tab group, the way
// Claude marks the tab it is driving. Both go when the work ends.
//
// A site reloads the page under the model (LinkedIn does, between a profile
// and its messages), which takes the frame with it, so it is put back every
// second or so while the work lasts. Best effort throughout: a tab that cannot
// be reached or grouped is simply not marked, and the work goes on.

import { pageGlow } from './pagetools.js'

const set = (tabId, on) => chrome.scripting.executeScript({ target: { tabId }, func: pageGlow, args: [on] }).catch(() => {})

/// Start marking the tab `tabOf()` names (it may change: LinkedIn opens new
/// tabs). Returns the function that ends it.
/// `ok`, when given, is asked first each time: a tab that has left the sites
/// the person allowed is not touched, even to draw on it.
export function shine(tabOf, ok) {
  const lit = new Set()
  const grouped = new Set()
  const mark = async () => {
    const id = tabOf()
    if (id == null) return
    if (ok && !(await ok().catch(() => false))) {
      if (lit.has(id)) set(id, false)
      return
    }
    lit.add(id)
    set(id, true)
    // Naming a group needs the `tabGroups` permission, which Chrome asks
    // people to approve: optional in the manifest, so only where it is granted.
    if (!chrome.tabGroups || grouped.has(id)) return
    grouped.add(id)
    try {
      // A tab the person already keeps in a group of their own is left there.
      const tab = await chrome.tabs.get(id)
      if (tab.groupId != null && tab.groupId !== -1) return grouped.delete(id)
      const groupId = await chrome.tabs.group({ tabIds: [id] })
      await chrome.tabGroups.update(groupId, { title: 'Huntwell', color: 'green' })
    } catch {
      grouped.delete(id)
    }
  }
  mark()
  const timer = setInterval(mark, 1200)
  return async () => {
    clearInterval(timer)
    for (const id of lit) set(id, false)
    for (const id of grouped) await chrome.tabs.ungroup([id]).catch(() => {})
  }
}
