import React, { useEffect, useState } from 'react'
import { ago, api, BrowserConnection, fmtDate } from '../api'
import { useAdvanced, useAuth } from '../auth'
import { Field, NewPasswordFields, PasswordInput, passwordsMatch, useToast } from '../components/ui'
import { PALETTES, Theme, useTheme } from '../theme'
import { TeamSection } from '../components/TeamSection'
import { CrmIntegrations } from '../components/CrmIntegrations'
import { Picker } from '../components/Picker'
import { HOME_BACKGROUNDS, HomeBackdrop } from '../components/HomeBackdrop'
import { MfaSetup } from './Auth'

/// Every zone this browser knows, for the picker. `supportedValuesOf` is the
/// one-liner where it exists; the fallback is short on purpose, since the zone
/// is already right for almost everyone before they open this.
function zoneList(here: string): string[] {
  let all: string[] = []
  try {
    all = (Intl as any).supportedValuesOf?.('timeZone') || []
  } catch {
    all = []
  }
  if (!all.length) {
    all = [
      'UTC', 'America/New_York', 'America/Chicago', 'America/Denver', 'America/Los_Angeles', 'America/Sao_Paulo',
      'Europe/London', 'Europe/Berlin', 'Europe/Madrid', 'Europe/Warsaw', 'Africa/Lagos', 'Africa/Johannesburg',
      'Asia/Dubai', 'Asia/Kolkata', 'Asia/Singapore', 'Asia/Tokyo', 'Australia/Sydney', 'Pacific/Auckland',
    ]
  }
  // Whatever is set has to be in the list, or the select would show blank.
  return all.includes(here) ? all : [here, ...all]
}

