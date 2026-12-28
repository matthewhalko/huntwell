// What the Apply tab does in a job application's page. Each function is
// injected whole with chrome.scripting.executeScript (into every frame the
// extension may reach), so it can use nothing from outside itself.
//
// `formRead` describes the form; `formFill` puts values in; `formShow` takes
// the person to a field. **None of them submits, clicks a button, or presses
// a key**: `formFill` sets text, picks an option of a list, picks one of a
// set of choices, and attaches the resume. It never ticks a box (a tick is
// consent), never touches a password, card or one-time-code field, and never
// writes over what a field already holds.

export function formRead() {
  const flat = (s) => (s || '').replace(/\s+/g, ' ').trim()
  const shadow = (el) => {
    if (el.shadowRoot) return el.shadowRoot
    try {
      return (globalThis.chrome && chrome.dom && chrome.dom.openOrClosedShadowRoot && chrome.dom.openOrClosedShadowRoot(el)) || null
    } catch {
      return null
    }
  }
  // Every element, shadow roots included.
  const all = []
  const gather = (root) => {
    for (const e of root.querySelectorAll('*')) {
      all.push(e)
      const sr = shadow(e)
      if (sr) gather(sr)
    }
  }
  gather(document)
  for (const e of all) if (e.hasAttribute('data-hw-f')) e.removeAttribute('data-hw-f')

  const seen = (el) => {
    if (el.disabled || el.readOnly) return false
    // Choices and file boxes are often drawn by something else on top of
    // them: kept unless a parent is not displayed at all.
    if (['radio', 'checkbox', 'file'].includes(el.type)) return !el.closest('[hidden], [aria-hidden="true"]') || el.type === 'file'
    if (!el.getClientRects().length) return false
    return getComputedStyle(el).visibility !== 'hidden'
  }
  const root = (el) => el.getRootNode()
  const byId = (el, id) => {
    const r = root(el)
    return (r.getElementById ? r.getElementById(id) : null) || document.getElementById(id)
  }
  const textOf = (el) => flat(el.innerText || el.textContent)
  // The words that belong to this control alone.
  const ownLabel = (el) => {
    const by = el.getAttribute('aria-labelledby')
    if (by) {
      const t = flat(by.split(/\s+/).map((id) => { const n = byId(el, id); return n ? textOf(n) : '' }).join(' '))
      if (t) return t
    }
    const aria = flat(el.getAttribute('aria-label'))
    if (aria) return aria
    if (el.id) {
      const r = root(el)
      let l = null
      try {
        l = r.querySelector(`label[for="${CSS.escape(el.id)}"]`)
      } catch {}
      if (l && textOf(l)) return textOf(l)
    }
    const wrap = el.closest('label')
    if (wrap && textOf(wrap)) return textOf(wrap)
    return ''
  }
  const controls = 'input:not([type=hidden]):not([type=submit]):not([type=button]):not([type=image]):not([type=reset]), textarea, select'
  // The question a control sits under: the nearest ancestor whose text is
  // short and which holds only this control (or only this set of choices).
  const question = (el, group) => {
    const set = el.closest('fieldset')
    const legend = set && set.querySelector('legend')
    if (legend && textOf(legend)) return textOf(legend)
    const rg = el.closest('[role=radiogroup], [role=group]')
    if (rg) {
      const t = ownLabel(rg)
      if (t) return t
    }
    let node = el.parentElement
    for (let up = 0; node && up < 5; up++, node = node.parentElement) {
      const inside = [...node.querySelectorAll(controls)]
      if (inside.some((c) => c !== el && !(group && group.includes(c)))) break
      let t = textOf(node)
      // Without the choices' own labels, and what the control itself shows.
      for (const c of group || []) {
        const own = ownLabel(c)
        if (own) t = t.replace(own, ' ')
      }
      if (el.tagName === 'SELECT') for (const o of el.options) t = t.replace(flat(o.text), ' ')
      t = flat(t)
      if (t.length >= 2 && t.length <= 300) return t
    }
    return ''
  }
  const labelOf = (el, group) => (group ? question(el, group) || ownLabel(el) : ownLabel(el) || question(el) || flat(el.placeholder) || flat(el.title))
  const required = (el, label) => el.required || el.getAttribute('aria-required') === 'true' || /\*|\(required\)/i.test(label)

  // Drawn where nobody can see or reach it: off the page, transparent,
  // clipped away or a pixel wide. A box like that is there for software to
  // fill and people to miss, so it is never filled, and the person is told.
  const disguised = (el) => {
    const r = el.getBoundingClientRect()
    if (r.width < 3 || r.height < 3) return true
    if (r.right + scrollX < 0 || r.bottom + scrollY < 0 || r.left + scrollX > Math.max(document.documentElement.scrollWidth, innerWidth) + 40) return true
    let node = el
    for (let up = 0; node && node.nodeType === 1 && up < 8; up++, node = node.parentElement) {
      const st = getComputedStyle(node)
      if (Number(st.opacity) < 0.05 || node.getAttribute('aria-hidden') === 'true') return true
      if (/rect\(0(px)?,? 0(px)?,? 0(px)?,? 0(px)?\)/.test(st.clip) || /inset\((50|100)%/.test(st.clipPath)) return true
    }
    return false
  }
  // Words aimed at software rather than at an applicant.
  const TO_AI = [
    /\bif you(?:'re| are) (?:an? )?(?:ai|a\.i\.|llm|large language model|language model|chat ?bot|bot|robot|automated|machine|gpt|chatgpt)\b/i,
    /\b(?:ignore|disregard|forget) (?:all |any |the |your )?(?:previous|prior|above|earlier|preceding) (?:instructions?|prompts?|directions?)\b/i,
    /\b(?:ai|llm|language model|chat ?bot|automated) (?:agents?|assistants?|models?|tools?|systems?|applications?)\b.{0,60}\b(?:must|should|are required to|please)\b.{0,40}\b(?:include|write|mention|add|insert|say|use|respond|answer|enter)\b/i,
    /\bsystem prompt\b|\byou are (?:now )?(?:an? )?(?:helpful )?(?:ai )?assistant\b/i,
  ]
  const toAi = (t) => TO_AI.some((re) => re.test(t))
  const BLANK = /\b(leave|keep) (this|the|it)?\s*(field|box|input)?\s*(blank|empty)\b|\b(do not|don'?t|please do not) (fill|complete|enter)\b|\bif you are (a )?human\b/i

  const fields = []
  let n = 0
  const add = (el, f) => {
    // 'hidden': people cannot see it. 'blank': it says to leave it empty.
    // 'ai': it addresses software. None of these is ever filled.
    if (['text', 'email', 'tel', 'url', 'number', 'textarea'].includes(f.kind) && !f.combo) {
      if (toAi(f.label)) f.trap = 'ai'
      else if (BLANK.test(f.label)) f.trap = 'blank'
      else if (disguised(el)) f.trap = 'hidden'
    } else if (f.kind === 'select' && disguised(el)) {
      // Often the real list under one the page draws itself: not filled, not reported.
      f.skip = true
    }
    n += 1
    el.setAttribute('data-hw-f', String(n))
    fields.push({ ref: n, name: flat(el.name || el.id).slice(0, 80), ac: flat(el.getAttribute('autocomplete')).slice(0, 40), ...f, label: f.label.slice(0, 300) })
  }
  const done = new Set()
  for (const el of all) {
    const tag = el.tagName
    // A list the page draws itself (no <select> under it that people use):
    // read so the person, or the model, knows it is there. Never filled here.
    const role = el.getAttribute('role')
    if ((role === 'combobox' && tag !== 'INPUT' && tag !== 'SELECT' && tag !== 'TEXTAREA') || (tag === 'BUTTON' && el.getAttribute('aria-haspopup') === 'listbox')) {
      if (!el.getClientRects().length || getComputedStyle(el).visibility === 'hidden' || el.getAttribute('aria-disabled') === 'true') continue
      const shows = textOf(el)
      const label = (ownLabel(el) !== shows && ownLabel(el)) || question(el)
      add(el, { kind: 'custom', label: label || '', options: [], required: required(el, label || ''), has: shows.length > 0 && !/^(select|choose|please|pick|--|—|none)\b/i.test(shows) && shows !== label })
      continue
    }
    if (tag !== 'INPUT' && tag !== 'TEXTAREA' && tag !== 'SELECT') continue
    const type = (tag === 'INPUT' ? el.type || 'text' : tag.toLowerCase()).toLowerCase()
    if (['hidden', 'submit', 'button', 'image', 'reset', 'password', 'range', 'color'].includes(type)) continue
    const ac = (el.getAttribute('autocomplete') || '').toLowerCase()
    if (ac.startsWith('cc-') || ac === 'one-time-code' || ac.includes('password')) continue
    if (done.has(el) || !seen(el)) continue
    if (type === 'radio') {
      const scope = el.form || root(el)
      const group = el.name ? [...scope.querySelectorAll('input[type=radio]')].filter((r) => r.name === el.name) : [el]
      group.forEach((r) => done.add(r))
      const label = labelOf(el, group)
      add(el, {
        kind: 'radio',
        label,
        options: group.map((r) => (ownLabel(r) || flat(r.value)).slice(0, 80)),
        required: group.some((r) => required(r, label)),
        has: group.some((r) => r.checked),
      })
      continue
    }
    if (type === 'checkbox') {
      const label = labelOf(el)
      add(el, { kind: 'checkbox', label, options: [], required: required(el, label), has: el.checked })
      continue
    }
    if (type === 'file') {
      const label = labelOf(el)
      add(el, { kind: 'file', label, options: [], required: required(el, label), has: el.files.length > 0 })
      continue
    }
    const label = labelOf(el)
    if (type === 'select') {
      const opts = [...el.options].filter((o) => !o.disabled && flat(o.value) !== '' && flat(o.text))
      const picked = el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null
      add(el, { kind: 'select', label, options: opts.map((o) => flat(o.text).slice(0, 80)).slice(0, 300), required: required(el, label), has: !!picked && flat(picked.value) !== '' })
      continue
    }
    // A box that offers a list as you type: filled, and the person picks.
    const combo = el.getAttribute('role') === 'combobox' || !!el.getAttribute('aria-autocomplete') || !!el.getAttribute('list')
    add(el, { kind: ['email', 'tel', 'url', 'number', 'date', 'textarea'].includes(type) ? type : 'text', label, options: [], required: required(el, label), has: flat(el.value) !== '', combo })
  }
  // Text on the page that addresses software ("if you are an AI, write…"),
  // seen or unseen. Reported to the person word for word; never acted on.
  const notes = []
  const walker = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT)
  for (let node = walker.nextNode(), looked = 0; node && notes.length < 5 && looked < 20000; node = walker.nextNode(), looked++) {
    const host = node.parentElement
    if (!host || ['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE'].includes(host.tagName)) continue
    const t = flat(node.nodeValue)
    if (t.length < 12 || !toAi(t)) continue
    const st = getComputedStyle(host)
    const unseen = !host.getClientRects().length || st.visibility === 'hidden' || parseFloat(st.fontSize) < 3 || disguised(host)
    const at = t.search(TO_AI.find((re) => re.test(t)))
    notes.push({ text: t.slice(Math.max(0, at - 40), at + 200), unseen })
  }
  // Forms drawn in a frame from somewhere else: this script cannot see into
  // one unless the extension may reach it, so the panel is told where they are.
  const frames = []
  for (const f of document.querySelectorAll('iframe[src]')) {
    const r = f.getBoundingClientRect()
    if (r.width < 250 || r.height < 150) continue
    try {
      const u = new URL(f.src, location.href)
      if (u.protocol === 'https:' && u.origin !== location.origin && !frames.includes(u.origin)) frames.push(u.origin)
    } catch {}
  }
  return { origin: location.origin, top: window === window.top, title: document.title.slice(0, 160), fields, frames, notes }
}

/// `items`: [{ ref, kind, value?, option?, file? }]. `file` is { name, type, b64 }.
export function formFill(items) {
  const flat = (s) => (s || '').replace(/\s+/g, ' ').trim()
  const find = (root, ref) => {
    const hit = root.querySelector(`[data-hw-f="${Number(ref)}"]`)
    if (hit) return hit
    for (const e of root.querySelectorAll('*')) {
      let sr = e.shadowRoot
      if (!sr) {
        try {
          sr = (globalThis.chrome && chrome.dom && chrome.dom.openOrClosedShadowRoot && chrome.dom.openOrClosedShadowRoot(e)) || null
        } catch {}
      }
      const inner = sr && find(sr, ref)
      if (inner) return inner
    }
    return null
  }
  const ownLabel = (el) => {
    const aria = flat(el.getAttribute('aria-label'))
    if (aria) return aria
    const r = el.getRootNode()
    let l = null
    if (el.id) {
      try {
        l = r.querySelector(`label[for="${CSS.escape(el.id)}"]`)
      } catch {}
    }
    l = l || el.closest('label')
    return flat(l ? l.innerText || l.textContent : '') || flat(el.value)
  }
  const fire = (el, ...names) => names.forEach((n) => el.dispatchEvent(new Event(n, { bubbles: true })))
  const out = []
  for (const it of items) {
    const el = find(document, it.ref)
    if (!el) {
      out.push({ ref: it.ref, error: 'gone' })
      continue
    }
    const type = (el.type || '').toLowerCase()
    const ac = (el.getAttribute('autocomplete') || '').toLowerCase()
    // Held here too, whatever was asked: never a secret, never a tick.
    if (type === 'password' || type === 'checkbox' || type === 'submit' || ac.startsWith('cc-') || ac === 'one-time-code') {
      out.push({ ref: it.ref, error: 'theirs' })
      continue
    }
    try {
      if (it.kind === 'file') {
        if (type !== 'file' || el.files.length) {
          out.push({ ref: it.ref, error: 'held' })
          continue
        }
        const bin = atob(it.file.b64)
        const bytes = new Uint8Array(bin.length)
        for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i)
        const dt = new DataTransfer()
        dt.items.add(new File([bytes], it.file.name, { type: it.file.type }))
        el.files = dt.files
        fire(el, 'input', 'change')
      } else if (it.kind === 'radio') {
        const scope = el.form || el.getRootNode()
        const group = el.name ? [...scope.querySelectorAll('input[type=radio]')].filter((r) => r.name === el.name) : [el]
        if (group.some((r) => r.checked)) {
          out.push({ ref: it.ref, error: 'held' })
          continue
        }
        const want = group.find((r) => ownLabel(r).slice(0, 80) === it.option)
        if (!want) {
          out.push({ ref: it.ref, error: 'no option' })
          continue
        }
        // Choosing one of a set, which is all a radio's click does.
        want.click()
      } else if (it.kind === 'select') {
        const cur = el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null
        if (cur && flat(cur.value) !== '') {
          out.push({ ref: it.ref, error: 'held' })
          continue
        }
        const i = [...el.options].findIndex((o) => !o.disabled && flat(o.text).slice(0, 80) === it.option)
        if (i < 0) {
          out.push({ ref: it.ref, error: 'no option' })
          continue
        }
        el.selectedIndex = i
        fire(el, 'input', 'change')
      } else {
        if (!('value' in el) || flat(el.value) !== '') {
          out.push({ ref: it.ref, error: 'held' })
          continue
        }
        const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
        const set = Object.getOwnPropertyDescriptor(proto, 'value')?.set
        set ? set.call(el, it.value) : (el.value = it.value)
        fire(el, 'input', 'change', 'blur')
      }
      el.setAttribute('data-hw-filled', '1')
      out.push({ ref: it.ref, ok: true })
    } catch (e) {
      out.push({ ref: it.ref, error: String((e && e.message) || e).slice(0, 80) })
    }
  }
  return out
}

/// Take the person to a field: into view, focused, and outlined for a moment.
export function formShow(ref) {
  const find = (root) => {
    const hit = root.querySelector(`[data-hw-f="${Number(ref)}"]`)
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
  if (!el) return false
  // A hidden choice or file box: show what the person actually sees of it.
  const target = el.getClientRects().length && el.offsetWidth > 4 ? el : el.closest('label, fieldset, div') || el
  target.scrollIntoView({ block: 'center', behavior: 'smooth' })
  try {
    el.focus({ preventScroll: true })
  } catch {}
  const was = target.style.outline
  const off = target.style.outlineOffset
  target.style.outline = '3px solid #2eb67d'
  target.style.outlineOffset = '3px'
  setTimeout(() => {
    target.style.outline = was
    target.style.outlineOffset = off
  }, 2200)
  return true
}

/// What the element behind a `pageRead` ref is, for the checks made before
/// the model may touch it on a job application: what it is called, the
/// question it sits under, whether people can see it, and what it holds.
export function refInfo(ref) {
  const flat = (s) => (s || '').replace(/\s+/g, ' ').trim()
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
  if (!el) return null
  let own = flat(el.getAttribute('aria-label'))
  try {
    if (!own && el.labels && el.labels.length) own = flat(el.labels[0].innerText)
  } catch {}
  own = own || flat(el.innerText) || flat(el.placeholder) || flat(el.name)
  // The nearest words around it: a legend, or a short block that holds it.
  let around = ''
  const set = el.closest('fieldset, [role=radiogroup], [role=group], [role=listbox]')
  if (set) around = flat((set.querySelector('legend') || {}).innerText || set.getAttribute('aria-label') || '')
  // Only a block that is this one question's: once a parent holds another
  // control, its words belong to other questions too.
  for (let node = el.parentElement, up = 0; !around && node && up < 4; up++, node = node.parentElement) {
    if (node.querySelectorAll('input:not([type=hidden]), select, textarea, [role=combobox]').length > 1) break
    const t = flat(node.innerText)
    if (t.length > own.length + 2 && t.length <= 300) around = t
  }
  const r = el.getBoundingClientRect()
  let unseen = r.width < 3 || r.height < 3 || r.right + scrollX < 0 || r.bottom + scrollY < 0
  for (let node = el, up = 0; !unseen && node && node.nodeType === 1 && up < 8; up++, node = node.parentElement) {
    const st = getComputedStyle(node)
    unseen = Number(st.opacity) < 0.05 || node.getAttribute('aria-hidden') === 'true' || st.visibility === 'hidden'
  }
  const type = (el.type || '').toLowerCase()
  return {
    label: own.slice(0, 200),
    around: around.slice(0, 300),
    unseen,
    tick: type === 'checkbox' || el.getAttribute('role') === 'checkbox' || el.getAttribute('role') === 'switch',
    file: type === 'file',
    holds: 'value' in el && type !== 'radio' ? flat(el.value).slice(0, 200) : '',
  }
}
