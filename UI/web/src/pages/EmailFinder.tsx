import React, { useEffect, useMemo, useState } from 'react'
import type { ColDef } from 'ag-grid-community'
import { ago, api, ApiError, can, EmailGuess, hasModule } from '../api'
import { useAuth } from '../auth'
import Grid from '../components/Grid'
import { useLoadView } from '../components/Skeleton'
import { CopyHover, Empty, Field, Loading, Spinner, useConfirm, useToast } from '../components/ui'

/**
 * Email finder (a module): a person's likeliest address at a company. The
 * server reads the company's site for the addresses it publishes, works out
 * how they are written, and checks candidates with NeverBounce
 * (`cmd/src/emailfinder.rs`). An answer may be constructed, so it always
 * carries how sure it is. One request, up to a minute.
 */

const CONFIDENCE: Record<EmailGuess['confidence'], { label: string; kind: string }> = {
  verified: { label: 'Verified', kind: 'ok' },
  found: { label: 'On their site', kind: 'ok' },
  likely: { label: 'Likely', kind: 'warn' },
  guess: { label: 'Guess', kind: 'warn' },
  none: { label: 'Not found', kind: 'bad' },
}

const REASON: Record<string, string> = {
  catchall: 'Their mail server accepts any address, so none can be confirmed',
  unanswered: 'Their mail server would not confirm it',
  check_failed: 'The check could not be made',
  none_valid: 'No address we tried exists',
  no_mail_server: 'This domain receives no mail',
}

const VERDICT: Record<string, { label: string; kind: string }> = {
  valid: { label: 'Exists', kind: 'ok' },
  invalid: { label: 'Does not exist', kind: 'bad' },
  catchall: { label: 'Accepts any address', kind: 'warn' },
  unknown: { label: 'No answer', kind: 'warn' },
  error: { label: 'Check failed', kind: 'bad' },
  unchecked: { label: 'Not checked', kind: '' },
}

function ConfidenceBadge({ g }: { g: EmailGuess }) {
  const c = CONFIDENCE[g.confidence] || CONFIDENCE.none
  return <span className={'badge ' + c.kind}>{c.label}</span>
}

/** How the answer was reached, as the facts under it. */
function basis(g: EmailGuess): string {
  const d = g.detail || {}
  const parts: string[] = []
  if (g.pattern) parts.push(g.source === 'common' ? `${g.pattern} (a common pattern)` : g.pattern)
  if (d.pages !== undefined) parts.push(d.pages ? `${d.pages} ${d.pages === 1 ? 'page' : 'pages'} read on ${g.website}` : `${g.website} could not be read`)
  const own = (d.addresses || []).filter((a) => !a.shared).length
  if (d.pages) parts.push(`${own} ${own === 1 ? "person's address" : "people's addresses"} published`)
  parts.push(`${g.checks} ${g.checks === 1 ? 'check' : 'checks'}`)
  return parts.join(' · ')
}

function Result({ g }: { g: EmailGuess }) {
  const d = g.detail || {}
  const tried = d.tried || []
  // The answer leads the list; alone, it is already the headline.
  const guesses = (d.guesses || []).filter((x) => x.email !== g.email || (d.guesses || []).length > 1)
  const addresses = d.addresses || []
  return (
    <div className="card ef-result">
      <div className="row between">
        <div className="ef-answer">
          {g.email ? (
            <>
              <span className="ef-email">{g.email}</span>
              <CopyHover text={g.email} what="Email" />
            </>
          ) : (
            <span className="ef-email muted">No address for {g.name}</span>
          )}
        </div>
        <ConfidenceBadge g={g} />
      </div>
      {g.reason && REASON[g.reason] && <div className="ef-reason">{REASON[g.reason]}</div>}
      <div className="muted ef-basis">{basis(g)}</div>
      {guesses.length > 0 && (
        <ol className="ef-list ef-top">
          {guesses.map((x, i) => {
            const v = VERDICT[x.verdict] || { label: x.verdict, kind: '' }
            return (
              <li key={x.email}>
                <span className="ef-rank">{i + 1}</span>
                <span className="ef-addr">{x.email}</span>
                <CopyHover text={x.email} what="Email" />
                <span className="muted ef-pattern">{x.pattern}</span>
                <span className={'badge ' + v.kind}>{v.label}</span>
              </li>
            )
          })}
        </ol>
      )}
      {(tried.length > 0 || addresses.length > 0) && (
        <details className="ef-details">
          <summary>Details</summary>
          {tried.length > 0 && (
            <>
              <h4>Checked</h4>
              <ul className="ef-list">
                {tried.map((t) => {
                  const v = VERDICT[t.verdict] || { label: t.verdict, kind: '' }
                  return (
                    <li key={t.email}>
                      <span className="ef-addr">{t.email}</span>
                      <span className={'badge ' + v.kind}>{v.label}</span>
                    </li>
                  )
                })}
              </ul>
            </>
          )}
          {addresses.length > 0 && (
            <>
              <h4>Published on {g.website}</h4>
              <ul className="ef-list">
                {addresses.map((a) => (
                  <li key={a.email}>
                    <span className="ef-addr">{a.email}</span>
                    <span className="muted">{a.shared ? 'shared inbox' : a.pattern || '—'}</span>
                  </li>
                ))}
              </ul>
            </>
          )}
        </details>
      )}
    </div>
  )
}

