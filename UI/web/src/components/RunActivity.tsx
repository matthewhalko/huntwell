import React from 'react'
import { LogLine } from '../api'

/**
 * A run's log, read the way a person would ask about it: what did it actually
 * do? The pipeline already prints every step and the agent narrates every tool
 * call — this turns those lines into an audit trail of actions (searched here,
 * opened that, kept six, saved four) instead of a wall of output.
 *
 * Parsing on this side is deliberate: the log is the run's own record, written
 * by a ported module that tracks the CLI, and it stays exactly as it is.
 */
export type ActKind =
  | 'iteration'
  | 'stage'
  | 'search'
  | 'page'
  | 'read'
  | 'check'
  | 'found'
  | 'stored'
  | 'plan'
  | 'info'
  | 'done'
  | 'warn'
  | 'error'

export interface Act {
  seq: number
  kind: ActKind
  text: string
  detail?: string
  at: string
  /// A search: its words. `api` when it went through the search API (no page
  /// in the browser), with what came back once the log says.
  query?: string
  api?: boolean
  results?: { title: string; url: string }[]
  /// A page that was opened.
  url?: string
}

/// A warning from inside the run, in words for the person watching, or null
/// when it is the run talking to itself. The log's own lines are instructions
/// to the model ("page budget spent… Do not open more pages — answer now")
/// and stay as they are there; none of that is news to a reader.
function plainWarning(body: string): string | null {
  if (/page budget spent|search allowance spent|no more tool calls|turns (used|without an answer)/i.test(body)) return null
  if (/search engines are not opened|^refused:|^not retried:|^not run:|not in the format|answered without opening|outgrew the model|still waiting on the model/i.test(body)) return null
  if (/came back empty/i.test(body)) return 'Nothing found on this one'
  if (/timed out|slow or hung/i.test(body)) return 'A page was slow to load — moved on'
  if (/tool error|net::|ERR_|could not (load|open|reach)|navigation/i.test(body)) return 'A page would not open — moved on'
  return 'A step did not work — carried on'
}

/// Friendly names for the pipeline's numbered stages.
const STAGES: Record<string, string> = {
  scrape: 'Searching the web',
  dedupe: 'Checking against what you already have',
  enrich: 'Filling in the details',
  store: 'Saving results',
  research: 'Researching the subject',
  compose: 'Writing the document',
  find: 'Looking for files',
  filter: 'Checking the files',
  fetch: 'Downloading files',
}

/// Old runs printed "prospects"; the product word is artifacts.
function asArtifacts(s: string): string {
  return s.replace(/\bprospects\b/g, 'artifacts').replace(/\bprospect\b/g, 'artifact')
}

const ENGINES: [RegExp, string][] = [
  [/(^|\.)google\./, 'Google'],
  [/bing\.com/, 'Bing'],
  [/duckduckgo\.com/, 'DuckDuckGo'],
  [/search\.brave\.com/, 'Brave Search'],
  [/ecosia\.org/, 'Ecosia'],
  [/startpage\.com/, 'Startpage'],
  [/search\.yahoo\.com/, 'Yahoo'],
  [/mojeek\.com/, 'Mojeek'],
  [/searx\./, 'SearX'],
  [/baidu\.com/, 'Baidu'],
]

/// A navigation is either a search (an engine plus the words typed into it) or
/// a page that was opened. They read very differently, so they are told apart.
function navigation(url: string): { kind: 'search' | 'page'; text: string; detail?: string; query?: string } {
  try {
    const u = new URL(url)
    const engine = ENGINES.find(([re]) => re.test(u.hostname))?.[1]
    if (engine) {
      const q = ['q', 'query', 'p', 'text', 'wd'].map((k) => u.searchParams.get(k)).find(Boolean)
      const page = u.searchParams.get('start') || u.searchParams.get('first') || u.searchParams.get('offset')
      if (q) {
        return {
          kind: 'search',
          query: q,
          text: `Searched ${engine} for “${q}”`,
          detail: page && page !== '0' ? `results page ${Math.floor(Number(page) / 10) + 1}` : undefined,
        }
      }
      return { kind: 'search', text: `Searched ${engine}` }
    }
    const path = u.pathname === '/' ? '' : u.pathname
    return { kind: 'page', text: `Opened ${u.hostname.replace(/^www\./, '')}${path}` }
  } catch {
    return { kind: 'page', text: `Opened ${url}` }
  }
}

