import React, { useEffect, useRef, useState } from 'react'
import { BrandMark } from '../components/icons'
import { AuthSkeleton } from '../components/Skeleton'
import { Navigate, useLocation, useNavigate, useParams } from 'react-router-dom'
import { api } from '../api'
import { useAuth } from '../auth'
import { Spinner } from '../components/ui'

/**
 * The other end of an invite link.
 *
 * Signed out, someone new goes straight to making their account from the
 * invitation, and someone who has one goes to sign in (their address filled
 * in) and comes back here — the invitation is bound to an email address, so
 * there is no way to accept it as anyone else.
 */
type Invite = { email: string; role: string; workspace: string; has_account?: boolean }

/// The invitation someone is part-way through accepting. Sign-up sends them
/// to confirm their address first, and that page has to know to come back
/// here, across a reload or a second sign-in too.
const PENDING = 'huntwell.join'
export function pendingJoin(): string {
  try {
    return sessionStorage.getItem(PENDING) || ''
  } catch {
    return ''
  }
}
function setPendingJoin(token: string) {
  try {
    if (token) sessionStorage.setItem(PENDING, token)
    else sessionStorage.removeItem(PENDING)
  } catch {
    /* the page works without it */
  }
}

export default function Join() {
  const { token } = useParams()
  const { me, loading, refresh } = useAuth()
  const nav = useNavigate()
  const loc = useLocation() as any
  // Straight from making the account for this invitation: the click that
  // made it was the acceptance, so it is not asked for again.
  const auto = !!loc.state?.accept
  const started = useRef(false)
  const [invite, setInvite] = useState<Invite | null>(null)
  const [err, setErr] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    api
      .get<Invite>(`/api/team/join/${token}`)
      .then(setInvite)
      .catch((e) => {
        setPendingJoin('')
        setErr(e.message || 'This invitation is no longer valid')
      })
  }, [token])

  const accept = async () => {
    setBusy(true)
    try {
      await api.post(`/api/team/join/${token}`, {})
      setPendingJoin('')
      await refresh()
      nav('/app')
    } catch (e: any) {
      setPendingJoin('')
      setErr(e.message || 'Could not accept that invitation')
      setBusy(false)
    }
  }
  const mine = !!me && !!invite && me.email.toLowerCase() === invite.email.toLowerCase()
  useEffect(() => {
    if (!auto || !mine || !me?.email_verified || started.current) return
    started.current = true
    accept()
  }, [auto, mine, me?.email_verified])


  if (loading) return <AuthSkeleton />
  if (!me) {
    // A link that no longer works says so here, not behind a sign-in.
    if (!invite && !err) return <AuthSkeleton />
    if (invite && !invite.has_account) return <Navigate to={`/signup?invite=${encodeURIComponent(token || '')}`} replace />
    if (invite) return <Navigate to="/login" state={{ from: `/join/${token}`, email: invite.email, joining: invite.workspace }} replace />
  }

  // Nothing answers an account whose address is not confirmed yet, the join
  // included: confirm first, then come back and accept.
  if (me && !me.email_verified && !err) {
    setPendingJoin(token || '')
    return <Navigate to="/verify" state={{ from: `/join/${token}` }} replace />
  }
  if (auto && mine && !err) return <AuthSkeleton />

  return (
    <div className="auth">
      <div className="card raised" style={{ maxWidth: 460 }}>
        <div className="brand" style={{ color: 'var(--text)', padding: '0 0 1rem' }}>
          <BrandMark />
          <span className="word">huntwell</span>
        </div>
        {err ? (
          <>
            <h1>That link didn't work</h1>
            <p className="muted">{err}</p>
            <button className="btn primary" onClick={() => nav(me ? '/app' : '/')}>
              Go to Huntwell
            </button>
          </>
        ) : !invite ? (
          <Spinner />
        ) : (
          <>
            <h1>Join {invite.workspace}</h1>
            <p className="muted">
              You've been invited to work in <b>{invite.workspace}</b> as {invite.role === 'admin' ? 'an admin' : 'a member'}. You'll
              share their search plans and everything those plans find.
            </p>
            {me && me.email.toLowerCase() !== invite.email.toLowerCase() && (
              <div className="notice" style={{ margin: '0.8rem 0' }}>
                This invitation was sent to <b>{invite.email}</b>, but you're signed in as {me.email}. Sign in as {invite.email} to
                accept it.
              </div>
            )}
            <button className="btn primary lg" onClick={accept} disabled={busy || !me || me.email.toLowerCase() !== invite.email.toLowerCase()}>
              {busy ? 'Joining…' : `Join ${invite.workspace}`}
            </button>
          </>
        )}
      </div>
    </div>
  )
}
