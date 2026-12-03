import React, { useEffect, useRef, useState } from 'react'
import { ModalBackdrop } from './ui'
import { Act, ICONS, clock } from './RunActivity'
import { SearchIcon } from './icons'

/// What the run is doing, beside the picture: the last of its searches, pages
/// and saves, a card each. A run that searches through the search API has no
/// page open while it does, so the picture alone can sit blank with the run
/// hard at work.
const SHOWN = 120

/// Steps that say nothing by themselves (it read the page it just opened, it
/// clicked something): left off the list, shown under the step they belong to.
const minor = (a: Act) =>
  (a.kind === 'read' && !a.text.startsWith('Looking up ')) || (a.kind === 'check' && a.text.startsWith('Checked '))

/// A step as a card: what kind of thing it was, the one thing to read, and a
/// line of context.
function card(a: Act): { label: string; title: string; sub?: string } {
  const after = (prefix: string) => a.text.slice(prefix.length)
  if (a.kind === 'search') {
    const hosts = [...new Set((a.results || []).map((r) => host(r.url)).filter(Boolean))].slice(0, 3)
    return {
      label: 'Web search',
      title: a.query || a.text,
      sub: a.results ? (hosts.length ? hosts.join(' · ') : 'No results') : a.detail,
    }
  }
  if (a.kind === 'page') {
    const h = a.url ? host(a.url) : ''
    let path = ''
    try {
      path = a.url ? decodeURIComponent(new URL(a.url).pathname).replace(/\/$/, '') : ''
    } catch {}
    return { label: 'Page', title: h || after('Opened '), sub: path || undefined }
  }
  if (a.text.startsWith('Looking up ')) return { label: 'Looking up', title: after('Looking up '), sub: a.detail }
  if (a.text.startsWith('Saved ')) return { label: 'Saved', title: after('Saved '), sub: a.detail }
  if (a.text.startsWith('Left out ')) return { label: 'Left out', title: after('Left out '), sub: a.detail }
  const label = a.kind === 'warn' ? 'Note' : a.kind === 'error' ? 'Problem' : a.kind === 'done' ? 'Finished' : a.kind === 'found' ? 'Found' : a.kind === 'plan' ? 'Planning' : 'Update'
  return { label, title: a.text, sub: a.detail }
}

function host(url: string): string {
  try {
    return new URL(url).hostname.replace(/^www\./, '')
  } catch {
    return ''
  }
}

/// A search made through the search API, drawn where the page would be: its
/// words, and the results once they are back. Results are scraped text and are
/// shown as text, never as links.
function SearchScene({ act }: { act: Act }) {
  return (
    <div className="search-scene">
      <div className="search-scene-bar">
        <SearchIcon size={18} />
        <span>{act.query}</span>
      </div>
      <div className="search-scene-list">
        {act.results
          ? act.results.map((r, i) => (
              <div className="search-scene-hit" key={i} style={{ animationDelay: i * 70 + 'ms' }}>
                <span className="search-scene-host">{host(r.url)}</span>
                <span className="search-scene-title">{r.title || host(r.url)}</span>
              </div>
            ))
          : [0, 1, 2, 3, 4].map((i) => (
              <div className="search-scene-hit waiting" key={i}>
                <span className="skel" style={{ width: '28%' }} />
                <span className="skel" style={{ width: 55 + ((i * 13) % 30) + '%' }} />
              </div>
            ))}
        {act.results && act.results.length === 0 && <div className="muted">No results</div>}
      </div>
    </div>
  )
}

