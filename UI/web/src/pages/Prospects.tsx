import React, { useEffect, useMemo, useState } from 'react'
import { api, can, fmtDate, money, Prospect } from '../api'
import { useAdvanced, useAuth } from '../auth'
import { Badge, Empty, Loading, useConfirm, useToast } from '../components/ui'
import { ResultDialog } from '../components/ResultDialog'
import { TickIcon } from '../components/icons'
import { useDraftOutreach } from './Outreach'
import Grid, { DropOrder } from '../components/Grid'
import type { ColDef } from 'ag-grid-community'
import { AddToCrm } from './Crm'


/// Which people columns give way first on a narrow window (see Grid).
const DROP: DropOrder = { estimated_value: 6, last_seen_utc: 5, source: 4, location: 3, title: 2, company: 1 }

/// `live`: the plan is running, so the table keeps reading while it does and
/// rows show up as they are saved (and once more when the run ends).
export function ProspectTable({ planId, live }: { planId?: number; live?: boolean }) {
  const { me } = useAuth()
  const write = can(me, 'plans')
  const outreach = useDraftOutreach()
  // Outreach and the CRM are advanced mode's (the top bar's toggle).
  const advanced = useAdvanced()
  const [rows, setRows] = useState<Prospect[] | null>(null)
  const [loading, setLoading] = useState(true)
  const [total, setTotal] = useState(0)
  const [q, setQ] = useState('')
  const [minValue, setMinValue] = useState(0)
  const [page, setPage] = useState(0)
  const [open, setOpen] = useState<Prospect | null>(null)
  const toast = useToast()
  const confirm = useConfirm()
  const limit = 50

  const params = () => {
    const p = new URLSearchParams()
    if (planId) p.set('plan_id', String(planId))
    if (q) p.set('search', q)
    if (minValue) p.set('min_value', String(minValue))
    return p
  }
  const load = async () => {
    const p = params()
    p.set('limit', String(limit))
    p.set('offset', String(page * limit))
    const r = await api.get<{ rows: Prospect[]; total: number }>(`/api/prospects?${p}`)
    setRows(r.rows)
    setTotal(r.total)
  }
  useEffect(() => {
    let cancelled = false
    setLoading(true)
    const t = setTimeout(async () => {
      try {
        const p = params()
        p.set('limit', String(limit))
        p.set('offset', String(page * limit))
        const r = await api.get<{ rows: Prospect[]; total: number }>(`/api/prospects?${p}`)
        if (!cancelled) {
          setRows(r.rows)
          setTotal(r.total)
        }
      } finally {
        if (!cancelled) setLoading(false)
      }
    }, 200)
    return () => {
      cancelled = true
      clearTimeout(t)
    }
  }, [planId, q, minValue, page])

  useEffect(() => {
    if (!live) return
    const t = setInterval(() => document.visibilityState === 'visible' && load().catch(() => {}), 4000)
    return () => {
      clearInterval(t)
      load().catch(() => {})
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [live, planId, q, minValue, page])

  const clear = async () => {
    if (
      !(await confirm({
        title: planId ? 'Delete these artifacts?' : 'Delete every artifact?',
        body: planId ? 'Delete every artifact in this plan? This cannot be undone.' : 'Delete EVERY artifact in your account? This cannot be undone.',
        confirm: 'Delete',
      }))
    )
      return
    await api.del(`/api/prospects?${params()}`)
    toast('Deleted')
    load()
  }
  const del = async (id: number) => {
    await api.del(`/api/prospects/${id}`)
    setOpen(null)
    load()
  }

  // Widths are relative (`flex` shares the space), with a floor each
  // (`minWidth`) so nothing is squeezed until it is cut off. When the window
  // is too narrow for every floor, columns give way in `DROP` order,
  // highest first: the value, when it was seen, where they are, their title,
  // then the company. The name and the email (the two that make a person
  // reachable) always stay, and the rest is in the row's dialog.
  const columns = useMemo<ColDef<Prospect>[]>(
    () => [
      { field: 'name', headerName: 'Name', flex: 1.4, minWidth: 150, cellRenderer: (p: { value: string }) => <b>{p.value}</b> },
      { field: 'title', headerName: 'Title', flex: 1.3, minWidth: 140 },
      { field: 'company', headerName: 'Company', flex: 1.4, minWidth: 150 },
      {
        field: 'email',
        headerName: 'Email',
        flex: 2.6,
        // Room for a whole address and its verified tick.
        minWidth: 310,
        tooltipField: 'email',
        cellRenderer: (p: { data: Prospect }) => (
          <span className="cell">
            {p.data.email}{' '}
            {p.data.email_status === 'verified' ? (
              // A tick, not the word: the badge was what pushed long addresses out of the column.
              <span className="email-ok" title="Verified">
                <TickIcon size={13} />
              </span>
            ) : (
              p.data.email_status && <Badge>{p.data.email_status}</Badge>
            )}
          </span>
        ),
      },
      { field: 'location', headerName: 'Location', flex: 1.1, minWidth: 130 },
      ...(planId ? [] : [{ field: 'source' as const, headerName: 'Plan', flex: 1.1, minWidth: 130, cellClass: 'muted' }]),
      {
        field: 'estimated_value',
        headerName: 'Value',
        flex: 0.7,
        minWidth: 90,
        type: 'rightAligned',
        valueFormatter: (p: { value: number | null }) => money(p.value),
        // Sorted as a number, not as the "$1,200" a reader sees.
        comparator: (a: number | null, b: number | null) => (a ?? -1) - (b ?? -1),
      },
      {
        field: 'last_seen_utc',
        headerName: 'Seen',
        flex: 1,
        minWidth: 150,
        cellClass: 'muted',
        valueFormatter: (p: { value: string }) => fmtDate(p.value),
      },
    ],
    [planId],
  )

  return (
    <div className="stack">
      <div className="row between">
        <div className="row">
          <input type="text" placeholder="Search name, company, email…" value={q} onChange={(e) => (setPage(0), setQ(e.target.value))} style={{ width: 260 }} />
          <input type="number" placeholder="Min value" min={0} value={minValue || ''} onChange={(e) => (setPage(0), setMinValue(+e.target.value || 0))} style={{ width: 130 }} />
          {rows === null ? <Loading inline /> : <span className="muted">{total} {total === 1 ? 'result' : 'results'}</span>}
        </div>
        <div className="row">
          {/* Export CSV lives in the plan's "…" menu (PlanDetail). */}
          {write && total > 0 && (
            <button className="btn danger" onClick={clear}>
              Clear
            </button>
          )}
        </div>
      </div>
      {rows === null || (loading && rows.length === 0) ? (
        <Grid loading rows={[]} columns={columns} />
      ) : rows.length === 0 ? (
        <Empty title="No artifacts here yet">Run a search plan and the rows land here, deduped and cleansed.</Empty>
      ) : (
        <Grid
          rows={rows}
          loading={loading}
          getRowId={(p) => String(p.prospect_id)}
          onRowClick={setOpen}
          columns={columns}
          drop={DROP}
          fill
        />
      )}
      {total > limit && (
        <div className="row between">
          <button className="btn sm" disabled={page === 0} onClick={() => setPage(page - 1)}>
            ← Previous
          </button>
          <span className="muted">
            page {page + 1} of {Math.ceil(total / limit)}
          </span>
          <button className="btn sm" disabled={(page + 1) * limit >= total} onClick={() => setPage(page + 1)}>
            Next →
          </button>
        </div>
      )}
      {open && (
        <ResultDialog
          title={open.name || open.company}
          fields={[
            ['Title', open.title],
            ['Company', open.company],
            ['Industry', open.industry],
            ['Email', open.email + (open.email_status ? ` (${open.email_status})` : '')],
            ['Phone', open.phone],
            ['Website', open.website],
            ['LinkedIn', open.linkedin],
            ['Location', open.location],
            ['Notes', open.notes],
            ['Value', money(open.estimated_value)],
            ['Plan', open.source],
            ['Key', open.source_key],
            ['First seen', fmtDate(open.first_seen_utc)],
          ]}
          onClose={() => setOpen(null)}
          onDelete={write ? () => del(open.prospect_id) : undefined}
          actions={
            write &&
            advanced && (
              <span className="row outreach-go">
                {outreach.picker}
                <button className="btn primary sm" onClick={() => outreach.start(open.prospect_id)} disabled={outreach.busy}>
                  {outreach.busy ? 'Writing…' : 'Draft outreach'}
                </button>
                <AddToCrm key={open.prospect_id} prospectId={open.prospect_id} />
              </span>
            )
          }
        />
      )}
    </div>
  )
}

type ResultRow = {
  kind: string
  id: number
  plan_id: number
  plan: string
  label: string
  sublabel: string
  url: string
  last_seen_utc: string
  detail?: Record<string, string | number | boolean | null>
}

function resultDeletePath(row: ResultRow): string | null {
  if (row.kind === 'prospect') return `/api/prospects/${row.id}`
  if (row.kind === 'artifact') return `/api/artifacts/${row.id}`
  if (row.kind === 'report') return `/api/reports/${row.id}`
  if (row.kind === 'file') return `/api/assets/${row.id}`
  return null
}

function resultField(v: string | number | boolean | null): React.ReactNode {
  if (v === null || v === undefined || v === '') return null
  if (typeof v === 'number' && Number.isFinite(v)) {
    return String(v)
  }
  const s = String(v)
  if (/^https?:\/\//.test(s)) {
    return (
      <a href={s} target="_blank" rel="noreferrer">
        {s}
      </a>
    )
  }
  return s
}
