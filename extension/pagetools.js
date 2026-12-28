// The three things Huntwell does in a page, shared by the Assistant tab and
// the LinkedIn driver. Each function is injected whole with
// chrome.scripting.executeScript, so it can use nothing from outside itself.
//
// They see inside shadow roots, open or closed (`chrome.dom` is there for
// injected functions): sites draw message windows in them.
//
// None of them sends. `pageClick` refuses anything that reads as Send, Post,
// Pay or the like; `pageType` never presses Enter.

export function pageRead(list = false) {
  // What is read is sorted before it is cut, because where a page is cut
  // decides what can be done on it: a long page used to be read from the top
  // until 24,000 characters were spent, and a message window, which sites
  // draw at the very end of the page, was never seen. So: every box that
  // takes text is kept; buttons from the top and from the end; then text and
  // links, top first, with a little of the end. The server takes 30,000.
  // `list`: a page of search results, read for who is on it (linkedinrun.js).
  // The room goes to its text and links, and a link that wraps a whole result
  // keeps more of its words.
  const FIELDS = list ? 1500 : 5000
  const BUTTONS_TOP = list ? 1000 : 6000
  const BUTTONS_END = list ? 500 : 5000
  const TEXT_TOP = list ? 20000 : 8000
  const TEXT_END = 2500
  const LABEL = list ? 400 : 120
  const MAX_LINES = 8000
  const lines = []
  let n = 0
  const skip = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'SVG', 'TEMPLATE', 'IFRAME', 'CANVAS', 'VIDEO'])
  const flat = (s) => (s || '').replace(/\s+/g, ' ').trim()
  const shadow = (el) => {
    if (el.shadowRoot) return el.shadowRoot
    try {
      return (globalThis.chrome && chrome.dom && chrome.dom.openOrClosedShadowRoot && chrome.dom.openOrClosedShadowRoot(el)) || null
    } catch {
      return null
    }
  }
  // A form control's own <label>, where it has no words of its own.
  const labelled = (el) => {
    try {
      return el.labels && el.labels.length ? el.labels[0].innerText : ''
    } catch {
      return ''
    }
  }
  const label = (el) => flat(el.getAttribute('aria-label') || el.innerText || labelled(el) || el.getAttribute('aria-placeholder') || el.getAttribute('data-placeholder') || el.placeholder || el.title || el.alt || el.name || '').slice(0, LABEL)
  const kindOf = (el) => {
    const tag = el.tagName
    const role = el.getAttribute('role')
    if (tag === 'A' && el.href) return 'link'
    if (tag === 'BUTTON' || role === 'button' || (tag === 'INPUT' && ['button', 'submit'].includes(el.type))) return 'button'
    // A list a page draws itself: what opens it, and the choices in it.
    if (role === 'combobox' && tag !== 'INPUT' && tag !== 'SELECT' && tag !== 'TEXTAREA') return 'button'
    if (role === 'option' || role === 'menuitem' || role === 'menuitemradio' || role === 'radio') return 'option'
    if (tag === 'INPUT') return ['hidden', 'password', 'file'].includes(el.type) ? null : `input ${el.type || 'text'}`
    if (tag === 'TEXTAREA' || role === 'textbox' || el.isContentEditable) return 'textbox'
    if (tag === 'SELECT') return 'select'
    return null
  }
  const push = (t, s) => {
    if (lines.length < MAX_LINES) lines.push({ t, s })
  }
  // Refs from an earlier read are stale: clear them, shadow roots included.
  const clear = (root) => {
    for (const e of root.querySelectorAll('*')) {
      if (e.hasAttribute('data-hw-ref')) e.removeAttribute('data-hw-ref')
      const sr = shadow(e)
      if (sr) clear(sr)
    }
  }
  clear(document)
  const walk = (node) => {
    for (const c of node.childNodes) {
      if (lines.length >= MAX_LINES) return
      if (c.nodeType === 3) {
        const t = flat(c.nodeValue)
        if (t.length > 1) push('text', t.slice(0, 600))
        continue
      }
      if (c.nodeType !== 1 || skip.has(c.tagName.toUpperCase())) continue
      const st = getComputedStyle(c)
      if (st.display === 'none' || st.visibility === 'hidden' || c.getAttribute('aria-hidden') === 'true') continue
      const kind = kindOf(c)
      if (kind) {
        n += 1
        c.setAttribute('data-hw-ref', String(n))
        let line = `[${n}] ${kind} "${label(c).replace(/"/g, "'")}"`
        if (kind === 'link') line += ` -> ${(list && /\/in\//.test(c.pathname) ? c.origin + c.pathname : c.href).slice(0, 160)}`
        if (kind === 'textbox' || kind.startsWith('input')) {
          const has = flat(c.value || (c.isContentEditable ? c.innerText : '')).slice(0, 200)
          if (has) line += ` (holds: ${has})`
        }
        push(kind === 'button' || kind === 'option' ? 'button' : kind === 'link' ? 'text' : 'field', line)
        continue
      }
      if (/^H[1-6]$/.test(c.tagName)) {
        const t = flat(c.innerText)
        if (t) push('text', '# ' + t.slice(0, 200))
        continue
      }
      walk(c)
      const sr = shadow(c)
      if (sr) walk(sr)
    }
  }
  walk(document.body)
  const keep = new Array(lines.length).fill(false)
  const take = (t, budget, fromEnd) => {
    let used = 0
    for (let k = 0; k < lines.length; k++) {
      const i = fromEnd ? lines.length - 1 - k : k
      if (lines[i].t !== t || keep[i]) continue
      if (used + lines[i].s.length + 1 > budget) break
      keep[i] = true
      used += lines[i].s.length + 1
    }
  }
  take('field', FIELDS)
  take('button', BUTTONS_TOP)
  take('button', BUTTONS_END, true)
  take('text', TEXT_TOP)
  take('text', TEXT_END, true)
  const out = [`PAGE ${location.href}`, `TITLE ${document.title}`]
  let gap = false
  lines.forEach((l, i) => {
    if (keep[i]) {
      if (gap) out.push('… (part of the page is left out here)')
      gap = false
      out.push(l.s)
    } else gap = true
  })
  if (gap) out.push('… (the page goes on)')
  return out.join('\n')
}