/// One step, opened: everything the run recorded about it, and the small
/// steps that followed (read the page, clicked something) before the next.
function StepDetail({ act, then }: { act: Act; then: Act[] }) {
  const c = card(act)
  return (
    <div className="step-detail">
      <div className={'step-detail-head k-' + act.kind}>
        <span className="feed-ico">{ICONS[act.kind]}</span>
        <span className="step-label">{c.label}</span>
        <span className="feed-at">{clock(act.at)}</span>
      </div>
      <h3>{c.title}</h3>
      {act.url && <div className="step-detail-url">{act.url}</div>}
      {!act.url && c.sub && <div className="muted">{c.sub}</div>}
      {then.length > 0 && (
        <div className="step-detail-then">
          {then.map((t) => (
            <div className={'feed-row k-' + t.kind} key={t.seq}>
              <span className="feed-ico">{ICONS[t.kind]}</span>
              <span className="feed-txt">
                {t.text}
                {t.detail && <span className="feed-detail">{t.detail}</span>}
              </span>
              <span className="feed-at">{clock(t.at)}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

/// Watching the browser a run is driving.
///
/// Huntwell's own viewer: frames come from our API, and nothing on screen or
/// in the page says who is running the browser underneath. It is deliberately
/// read-only — watching is what this is for, and a view that could click would
/// be a way to take the browser away from the run, or to reach the sites it is
/// signed in to.
export default function BrowserView({ id, acts, onClose }: { id: string; acts: Act[]; onClose: () => void }) {
  const [src, setSrc] = useState('')
  const [error, setError] = useState('')
  // Kept so a new frame replaces the old one only once it has loaded, which is
  // what stops the view flickering white between polls.
  const objectUrl = useRef('')

  useEffect(() => {
    let live = true
    let timer: number | undefined

    const tick = async () => {
      if (!live) return
      try {
        const res = await fetch(`/api/executions/${id}/browser/frame?t=${Date.now()}`, { credentials: 'include' })
        if (!res.ok) throw new Error(res.status === 503 ? 'The browser is not answering just now.' : 'That run has no browser to watch.')
        const blob = await res.blob()
        if (!live) return
        const next = URL.createObjectURL(blob)
        if (objectUrl.current) URL.revokeObjectURL(objectUrl.current)
        objectUrl.current = next
        setSrc(next)
        setError('')
      } catch (e: any) {
        if (live) setError(e.message || String(e))
      }
      // A run acts every few seconds, so this is as often as there is anything
      // new to see — and each frame is a round trip to the browser.
      if (live) timer = window.setTimeout(tick, 1500)
    }

    tick()
    return () => {
      live = false
      if (timer) window.clearTimeout(timer)
      if (objectUrl.current) URL.revokeObjectURL(objectUrl.current)
      objectUrl.current = ''
    }
  }, [id])

  // Escape closes, the way every other overlay in the app does.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  const steps = acts.filter((a) => a.kind !== 'iteration' && !minor(a)).slice(-SHOWN)
  // A step the reader clicked stays on screen until they go back to live:
  // new steps keep arriving in the list, and nothing moves under them.
  const [picked, setPicked] = useState<number | null>(null)
  const pickedAct = picked === null ? null : acts.find((a) => a.seq === picked) || null
  // The small steps after the picked one, up to the next card.
  const then: Act[] = []
  if (pickedAct) {
    for (const a of acts.slice(acts.indexOf(pickedAct) + 1)) {
      if (!minor(a) || then.length >= 12) break
      then.push(a)
    }
  }
  // Live, the newest thing with something to look at decides the picture: a
  // page in the browser, or a search that never opened one.
  const scene = [...steps].reverse().find((a) => a.kind === 'search' || a.kind === 'page')
  const searching = scene?.api ? scene : null
  // The list follows the run only while live and only from its end: a reader
  // who scrolled back, or picked a step, is left where they are.
  const feed = useRef<HTMLDivElement>(null)
  const last = steps.length ? steps[steps.length - 1].seq : 0
  useEffect(() => {
    const el = feed.current
    if (el && picked === null && el.scrollHeight - el.scrollTop - el.clientHeight < 200) el.scrollTop = el.scrollHeight
  }, [last, picked])
  useEffect(() => {
    if (feed.current) feed.current.scrollTop = feed.current.scrollHeight
  }, [])

  return (
    <ModalBackdrop onClick={onClose}>
      <div className="modal browser-view" onClick={(e) => e.stopPropagation()}>
        <div className="row browser-view-head">
          <div>
            <b>Live browser</b>
            <span className="muted"> — what this run is looking at right now</span>
          </div>
          <div className="row">
            {pickedAct && (
              <button className="btn sm primary" onClick={() => setPicked(null)}>
                Back to live
              </button>
            )}
            <button className="btn sm" onClick={onClose}>
              Close
            </button>
          </div>
        </div>
        <div className="browser-view-body">
          <div className="browser-view-feed" ref={feed}>
            {steps.map((a) => {
              if (a.kind === 'stage') {
                return (
                  <div className="feed-round" key={a.seq}>
                    <span>{a.text}</span>
                  </div>
                )
              }
              const c = card(a)
              return (
                <button type="button" className={'step-card k-' + a.kind + (a.seq === picked ? ' on' : '')} key={a.seq} onClick={() => setPicked(a.seq === picked ? null : a.seq)}>
                  <span className="feed-ico">{ICONS[a.kind]}</span>
                  <span className="step-body">
                    <span className="step-top">
                      <span className="step-label">{c.label}</span>
                      <span className="feed-at">{clock(a.at)}</span>
                    </span>
                    <span className="step-title">{c.title}</span>
                    {c.sub && <span className="step-sub">{c.sub}</span>}
                  </span>
                </button>
              )
            })}
            <div className="step-live">
              <span className="feed-dot" />
              <span className="muted">Working</span>
            </div>
          </div>
          <div className="browser-view-frame">
            {pickedAct ? (
              pickedAct.api ? (
                <SearchScene act={pickedAct} key={pickedAct.seq} />
              ) : (
                <StepDetail act={pickedAct} then={then} key={pickedAct.seq} />
              )
            ) : searching ? (
              <SearchScene act={searching} key={searching.seq} />
            ) : src ? (
              <img src={src} alt="The page this run is reading" />
            ) : (
              <div className="muted browser-view-waiting">{error || 'Connecting to the browser…'}</div>
            )}
            {!pickedAct && !searching && src && error && <div className="browser-view-note">{error}</div>}
          </div>
        </div>
      </div>
    </ModalBackdrop>
  )
}