export default function Settings() {
  const { me, refresh, setHomeBackground } = useAuth()
  const { theme, setTheme } = useTheme()
  const advanced = useAdvanced()
  const toast = useToast()
  const [name, setName] = useState(me?.display_name || '')
  const [cur, setCur] = useState('')
  const [nw, setNw] = useState('')
  const [nw2, setNw2] = useState('')
  const auto = me?.timezone_auto !== false
  const zone = me?.timezone || 'UTC'
  const zones = React.useMemo(() => zoneList(zone), [zone])
  const save = async () => {
    try {
      await api.put('/api/auth/me', { display_name: name, theme })
      await refresh()
      toast('Saved')
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  /// Picking a zone pins it: the browser stops overriding it from here on.
  const pickZone = async (tz: string) => {
    try {
      await api.put('/api/auth/me', { timezone: tz })
      await refresh()
      toast('Timezone saved')
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  const pickTheme = async (t: Theme) => {
    setTheme(t)
    try {
      await api.put('/api/auth/me', { theme: t })
    } catch {}
  }
  const changePw = async () => {
    try {
      await api.post('/api/auth/password', { current: cur, new: nw })
      setCur('')
      setNw('')
      setNw2('')
      toast('Password changed')
    } catch (e: any) {
      toast(e.message, true)
    }
  }

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Settings</h1>
        </div>
      </div>
      <div className="two">
        <div className="stack">
          <TeamSection />
          {/* Connecting another CRM is advanced mode's. */}
          {advanced && <CrmIntegrations />}
          <div className="card">
            <h3>Appearance</h3>
            <div className="th-pick" role="radiogroup" aria-label="Theme">
              {[{ id: 'system', name: 'System' }, { id: 'light', name: 'Light' }, { id: 'dark', name: 'Dark' }, ...PALETTES].map((t) => (
                <button key={t.id} type="button" role="radio" aria-checked={theme === t.id} className={'bg-tile' + (theme === t.id ? ' on' : '')} onClick={() => pickTheme(t.id)}>
                  {t.id === 'system' ? (
                    <span className="th-art split">
                      <ThemeSwatch id="light" />
                      <ThemeSwatch id="dark" />
                    </span>
                  ) : (
                    <ThemeSwatch id={t.id} />
                  )}
                  <span className="bg-tile-name">{t.name}</span>
                </button>
              ))}
            </div>
            <h4 className="bg-pick-title">Home background</h4>
            <div className="bg-pick" role="radiogroup" aria-label="Home background">
              {HOME_BACKGROUNDS.map((b) => {
                const on = (me?.home_background || '') === b.id
                return (
                  <button key={b.id || 'plain'} type="button" role="radio" aria-checked={on} className={'bg-tile' + (on ? ' on' : '')} onClick={() => setHomeBackground(b.id)}>
                    <span className="bg-tile-art">
                      <HomeBackdrop id={b.id} preview />
                    </span>
                    <span className="bg-tile-name">{b.name}</span>
                  </button>
                )
              })}
            </div>
          </div>
          <div className="card">
            <h3>Profile</h3>
            <Field label="Email">
              <input type="text" value={me?.email || ''} readOnly disabled />
            </Field>
            <Field label="Display name">
              <input type="text" value={name} onChange={(e) => setName(e.target.value)} />
            </Field>
            <Field
              label="Timezone"
              hint={auto ? undefined : 'Scheduled searches run at this local time, wherever you sign in from.'}
            >
              <Picker value={zone} onChange={pickZone} options={zones.map((z) => ({ value: z, label: z.replace(/_/g, ' ') }))} />
            </Field>
            <button className="btn primary" onClick={save}>
              Save
            </button>
          </div>
        </div>
        <div className="stack">
          <div className="card">
            <h3>Password</h3>
            <Field label="Current password">
              <PasswordInput value={cur} onChange={setCur} autoComplete="current-password" />
            </Field>
            <NewPasswordFields label="New password" value={nw} onChange={setNw} confirm={nw2} onConfirm={setNw2} />
            <button className="btn" disabled={!cur || !passwordsMatch(nw, nw2)} onClick={changePw}>
              Change password
            </button>
          </div>
          <TwoFactor />
          <ConnectedLogins />
        </div>
      </div>
    </>
  )
}

/// Sites people most often want a signed-in session for. The URL is the site's
/// own login page — we open it, the user signs in there, and nothing about
/// those credentials comes back to us.
///
/// The big social platforms are deliberately NOT here. Anyone may still connect
/// one through "another site", but a named one-click shortcut is Huntwell
/// recommending it, and a shipped recommendation to scrape a platform whose
/// terms forbid it is the evidence that turns a customer's breach into our
/// inducement of it. Suggest the sites whose terms we are not steering people
/// through; leave the rest to the person who accepted them.
const LOGIN_SITES: { site: string; label: string; url: string }[] = [
  { site: 'crunchbase', label: 'Crunchbase', url: 'https://www.crunchbase.com/login' },
  { site: 'glassdoor', label: 'Glassdoor', url: 'https://www.glassdoor.com/profile/login_input.htm' },
  { site: 'indeed', label: 'Indeed', url: 'https://secure.indeed.com/auth' },
  { site: 'reddit', label: 'Reddit', url: 'https://www.reddit.com/login' },
  { site: 'github', label: 'GitHub', url: 'https://github.com/login' },
  { site: 'yelp', label: 'Yelp', url: 'https://www.yelp.com/login' },
  { site: 'zillow', label: 'Zillow', url: 'https://www.zillow.com/user/acct/login/' },
  { site: 'wellfound', label: 'Wellfound', url: 'https://wellfound.com/login' },
]

/// The right to collect from the platforms that forbid it, claimed by the
/// workspace and recorded with a date (`store::PLATFORM_ACK_TEXT`).
function PlatformAck() {
  const { me, refresh } = useAuth()
  const toast = useToast()
  return (
    <label className="check ack">
      <input
        type="checkbox"
        checked={!!me?.platform_ack}
        onChange={async (e) => {
          try {
            await api.put('/api/auth/me', { platform_ack: e.target.checked })
            await refresh()
          } catch (err: any) {
            toast(err.message, true)
          }
        }}
      />
      <span>
        I have the right to collect data from LinkedIn, Facebook, Instagram, X and Threads, and I accept responsibility
        for doing so, including any claim brought by those platforms.{' '}
        {me?.platform_ack_at ? (
          <span className="muted">Accepted {fmtDate(me.platform_ack_at)} — applies to everyone in this workspace.</span>
        ) : (
          <span className="muted">Left unticked, plans skip those sites and they cannot be connected.</span>
        )}
      </span>
    </label>
  )
}

// Connect a signed-in session to a site once; runs reuse it when they read
// pages on that site.
function ConnectedLogins() {
  const toast = useToast()
  const [conns, setConns] = useState<BrowserConnection[]>([])
  const [available, setAvailable] = useState(true)
  // Operator switch on the account. Null until we know: the section stays
  // hidden rather than flashing a feature that is off for almost everyone.
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [pending, setPending] = useState<{ session_id: string; site: string; url: string } | null>(null)
  const [customUrl, setCustomUrl] = useState('')
  const [showCustom, setShowCustom] = useState(false)

  const load = () =>
    api
      .get<{ connections: BrowserConnection[]; available: boolean; enabled: boolean }>('/api/browser/connections')
      .then((r) => {
        setConns(r.connections || [])
        setAvailable(r.available)
        setEnabled(r.enabled)
      })
      .catch(() => setEnabled(false))
  useEffect(() => {
    load()
  }, [])

  const connectedAt = (site: string) => conns.find((c) => c.site === site)?.connected_at

  const connect = async (site: string, url: string) => {
    try {
      const r = await api.post<{ session_id: string; live_view_url: string }>('/api/browser/login', { site, url })
      window.open(r.live_view_url, '_blank', 'noopener,noreferrer')
      setPending({ session_id: r.session_id, site, url })
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  const finish = async () => {
    if (!pending) return
    try {
      await api.post('/api/browser/login/finish', pending)
      setPending(null)
      toast('Session connected')
      load()
    } catch (e: any) {
      toast(e.message, true)
    }
  }
  const connectCustom = () => {
    try {
      const host = new URL(customUrl).hostname.replace(/^www\./, '')
      connect(host, customUrl)
      setCustomUrl('')
      setShowCustom(false)
    } catch {
      toast('Enter a full URL, e.g. https://example.com/login', true)
    }
  }

  // Sites already connected first, so the state of things reads at a glance.
  const sites = [...LOGIN_SITES].sort((a, b) => Number(!!connectedAt(b.site)) - Number(!!connectedAt(a.site)))
  const extra = conns.filter((c) => !LOGIN_SITES.some((s) => s.site === c.site))

  // Off for this account: the feature does not exist on the page. The admin
  // Users screen is what turns it on.
  // The acknowledgement still is: a plan run on LinkedIn from Huntwell for
  // Chrome needs it, and that uses no connected login.
  if (enabled === null) return null
  if (!enabled)
    return (
      <div className="card">
        <h3>Restricted sites</h3>
        <PlatformAck />
      </div>
    )

  return (
    <div className="card">
      <h3>Connected logins</h3>
      <p className="muted" style={{ marginTop: 0 }}>
        Some pages only exist once you are signed in. Connect an authenticated session to a site and your search plans can
        read those pages too.
      </p>
      <p className="notice" style={{ marginTop: '0.6rem' }}>
        You sign in on the site itself, exactly as you normally would. <b>We never see your password, and no password or
        login is stored on our servers.</b> You can disconnect a site at any time.
      </p>
      {/* The restricted platforms. Off unless the account says it holds the
          right to collect there — recorded with a date, because that is what a
          dispute turns on. */}
      <PlatformAck />

      {!available ? (
        <p className="notice">Connected logins aren't set up on this server yet.</p>
      ) : pending ? (
        <div className="notice" style={{ marginTop: '0.7rem' }}>
          A sign-in window opened in a new tab — sign in to <b style={{ textTransform: 'capitalize' }}>{pending.site}</b>{' '}
          there (password, 2FA and all), then come back and confirm.
          <div className="row" style={{ gap: '0.6rem', marginTop: '0.6rem' }}>
            <button className="btn primary" onClick={finish}>
              I've finished signing in
            </button>
            <button className="btn ghost" onClick={() => setPending(null)}>
              Cancel
            </button>
          </div>
        </div>
      ) : (
        <>
          <div className="site-grid">
            {sites.map((s) => {
              const at = connectedAt(s.site)
              return (
                <button key={s.site} className={'site-tile' + (at ? ' on' : '')} onClick={() => connect(s.site, s.url)}>
                  <span className="nm">{s.label}</span>
                  <span className="st">{at ? `✓ connected ${ago(at)}` : 'Connect'}</span>
                </button>
              )
            })}
          </div>
          {extra.length > 0 && (
            <table style={{ marginTop: '0.8rem' }}>
              <tbody>
                {extra.map((c) => (
                  <tr key={c.site}>
                    <td>
                      <b>{c.site}</b>
                    </td>
                    <td className="num muted">connected {ago(c.connected_at)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {showCustom ? (
            <div className="row" style={{ gap: '0.6rem', flexWrap: 'nowrap', marginTop: '0.8rem' }}>
              <input
                type="url"
                autoFocus
                placeholder="https://site.com/login"
                value={customUrl}
                onChange={(e) => setCustomUrl(e.target.value)}
                style={{ flex: 1, width: 'auto', minWidth: 0 }}
              />
              <button className="btn" disabled={!/^https?:\/\//.test(customUrl)} onClick={connectCustom}>
                Connect
              </button>
            </div>
          ) : (
            <button className="btn ghost sm" style={{ marginTop: '0.8rem' }} onClick={() => setShowCustom(true)}>
              Another site…
            </button>
          )}
        </>
      )}
    </div>
  )
}

/// Two-factor authentication: on or off, and the way to change it. Turning it
/// off asks for the password and a current code, so a stolen session cannot.
function TwoFactor() {
  const { me, refresh } = useAuth()
  const toast = useToast()
  const [setup, setSetup] = useState(false)
  const [pw, setPw] = useState('')
  const [code, setCode] = useState('')
  const [busy, setBusy] = useState(false)
  const off = async () => {
    setBusy(true)
    try {
      await api.post('/api/auth/mfa/disable', { password: pw, code })
      await refresh()
      setPw('')
      setCode('')
      toast('Two-factor turned off')
    } catch (e: any) {
      toast(e.message, true)
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className="card">
      <h3>Two-factor authentication</h3>
      {me?.mfa_enabled ? (
        <>
          <p className="muted">On. Signing in asks for a code from your authenticator app.</p>
          <Field label="Password">
            <input type="password" value={pw} onChange={(e) => setPw(e.target.value)} autoComplete="current-password" />
          </Field>
          <Field label="Current code">
            <input type="text" inputMode="numeric" autoComplete="one-time-code" maxLength={7} value={code} onChange={(e) => setCode(e.target.value)} />
          </Field>
          <button className="btn" disabled={busy || !pw || code.replace(/\D/g, '').length !== 6} onClick={off}>
            Turn off two-factor
          </button>
        </>
      ) : setup ? (
        <MfaSetup intro="Scan a QR with your authenticator app; from then on signing in asks for its code." askPassword onDone={() => { setSetup(false); toast('Two-factor is on') }} skipLabel="Cancel" />
      ) : (
        <>
          <p className="muted">Off. An authenticator app keeps your account safe even if your password leaks.</p>
          <button className="btn primary" onClick={() => setSetup(true)}>
            Set up two-factor
          </button>
        </>
      )}
    </div>
  )
}

/// A theme as the app in miniature: its frame, a page, a card and a button,
/// drawn from that theme's own tokens (`.pal-*` in styles.css).
function ThemeSwatch({ id }: { id: string }) {
  return (
    <span className={`th-art pal-${id}`} aria-hidden>
      <i className="th-rail" />
      <i className="th-page" />
    </span>
  )
}
