import React, { useEffect, useState } from 'react'
import { ago, api, Member, Team as TeamT } from '../api'
import { useAuth } from '../auth'
import { Field, Modal, useToast } from './ui'
import { Picker } from './Picker'
import { SkeletonFields, SkeletonRows, useLoadView } from './Skeleton'

const ROLES = [{ value: 'member', label: 'No — member' }, { value: 'admin', label: 'Yes — admin' }]

/**
 * Who you work with — a section of Settings, since it is about the account
 * rather than about the searching.
 *
 * A workspace is simply the account that owns the data; a team is other people
 * given access to it. That is why everything on this page is about people
 * rather than about the plans — the plans are already shared the moment
 * somebody joins.
 */
/// Initials for the avatar tile: two letters from a name, one from an email.
function initials(name: string, email: string): string {
  const n = name.trim()
  if (n) {
    const parts = n.split(/\s+/)
    return ((parts[0][0] || '') + (parts.length > 1 ? parts[parts.length - 1][0] : '')).toUpperCase()
  }
  return (email.trim()[0] || '?').toUpperCase()
}

/// Which of the four brand colours a person gets. Stable per account, so a
/// teammate is the same colour every time you look at the list.
function tint(seed: number): string {
  return ['var(--brand-sky)', 'var(--brand-green)', 'var(--brand-yellow)', 'var(--brand-pink)'][Math.abs(seed) % 4]
}

/// A short read of a guest's caps, so an admin can scan the list without opening each one.
function capHint(m: Member): string | null {
  if (m.owner) return null
  const p = m.permissions || []
  if (p.includes('readonly') || p.length === 0) return 'read-only'
  const bits = (['plans', 'credits', 'keys'] as const).filter((k) => p.includes(k))
  if (bits.length === 3) return null
  if (bits.length === 0) return 'read-only'
  return bits.join(' · ')
}

