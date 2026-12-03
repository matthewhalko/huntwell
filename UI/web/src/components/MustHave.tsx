import React, { useState } from 'react'
import { api, ContactField, mustHaveGroups, Plan } from '../api'
import { useToast } from './ui'

const LABELS: Record<ContactField, string> = {
  work_email: 'Work email',
  personal_email: 'Personal email',
  shared_email: 'Shared inbox',
  phone: 'Phone number',
  linkedin: 'LinkedIn profile',
  work_address: 'Business address',
  home_address: 'Home address',
}

/// What a result must have to be kept: a switch per contact detail the plan
/// collects, saved as it is flipped so the run that follows already has it.
/// In both run dialogs and on the plan's Edit tab. Nothing for a plan that
/// collects none (a report, a table of cars).
export function MustHave({ plan, onSaved }: { plan: Plan; onSaved?: (p: Plan) => void }) {
  const toast = useToast()
  const fields = plan.ContactFields || []
  const [on, setOn] = useState<ContactField[]>(plan.RequireContact || [])
  // "Any" unless "all" was chosen: with fewer than two groups ticked nobody
  // has been asked yet, so a second tick starts as any of them.
  const [any, setAny] = useState(!!plan.RequireAny || mustHaveGroups(plan.RequireContact || []) < 2)
  if (!fields.length) return null
  const save = async (next: ContactField[], nextAny: boolean) => {
    const was: [ContactField[], boolean] = [on, any]
    setOn(next)
    setAny(nextAny)
    try {
      onSaved?.(await api.put<Plan>(`/api/plans/${plan.PlanId}/require`, { require: nextAny ? ['any', ...next] : next }))
    } catch (e: any) {
      setOn(was[0])
      setAny(was[1])
      toast(e.message, true)
    }
  }
  const toggle = (f: ContactField) => save(on.includes(f) ? on.filter((x) => x !== f) : [...on, f], any)
  return (
    <fieldset className="must-have">
      <legend>Only keep people with</legend>
      {fields.map((f) => (
        <button key={f} type="button" role="switch" aria-checked={on.includes(f)} className={'sw' + (on.includes(f) ? ' on' : '')} onClick={() => toggle(f)}>
          <span className="sw-track" aria-hidden>
            <span className="sw-knob" />
          </span>
          {LABELS[f]}
        </button>
      ))}
      {mustHaveGroups(on) > 1 && (
        <div className="seg small must-mode">
          <button type="button" className={any ? '' : 'active'} onClick={() => save(on, false)}>
            All of these
          </button>
          <button type="button" className={any ? 'active' : ''} onClick={() => save(on, true)}>
            Any of these
          </button>
        </div>
      )}
    </fieldset>
  )
}
