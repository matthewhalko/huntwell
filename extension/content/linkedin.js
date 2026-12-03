// Huntwell for Chrome — LinkedIn.
//
// On a tab the panel opened for a queued message: check the page is the
// person's profile, then have the driver (extension/driver.js: a saved recipe,
// else Huntwell's model) open LinkedIn's message window and fill the message
// in. This script points at Send; the person reads it and presses Send; we
// see the box empty and record it.
// On a people search (no profile link was known), say so and wait for them to
// open the right profile.
//
// LinkedIn's markup changes often, so every lookup tries a few shapes and
// anything that is not found ends in the banner's Copy / Mark sent / Skip.

;(() => {
  const HW = window.HW
  let handled = ''

  /// Every banner also tells the panel where things stand, so the person's
  /// card there shows it: working, ready for them, waiting on them, or stuck.
  function banner(o) {
    const stage = o.tone === 'ok' ? (/^sent/i.test(o.title) ? 'gone' : 'ready') : o.tone === 'warn' ? 'stuck' : /^writing/i.test(o.title) ? 'drafting' : /^looking/i.test(o.title) ? 'checking' : /^opening/i.test(o.title) ? 'filling' : 'waiting'
    HW.ask({ type: 'stage', stage, note: o.title })
    HW.banner(o)
  }

  /// The Send button that goes with a message box: in its form, else the
  /// nearest button called Send. Only ever pointed at, never pressed.
  function sendFor(box) {
    const form = box.closest('form') || box.closest('.msg-form')
    const inForm = form && (form.querySelector('button.msg-form__send-button, button[type="submit"]') || [...form.querySelectorAll('button')].find((b) => /^send\b/i.test((b.textContent || '').trim())))
    if (inForm) return inForm
    const root = box.getRootNode()
    return [...root.querySelectorAll('button')].filter(HW.visible).find((b) => /^send\b/i.test((b.getAttribute('aria-label') || b.textContent || '').trim())) || null
  }

  /// Get the message into LinkedIn's message box. The finding and filling is
  /// the driver's (extension/driver.js, run by the background worker: a saved
  /// recipe, else Huntwell's model); this only starts it. The answer comes
  /// back as a `driven` message, to whichever page is open by then.
  async function fill(item) {
    banner({ title: 'Opening a message…', text: `Huntwell is getting your message to ${item.name || 'them'} into LinkedIn's message box.` })
    const r = await HW.ask({ type: 'drive' })
    if (r && r.error) banner({ title: "Couldn't start", text: r.error, tone: 'warn', actions: HW.fallbackActions(item) })
  }

  /// The driver has finished: the message is in the box (point at Send and
  /// watch for it), or LinkedIn would not allow it, or it could not be done.
  function driven(item, result) {
    if (result.ok) {
      const box = HW.deepAll('[data-hw-filled]').filter(HW.visible).pop()
      if (box) {
        const send = sendFor(box)
        HW.pointAt(send)
        HW.watchSend(item, box, send)
      }
      banner({
        title: 'Ready — read it, then press Send',
        text: `Huntwell filled in your message to ${item.name || 'them'}. Edit anything you like. Nothing is sent until you press Send.`,
        tone: 'ok',
        actions: [{ label: 'Mark sent', onClick: () => HW.reportSent(item) }, ...HW.fallbackActions(item).filter((a) => a.label === 'Skip')],
      })
      return
    }
    banner({
      title: result.blocked ? `LinkedIn won't let you message ${item.name || 'them'} here` : "Couldn't fill the message in",
      text: result.blocked || result.failed || 'Use Copy message and paste it in, then press Send.',
      tone: 'warn',
      actions: HW.fallbackActions(item),
    })
  }
  chrome.runtime.onMessage.addListener((msg) => {
    if (msg && msg.type === 'driven' && msg.item) driven(msg.item, msg.result || {})
    // Outreach was started for the person this tab was opened to read.
    if (msg && msg.type === 'job-set') {
      handled = ''
      tick()
    }
    // The search for a person whose link was dead has ended. Found: the tab is
    // on a profile now and the usual "is this them?" follows. Not found: say so.
    if (msg && msg.type === 'found' && msg.item) {
      handled = ''
      if (msg.result && msg.result.found) tick()
      else lost(msg.item, (msg.result && msg.result.missing) || '')
    }
  })

  function lost(item, why) {
    banner({
      title: `Couldn't find ${item.name || 'them'} on LinkedIn`,
      text: (why || 'No profile matched.') + (item.pending ? ' No message was written.' : ''),
      tone: 'warn',
      actions: acts(item),
    })
  }

  /// A dead profile link: look for the person. Automatic when the setting is
  /// on (Settings in the panel); otherwise offered as a button. `false` when
  /// the search is not started.
  async function findThem(item) {
    banner({ title: `Looking for ${item.name || 'them'} on LinkedIn…`, text: 'The link Huntwell had is dead, so it is searching for their profile.' })
    const r = await HW.ask({ type: 'find' })
    if (r && r.error) banner({ title: "Couldn't start the search", text: r.error, tone: 'warn', actions: acts(item) })
  }
  const autoFind = async () => {
    try {
      return (await chrome.storage.local.get('autoFind')).autoFind === true
    } catch {
      return false
    }
  }

  /// Outline the person on a People page who best fits the queued message:
  /// their name first, then the words of their title, then seniority. A hint
  /// for the eye only: nothing is opened or clicked.
  async function bestFit(item) {
    const words = (t) => (t || '').toLowerCase().split(/[^a-z0-9]+/).filter((w) => w.length > 2)
    const name = words(item.name)
    const title = words(item.title)
    const senior = ['founder', 'owner', 'ceo', 'president', 'principal', 'partner', 'managing', 'director', 'chief', 'head']
    const cards = await HW.waitFor(() => {
      const found = [...document.querySelectorAll('main li')].filter((li) => li.querySelector('a[href*="/in/"]') && HW.visible(li))
      return found.length ? found : null
    }, 8000)
    if (!cards) return
    let best = null
    let top = 0
    for (const li of cards) {
      const text = ' ' + words(li.innerText).join(' ') + ' '
      const has = (w) => text.includes(' ' + w + ' ')
      const score = name.filter(has).length * 5 + title.filter(has).length * 2 + (senior.some(has) ? 1 : 0)
      if (score > top) {
        top = score
        best = li
      }
    }
    if (!best) return
    best.style.outline = '3px solid #007a5a'
    best.style.outlineOffset = '2px'
    best.style.borderRadius = '8px'
    best.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }

  /// A message not written yet (the panel opened this tab to check the
  /// person's page first) has a result's reference instead of a draft's id.
  const jid = (item) => item.id || item.ref
  const acts = (item) => (item.pending ? [] : HW.fallbackActions(item))

  /// Is this /in/ page a person's profile? Waits for it to show a name, or to
  /// say it is not there. Unsure (nothing either way) counts as a profile.
  async function realProfile() {
    const gone = () => /^\/(404|in\/unavailable)/.test(location.pathname) || /this page doesn[’']t exist|page not found|profile is not available|profile unavailable|this profile is unavailable/i.test((document.querySelector('main') || document.body).innerText.slice(0, 4000))
    const found = await HW.waitFor(() => (gone() ? 'gone' : document.querySelector('main h1') ? 'ok' : null), 8000)
    return found !== 'gone' && !gone()
  }

  /// A people search (or a company's people) that came back empty.
  async function noResults() {
    const state = await HW.waitFor(() => {
      const main = document.querySelector('main')
      if (!main) return null
      if (/no results found|no matching results|0 results/i.test(main.innerText.slice(0, 3000))) return 'none'
      return main.querySelector('a[href*="/in/"]') ? 'some' : null
    }, 6000)
    return state === 'none'
  }

  /// Fill the message in, writing it first when the tab was opened to check
  /// the page before any credit was spent. Only reached on a real profile.
  async function go(item) {
    if (!item.pending) return fill(item)
    banner({ title: 'Writing your message…', text: `To ${item.name || 'this person'}.` })
    const r = await HW.ask({ type: 'draft-now' })
    if (!r || r.error || !r.item) {
      banner({ title: "Couldn't write the message", text: (r && r.error) || 'Try again from the Huntwell panel.', tone: 'warn' })
      return
    }
    return fill(r.item)
  }

  async function tick() {
    const { item } = await HW.ask({ type: 'job' })
    if (!item || item.channel !== 'linkedin') return
    const onProfile = /^\/in\/[^/]+/.test(location.pathname)
    const key = jid(item) + ':' + location.pathname + (item.driving ? ':d' : '')
    if (handled === key) return
    handled = key
    // The driver is working in this tab (it may have just brought it here):
    // say so and keep out of its way.
    if (item.driving && item.finding && Date.now() - item.driving < 120000) {
      HW.banner({ title: `Looking for ${item.name || 'them'} on LinkedIn…`, text: 'The link Huntwell had is dead, so it is searching for their profile.' })
      return
    }
    if (item.driving && Date.now() - item.driving < 120000) {
      HW.banner({ title: 'Opening a message…', text: `Huntwell is getting your message to ${item.name || 'them'} into LinkedIn's message box.` })
      return
    }
    // LinkedIn's Messaging page, reached some other way: the person says when
    // the right conversation is open.
    if (location.pathname.startsWith('/messaging')) {
      if (item.pending || Date.now() - (item.openedAt || 0) < 15000) return
      banner({
        title: `Message ${item.name || 'them'}`,
        text: 'Open your conversation with them, then fill the message in.',
        actions: [{ label: 'Fill message', primary: true, onClick: () => fill(item) }, ...acts(item)],
      })
      return
    }
    // A company's People page (the link Huntwell holds is the company's, not a
    // person's): the likeliest contact is outlined, and the person picks.
    // Opening someone from here is a choice made by eye, so the profile asks
    // "is this them?" before anything is filled in.
    const org = location.pathname.match(/^\/(company|school|showcase)\/[^/]+/)
    if (org) {
      sessionStorage.setItem('huntwell-searched-' + jid(item), '1')
      if (!/\/people\/?$/.test(location.pathname)) {
        location.assign(location.origin + org[0] + '/people/' + (item.name ? '?keywords=' + encodeURIComponent(item.name) : ''))
        return
      }
      banner({
        title: item.name ? `Find ${item.name}` : 'Pick who to contact',
        text: "This is the company's people. Open the right person's profile and Huntwell will offer to fill the message in.",
        actions: acts(item),
      })
      bestFit(item)
      return
    }
    // The link Huntwell holds was tried and was not a profile (scraped links
    // are sometimes a company page, or a profile that does not exist): from
    // then on this is a search, and the person confirms who it is.
    const tried = 'huntwell-searched-' + jid(item)
    const searched = sessionStorage.getItem(tried) === '1'
    if (!onProfile) {
      if (/^\/(login|authwall|checkpoint|uas|signup)\b/.test(location.pathname)) {
        banner({ title: 'Sign in to LinkedIn', text: 'Then Huntwell will carry on from here.', tone: 'warn', actions: acts(item) })
        return
      }
      const onSearch = location.pathname.startsWith('/search/')
      if (onSearch) sessionStorage.setItem(tried, '1')
      if (item.linkedin && !searched && !onSearch) {
        // Opening a search is navigation, like the panel's own: nothing is sent.
        sessionStorage.setItem(tried, '1')
        if (item.name && (await autoFind())) return findThem(item)
        const words = [item.name, item.company].filter(Boolean).join(' ')
        if (words) {
          location.assign('https://www.linkedin.com/search/results/people/?keywords=' + encodeURIComponent(words))
          return
        }
      }
      // A search that found no one: say so, and nothing is drafted.
      if (onSearch && (await noResults())) {
        banner({
          title: `LinkedIn found no one for ${item.name || 'this search'}`,
          text: item.pending ? 'No message was written. Try other words in the search box, or skip this person.' : 'Try other words in the search box, or skip this person.',
          tone: 'warn',
          actions: acts(item),
        })
        return
      }
      banner({
        title: `Find ${item.name || 'them'}`,
        text:
          item.linkedin && searched
            ? "The link Huntwell had for them wasn't a profile, so this is a search. Open the right person and Huntwell will offer to fill the message in."
            : "Huntwell didn't have their profile link, so this is a search. Open the right person's profile and Huntwell will offer to fill the message in.",
        actions: acts(item),
      })
      return
    }
    // On a profile. First: is it one? A link can lead to "this page doesn't
    // exist" or a profile that is not available, and nothing is drafted (or
    // filled) for a page like that.
    if (!(await realProfile())) {
      const first = sessionStorage.getItem(tried) !== '1'
      sessionStorage.setItem(tried, '1')
      if (first && item.name && (await autoFind())) return findThem(item)
      const words = [item.name, item.company].filter(Boolean).join(' ')
      banner({
        title: "This profile isn't available",
        text: item.pending ? 'The link Huntwell has does not lead to a person, so no message was written.' : 'The link Huntwell has does not lead to a person.',
        tone: 'warn',
        actions: [
          ...(item.name ? [{ label: 'Find with AI', primary: true, onClick: () => findThem(item) }] : []),
          ...(words ? [{ label: 'Search LinkedIn', onClick: () => location.assign('https://www.linkedin.com/search/results/people/?keywords=' + encodeURIComponent(words)) }] : []),
          ...acts(item),
        ],
      })
      return
    }
    if (item.linkedin && !searched) return go(item)
    // Found by search: make sure it is the right person before filling.
    banner({
      title: `Is this ${item.name || 'the right person'}?`,
      text: [item.title, item.company].filter(Boolean).join(' · ') || 'Check before filling the message in.',
      actions: [{ label: item.pending ? 'Draft & fill' : 'Fill message', primary: true, onClick: () => go(item) }, ...acts(item)],
    })
  }

  // LinkedIn is a single-page app: a new profile is a new URL, not a new page.
  let last = location.href
  setInterval(() => {
    if (location.href !== last) {
      last = location.href
      tick()
    }
  }, 700)
  tick()
})()