export function TeamSection() {
  const { me } = useAuth()
  const toast = useToast()
  const [team, setTeam] = useState<TeamT | null>(null)
  const [email, setEmail] = useState('')
  const [role, setRole] = useState('member')
  const [busy, setBusy] = useState(false)
  const [emailed, setEmailed] = useState(false)
  const [link, setLink] = useState('')
  const [sentTo, setSentTo] = useState('')
  // The workspace's own name, like a Slack workspace: what everyone in it sees
  // in the switcher and what its invitations are sent in the name of.
  const [wsName, setWsName] = useState('')
  const [renaming, setRenaming] = useState(false)
  const [editing, setEditing] = useState<Member | null>(null)
  const [draft, setDraft] = useState({ role: 'member', readonly: false, plans: true, credits: false, keys: true })
  const [saving, setSaving] = useState(false)

  const load = () =>
    api
      .get<TeamT>('/api/team')
      .then((t) => {
        setTeam(t)
        setWsName(t.workspace)
      })
      .catch(() => {})

  const rename = async () => {
    setRenaming(true)
    try {
      const r = await api.put<{ workspace: string }>('/api/team', { name: wsName.trim() })
      setWsName(r.workspace)
      toast('Workspace renamed')
      load()
    } catch (e: any) {
      toast(e.message || 'Could not rename the workspace', true)
    } finally {
      setRenaming(false)
    }
  }
  useEffect(() => {
    load()
  }, [me?.workspace_id])

  const inviteLink = (token: string) => `${window.location.origin}/join/${token}`

  const invite = async (e?: React.FormEvent) => {
    e?.preventDefault()
    if (!email.trim() || busy) return
    setBusy(true)
    try {
      const r = await api.post<{ invite: { token: string }; emailed: boolean }>('/api/team/invite', { email: email.trim(), role })
      setLink(inviteLink(r.invite.token))
      setSentTo(email.trim())
      setEmailed(!!r.emailed)
      toast(r.emailed ? `Invite sent to ${email.trim()}` : `Invite ready for ${email.trim()}. Copy the link to send it`)
      setEmail('')
      load()
    } catch (e: any) {
      toast(e.message || 'Could not send that invitation', true)
    } finally {
      setBusy(false)
    }
  }

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text)
      toast('Invite link copied')
    } catch {
      toast('Copy failed. Try again', true)
    }
  }

  const revoke = async (id: number) => {
    await api.del(`/api/team/invites/${id}`)
    load()
  }
  const remove = async (id: number, who: string) => {
    if (!confirm(`Remove ${who} from this workspace? They keep their own account and their own plans.`)) return
    await api.del(`/api/team/members/${id}`)
    load()
  }

  const openPerms = (m: Member) => {
    const p = m.permissions || []
    const readonly = p.includes('readonly')
    setDraft({
      role: m.role === 'admin' ? 'admin' : 'member',
      readonly,
      plans: !readonly && p.includes('plans'),
      credits: !readonly && p.includes('credits'),
      keys: !readonly && p.includes('keys'),
    })
    setEditing(m)
  }

  const togglePerm = (key: 'readonly' | 'plans' | 'credits' | 'keys') => {
    if (key === 'readonly') {
      setDraft((d) =>
        d.readonly
          ? { ...d, readonly: false, plans: true, credits: d.role === 'admin', keys: true }
          : { ...d, readonly: true, plans: false, credits: false, keys: false },
      )
      return
    }
    setDraft((d) => ({ ...d, readonly: false, [key]: !d[key] }))
  }

  const savePerms = async () => {
    if (!editing || saving) return
    setSaving(true)
    try {
      const permissions = draft.readonly ? ['readonly'] : (['plans', 'credits', 'keys'] as const).filter((k) => draft[k])
      await api.put(`/api/team/members/${editing.account_id}/permissions`, { permissions, role: draft.role })
      toast('Permissions saved')
      setEditing(null)
      load()
    } catch (e: any) {
      toast(e.message || 'Could not save permissions', true)
    } finally {
      setSaving(false)
    }
  }

  // Until the team is here the section is its skeleton, so the page's other
  // cards do not sit at the top and then jump down when it arrives.
  const view = useLoadView(team !== null)
  if (team === null || view !== 'ready') {
    if (view !== 'skeleton') return null
    return (
      <>
        <div className="card">
          <h3 style={{ marginTop: 0 }}>Workspace</h3>
          <SkeletonFields fields={2} />
        </div>
        <div className="card">
          <h3 style={{ marginTop: 0 }}>Team</h3>
          <SkeletonRows rows={3} head={false} />
        </div>
      </>
    )
  }

  return (
    <>
      {team?.can_invite && (
        <div className="card">
          <h3 style={{ marginTop: 0 }}>Workspace</h3>
          <Field label="Workspace name">
            <div className="row" style={{ gap: '0.5rem', flexWrap: 'nowrap' }}>
              <input value={wsName} onChange={(e) => setWsName(e.target.value)} placeholder={team?.workspace} style={{ flex: 1, minWidth: 0 }} />
              <button className="btn" onClick={rename} disabled={renaming || wsName.trim() === team?.workspace}>
                Rename
              </button>
            </div>
          </Field>
          <hr />
          <h3>Invite someone</h3>
          <form onSubmit={invite} className="row field-row" style={{ gap: '0.6rem', flexWrap: 'wrap' }}>
            <Field label="Their email">
              <input type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="teammate@company.com" style={{ width: 260 }} />
            </Field>
            <Field label="Can they invite others?">
              <div style={{ width: 170 }}>
                <Picker value={role} onChange={setRole} options={ROLES} />
              </div>
            </Field>
            <button className="btn primary" type="submit" disabled={busy || !email.trim()}>
              Send invite
            </button>
          </form>
          {link && (
            <div className="invited" role="status" key={link}>
              <span className="invited-confetti" aria-hidden>
                {Array.from({ length: 14 }, (_, n) => (
                  <i key={n} style={{ '--n': n } as React.CSSProperties} />
                ))}
              </span>
              <span className="invited-check" aria-hidden>
                <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round">
                  <path d="M5 12.5l4.5 4.5L19 7.5" />
                </svg>
              </span>
              <div className="invited-text">
                <b>{emailed ? `Invitation sent to ${sentTo}` : `Invitation ready for ${sentTo}`}</b>
                <span>{emailed ? 'The link works once and expires in 14 days.' : 'Copy the link and send it to them. It works once and expires in 14 days.'}</span>
              </div>
              <button className="btn" onClick={() => copy(link)}>
                Copy link
              </button>
            </div>
          )}
        </div>
      )}

      <div className="card">
        <h3 style={{ marginTop: 0 }}>Team</h3>
        <div className="members">
          {team?.members.map((m) => {
            const editable = !!(team?.can_invite && !m.owner && m.account_id !== me?.account_id)
            const hint = capHint(m)
            return (
              <div
                className={'member' + (editable ? ' can-edit' : '')}
                key={m.account_id}
                onClick={editable ? () => openPerms(m) : undefined}
                role={editable ? 'button' : undefined}
                tabIndex={editable ? 0 : undefined}
                onKeyDown={
                  editable
                    ? (e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault()
                          openPerms(m)
                        }
                      }
                    : undefined
                }
              >
                <span className="avatar" style={{ background: tint(m.account_id) }} aria-hidden>
                  {initials(m.display_name, m.email)}
                </span>
                <div className="member-main">
                  <div className="member-name">
                    {m.display_name || m.email}
                    {m.account_id === me?.account_id && <span className="you">you</span>}
                  </div>
                  {!!m.display_name && <div className="member-sub">{m.email}</div>}
                </div>
                <span className="badge">{m.owner ? 'owner' : m.role}</span>
                {hint && <span className="badge">{hint}</span>}
                <span className="member-when">joined {ago(m.joined_at)}</span>
                <span className="member-act">
                  {editable && (
                    <button
                      className="btn sm danger"
                      onClick={(e) => {
                        e.stopPropagation()
                        remove(m.account_id, m.display_name || m.email)
                      }}
                    >
                      Remove
                    </button>
                  )}
                </span>
              </div>
            )
          })}
        </div>
      </div>

      {!!team?.invites.length && (
        <div className="card" style={{ marginTop: '1.4rem' }}>
          <h3 style={{ marginTop: 0 }}>Invited, not joined yet</h3>
          <div className="members">
            {team.invites.map((i) => (
              <div className="member" key={i.invite_id}>
                <span className="avatar pending" aria-hidden>
                  {initials('', i.email)}
                </span>
                <div className="member-main">
                  <div className="member-name">{i.email}</div>
                  <div className="member-sub">
                    as {i.role} · expires {ago(i.expires_at)}
                  </div>
                </div>
                <span className="member-act">
                  <button className="btn sm" onClick={() => copy(inviteLink(i.token))}>
                    Copy link
                  </button>
                  <button className="btn sm danger" onClick={() => revoke(i.invite_id)}>
                    Revoke
                  </button>
                </span>
              </div>
            ))}
          </div>
        </div>
      )}

      {editing && (
        <Modal title={editing.display_name || editing.email} onClose={() => setEditing(null)}>
          <p className="muted" style={{ margin: '0 0 0.8rem' }}>
            What they may change in this workspace, and whether they can invite others.
          </p>
          <Field label="Can they invite others?">
            <div style={{ width: 170 }}>
              <Picker value={draft.role} onChange={(v) => setDraft((d) => ({ ...d, role: v }))} options={ROLES} />
            </div>
          </Field>
          <div className="perm-list">
            <label className="check">
              <input type="checkbox" checked={draft.readonly} onChange={() => togglePerm('readonly')} />
              <span>
                Read only
                <small>Can look at plans, results and usage. Cannot change them.</small>
              </span>
            </label>
            <label className="check">
              <input type="checkbox" checked={draft.plans} onChange={() => togglePerm('plans')} />
              <span>
                Create and run plans
                <small>New searches, edits, runs, and deleting what they find.</small>
              </span>
            </label>
            <label className="check">
              <input type="checkbox" checked={draft.credits} onChange={() => togglePerm('credits')} />
              <span>
                Buy credits
                <small>Purchase prepaid credits and change the card on file.</small>
              </span>
            </label>
            <label className="check">
              <input type="checkbox" checked={draft.keys} onChange={() => togglePerm('keys')} />
              <span>
                Create API keys
                <small>Issue keys that act for this workspace.</small>
              </span>
            </label>
          </div>
          <div className="row" style={{ justifyContent: 'flex-end', gap: '0.5rem' }}>
            <button className="btn" type="button" onClick={() => setEditing(null)}>
              Cancel
            </button>
            <button className="btn primary" type="button" disabled={saving} onClick={savePerms}>
              {saving ? 'Saving…' : 'Save permissions'}
            </button>
          </div>
        </Modal>
      )}
    </>
  )
}