export default function EmailFinder() {
  const { me } = useAuth()
  const toast = useToast()
  const confirm = useConfirm()
  const on = hasModule(me, 'email_finder')
  const write = can(me, 'plans')
  const [items, setItems] = useState<EmailGuess[] | null>(null)
  const [ready, setReady] = useState(true)
  const [name, setName] = useState('')
  const [website, setWebsite] = useState('')
  const [busy, setBusy] = useState(false)
  const [shown, setShown] = useState<EmailGuess | null>(null)
  const view = useLoadView(items !== null)

  useEffect(() => {
    if (!on) return
    api
      .get<{ items: EmailGuess[]; ready: boolean }>('/api/email-finder')
      .then((r) => {
        setItems(r.items)
        setReady(r.ready)
      })
      .catch(() => setItems([]))
  }, [on])

  const find = async (e: React.FormEvent) => {
    e.preventDefault()
    if (busy || !name.trim() || !website.trim()) return
    setBusy(true)
    try {
      const r = await api.post<{ item: EmailGuess }>('/api/email-finder', { name, website })
      setShown(r.item)
      setItems((old) => [r.item, ...(old || [])])
      setName('')
    } catch (err) {
      toast(err instanceof ApiError ? err.message : 'That lookup failed. Try again.', true)
    } finally {
      setBusy(false)
    }
  }

  const remove = async (g: EmailGuess) => {
    if (!(await confirm({ title: 'Delete this lookup?', body: `${g.name} at ${g.website}`, confirm: 'Delete', danger: true }))) return
    try {
      await api.del(`/api/email-finder/${g.email_guess_id}`)
      setItems((old) => (old || []).filter((x) => x.email_guess_id !== g.email_guess_id))
      if (shown?.email_guess_id === g.email_guess_id) setShown(null)
    } catch (err) {
      toast(err instanceof ApiError ? err.message : 'Could not delete it.', true)
    }
  }

  const columns = useMemo<ColDef<EmailGuess>[]>(
    () => [
      { field: 'name', headerName: 'Name', flex: 1.1, minWidth: 150, cellRenderer: (p: { value: string }) => <b>{p.value}</b> },
      { field: 'website', headerName: 'Website', flex: 1, minWidth: 140 },
      { field: 'email', headerName: 'Email', flex: 1.5, minWidth: 210, valueFormatter: (p) => p.value || '—' },
      {
        field: 'confidence',
        headerName: 'Confidence',
        width: 150,
        minWidth: 130,
        cellRenderer: (p: { data?: EmailGuess }) => (p.data ? <ConfidenceBadge g={p.data} /> : null),
      },
      { field: 'created_by_name', headerName: 'By', flex: 0.8, minWidth: 110 },
      { field: 'created_at', headerName: 'When', width: 130, minWidth: 110, sort: 'desc', valueFormatter: (p) => ago(p.value) },
      {
        headerName: '',
        width: 84,
        minWidth: 84,
        sortable: false,
        cellRenderer: (p: { data?: EmailGuess }) =>
          p.data && write ? (
            <button
              className="btn sm ghost"
              onClick={(e) => {
                e.stopPropagation()
                remove(p.data!)
              }}
            >
              Delete
            </button>
          ) : null,
      },
    ],
    [write, shown],
  )

  if (!on) {
    return (
      <Empty title="Email finder is not switched on for this workspace" />
    )
  }

  return (
    <div className="ef">
      <div className="page-head">
        <h1>Email finder</h1>
      </div>
      {!ready && <div className="notice">The email finder is not set up on this server yet.</div>}
      <form className="card ef-form" onSubmit={find}>
        <div className="row field-row">
          <Field label="Name">
            <input type="text" value={name} maxLength={120} placeholder="Jane Doe" autoComplete="off" autoFocus onChange={(e) => setName(e.target.value)} disabled={busy} />
          </Field>
          <Field label="Company website">
            <input type="text" value={website} maxLength={255} placeholder="acme.com" autoComplete="off" inputMode="url" onChange={(e) => setWebsite(e.target.value)} disabled={busy} />
          </Field>
          <button className="btn primary" type="submit" disabled={!write || !ready || busy || !name.trim() || !website.trim()}>
            {busy ? (
              <>
                <Spinner /> Reading the site…
              </>
            ) : (
              'Find email'
            )}
          </button>
        </div>
      </form>

      {shown && <Result g={shown} />}

      {items === null || view !== 'ready' ? (
        view === 'skeleton' ? (
          <Loading />
        ) : null
      ) : items.length > 0 ? (
        <Grid rows={items} columns={columns} getRowId={(r) => String(r.email_guess_id)} onRowClick={(r) => setShown(r)} drop={{ created_by_name: 3, created_at: 2, website: 1 }} />
      ) : null}
    </div>
  )
}