/// One log line in, at most one activity out. Lines that only repeat what a
/// neighbouring line already said (tool results, session banners, the run
/// header) return null: the point is a trail somebody can read.
function toAct(l: LogLine): Act | null {
  const raw = l.line.replace(/\s+$/, '')
  const at = l.ts
  const seq = l.seq
  const act = (kind: ActKind, text: string, detail?: string): Act => ({ seq, kind, text, detail, at })
  let m: RegExpMatchArray | null

  if ((m = raw.match(/^═══ iteration (\d+)\/(\d+)/))) return act('iteration', `Round ${m[1]} of ${m[2]}`)
  if ((m = raw.match(/^\[\d\/\d ([a-z ]+)\]\s*(.*)$/))) {
    const name = STAGES[m[1].trim()] || m[1].trim()
    return act('stage', name, m[2] && !/^nothing/.test(m[2]) ? undefined : m[2] || undefined)
  }
  if ((m = raw.match(/^\[iteration (\d+) done\] \+(\d+) new in (.+)$/)))
    return act('done', `Round ${m[1]} finished — ${m[2]} new`, `took ${m[3]}`)
  if ((m = raw.match(/^\[planner\] (.+)$/))) {
    if (/skipped/.test(m[1])) return act('plan', 'Already knows where to look next')
    if (/suggested (\d+)/.test(m[1])) return act('plan', `Chose ${m[1].match(/suggested (\d+)/)![1]} new places to look`)
    if (/asking/.test(m[1])) return act('plan', 'Working out where to look next')
    return act('plan', m[1])
  }
  if ((m = raw.match(/^\[skip\] (.+)$/))) return act('done', m[1].charAt(0).toUpperCase() + m[1].slice(1))
  if ((m = raw.match(/^\[stop\] (.+)$/))) return act('done', asArtifacts(m[1]))
  if ((m = raw.match(/^\[done\] (.+)$/))) return act('done', asArtifacts(m[1]))
  // An iteration that errored. Previously invisible here, which is how a run
  // that searched nothing at all could read as a quiet success.
  if ((m = raw.match(/^\[iter (\d+)\] error: (.+)$/))) return act('error', `Round ${m[1]} failed`, m[2])
  if ((m = raw.match(/^\[warn\] (.+)$/))) {
    const plain = plainWarning(m[1])
    return plain ? act('warn', plain) : null
  }
  if ((m = raw.match(/^\[resume\] (.+)$/))) return act('info', m[1])
  // Pool dispatch, before the run process even starts.
  if (/^queued —/.test(raw)) return act('info', 'Waiting for a worker')
  if ((m = raw.match(/^routed to (\S+) on host (\d+)/))) return act('info', `Assigned to a worker (${m[1]})`)
  if (/^picked up by/.test(raw)) return act('info', 'Worker picked it up')

  // Stage results.
  if ((m = raw.match(/^\s*rounds\s+(\d+) call\(s\), one per site, (\d+) page\(s\) each$/))) return act('info', `Searching ${m[1]} sites one at a time`, `up to ${m[2]} pages each`)
  if ((m = raw.match(/^\s*→ scrape (\S+): (\d+) row\(s\) in (.+)$/))) return act('found', `${m[1]} gave ${m[2]} rows`, `took ${m[3]}`)
  if ((m = raw.match(/^\s*→ target reached — (\d+) site\(s\) not opened this round$/))) return act('info', `Enough found — skipped ${m[1]} more sites`)
  if ((m = raw.match(/^\s*→ (\d+) rows returned in (.+)$/))) return act('found', `Came back with ${m[1]} rows`, `took ${m[2]}`)
  if ((m = raw.match(/^\s*→ (\d+) candidate file\(s\) in (.+)$/))) return act('found', `Found ${m[1]} files`, `took ${m[2]}`)
  if ((m = raw.match(/^\s*→ (\d+) new · (\d+) already stored · (\d+) unmappable · (\d+) below min value · (\d+) no name$/)))
    return act('check', `${m[1]} new · ${m[2]} you already had`, Number(m[3]) + Number(m[4]) + Number(m[5]) > 0 ? `${Number(m[3]) + Number(m[4]) + Number(m[5])} discarded` : undefined)
  if ((m = raw.match(/^\s*→ (\d+) new · (\d+) already stored/))) return act('check', `${m[1]} new · ${m[2]} you already had`)
  if ((m = raw.match(/^\s*→ (\d+) to fetch · (\d+) already stored · (\d+) rejected$/)))
    return act('check', `${m[1]} to download · ${m[2]} you already had`, Number(m[3]) ? `${m[3]} rejected` : undefined)
  if ((m = raw.match(/^\s*→ “(.+)” · (\d+) words · (\d+) source\(s\) in (.+)$/)))
    return act('found', `Wrote “${m[1]}”`, `${m[2]} words from ${m[3]} sources`)
  if ((m = raw.match(/^\s*· not kept \((.+?)\): (.+)$/))) return act('check', `Left out ${m[2].split('|')[0].trim()}`, m[1])
  if ((m = raw.match(/^\s*→ target met — (\d+) more candidate\(s\) saved for the next run$/))) return act('info', `Enough found — ${m[1]} saved for next time`)
  if ((m = raw.match(/^\s*→ (\d+) candidate\(s\) saved from an earlier run/))) return act('info', `Starting with ${m[1]} found last time`)
  if ((m = raw.match(/^\s*→ looking up (\d+) now — (\d+) more saved for the next run$/))) return act('info', `Looking up ${m[1]} — ${m[2]} saved for next time`)
  if (/^\s*→ target reached — no search needed$/.test(raw)) return act('info', 'Enough found — no search needed')
  if ((m = raw.match(/^\s*→ stopped — (\d+) candidate\(s\) saved for the next run$/))) return act('info', `Stopped — ${m[1]} saved for next time`)
  if ((m = raw.match(/^\s*· lookup failed — saved for the next run: (.+)$/))) return act('info', `Couldn't look up ${m[1].split('|')[0].trim()} — saved for next time`)
  if (/^\s*reused from another of this workspace's plans/.test(raw)) return act('stored', 'Already known from another plan — no lookup needed')
  if ((m = raw.match(/^\s*(\S+) cannot receive mail \(/))) return act('check', `${m[1]} can't receive mail`)
  if ((m = raw.match(/^\s*→ (\d+) checked before without a must-have/))) return act('info', `Skipped ${m[1]} checked before`)
  if ((m = raw.match(/^\s*✓ stored \d+\/\d+\s+(.+)$/))) return act('stored', `Saved ${m[1].split('|')[0].trim()}`)
  if (/^\s*✓ report stored/.test(raw)) return act('stored', 'Saved the report')
  if ((m = raw.match(/^\s*✓ (.+) · (.+) · (.+)$/))) return act('stored', `Saved ${m[1]}`, m[2])
  if ((m = raw.match(/^\s*\[(\d+)\/(\d+)\] (.+)$/))) return act('read', `Looking up ${m[3]}`, `${m[1]} of ${m[2]}`)

  // The agent's own narration: "   12.3s  → browser.navigate https://…"
  if ((m = raw.match(/^\s+\S+\s+([→↩▸·⚠✖])\s(.+)$/))) {
    const [marker, body] = [m[1], m[2]]
    if (marker === '⚠' || marker === '✖') {
      // Cursor internals leaked into older runs ("Tool browser_scroll not
      // found in namespace browser"). That is the model inventing a tool,
      // not a broken scrape — hide it rather than show JSON to the reader.
      if (/not found in namespace/i.test(body) || /browser_scroll/.test(body)) return null
      if (marker === '✖') return act('error', body)
      const plain = plainWarning(body)
      return plain ? act('warn', plain) : null
    }
    if (marker !== '→') return null // results, session banners, payload notes
    let t: RegExpMatchArray | null
    // A search through the search API: "web_search hotel general manager…"
    if ((t = body.match(/^(?:\S+\.)?web_search\s+(.+)$/))) return { ...act('search', `Searched the web for “${t[1]}”`), query: t[1], api: true }
    if ((t = body.match(/^browser\.navigate\s+(\S+)/))) {
      const n = navigation(t[1])
      return { ...act(n.kind, n.text, n.detail), query: n.query, url: n.kind === 'page' ? t[1] : undefined }
    }
    if (/^browser\.(snapshot|take_snapshot)/.test(body)) return act('read', 'Read the page')
    if (/^browser\.more/.test(body)) return act('read', 'Read further down the page')
    if (/^browser\.evaluate/.test(body)) return act('read', 'Pulled details off the page')
    if ((t = body.match(/^browser\.click\s+(.+)$/))) return act('read', `Clicked ${t[1]}`)
    if (/^browser\.(type|fill|press)/.test(body)) return act('read', 'Typed into the page')
    if (/^browser\.(tabs|close|resize|wait)/.test(body)) return null
    if ((t = body.match(/^(?:artifacts|prospects)\.known\s+(.+)$/))) return act('check', 'Checked names against what you already have', t[1])
    if (/^(?:artifacts|prospects)\./.test(body)) return act('check', 'Checked where it has already looked')
    return null
  }
  return null
}

function searchResults(json: string): { title: string; url: string }[] {
  try {
    const rows = JSON.parse(json)
    if (!Array.isArray(rows)) return []
    return rows
      .filter((r) => Array.isArray(r) && typeof r[0] === 'string' && typeof r[1] === 'string')
      .map((r) => ({ title: r[0], url: r[1] }))
  } catch {
    return []
  }
}

export function toActivity(lines: LogLine[]): Act[] {
  const out: Act[] = []
  for (const l of lines) {
    // What an API search returned belongs to the search before it.
    const r = l.line.match(/^\s*⌕ results (\[.*\])\s*$/)
    if (r) {
      const last = [...out].reverse().find((a) => a.api)
      if (last && !last.results) last.results = searchResults(r[1])
      continue
    }
    const a = toAct(l)
    if (!a) continue
    // Reading the same page twice in a row is one action to a reader.
    const prev = out[out.length - 1]
    if (prev && prev.kind === a.kind && prev.text === a.text && !a.detail) continue
    out.push(a)
  }
  return out.length > 800 ? out.slice(-800) : out
}

/// What the header strip says: where the run has got to.
export function runProgress(acts: Act[]) {
  let round = ''
  let stage = ''
  let found = 0
  let saved = 0
  let searches = 0
  let pages = 0
  for (const a of acts) {
    if (a.kind === 'iteration') round = a.text
    if (a.kind === 'stage') stage = a.text
    if (a.kind === 'search') searches++
    if (a.kind === 'page') pages++
    if (a.kind === 'stored') saved++
    const m = a.kind === 'found' && a.text.match(/(\d+)/)
    if (m) found += Number(m[1])
  }
  return { round, stage, found, saved, searches, pages }
}

/// How far through a run is, as a share (0..1), for basic mode's progress
/// bar. An estimate, and said as one ("About 40% done"): nothing knows when a
/// search will end. It is read off the same trail as everything else:
///   - which round of how many, and where in the round's stages it is;
///   - inside a stage, the work counted so far (pages opened while searching,
///     "3 of 8" while filling in details);
///   - when the run has a target, how much of it has been found, since
///     reaching the target ends the run whatever round it is in.
/// The caller keeps the highest value seen, so the bar never goes backwards.
export function runEstimate(acts: Act[], found: number, target: number): number {
  let round = 1
  let rounds = 1
  // Where the current stage starts and ends within a round.
  let from = 0
  let to = 0.05
  let pages = 0
  let step = 0
  const SPANS: Record<string, [number, number]> = {
    [STAGES.scrape]: [0.04, 0.45],
    [STAGES.dedupe]: [0.46, 0.5],
    [STAGES.enrich]: [0.5, 0.92],
    [STAGES.store]: [0.93, 0.98],
    [STAGES.research]: [0.04, 0.7],
    [STAGES.compose]: [0.72, 0.96],
    [STAGES.find]: [0.04, 0.45],
    [STAGES.filter]: [0.46, 0.55],
    [STAGES.fetch]: [0.55, 0.96],
  }
  for (const a of acts) {
    let m: RegExpMatchArray | null
    if (a.kind === 'iteration' && (m = a.text.match(/(\d+) of (\d+)/))) {
      round = Number(m[1])
      rounds = Math.max(1, Number(m[2]))
      ;[from, to, pages, step] = [0, 0.04, 0, 0]
    } else if (a.kind === 'stage') {
      ;[from, to] = SPANS[a.text] || [to, Math.min(0.98, to + 0.1)]
      ;[pages, step] = [0, 0]
    } else if (a.kind === 'page' || a.kind === 'search') pages++
    else if (a.kind === 'read' && a.detail && (m = a.detail.match(/^(\d+) of (\d+)$/))) step = Number(m[1]) / Math.max(1, Number(m[2]))
  }
  // Counted work when there is a count; otherwise pages opened, which slow
  // toward the end of the stage and never quite reach it.
  const within = step > 0 ? step : 1 - Math.exp(-pages / 10)
  const byRounds = (round - 1 + from + (to - from) * within) / rounds
  const byTarget = target > 0 ? Math.min(1, found / target) * 0.95 : 0
  return Math.max(0, Math.min(1, Math.max(byRounds, byTarget)))
}

/// What a run is doing this moment, in a few plain words, for basic mode:
/// the latest thing worth saying ("Reading tidewaterinn.com", "Saved Dana
/// Whitlock"), skipping the clicks and checks that mean nothing to a reader.
export function runNow(acts: Act[]): string {
  for (let i = acts.length - 1; i >= 0 && i >= acts.length - 40; i--) {
    const a = acts[i]
    if (a.kind === 'search') return a.text.replace(/^Searched /, 'Searching ')
    // "Opened host/path" → the site alone.
    if (a.kind === 'page') return 'Reading ' + a.text.replace(/^Opened /, '').split('/')[0]
    if (a.kind === 'read' && a.text.startsWith('Looking up ')) return a.text
    if (a.kind === 'stored' || a.kind === 'found') return a.text
    if (a.kind === 'plan') return a.text
    if (a.kind === 'stage' || a.kind === 'iteration') break
  }
  return ''
}

const Ico = ({ children }: { children: React.ReactNode }) => (
  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
    {children}
  </svg>
)

export const ICONS: Record<ActKind, React.ReactNode> = {
  search: (
    <Ico>
      <circle cx="11" cy="11" r="7" />
      <path d="m20 20-3.5-3.5" />
    </Ico>
  ),
  page: (
    <Ico>
      <path d="M6 3h8l4 4v14H6z" />
      <path d="M14 3v4h4" />
    </Ico>
  ),
  read: (
    <Ico>
      <path d="M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6-10-6-10-6z" />
      <circle cx="12" cy="12" r="2.5" />
    </Ico>
  ),
  check: (
    <Ico>
      <path d="M20 6 9 17l-5-5" />
    </Ico>
  ),
  found: (
    <Ico>
      <path d="M4 6h16M4 12h16M4 18h10" />
    </Ico>
  ),
  stored: (
    <Ico>
      <ellipse cx="12" cy="6" rx="8" ry="3" />
      <path d="M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6" />
    </Ico>
  ),
  plan: (
    <Ico>
      <path d="M12 3v4M12 17v4M3 12h4M17 12h4" />
      <circle cx="12" cy="12" r="3.5" />
    </Ico>
  ),
  stage: (
    <Ico>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 7v5l3 2" />
    </Ico>
  ),
  iteration: (
    <Ico>
      <path d="M4 12a8 8 0 0 1 8-8 8 8 0 0 1 7 4" />
      <path d="M20 12a8 8 0 0 1-8 8 8 8 0 0 1-7-4" />
    </Ico>
  ),
  info: (
    <Ico>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 11v5M12 8h.01" />
    </Ico>
  ),
  done: (
    <Ico>
      <path d="M5 21V4h9l1 2h5v9h-6l-1-2H5" />
    </Ico>
  ),
  warn: (
    <Ico>
      <path d="M12 4 2.5 20h19z" />
      <path d="M12 10v4M12 17h.01" />
    </Ico>
  ),
  error: (
    <Ico>
      <circle cx="12" cy="12" r="9" />
      <path d="m15 9-6 6M9 9l6 6" />
    </Ico>
  ),
}

export const clock = (ts: string) => {
  try {
    return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })
  } catch {
    return ''
  }
}

export function RunActivity({ acts, live }: { acts: Act[]; live: boolean }) {
  if (!acts.length) {
    return <p className="muted">{live ? 'Starting up…' : 'Nothing was recorded for this run.'}</p>
  }
  return (
    <div className="feed">
      {acts.map((a) =>
        a.kind === 'iteration' ? (
          <div className="feed-round" key={a.seq}>
            <span>{a.text}</span>
          </div>
        ) : (
          <div className={'feed-row k-' + a.kind} key={a.seq}>
            <span className="feed-ico">{ICONS[a.kind]}</span>
            <span className="feed-txt">
              {a.text}
              {a.detail && <span className="feed-detail">{a.detail}</span>}
            </span>
            <span className="feed-at">{clock(a.at)}</span>
          </div>
        ),
      )}
      {live && (
        <div className="feed-row k-live">
          <span className="feed-ico">
            <span className="feed-dot" />
          </span>
          <span className="feed-txt muted">still working…</span>
        </div>
      )}
    </div>
  )
}
