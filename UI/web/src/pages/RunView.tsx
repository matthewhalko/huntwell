import { stoppedText } from '../components/StoppedEarly'
import React, { useEffect, useRef, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { api, can, fmtTokens, LogLine, Run } from '../api'
import { useAdvanced, useAuth } from '../auth'
import { Badge, StatusBadge, useToast } from '../components/ui'
import { CheckIcon, SearchIcon } from '../components/icons'
import BrowserView from '../components/BrowserView'
import { PatternBackdrop } from '../components/PatternBackdrop'
import { RunActivity, runEstimate, runNow, runProgress, toActivity } from '../components/RunActivity'

/// "Today, 2:14 PM" when it is today, otherwise a short date with the clock.
function when(s?: string | null): string {
  if (!s) return '—'
  const d = new Date(s)
  if (isNaN(d.getTime())) return s
  const time = d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
  const now = new Date()
  if (d.toDateString() === now.toDateString()) return `Today, ${time}`
  const yest = new Date(now)
  yest.setDate(now.getDate() - 1)
  if (d.toDateString() === yest.toDateString()) return `Yesterday, ${time}`
  const opts: Intl.DateTimeFormatOptions = { month: 'short', day: 'numeric' }
  if (d.getFullYear() !== now.getFullYear()) opts.year = 'numeric'
  return `${d.toLocaleDateString(undefined, opts)}, ${time}`
}

/// How long between two moments, in words. A finished run rounds to the minute
/// past a minute and a half; a run still going keeps the seconds so it ticks.
function ranFor(start: string, end: string | null, nowMs: number): string {
  const a = new Date(start).getTime()
  const b = end ? new Date(end).getTime() : nowMs
  if (isNaN(a) || isNaN(b) || b < a) return '—'
  let sec = Math.round((b - a) / 1000)
  if (end && sec >= 90) sec = Math.round(sec / 60) * 60
  if (sec < 5) return 'a few seconds'
  if (sec < 60) return `${sec} seconds`
  const min = Math.floor(sec / 60)
  const rem = sec % 60
  if (min < 60) {
    if (!end && min < 10 && rem) return `${min} min ${rem} sec`
    return min === 1 ? '1 minute' : `${min} minutes`
  }
  const hr = Math.floor(min / 60)
  const minRem = min % 60
  const hours = hr === 1 ? '1 hour' : `${hr} hours`
  if (hr < 48) return minRem ? `${hours} ${minRem} min` : hours
  const days = Math.floor(hr / 24)
  const hrRem = hr % 24
  return hrRem ? `${days} days ${hrRem} hr` : `${days} days`
}

function startedBy(trigger: string): string {
  if (trigger === 'manual') return 'You'
  if (trigger === 'schedule') return 'A schedule'
  if (trigger === 'api') return 'The API'
  if (trigger === 'support') return 'Huntwell support'
  if (trigger === 'extension') return 'Huntwell for Chrome'
  if (trigger === 'browser') return 'Huntwell for Chrome, on LinkedIn'
  return trigger || '—'
}

export default function RunView() {
  const { me } = useAuth()
  const write = can(me, 'plans')
  const { id } = useParams()
  const nav = useNavigate()
  const toast = useToast()
  // Basic mode gets the short version of this page: what it is doing, how far
  // it has got, and the two things to do about it. The full record (facts,
  // tokens, every step) is advanced mode's, or one click on "Show details".
  const advanced = useAdvanced()
  const [details, setDetails] = useState(false)
  const full = advanced || details
  const [run, setRun] = useState<Run | null>(null)
  const [lines, setLines] = useState<LogLine[]>([])
  const [away, setAway] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  const pinned = useRef(true)
  const lastSeq = useRef(0)
  // The furthest the progress estimate has got, so the bar never goes back.
  const furthest = useRef(0)

  const atBottom = (el: HTMLDivElement) => el.scrollHeight - el.scrollTop - el.clientHeight < 48

  const jumpLatest = () => {
    pinned.current = true
    setAway(false)
    if (box.current) box.current.scrollTop = box.current.scrollHeight
  }

  const loadRun = () => api.get<Run>(`/api/executions/${id}`).then(setRun).catch(() => {})

  useEffect(() => {
    lastSeq.current = 0
    furthest.current = 0
    pinned.current = true
    setAway(false)
    setLines([])
    loadRun()
    const es = new EventSource(`/api/executions/${id}/log`)
    es.addEventListener('line', (e) => {
      const l: LogLine = JSON.parse((e as MessageEvent).data)
      if (l.seq <= lastSeq.current) return
      lastSeq.current = l.seq
      setLines((prev) => (prev.length > 5000 ? [...prev.slice(-4000), l] : [...prev, l]))
    })
    // Tokens are booked after each model call; this event is that booking,
    // so the cost ticks while the run is still going.
    es.addEventListener('meter', (e) => {
      try {
        const next: Run = JSON.parse((e as MessageEvent).data)
        if (next?.execution_id) setRun(next)
      } catch {
        /* a truncated frame is ignored; the next tick or poll fills in */
      }
    })
    es.addEventListener('done', () => {
      es.close()
      loadRun()
    })
    es.onerror = () => {
      /* EventSource reconnects on its own; a finished run closes above */
    }
    const t = setInterval(loadRun, 5000)
    return () => {
      es.close()
      clearInterval(t)
    }
  }, [id])

  useEffect(() => {
    if (pinned.current && box.current) box.current.scrollTop = box.current.scrollHeight
  }, [lines])

  // Opened in a new tab, never framed: the URL is a live remote control of a
  // browser holding this workspace's signed-in sessions, and it is fetched
  // fresh each time rather than held anywhere.
  // Huntwell's own viewer, not a link out to whoever is running the browser.
  // Read-only on purpose: watching is what was asked for, and a view that
  // could drive would be a way to take the browser away from the run — or to
  // reach the sites it is signed in to.
  const [watching, setWatching] = useState(false)
  const watch = async () => {
    try {
      await api.get<{ frames: string }>(`/api/executions/${id}/browser`)
      setWatching(true)
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  const cancel = async () => {
    try {
      await api.post(`/api/executions/${id}/cancel`)
      toast('Run stopped')
      nav(run?.plan_id ? `/app/plans/${run.plan_id}` : '/app/plans')
    } catch (e: any) {
      toast(e.message, true)
    }
  }

  const live = !!run && (run.status === 'running' || run.status === 'queued')
  // A running execution's "running for" should move without waiting on the
  // five-second poll that refreshes the rest of the record.
  const [nowMs, setNowMs] = useState(() => Date.now())
  useEffect(() => {
    if (!live) return
    const t = setInterval(() => setNowMs(Date.now()), 1000)
    return () => clearInterval(t)
  }, [live])
  const acts = toActivity(lines)
  const prog = runProgress(acts)
  if (!full) {
    const found = run?.new_prospects || 0
    const failed = run?.status === 'failed'
    const stopped = run?.status === 'cancelled'
    const headline = !run
      ? ''
      : run.status === 'queued'
        ? 'Waiting to start…'
        : live
          ? (prog.stage || 'Searching the web') + '…'
          : failed
            ? "This run didn't finish"
            : stopped
              ? 'Stopped'
              : found > 0
                ? `Done. ${found.toLocaleString()} found`
                : 'Done. Nothing new this time'
    // An estimate of how far through it is (see `runEstimate`), held at its
    // highest so far and short of full until the run has actually ended.
    const target = Number((run?.args_json as { target?: number } | null)?.target) || 0
    if (run && live && run.status !== 'queued') furthest.current = Math.max(furthest.current, Math.min(0.97, runEstimate(acts, found, target)))
    const pct = !run || run.status === 'queued' ? 0 : live ? Math.max(3, Math.round(furthest.current * 100)) : 100
    const doing = live && run?.status !== 'queued' ? runNow(acts) : ''
    return (
      <div className="run-simple">
        {/* The home page's moving dot grid, filling the pane behind the card. */}
        <PatternBackdrop tone="page" />
        {watching && <BrowserView id={id!} acts={acts} onClose={() => setWatching(false)} />}
        {run && (
          <Link to={`/app/plans/${run.plan_id}`} state={{ tab: 'results' }} className="run-simple-back">
            ← Back
          </Link>
        )}
        {run && (
          <div className={'run-hero' + (live ? ' live' : '')} role="status">
            {live ? (
              <div className="run-radar big" aria-hidden>
                <span />
                <span />
                <span />
                <SearchIcon size={30} />
              </div>
            ) : (
              <div className={'run-hero-mark' + (failed ? ' bad' : stopped ? ' off' : '')} aria-hidden>
                {failed ? '!' : <CheckIcon size={40} />}
              </div>
            )}
            <h1 key={headline}>{headline}</h1>
            {/* Which search this is, as a pill under what it is doing. */}
            <div className="run-hero-plan" title={run.source}>
              {run.source}
            </div>
            {/* What it is doing this moment; the space is kept so the card does not jump. */}
            {live && (
              <p className="run-now" key={doing}>
                {doing || '\u00a0'}
              </p>
            )}
            {live && run.status !== 'queued' && (
              <div className="run-meter">
                <div className="run-meter-track" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}>
                  <div className="run-meter-fill" style={{ width: pct + '%' }} />
                </div>
                <div className="run-meter-text">About {pct}% done</div>
              </div>
            )}
            {!live && stoppedText(run) && <p className="run-now">{stoppedText(run)}</p>}
            <div className="run-hero-pills">
              {/* Finished, the headline already says how many. */}
              {live && <Badge kind={found > 0 ? 'ok' : ''}>{`${found.toLocaleString()} found so far`}</Badge>}
              {(run.not_kept || 0) > 0 && <Badge>{`${run.not_kept!.toLocaleString()} missing a must-have`}</Badge>}
              {prog.pages > 0 && <Badge>{`${prog.pages.toLocaleString()} page${prog.pages === 1 ? '' : 's'} read`}</Badge>}
              {run.status !== 'queued' && <Badge>{`${live ? 'running for' : 'took'} ${ranFor(run.started_at, live ? null : run.finished_at, nowMs)}`}</Badge>}
            </div>
            <div className="row run-hero-actions">
              {live && run.watchable && (
                <button className="btn" onClick={watch}>
                  ▷ Watch the browser
                </button>
              )}
              {live && write && (
                <button className="btn danger" onClick={cancel}>
                  ■ Stop
                </button>
              )}
              {!live && (
                <Link to={`/app/plans/${run.plan_id}`} state={{ tab: 'results' }} className="btn primary lg">
                  {found > 0 ? 'See results' : 'Back to the plan'}
                </Link>
              )}
            </div>
            <button type="button" className="linkish run-simple-more" onClick={() => setDetails(true)}>
              Show details
            </button>
          </div>
        )}
      </div>
    )
  }
  return (
    <>
      {watching && <BrowserView id={id!} acts={acts} onClose={() => setWatching(false)} />}
      {!advanced && (
        <button type="button" className="linkish plan-back" onClick={() => setDetails(false)}>
          ← Hide details
        </button>
      )}
      <div className="page-head run-head">
        <div className="run-head-top">
          <h1>
            Run #{id} {run && <StatusBadge status={run.status} />}
          </h1>
          <div className="row">
            {live && run?.watchable && (
              <button className="btn" onClick={watch}>
                ▷ Watch the browser
              </button>
            )}
            {live && write && (
              <button className="btn danger" onClick={cancel}>
                ■ Stop run
              </button>
            )}
            {run && !live && run.new_prospects > 0 && (
              <Link to={`/app/plans/${run.plan_id}`} state={{ tab: 'results' }} className="btn primary">
                See artifacts
              </Link>
            )}
          </div>
        </div>
        {run && (
          <dl className="run-facts">
            <div>
              <dt>Plan</dt>
              <dd>
                <Link to={`/app/plans/${run.plan_id}`}>{run.source}</Link>
              </dd>
            </div>
            <div>
              <dt>Started</dt>
              <dd>{when(run.started_at)}</dd>
            </div>
            <div>
              <dt>Finished</dt>
              <dd>{run.finished_at ? when(run.finished_at) : run.status === 'queued' ? 'Not yet' : live ? 'Still going' : '—'}</dd>
            </div>
            <div>
              <dt>{run.status === 'queued' ? 'Waiting' : live ? 'Running for' : 'Ran for'}</dt>
              <dd>{ranFor(run.started_at, live ? null : run.finished_at, nowMs)}</dd>
            </div>
            <div>
              <dt>Started by</dt>
              <dd>{startedBy(run.trigger)}</dd>
            </div>
          </dl>
        )}
      </div>
      {run && (live || run.tokens > 0 || run.new_prospects > 0) && (
        <div className="run-cost">
          <span className="rc-amount">{fmtTokens(run.tokens)}</span>
          <span className="muted">tokens</span>
          <span className="rc-sep" />
          <span>
            <b>{run.new_prospects}</b> found
          </span>
          {(run.not_kept || 0) > 0 && <span className="muted">{run.not_kept} missing a must-have</span>}
          {(run.web_searches || 0) > 0 && <span className="muted">{run.web_searches} API searches</span>}
          {run.new_prospects > 0 && run.tokens > 0 ? (
            <span className="muted">{fmtTokens(Math.round(run.tokens / run.new_prospects))} each</span>
          ) : (
            run.status !== 'running' &&
            run.status !== 'queued' && <span className="danger">nothing found for it</span>
          )}
        </div>
      )}

      {(prog.round || prog.stage) && (
        <div className="run-strip">
          {prog.round && <span className="rs-round">{prog.round}</span>}
          {prog.stage && <span className="rs-stage">{prog.stage}</span>}
          <span className="rs-counts">
            {prog.searches} search{prog.searches === 1 ? '' : 'es'} · {prog.pages} page{prog.pages === 1 ? '' : 's'} opened ·{' '}
            {prog.saved} saved
          </span>
        </div>
      )}

      <div className="feed-wrap">
        <div
          className="feed-box"
          ref={box}
          onScroll={() => {
            const el = box.current
            if (!el) return
            const bottom = atBottom(el)
            pinned.current = bottom
            setAway(!bottom)
          }}
        >
          <RunActivity acts={acts} live={live} />
        </div>
        {away && (
          <button type="button" className="btn sm feed-jump" onClick={jumpLatest}>
            Jump to latest
          </button>
        )}
      </div>
    </>
  )
}
