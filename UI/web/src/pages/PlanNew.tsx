import React, { useEffect, useRef, useState } from 'react'
import { useLocation, useNavigate } from 'react-router-dom'
import { api, can, EFFORTS, Plan } from '../api'
import { useAuth } from '../auth'
import { MustHaveChips, PlanAskOptions, usePlanAsk } from '../components/PlanAskOptions'
import { BuildingPhrase, useBuildingPhrase, useToast } from '../components/ui'

/**
 * One question, centred on the screen: what are you looking for?
 *
 * Same options as Home's ask box — they share PlanAskOptions — because they
 * are the same act. The plan is created the moment it is asked for and drafts
 * itself in the background, so this page hands over to the plan's own page
 * rather than holding the user on a spinner.
 */
export default function PlanNew() {
  const { me } = useAuth()
  const nav = useNavigate()
  const toast = useToast()
  const loc = useLocation() as { state?: { icp?: string } }
  const [brief, setBrief] = useState(loc.state?.icp || '')
  const ask = usePlanAsk()
  const [busy, setBusy] = useState(false)
  const note = useBuildingPhrase(busy)
  const [status, setStatus] = useState<any>(null)

  useEffect(() => {
    api.get('/api/status').then(setStatus).catch(() => {})
  }, [])
  useEffect(() => {
    if (me && !can(me, 'plans')) nav('/app', { replace: true })
  }, [me, nav])

  /// Creating the plan takes milliseconds; *writing* it takes the agent about
  /// a minute. The box keeps its rainbow border for that whole minute — the
  /// wait belongs to the thing that started it — and only then hands over to
  /// the plan's own page.
  // The build in flight: Stop marks it and deletes its plan (as on Home).
  const flight = useRef<{ stopped: boolean; planId: number | null } | null>(null)
  const drop = (id: number) => api.del(`/api/plans/${id}`).catch(() => {})
  const stop = () => {
    const f = flight.current
    if (!f || f.stopped) return
    f.stopped = true
    if (f.planId) drop(f.planId)
    setBusy(false)
    toast('Stopped')
  }
  const create = async (e?: React.FormEvent) => {
    e?.preventDefault()
    if (!brief.trim() || busy) return
    setBusy(true)
    const f = { stopped: false, planId: null as number | null }
    flight.current = f
    try {
      const plan = await api.post<Plan>('/api/plans', ask.body(brief.trim()))
      f.planId = plan.PlanId
      if (f.stopped) return void drop(plan.PlanId)
      // Wait for the agent to finish writing the search. Three minutes is far
      // past the agent's own timeout; it only fires if the server went away.
      for (let n = 0; n < 90; n++) {
        if (f.stopped) return
        const p = await api.get<Plan>(`/api/plans/${plan.PlanId}`)
        if (f.stopped) return
        if (p.Status === 'failed') throw new Error("That search couldn't be built. Try describing it a different way.")
        if (p.Status !== 'drafting') break
        await new Promise((r) => setTimeout(r, 2000))
      }
      nav(`/app/plans/${plan.PlanId}`, { state: { welcome: true } })
    } catch (e: any) {
      if (!f.stopped) toast(e.message || 'Could not create that plan', true)
    } finally {
      if (!f.stopped) setBusy(false)
    }
  }
  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      create()
    }
  }

  const agentReady = !status || (status.agent && status.cursor_key)

  return (
    <div className="ask-hero">
      <h1>
        What are you <span className="grad-text">looking for</span>?
      </h1>
      <p className="sub">Say it in plain words. Huntwell works out how to find it.</p>

      {!agentReady && <div className="error">The AI agent isn't configured on this server, so plans can't be built.</div>}

      <form className={'ask' + (busy ? ' busy' : '')} onSubmit={create}>
        <textarea
          className="ask-input"
          rows={3}
          autoFocus
          maxLength={600}
          placeholder="Hotel GMs on the Oregon coast. Or: a report on Kapital's funding history."
          value={brief}
          onChange={(e) => setBrief(e.target.value)}
          onKeyDown={onKey}
        />
        <MustHaveChips ask={ask} brief={brief} disabled={busy} />
        <div className="ask-actions">
          <span className="muted sm">{note ? <BuildingPhrase text={note} /> : 'Enter to create · Shift+Enter for a new line'}</span>
          <div className="row" style={{ gap: '0.5rem' }}>
            {busy && (
              <button className="btn" type="button" onClick={stop}>
                ■ Stop
              </button>
            )}
            <button className="btn primary" type="submit" disabled={!brief.trim() || busy || !agentReady}>
              {busy ? note : 'Create search plan'}
            </button>
          </div>
        </div>
        <PlanAskOptions ask={ask} />
      </form>
      <p className="muted sm" style={{ marginTop: '0.7rem' }}>{EFFORTS.find((e) => e.value === ask.effort)?.hint}</p>
    </div>
  )
}