export function pageClick(ref) {
  const find = (root) => {
    const hit = root.querySelector(`[data-hw-ref="${Number(ref)}"]`)
    if (hit) return hit
    for (const e of root.querySelectorAll('*')) {
      let sr = e.shadowRoot
      if (!sr) {
        try {
          sr = (globalThis.chrome && chrome.dom && chrome.dom.openOrClosedShadowRoot && chrome.dom.openOrClosedShadowRoot(e)) || null
        } catch {}
      }
      const inner = sr && find(sr)
      if (inner) return inner
    }
    return null
  }
  const el = find(document)
  if (!el) return { error: 'no element with that ref now: read the page again' }
  const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.title || '').replace(/\s+/g, ' ').trim().slice(0, 80)
  // The person's to press: anything that sends, publishes, pays, deletes or signs in.
  const theirs = /^(send|post|publish|submit|reply|comment|pay|buy|purchase|place order|order|check ?out|delete|remove|confirm|sign in|log in|sign up|connect|follow|invite|apply|share|tweet|accept|agree|save|done|try premium|upgrade|reactivate|start (my )?free)\b/i
  const form = el.form || el.closest('form')
  const submits = form && (el.type === 'submit' || (el.tagName === 'BUTTON' && !el.getAttribute('type')))
  const search = form && (form.getAttribute('role') === 'search' || form.querySelector('input[type=search], input[name=q]'))
  if (theirs.test(label) || (submits && !search)) return { error: `"${label}" is for the person to press, not you. Tell them it is ready.` }
  el.scrollIntoView({ block: 'center' })
  el.click()
  return { ok: `clicked "${label}"` }
}

