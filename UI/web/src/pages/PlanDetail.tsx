import { StoppedEarly } from '../components/StoppedEarly'
import React, { useEffect, useRef, useState } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom'
import { ago, api, can, FieldSpec, fmtDate, fmtTokens, Plan, Run, scheduleLabel, fmtDuration, DEFAULT_TOKEN_LIMIT } from '../api'
import { useAdvanced, useAuth } from '../auth'
import { Badge, Empty, Loading, Modal, ModalBackdrop, Spinner, StatusBadge, useConfirm, useToast } from '../components/ui'
import { PageSkeleton, useLoadView } from '../components/Skeleton'
import { CheckIcon, ClockIcon, SearchIcon } from '../components/icons'
import { SearchSeeds } from '../components/SearchSeeds'
import { ArtifactTable } from '../components/ArtifactTable'
import { KnowledgeGraph } from '../components/KnowledgeGraph'
import { ReportView } from '../components/ReportView'
import { MustHave } from '../components/MustHave'
import { AssetGrid } from '../components/AssetGrid'
import { PlanSettings } from './PlanSettings'
import { SlackSettings } from '../components/SlackSettings'
import { PlanCrmSettings } from '../components/PlanCrmSettings'
import { PlanOutreachSettings } from '../components/PlanOutreachSettings'
import { ProspectTable } from './Prospects'

// Parse a plan's custom-artifact column schema (tolerant of malformed JSON).
export function parseSchema(json: string): FieldSpec[] {
  try {
    const v = JSON.parse(json || '[]')
    return Array.isArray(v) ? v.filter((f) => f && f.key) : []
  } catch {
    return []
  }
}

/// Results is the page. History, Graph and Trail are tabs in advanced mode
/// only; basic mode has no tab bar at all: Edit and the run history open from
/// the "…" menu (history as a dialog).
type Tab = 'results' | 'history' | 'graph' | 'trail' | 'edit'

/// What this kind of plan finds, for "42 people found".
function noun(kind: Plan['Kind'], n: number): string {
  const one = n === 1
  if (kind === 'report') return one ? 'report' : 'reports'
  if (kind === 'assets') return one ? 'file' : 'files'
  if (kind === 'artifacts') return one ? 'result' : 'results'
  return one ? 'person' : 'people'
}

