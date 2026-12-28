import React, { useState } from 'react'
import { api, Run } from '../api'
import { useToast } from './ui'

/// Why a run ended before its work was done, in the run's own words
/// (`execution.stopped_reason` / `stopped_note`), or null when it did not.
export function stoppedText(run: Run): string | null {
  if (run.stopped_reason === 'low_yield') return `Stopped early: ${run.stopped_note || 'almost nobody looked up was kept.'}`
  if (run.stopped_reason === 'linkedin') return `Stopped early: ${run.stopped_note || 'LinkedIn could not be read.'}`
  if (run.stopped_reason === 'token_limit') return 'Stopped at its token limit.'
  return null
}

/// On the plan, over its results: the last run stopped early, and the two
/// ways on — ask for less, or have the rest looked up all the same.
export function StoppedEarly({ run, onLoosen, onStarted }: { run: Run; onLoosen?: () => void; onStarted?: () => void }) {
  const toast = useToast()
  const [busy, setBusy] = useState(false)
  const text = stoppedText(run)
  if (!text) return null
  const keepGoing = async () => {
    setBusy(true)
    try {
      await api.post('/api/executions', { plan_id: run.plan_id, target: run.args_json?.target || undefined, keep_going: true })
      onStarted?.()
    } catch (e: any) {
      toast(e.message || 'Could not start that run', true)
      setBusy(false)
    }
  }
  return (
    <div className="notice stopped-early" role="status">
      <span>{text}</span>
      {run.stopped_reason === 'low_yield' && onLoosen && (
        <span className="stopped-early-actions">
          <button className="btn sm" type="button" onClick={onLoosen}>
            Change must-haves
          </button>
          <button className="btn sm" type="button" disabled={busy} onClick={keepGoing}>
            Continue anyway
          </button>
        </span>
      )}
    </div>
  )
}