export function pageType(ref, text) {
  const find = (root) => {
    const hit = root.querySelector(`[data-hw-ref="${Number(ref)}"]`)
    if (hit) return hit
    for (const e of root.querySelectorAll('*')) {
      let sr = e.shadowRoot
      if (!sr) {
        try {
          sr = (globalThis.chrome && chrome.dom && chrome.dom.openOrClosedShadowRoot && chrome.dom.openOrClosedShadowRoot(e)) || null
        } catch {}
      }
      const inner = sr && find(sr)
      if (inner) return inner
    }
    return null
  }
  const el = find(document)
  if (!el) return { error: 'no element with that ref now: read the page again' }
  const ac = (el.getAttribute('autocomplete') || '').toLowerCase()
  if (el.type === 'password' || ac.startsWith('cc-') || ac === 'one-time-code') return { error: 'that field is the person’s to fill in' }
  el.scrollIntoView({ block: 'center' })
  el.focus()
  if (el.isContentEditable) {
    // A paste first (rich editors keep its line breaks), then typing if the
    // editor ignored it.
    const sel = el.getRootNode().getSelection ? el.getRootNode().getSelection() : getSelection()
    try {
      sel.selectAllChildren(el)
    } catch {}
    const dt = new DataTransfer()
    dt.setData('text/plain', text)
    el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }))
    const want = text.replace(/\s+/g, ' ').trim().slice(0, 30)
    if (!(el.innerText || '').replace(/\s+/g, ' ').includes(want)) {
      const lines = text.split('\n')
      lines.forEach((line, i) => {
        if (line) document.execCommand('insertText', false, line)
        if (i < lines.length - 1) document.execCommand('insertLineBreak')
      })
    }
  } else if ('value' in el) {
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
    const set = Object.getOwnPropertyDescriptor(proto, 'value')?.set
    set ? set.call(el, text) : (el.value = text)
    el.dispatchEvent(new Event('input', { bubbles: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
  } else {
    return { error: 'that element does not take text' }
  }
  // So the site's own script can find what was filled (to watch for the send).
  el.setAttribute('data-hw-filled', '1')
  return { ok: 'typed. Nothing was sent: the person presses Send.' }
}

/// A lit frame round the page while Huntwell's model is working in the tab,
/// so nobody wonders who is clicking. It only draws: it takes no clicks
/// (`pointer-events: none`), holds nothing a page can read, and is lifted the
/// moment the work ends. Safe to ask for again: one frame, however often.
export function pageGlow(on) {
  const ID = 'huntwell-working'
  const old = document.getElementById(ID)
  if (!on) {
    if (old) old.remove()
    return
  }
  if (old) return
  const host = document.createElement('div')
  host.id = ID
  host.setAttribute('aria-hidden', 'true')
  host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483646;pointer-events:none'
  const root = host.attachShadow({ mode: 'closed' })
  root.innerHTML = `<style>
    .f{position:fixed;inset:0;pointer-events:none;border-radius:10px;padding:4px;
      background:linear-gradient(120deg,#36c5f0,#2eb67d 38%,#ecb22e 66%,#e01e5a,#36c5f0);background-size:300% 300%;
      -webkit-mask:linear-gradient(#000 0 0) content-box,linear-gradient(#000 0 0);-webkit-mask-composite:xor;mask-composite:exclude;
      animation:hw-move 4s linear infinite,hw-in .3s ease-out both}
    .g{position:fixed;inset:0;pointer-events:none;box-shadow:inset 0 0 26px 2px rgba(46,182,125,.5);animation:hw-pulse 2s ease-in-out infinite}
    @keyframes hw-move{to{background-position:300% 0}}
    @keyframes hw-pulse{50%{opacity:.35}}
    @keyframes hw-in{from{opacity:0}}
    @media (prefers-reduced-motion:reduce){.f,.g{animation:none}}
  </style><div class="g"></div><div class="f"></div>`
  document.documentElement.appendChild(host)
}
