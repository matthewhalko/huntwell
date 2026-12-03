import React, { useEffect, useState } from 'react'
import { api, Run } from '../api'
import { RunsTab } from './PlanDetail'

export default function Runs() {
  const [runs, setRuns] = useState<Run[] | null>(null)
  const [q, setQ] = useState('')
  const load = () => api.get<Run[]>('/api/executions?limit=200').then(setRuns)
  useEffect(() => {
    load()
    const t = setInterval(load, 8000)
    return () => clearInterval(t)
  }, [])
  // By the plan's name, the run's number or its status.
  const words = q.trim().toLowerCase()
  const shown = (runs || []).filter((r) => !words || `${r.source} #${r.execution_id} ${r.status}`.toLowerCase().includes(words))
  return (
    <>
      <div className="page-head">
        <div>
          <h1>History</h1>
        </div>
        <div className="row">
          <input type="text" placeholder="Filter…" value={q} onChange={(e) => setQ(e.target.value)} className="head-filter" />
        </div>
      </div>
      <RunsTab runs={shown} loading={runs === null} none={runs?.length ? 'No runs match' : undefined} />
    </>
  )
}