export default function PlanDetail() {
  const { me } = useAuth()
  const write = can(me, 'plans')
  const { id } = useParams()
  const nav = useNavigate()
  const toast = useToast()
  const confirm = useConfirm()
  const [plan, setPlan] = useState<Plan | null>(null)
  const [runs, setRuns] = useState<Run[]>([])
  const loc = useLocation()
  const locState = (loc.state || {}) as { tab?: Tab | 'overview'; welcome?: boolean; view?: boolean }
  // Arrived from a report plan's row: open the document straight away, once.
  const [viewReport] = useState(!!locState.view)
  // 'overview' is what links from before the page was one screen still say.
  const [tab, setTab] = useState<Tab>(!locState.tab || locState.tab === 'overview' || (locState.tab === 'edit' && !write) ? 'results' : locState.tab)
  // Basic mode's run history: a dialog, so the page stays one screen.
  const [historyOpen, setHistoryOpen] = useState(false)
  // 'first' is the just-created welcome; 'run' is the header button. Same
  // dialog, different copy, so the first visit makes Run now the obvious next
  // step rather than a control they have to notice.
  const [runModal, setRunModal] = useState<'first' | 'run' | null>(null)
  // History, Graph and Trail are advanced mode's tabs; turning it off on one
  // of them goes back to the results rather than leaving a tab with no button.
  const advanced = useAdvanced()
  useEffect(() => {
    if (!write && tab === 'edit') setTab('results')
    if (!advanced && (tab === 'history' || tab === 'graph' || tab === 'trail')) setTab('results')
  }, [write, tab, advanced])

  const load = async () => {
    try {
      const [p, r] = await Promise.all([api.get<Plan>(`/api/plans/${id}`), api.get<Run[]>(`/api/executions?plan_id=${id}&limit=50`)])
      setPlan(p)
      setRuns(r)
    } catch (e: any) {
      toast(e.message, true)
      nav('/app/plans')
    }
  }
  useEffect(() => {
    load()
  }, [id])
  const liveRun = runs.some((r) => r.status === 'running' || r.status === 'queued')
  useEffect(() => {
    const t = setInterval(
      () => api.get<Run[]>(`/api/executions?plan_id=${id}&limit=50`).then(setRuns).catch(() => {}),
      liveRun ? 2000 : 8000,
    )
    return () => clearInterval(t)
  }, [id, liveRun])
  // While a run is going the plan's count moves with it (the first result is
  // what turns "Nothing yet" into the table).
  useEffect(() => {
    if (!liveRun) return
    const t = setInterval(() => api.get<Plan>(`/api/plans/${id}`).then(setPlan).catch(() => {}), 5000)
    return () => clearInterval(t)
  }, [liveRun, id])
  // A run that just ended has changed what the plan holds: read the count again.
  const wasLive = useRef(false)
  useEffect(() => {
    if (wasLive.current && !liveRun) api.get<Plan>(`/api/plans/${id}`).then(setPlan).catch(() => {})
    wasLive.current = liveRun
  }, [liveRun, id])
  // A plan still being written becomes a different page when it lands, so poll
  // the plan itself until it does.
  useEffect(() => {
    if (plan?.Status !== 'drafting') return
    const t = setInterval(() => api.get<Plan>(`/api/plans/${id}`).then(setPlan).catch(() => {}), 2500)
    return () => clearInterval(t)
  }, [plan?.Status, id])
  // A brand-new plan arrives with `welcome` in the history state. Open the
  // summary once it is ready, then drop the flag so a refresh is just the page.
  useEffect(() => {
    if (!locState.welcome || !plan || plan.Status !== 'ready') return
    setRunModal('first')
    nav(loc.pathname, { replace: true, state: {} })
  }, [locState.welcome, plan?.Status, plan?.PlanId, loc.pathname, nav])

  // Drop the flag so a refresh or Back is just the page, not the viewer again.
  useEffect(() => {
    if (locState.view) nav(loc.pathname, { replace: true, state: { tab: 'results' } })
  }, [locState.view, loc.pathname, nav])

  const planView = useLoadView(plan !== null)
  if (!plan || planView !== 'ready') return planView === 'skeleton' ? <PageSkeleton kind="detail" /> : null
  const active = runs.find((r) => r.status === 'running' || r.status === 'queued')

  const save = async (p: Plan) => {
    try {
      const saved = await api.put<Plan>(`/api/plans/${id}`, p)
      setPlan(saved)
      toast('Saved')
      setTab('results')
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  const rebuild = async () => {
    try {
      setPlan(await api.post<Plan>(`/api/plans/${id}/rebuild`, {}))
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  const remove = async () => {
    const ok = await confirm({
      title: 'Delete this plan?',
      body: `Delete “${plan.Source}” and every artifact it found? This cannot be undone.`,
      confirm: 'Delete plan',
    })
    if (!ok) return
    try {
      await api.del(`/api/plans/${id}`)
      toast('Plan deleted')
      nav('/app/plans')
    } catch (e: any) {
      toast(e.message || 'Could not delete that plan', true)
    }
  }

  const count = plan.ResultCount || 0
  // Never run and nothing found: say so, with the one thing to do about it.
  const untouched = plan.Status === 'ready' && count === 0 && !runs.some((r) => r.status === 'succeeded')
  const showHistory = () => (advanced ? setTab('history') : setHistoryOpen(true))
  const tabs: Tab[] = ['results', 'history', 'graph', 'trail', ...(write ? (['edit'] as Tab[]) : [])]

  return (
    <>
      <div className="page-head plan-head">
        <div>
          <h1>{plan.Source}</h1>
          {plan.Status === 'ready' && <PlanSummaryLine plan={plan} runs={runs} count={count} onHistory={showHistory} />}
        </div>
        <div className="row plan-actions">
          {active ? (
            // On the results the running card carries this button.
            tab !== 'results' && (
              <Link to={`/app/executions/${active.execution_id}`} className="btn">
                <StatusBadge status="running" /> Watch it work
              </Link>
            )
          ) : write ? (
            <button className="btn primary" onClick={() => setRunModal('run')} disabled={plan.Status !== 'ready'}>
              ▶ Run now
            </button>
          ) : null}
          <MoreMenu
            items={[
              ...(write ? [{ label: 'Edit', onClick: () => setTab('edit') }] : []),
              ...(runs.length ? [{ label: 'Run history', onClick: showHistory }] : []),
              // Every result the plan holds, as a file. Tables only: a report
              // saves as a PDF from its viewer, files download themselves.
              ...(count > 0 && (plan.Kind === 'artifacts' || plan.Kind === 'prospects' || !plan.Kind)
                ? [
                    {
                      label: 'Export CSV',
                      onClick: () => window.location.assign(`/api/${plan.Kind === 'artifacts' ? 'artifacts' : 'prospects'}.csv?plan_id=${plan.PlanId}`),
                    },
                  ]
                : []),
              ...(write ? [{ label: 'Delete', onClick: remove, danger: true }] : []),
            ]}
          />
        </div>
      </div>

      {advanced ? (
        <div className="tabs">
          {tabs.map((t) => (
            <button key={t} className={tab === t ? 'active' : ''} onClick={() => setTab(t)}>
              {t[0].toUpperCase() + t.slice(1)}
            </button>
          ))}
        </div>
      ) : (
        tab !== 'results' && (
          <button type="button" className="linkish plan-back" onClick={() => setTab('results')}>
            ← Back to results
          </button>
        )
      )}

      {tab === 'results' && plan.Status === 'drafting' && (
        <div className="empty">
          <Spinner />
          <h2 style={{ marginTop: '1rem' }}>Building this search…</h2>
          <p className="muted">Working out where to look and what a good result looks like. This takes up to a minute.</p>
        </div>
      )}
      {tab === 'results' && plan.Status === 'failed' && (
        <div className="card">
          <h3>This search couldn't be built</h3>
          <p className="muted" style={{ margin: '0.4rem 0 0.9rem' }}>
            The description may be too vague, or the agent was unavailable. Edit what you're looking for, or try again.
          </p>
          {write && (
            <button className="btn primary" onClick={rebuild}>
              Try again
            </button>
          )}
        </div>
      )}
      {tab === 'results' && active && <RunningCard run={active} kind={plan.Kind} />}
      {tab === 'results' && !active && runs[0] && (
        <StoppedEarly
          run={runs[0]}
          onLoosen={write ? () => setRunModal('run') : undefined}
          onStarted={() => api.get<Run[]>(`/api/executions?plan_id=${id}&limit=50`).then(setRuns).catch(() => {})}
        />
      )}
      {tab === 'results' && untouched && !active && (
        <Empty title="Nothing yet" icon={<SearchIcon size={38} />}>
          {write && (
            <button className="btn primary lg" onClick={() => setRunModal('run')}>
              ▶ Run now
            </button>
          )}
        </Empty>
      )}
      {tab === 'history' && <RunsTab runs={runs} inPlan />}
      {tab === 'results' &&
        plan.Status === 'ready' &&
        !untouched &&
        (plan.Kind === 'artifacts' ? (
          <ArtifactTable planId={plan.PlanId} live={!!active} />
        ) : plan.Kind === 'report' ? (
          <ReportView planId={plan.PlanId} openViewer={viewReport} />
        ) : plan.Kind === 'assets' ? (
          <AssetGrid planId={plan.PlanId} />
        ) : (
          <ProspectTable planId={plan.PlanId} live={!!active} />
        ))}
      {tab === 'graph' && <KnowledgeGraph planId={plan.PlanId} live={!!active} />}
      {tab === 'trail' && <TrailTab planId={plan.PlanId} />}
      {tab === 'edit' && (
        <PlanSettings
          key={plan.UpdatedAt || 'x'}
          plan={plan}
          onRequire={setPlan}
          onSaved={(saved) => {
            setPlan(saved)
            setTab('results')
          }}
        />
      )}
      {/* Outreach, Slack and CRM are advanced mode's: basic edits the search itself. */}
      {tab === 'edit' && advanced && <PlanOutreachSettings planId={plan.PlanId} canWrite={write} />}
      {tab === 'edit' && advanced && <SlackSettings planId={plan.PlanId} canWrite={write} />}
      {tab === 'edit' && advanced && <PlanCrmSettings planId={plan.PlanId} canWrite={write} />}

      {historyOpen && (
        <Modal title="Run history" onClose={() => setHistoryOpen(false)} className="history-dialog">
          <RunsTab runs={runs} inPlan />
        </Modal>
      )}
      {runModal && <RunModal
          plan={plan}
          first={runModal === 'first'}
          onSaved={setPlan}
          onStarted={() => {
            setTab('results')
            api.get<Run[]>(`/api/executions?plan_id=${id}&limit=50`).then(setRuns).catch(() => {})
          }}
          onClose={() => setRunModal(null)} />}
    </>
  )
}

/// The line under a plan's name: how much it has found, how the last run
/// went, when it next runs itself, and the way into its run history.
function PlanSummaryLine({ plan, runs, count, onHistory }: { plan: Plan; runs: Run[]; count: number; onHistory: () => void }) {
  const active = runs.some((r) => r.status === 'running' || r.status === 'queued')
  const last = runs.find((r) => r.status !== 'running' && r.status !== 'queued')
  const when = last ? ago(last.finished_at || last.started_at) : ''
  const pills: React.ReactNode[] = []
  if (count > 0 || last) pills.push(<Badge key="n" kind={count > 0 ? 'ok' : ''}>{`${count.toLocaleString()} ${noun(plan.Kind, count)} found`}</Badge>)
  if (active)
    pills.push(
      <Badge key="r" kind="info" pulse>
        Running now
      </Badge>,
    )
  else if (last)
    pills.push(
      last.status === 'failed' ? (
        <Badge key="l" kind="bad">{`Last run failed ${when}`}</Badge>
      ) : (
        <Badge key="l">{last.status === 'cancelled' ? `Last run stopped ${when}` : `Last run ${when}`}</Badge>
      ),
    )
  // Why a run kept fewer than it found: the newest run's count.
  const left = (runs[0]?.not_kept || 0)
  if (left > 0) pills.push(<Badge key="m">{`${left.toLocaleString()} missing a must-have`}</Badge>)
  if (plan.ScheduleEnabled)
    pills.push(
      <Badge key="s">
        <ClockIcon size={12} /> {scheduleLabel(plan)}
        {plan.NextRunAt ? `, next ${fmtDate(plan.NextRunAt)}` : ''}
      </Badge>,
    )
  if (!pills.length) return null
  return (
    <div className="plan-summary">
      {pills}
      {runs.length > 0 && (
        <button type="button" className="linkish" onClick={onHistory}>
          View history
        </button>
      )}
    </div>
  )
}

const RUNNING_PHRASES = ['Searching the web…', 'Opening pages…', 'Reading what it found…', 'Checking the details…', 'Collecting results…']

/// A run in flight, on the plan's own page: the brand's rainbow running round
/// the card (the same shimmer the search box wears while a plan is built),
/// rings pulsing out from a magnifier, what it is doing in words, how long it
/// has been going and how much it has found, and the way in to watch.
function RunningCard({ run, kind }: { run: Run; kind: Plan['Kind'] }) {
  const [tick, setTick] = useState(0)
  useEffect(() => {
    const t = setInterval(() => setTick((n) => n + 1), 1000)
    return () => clearInterval(t)
  }, [])
  const queued = run.status === 'queued'
  const phrase = queued ? 'Waiting for a free slot…' : RUNNING_PHRASES[Math.floor(tick / 4) % RUNNING_PHRASES.length]
  const found = run.new_prospects || 0
  return (
    <div className={'run-card' + (queued ? ' queued' : '')} role="status">
      <div className="run-radar" aria-hidden>
        <span />
        <span />
        <span />
        <SearchIcon size={24} />
      </div>
      <div className="run-card-text">
        <div className="run-card-verb" key={phrase}>
          {phrase}
        </div>
        <div className="muted sm">
          {queued ? 'Queued' : `Running for ${fmtDuration(run.started_at)}`}
          {found > 0 && ` · ${found.toLocaleString()} ${noun(kind, found)} found so far`}
          {(run.not_kept || 0) > 0 && ` · ${run.not_kept!.toLocaleString()} missing a must-have`}
        </div>
      </div>
      <Link to={`/app/executions/${run.execution_id}`} className="btn primary">
        Watch it work
      </Link>
    </div>
  )
}

/// The "…" beside Run now: the things done to a plan now and then, kept off
/// the page until asked for (Delete especially).
function MoreMenu({ items }: { items: { label: string; onClick: () => void; danger?: boolean }[] }) {
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!open) return
    const away = (e: MouseEvent) => !box.current?.contains(e.target as Node) && setOpen(false)
    const esc = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false)
    document.addEventListener('mousedown', away)
    window.addEventListener('keydown', esc)
    return () => {
      document.removeEventListener('mousedown', away)
      window.removeEventListener('keydown', esc)
    }
  }, [open])
  if (!items.length) return null
  return (
    <div className="more-menu" ref={box}>
      <button type="button" className="btn more-btn" aria-label="More" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(!open)}>
        ⋯
      </button>
      {open && (
        <div className="more-list" role="menu">
          {items.map((it) => (
            <button
              key={it.label}
              type="button"
              role="menuitem"
              className={it.danger ? 'danger' : ''}
              onClick={() => {
                setOpen(false)
                it.onClick()
              }}
            >
              {it.label}
            </button>
          ))}
        </div>
      )}
    </div>
  )
}

/// The runs table. Across plans (History) each row names its plan;
/// inside one plan the name is already the page title, so that column gives
/// way to when each run finished and how long it took.
export function RunsTab({ runs, loading, inPlan, none }: { runs: Run[]; loading?: boolean; inPlan?: boolean; none?: string }) {
  const nav = useNavigate()
  const runsView = useLoadView(!loading)
  if (runsView !== 'ready') return runsView === 'skeleton' ? <Loading /> : null
  if (!runs.length) return <Empty title={none || 'No runs yet'} />
  const tokens = runs.reduce((a, r) => a + (r.tokens || 0), 0)
  const found = runs.reduce((a, r) => a + (r.new_prospects || 0), 0)
  return (
    <>
      <div className="run-total">
        <span>
          <b>{fmtTokens(tokens)}</b> tokens across {runs.length} run{runs.length === 1 ? '' : 's'}
        </span>
        <span className="muted">
          {found} found{found > 0 ? ` · ${fmtTokens(Math.round(tokens / found))} each` : ' · nothing yet'}
        </span>
      </div>
      <div className="card pad0 table-wrap">
        <table className="runs-table">
          <thead>
            <tr>
              <th>Run</th>
              {!inPlan && <th>Plan</th>}
              <th>Status</th>
              <th>Started</th>
              {inPlan && <th>Finished</th>}
              {inPlan && <th className="num">Duration</th>}
              <th className="num">Found</th>
              <th className="num">Tokens</th>
              <th className="num">Each</th>
            </tr>
          </thead>
          <tbody>
            {runs.map((r) => {
              // A run that spent tokens and came back empty is the thing worth
              // spotting, so it is said in words rather than left as a dash.
              const barren = r.status === 'succeeded' && !r.new_prospects && (r.tokens || 0) > 0
              return (
                // The whole row opens the run. The link stays inside it so
                // middle-click and "open in new tab" still work, and so the
                // row reads as something you can click.
                <tr
                  key={r.execution_id}
                  className={'clickable' + (barren ? ' run-barren' : '')}
                  onClick={() => nav(`/app/executions/${r.execution_id}`)}
                >
                  <td>
                    <Link to={`/app/executions/${r.execution_id}`} onClick={(e) => e.stopPropagation()}>
                      #{r.execution_id}
                    </Link>
                  </td>
                  {!inPlan && <td>{r.source}</td>}
                  <td>
                    <StatusBadge status={r.status} />
                  </td>
                  <td>{fmtDate(r.started_at)}</td>
                  {inPlan && <td>{r.finished_at ? fmtDate(r.finished_at) : <span className="muted">{r.status === 'queued' ? 'waiting' : 'running'}</span>}</td>}
                  {inPlan && (
                    <td className="num">
                      {r.status === 'queued' ? '—' : r.finished_at ? fmtDuration(r.started_at, r.finished_at) : <span className="muted">{fmtDuration(r.started_at)}</span>}
                    </td>
                  )}
                  <td className="num">{r.new_prospects}</td>
                  <td className="num">{r.tokens ? fmtTokens(r.tokens) : '—'}</td>
                  <td className="num">
                    {r.new_prospects > 0 && r.tokens > 0 ? (
                      fmtTokens(Math.round(r.tokens / r.new_prospects))
                    ) : barren ? (
                      <span className="danger">nothing found</span>
                    ) : (
                      '—'
                    )}
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </>
  )
}

function TrailTab({ planId }: { planId: number }) {
  const [t, setT] = useState<any>(null)
  const load = () => api.get(`/api/plans/${planId}/trail`).then(setT)
  useEffect(() => {
    load()
  }, [planId])
  const trailView = useLoadView(!!t)
  if (!t || trailView !== 'ready') return trailView === 'skeleton' ? <Loading /> : null
  return (
    <div className="stack trail">
      <div className="two">
        <div className="card pad0">
          <div className="trail-pane-head">
            Searches <b>{t.queries.length}</b>
          </div>
          <div className="table-wrap trail-scroll">
            <table>
              <thead>
                <tr>
                  <th>Search</th>
                  <th>Engine</th>
                  <th>Uses</th>
                  <th>Deepest</th>
                  <th>Artifacts</th>
                  <th>Last</th>
                </tr>
              </thead>
              <tbody>
                {t.queries.length === 0 && (
                  <tr>
                    <td colSpan={6} className="muted">
                      No searches recorded yet.
                    </td>
                  </tr>
                )}
                {t.queries.map((q: any) => (
                  <tr key={q.query_key}>
                    <td>{q.query}</td>
                    <td className="muted">{q.engine}</td>
                    <td className="num">{q.hits}</td>
                    <td className="num">p{q.max_depth}</td>
                    <td className="num">{q.new_prospects}</td>
                    <td className="muted">{ago(q.last_used_at)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
        <div className="card pad0">
          <div className="trail-pane-head">
            Pages opened <b>{t.pages.length}</b>
          </div>
          <div className="table-wrap trail-scroll">
            <table>
              <thead>
                <tr>
                  <th>Page</th>
                  <th>Visits</th>
                </tr>
              </thead>
              <tbody>
                {t.pages.length === 0 && (
                  <tr>
                    <td colSpan={2} className="muted">
                      No pages recorded yet.
                    </td>
                  </tr>
                )}
                {t.pages.map((p: any) => (
                  <tr key={p.url}>
                    <td>
                      <span className="cell" title={p.url}>
                        {p.url}
                      </span>
                    </td>
                    <td className="num">{p.visits}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </div>
      <SearchSeeds planId={planId} rows={t.frontier || []} onChange={load} />
    </div>
  )
}

function RunModal({ plan, first, onSaved, onStarted, onClose }: { plan: Plan; first?: boolean; onSaved?: (p: Plan) => void; onStarted?: () => void; onClose: () => void }) {
  const nav = useNavigate()
  const advanced = useAdvanced()
  const toast = useToast()
  const [target, setTarget] = useState(plan.TargetProspects)
  // Empty = the default for what is asked for; 0 = no limit, chosen.
  const [maxTokens, setMaxTokens] = useState('')
  const [rate, setRate] = useState<number | null>(null)
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    if (first) return
    api
      .get<{ usd_per_mtoken?: number }>('/api/usage')
      .then((u) => setRate(u.usd_per_mtoken ?? null))
      .catch(() => {})
  }, [first])
  const typed = maxTokens.trim() !== ''
  const usual = DEFAULT_TOKEN_LIMIT
  const limit = typed ? Math.max(0, Math.floor(Number(maxTokens.replace(/[,_\s]/g, '')) || 0)) : usual
  useEffect(() => {
    if (!first) return
    const fn = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', fn)
    return () => window.removeEventListener('keydown', fn)
  }, [first, onClose])
  const start = async () => {
    setBusy(true)
    try {
      const r = await api.post<{ execution_id: number }>('/api/executions', {
        plan_id: plan.PlanId,
        target: target || undefined,
        max_tokens: typed ? limit : undefined,
      })
      // Basic mode stays on the plan, where the running card shows it going;
      // the run's own page is one click away ("Watch it work"), never forced.
      if (advanced) nav(`/app/executions/${r.execution_id}`)
      else {
        onStarted?.()
        onClose()
      }
    } catch (e: any) {
      const msg = e.message || 'Could not start that run'
      toast(msg, true)
      if (/payment method|card/i.test(msg) || /credits remaining|buy credits/i.test(msg)) {
        nav('/app/usage', { state: { needCard: /card|payment method/i.test(msg), needCredits: /credits/i.test(msg) } })
      }
      setBusy(false)
    }
  }
  if (first) {
    return (
      <ModalBackdrop onClick={onClose}>
        <div className="modal plan-ready" onClick={(e) => e.stopPropagation()}>
          <button className="iconbtn plan-ready-close" type="button" onClick={onClose} aria-label="Close">
            ✕
          </button>
          <div className="plan-ready-mark" aria-hidden>
            <CheckIcon size={40} />
          </div>
          <h2>Your search is ready</h2>
          {plan.Source && <p className="muted">{plan.Source}</p>}
          <MustHave plan={plan} onSaved={onSaved} />
          <div className="row" style={{ justifyContent: 'center' }}>
            <button className="btn ghost" type="button" onClick={onClose}>
              Not yet
            </button>
            <button className="btn primary" type="button" disabled={busy} onClick={start}>
              {busy ? 'Starting…' : '▶ Run now'}
            </button>
          </div>
        </div>
      </ModalBackdrop>
    )
  }
  return (
    <Modal title={`Run "${plan.Source}"`} onClose={onClose}>
      <div className="run-limits">
        <div className="field">
          <label htmlFor="run-target">Target results</label>
          <input id="run-target" type="number" min={0} max={500} value={target} onChange={(e) => setTarget(+e.target.value)} />
        </div>
        <div className="field">
          <label htmlFor="run-max-tokens">Max tokens</label>
          <input
            id="run-max-tokens"
            inputMode="numeric"
            placeholder={usual.toLocaleString()}
            value={maxTokens}
            onChange={(e) => setMaxTokens(e.target.value.replace(/[^0-9,_ ]/g, ''))}
          />
        </div>
      </div>
      {limit > 0 && (
        <p className="muted sm run-limit-note">
          {`Stops once it has spent ${limit.toLocaleString()} tokens${rate ? ` (about $${((limit * rate) / 1e6).toFixed(2)})` : ''} and keeps what it found.`}
        </p>
      )}
      <MustHave plan={plan} onSaved={onSaved} />
      <div className="row" style={{ justifyContent: 'flex-end' }}>
        <button className="btn ghost" type="button" onClick={onClose}>
          Cancel
        </button>
        <button className="btn primary" type="button" disabled={busy} onClick={start}>
          {busy ? 'Starting…' : '▶ Run now'}
        </button>
      </div>
    </Modal>
  )
}
