// Thin fetch wrapper. Same-origin, cookie sessions; a 401 anywhere sends the
// app back to sign-in.

export class ApiError extends Error {
  status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

let onUnauthorized: (() => void) | null = null
export function setUnauthorizedHandler(fn: () => void) {
  onUnauthorized = fn
}

/// What to say when the answer is not Huntwell's own — the server could not
/// be reached, or something in front of it answered instead.
function unreachable(status: number): string {
  if (status === 502 || status === 503 || status === 504 || (status >= 520 && status <= 530))
    return "Huntwell couldn't be reached just now — try again in a moment."
  if (status === 413) return 'That was too large to send.'
  if (status === 429) return 'Too many requests at once — wait a moment and try again.'
  return `Something went wrong (${status}) — try again in a moment.`
}

async function request<T>(method: string, url: string, body?: unknown): Promise<T> {
  const res = await fetch(url, {
    method,
    headers: body !== undefined ? { 'content-type': 'application/json' } : undefined,
    body: body !== undefined ? JSON.stringify(body) : undefined,
    credentials: 'same-origin',
  })
  if (res.status === 401 && !url.startsWith('/api/auth/')) onUnauthorized?.()
  const text = await res.text()
  let data: any = null
  try {
    data = text ? JSON.parse(text) : null
  } catch {
    // Not our JSON: a proxy's or Cloudflare's error page, or a bare string.
    // An HTML page is never shown as a message — only what it means.
    data = /^\s*</.test(text) ? null : { error: text.slice(0, 300) }
  }
  if (!res.ok) throw new ApiError(res.status, data?.error || unreachable(res.status))
  return data as T
}

export const api = {
  get: <T>(url: string) => request<T>('GET', url),
  post: <T>(url: string, body?: unknown) => request<T>('POST', url, body ?? {}),
  put: <T>(url: string, body?: unknown) => request<T>('PUT', url, body ?? {}),
  del: <T>(url: string) => request<T>('DELETE', url),
}

// ---- types (mirroring the Rust side) ----

/// `GET /api/auth/config`: what the sign-in and sign-up pages need before
/// anyone is signed in. A site key means the server will demand a Turnstile
/// token with those forms.
export interface AuthConfig {
  open_signup: boolean
  /** Sign-up needs an invitation; everyone else asks to join the waitlist. */
  invite_only?: boolean
  turnstile_site_key: string | null
  /** The standard rate per million tokens, which the Pricing page quotes. */
  usd_per_mtoken?: number
  /** Whether the support bubble takes visitors: only behind Turnstile. */
  support_chat?: boolean
  /** A dev server: email "test" with no password signs in. */
  dev_login?: boolean
}

/** What an invitation link carries: the address it was sent to and who sent it. */
export type InvitationInfo =
  | { kind: 'platform'; email: string; name: string }
  | { kind: 'team'; email: string; workspace: string }

export interface Me {
  account_id: number
  email: string
  display_name: string
  timezone: string
  /// While true the zone follows the browser; false once picked by hand.
  timezone_auto: boolean
  /// Plan kinds this workspace may create, from the server.
  kinds?: string[]
  /// Optional modules an operator switched on for this workspace (`crm`, …).
  modules?: string[]
  /// Advanced mode: the top bar's toggle. See `useAdvanced`.
  advanced?: boolean
  home_background?: string
  /// Whether they claimed the right to collect from the restricted platforms.
  platform_ack?: boolean
  platform_ack_at?: string | null
  theme: 'light' | 'dark' | 'system'
  created_at: string
  /// False until the link in the verification email is followed; the app
  /// shows the check-your-email screen instead of anything else until then.
  email_verified: boolean
  /// Whether a TOTP authenticator is on for this account.
  mfa_enabled: boolean
  open_signup: boolean
  /// False until first-run setup is done; the app shows the setup dialog on it.
  onboarded: boolean
  /// The workspace this session is working in — theirs, or a shared one.
  workspace_id: number
  own_workspace: boolean
  /// Writes this person may make in the current workspace.
  can?: { plans: boolean; credits: boolean; keys: boolean }
}

export type Cap = 'plans' | 'credits' | 'keys'

/** Whether a module is switched on for the current workspace. */
export function hasModule(me: Me | null | undefined, module: string): boolean {
  return !!me?.modules?.includes(module)
}

/** Whether this session may make a write of this kind. Missing `can` (an older session payload) stays allowed. */
export function can(me: Me | null | undefined, cap: Cap): boolean {
  if (!me) return false
  if (!me.can) return true
  return !!me.can[cap]
}

/// A person with access to a workspace.
export interface Member {
  account_id: number
  email: string
  display_name: string
  role: string
  joined_at: string
  owner: boolean
  /** Effective tokens: `plans`, `credits`, `keys`, or `readonly`. */
  permissions?: string[]
}

export interface InviteRow {
  invite_id: number
  email: string
  role: string
  token: string
  created_at: string
  expires_at: string
}

export interface Team {
  workspace_id: number
  /// What this workspace is called — its own name, or whose it is.
  workspace: string
  your_role: string
  can_invite: boolean
  members: Member[]
  invites: InviteRow[]
}

/// A workspace this person can work in: their own, or one they were invited to.
export interface Workspace {
  workspace_id: number
  name: string
  role: string
  own: boolean
}

/// The card on file and the prepaid wallet. Both gate a run.
export interface Billing {
  stripe: boolean
  in_app?: boolean
  production?: boolean
  has_card: boolean
  has_credits?: boolean
  credits_usd?: number
  /** A run needs a card now. False while free credit an operator added is left. */
  card_required?: boolean
  /** No card, running on free credit an operator added. */
  free_credit?: boolean
  /** That free credit is used up and there is still no card. */
  free_credit_spent?: boolean
  card: { brand: string; last4: string; added_at: string | null } | null
  auto_reload?: AutoReload
  /** The version of the wording agreed to; the wording is AutoReloadCard's. */
  auto_reload_terms?: string
  auto_reload_max_per_day?: number
}

/** When the balance falls below `below_usd`, charge the card `amount_usd`. */
export interface AutoReload {
  enabled: boolean
  below_usd: number
  amount_usd: number
  agreed_at: string | null
  terms: string
  last_at: string | null
  /** Why the last attempt failed or paused; "" when it worked. */
  last_error: string
}

// A saved authenticated login (a Browserbase Context connection).
export interface BrowserConnection {
  site: string
  url: string
  connected_at: string
}

// A column of a custom-artifact plan's schema.
export interface FieldSpec {
  key: string
  label: string
  type: 'text' | 'longtext' | 'number' | 'money' | 'url' | 'date'
  role?: '' | 'key' | 'title' | 'url'
  // Hard limits the brief stated; rows outside them are dropped before enrich.
  min?: number
  max?: number
}

// One collected artifact (custom-schema row). `fields` is keyed by schema key.
export interface Artifact {
  artifact_id: number
  plan_id: number
  source_key: string
  title: string
  url: string
  fields: Record<string, string | number | boolean | null>
  source: string
  first_seen_utc: string
  last_seen_utc: string
}

// One synthesized report document (Kind='report').
export interface Report {
  report_id: number
  plan_id: number
  execution_id: number | null
  source_key: string
  subject: string
  title: string
  markdown: string
  sources: { title?: string; url?: string }[]
  word_count: number
  source: string
  first_seen_utc: string
  last_seen_utc: string
}

// One collected file (Kind='assets'). Bytes live in the object store; download
// them from /api/assets/{asset_id}.
export interface Asset {
  asset_id: number
  plan_id: number
  execution_id: number | null
  source_key: string
  title: string
  source_url: string
  filename: string
  content_type: string
  size_bytes: number
  source: string
  first_seen_utc: string
  last_seen_utc: string
}

export type PlanKind = 'prospects' | 'artifacts' | 'report' | 'assets' | ''

/// How hard a run tries. One choice standing in for the iteration count and
/// the give-up threshold behind it.
export type Effort = 'quick' | 'normal' | 'thorough' | 'exhaustive'

export const EFFORTS: { value: Effort; label: string; hint: string }[] = [
  { value: 'quick', label: 'Quick look', hint: 'One pass. Fastest and cheapest.' },
  { value: 'normal', label: 'Normal', hint: 'A few angles, stopping when two come up empty.' },
  { value: 'thorough', label: 'Thorough', hint: 'Many angles and deeper result pages.' },
  { value: 'exhaustive', label: 'Exhaustive', hint: 'Keeps hunting until it repeatedly finds nothing new.' },
]

/// A plan as its owner sees it: what they asked for, what it collects, when it
/// runs. The prompts, field mapping and dedupe key that make it work are
/// drafted server-side and never sent to the browser.
/** `GET /api/plans/{id}/slack`. The webhook itself never comes back — only a hint of it. */
export interface PlanSlack {
  enabled: boolean
  configured: boolean
  hint: string
  /** 'auto': rows up to `limit` in one post, else a summary and a link. 'all': every row. */
  layout: 'auto' | 'all'
  limit: number
  /** Why the last post failed for good; "" when it went through. */
  last_error: string
  last_at: string | null
  max_limit: number
}

/// The two email kinds are alternatives: a result is kept when its address is
/// of a ticked kind. With neither, email is not required.
export type ContactField = 'work_email' | 'personal_email' | 'shared_email' | 'phone' | 'linkedin' | 'work_address' | 'home_address'
/// The must-have ticks fall into groups whose members are alternatives: a
/// result needs every ticked group, or with "any" just one of them.
export const mustHaveGroup = (f: ContactField) => (f.endsWith('_email') ? 'email' : f.endsWith('_address') ? 'address' : f)
export const mustHaveGroups = (on: ContactField[]) => new Set(on.map(mustHaveGroup)).size

export interface Plan {
  PlanId: number
  Source: string
  /// The brief, in the user's own words.
  Description: string
  Kind: PlanKind
  /// For 'report' and 'assets': the one subject the run is about.
  Subject: string
  TargetProspects: number
  /// How hard it tries — the iteration count and give-up threshold behind it.
  Effort: Effort
  /// 'drafting' while the search is being written, then 'ready' — or 'failed'
  /// if the agent could not write it.
  Status: 'drafting' | 'ready' | 'failed'
  Favorite: boolean
  AlertEmail: boolean
  ScheduleEnabled: boolean
  ScheduleTime: string
  ScheduleDays: string
  NextRunAt: string | null
  UpdatedAt: string
  CreatedAt?: string | null
  /// Whether it can run at all.
  Ready: boolean
  /// Per-stage Cursor model ids. Empty means the install default / Cursor.
  Models?: PlanStageModels
  /** How many results the plan holds (GET /api/plans/{id} only). */
  ResultCount?: number
  /** Contact details a result must have to be kept. */
  RequireContact?: ContactField[]
  /// Any one of the ticked details is enough, instead of all of them.
  RequireAny?: boolean
  /** The contact details this plan collects at all: what can be required. */
  ContactFields?: ContactField[]
  /** A custom-columns plan's output columns, in order, with what goes in each. */
  Columns?: { name: string; prompt: string }[]
}

export interface PlanStageModels {
  scrape: string
  enrich: string
  planner: string
}

export interface CatalogModel {
  id: string
  label: string
  cursor_input_per_m: number | null
  cursor_output_per_m: number | null
  sell_input_per_m: number | null
  sell_output_per_m: number | null
}

export interface ModelCatalog {
  markup: number
  models: CatalogModel[]
}

export interface PlanSummary extends Plan {
  prospects: number
  executions: number
  /// What this plan has cost across every run.
  tokens: number
  spend_usd: number
  last_execution_at: string
  last_execution_status: string
  active_execution_id: number | null
}

/// The token limit a run gets when none is set: `pipeline::DEFAULT_TOKEN_CAP`,
/// kept in step with it.
export const DEFAULT_TOKEN_LIMIT = 5_000_000

export interface Run {
  execution_id: number
  plan_id: number
  source: string
  status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'
  trigger: string
  started_at: string
  finished_at: string | null
  exit_code: number | null
  args_json: any
  new_prospects: number
  /// Looked up and not kept: they lacked one of the plan's must-haves.
  not_kept?: number
  /// Searches made through the search API; 0 = it searched in the browser.
  web_searches?: number
  /// Why it ended before its work was done ('' = it did not), and what it had found by then.
  stopped_reason?: '' | 'low_yield' | 'token_limit' | 'linkedin'
  stopped_note?: string
  /// Billable tokens this run spent, and what that comes to at your rate.
  tokens: number
  cost_usd: number
  /// Null when the run found nothing — kept distinct from "cheap per result".
  cost_per_result: number | null
  /// True when this run has a remote browser that Watch can open.
  watchable?: boolean
}

/// How long a run took, or has been going: "42s", "3m 05s", "1h 12m".
/// Measured to now while it is still running.
export function fmtDuration(start: string, end?: string | null): string {
  const a = Date.parse(start)
  const b = end ? Date.parse(end) : Date.now()
  if (!Number.isFinite(a) || !Number.isFinite(b)) return '—'
  const s = Math.max(0, Math.round((b - a) / 1000))
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, '0')}s`
  return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, '0')}m`
}

/// Dollars at the precision small amounts need: $0.04 rather than $0.00.
export function usdFine(n: number): string {
  if (!n) return '$0'
  return n < 1 ? `$${n.toFixed(2)}` : `$${n.toFixed(2)}`
}

export interface LogLine {
  seq: number
  ts: string
  stream: 'stdout' | 'stderr'
  line: string
}

export interface Prospect {
  prospect_id: number
  plan_id: number
  name: string
  title: string
  company: string
  industry: string
  email: string
  email_status: string
  phone: string
  website: string
  linkedin: string
  location: string
  notes: string
  estimated_value: number | null
  source: string
  source_key: string
  first_seen_utc: string
  last_seen_utc: string
}

export interface ApiKey {
  key_id: number
  token: string
  /// Shown once, at creation: the signing secret for this key.
  secret?: string
  token_hint: string
  label: string
  plan_id: number | null
  source: string
  allow_cidr: string
  expires_at: string
  created_at: string
  last_used_at: string
  last_used_ip: string
  uses: number
  revoked: boolean
  expired: boolean
  /** 'signed' — the /v1 API, every request signed. 'mcp' — Claude's connector at /mcp. */
  kind?: 'signed' | 'mcp' | 'ext'
}

export interface Overview {
  overview: { plans: number; prospects: number; prospects_7d: number; executions: number; active_executions: number; last_execution_at: string }
  recent_executions: Run[]
  latest_prospects: Prospect[]
}

// Prepaid credits plus this period's consumption. `remaining_usd` / `credits_usd`
// is what a run can still spend.
export interface Usage {
  budget_usd: number
  topups_usd: number
  available_usd: number
  used_usd: number
  remaining_usd: number
  credits_usd: number
  tokens_used: number
  cogs_usd: number
  period_start: string
}

// Dollars, to cents: 12.5 → "$12.50".
export function usd(n: number): string {
  return `$${(n ?? 0).toFixed(2)}`
}

// Compact token counts: 1_240_000 → "1.2M".
export function fmtTokens(n: number): string {
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)}B`
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`
  if (n >= 1e3) return `${Math.round(n / 1e3)}K`
  return `${n}`
}

export function fmtDate(s?: string | null): string {
  if (!s) return '—'
  const d = new Date(s)
  if (isNaN(d.getTime())) return s
  return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })
}

export function ago(s?: string | null): string {
  if (!s) return 'never'
  const t = new Date(s).getTime()
  if (isNaN(t)) return s
  const diff = Math.max(0, Date.now() - t) / 1000
  if (diff < 60) return 'just now'
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`
  return `${Math.floor(diff / 86400)}d ago`
}

// Human label for a plan's schedule: "daily 09:00", "Mondays 09:00", "Mon Thu 09:00".
const DOW = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat']
export function scheduleLabel(p: { ScheduleEnabled: boolean; ScheduleTime: string; ScheduleDays: string }): string {
  if (!p.ScheduleEnabled) return ''
  const days = p.ScheduleDays.split(',')
    .map((s) => s.trim())
    .filter(Boolean)
    .map(Number)
  const when = days.length === 0 ? 'daily' : days.length === 1 ? `${DOW[days[0]] || '?'}s` : days.map((d) => DOW[d] || '?').join(' ')
  return `${when} ${p.ScheduleTime}`
}

export function fmtBytes(n: number): string {
  if (!n) return '—'
  if (n >= 1024 * 1024 * 1024) return `${(n / 1024 ** 3).toFixed(1)} GB`
  if (n >= 1024 * 1024) return `${(n / 1024 ** 2).toFixed(1)} MB`
  if (n >= 1024) return `${Math.round(n / 1024)} KB`
  return `${n} B`
}

export function money(v: number | null): string {
  if (v === null || v === undefined) return ''
  if (v >= 1e9) return `$${(v / 1e9).toFixed(1)}B`
  if (v >= 1e6) return `$${(v / 1e6).toFixed(1)}M`
  if (v >= 1e3) return `$${Math.round(v / 1e3)}K`
  return `$${v}`
}

/** A cold outreach draft. `body` is without the footer; the footer is the
 *  sender's own, appended verbatim when the email is copied. */
export interface Outreach {
  outreach_id: number
  created_by: number
  created_by_name: string
  prospect_id: number | null
  recipient_name: string
  recipient_email: string
  recipient_title: string
  recipient_company: string
  recipient_notes: string
  /** Their LinkedIn profile, when the record had one — "Open in LinkedIn" goes there. */
  recipient_linkedin?: string
  subject: string
  body: string
  footer: string
  version: number
  created_at: string
  updated_at: string
  /** The plan whose own outreach it was written to, if any. */
  plan_id?: number | null
  /** The saved profile it was written with, if any. */
  design_id?: number | null
  /** What it was written for: the profile's or the plan's name; null = the workspace's settings. */
  campaign?: string | null
  /** Their Reddit username, without "u/". */
  recipient_reddit?: string
  /** Queued for Huntwell for Chrome: 'linkedin' | 'reddit'; '' when not queued. */
  send_channel?: string
  queued_at?: string | null
  /** When it went, and how ('linkedin' | 'reddit' | 'email' | 'other'). */
  sent_at?: string | null
  sent_via?: string
}

const SENT_VIA: Record<string, string> = { linkedin: 'LinkedIn', reddit: 'Reddit', email: 'email', other: 'hand' }
/** "Sent via LinkedIn", "Queued for Reddit", or '' — a draft's sending state in a few words. */
export function outreachState(o: Pick<Outreach, 'sent_at' | 'sent_via' | 'send_channel'>): string {
  if (o.sent_at) return `Sent via ${SENT_VIA[o.sent_via || 'other'] ?? o.sent_via}`
  if (o.send_channel) return `Queued for ${SENT_VIA[o.send_channel] ?? o.send_channel}`
  return ''
}

export interface OutreachVersion {
  version: number
  subject: string
  body: string
  /** draft | revise | edit | restore */
  source: string
  feedback: string
  model: string
  created_at: string
}

export interface OutreachProfile {
  product: string
  rules: string
  footer: string
  /** Whether this server can draft at all. */
  ready: boolean
  /** Plans with their own outreach on — a hand-entered draft can be written to one. */
  campaigns?: { plan_id: number; name: string }[]
  /** Saved profiles — any draft can be written with one. */
  designs?: { design_id: number; name: string }[]
}

/** A saved outreach profile: belongs to no plan; picked for a draft, or used by a plan. */
export interface OutreachDesign {
  design_id: number
  name: string
  brief: string
  product: string
  rules: string
  /** Plans using it as their outreach. */
  plans: number
  updated_at: string
}

/** `GET /api/plans/{id}/outreach`: a plan's own outreach design, and the workspace's it falls back to. */
export interface PlanOutreach {
  custom: boolean
  /** With `custom` off: the saved profile the plan uses, if any. */
  design_id: number | null
  brief: string
  product: string
  rules: string
  workspace: { product: string; rules: string }
}

/** The recipient as one address line: `Ana Ruiz <ana@x.com>`, or whichever half is known. */
export function outreachTo(o: Pick<Outreach, 'recipient_name' | 'recipient_email'>): string {
  const n = o.recipient_name.trim()
  const e = o.recipient_email.trim()
  return n && e ? `${n} <${e}>` : e || n
}

/** The body as it is sent: the draft, then the footer. */
export function outreachBody(o: Pick<Outreach, 'body' | 'footer'>): string {
  return o.footer.trim() ? `${o.body.trimEnd()}\n\n${o.footer.trimEnd()}` : o.body.trimEnd()
}

/** The whole email, ready to paste. */
export function outreachEmail(o: Outreach): string {
  const to = outreachTo(o)
  return `${to ? `To: ${to}\n` : ''}Subject: ${o.subject}\n\n${outreachBody(o)}`
}

/** A CRM a workspace connected (Settings → CRM integrations). The credential never comes back. */
export interface CrmConnection {
  connection_id: number
  provider: string
  provider_name: string
  /** The CRM account, e.g. "Acme (acme.pipedrive.com)". */
  label: string
  /** The CRM refused the credential; nothing is pushed until it is reconnected. */
  paused: boolean
  last_error: string
  last_ok_at: string | null
  create_lead: boolean
}

/** A plan sending results to one connection, with what it has sent. */
export interface PlanCrmLink {
  connection_id: number
  enabled: boolean
  since: string
  last_sync_at: string | null
  last_error: string
  created: number
  matched: number
  failed: number
}

/// The built-in CRM (the `crm` module): a person the workspace keeps track of.
export interface Contact {
  contact_id: number
  name: string
  email: string
  phone: string
  title: string
  company: string
  website: string
  linkedin: string
  location: string
  notes: string
  /// lead | contacted | qualified | customer | lost
  stage: string
  /// YYYY-MM-DD, or null.
  follow_up_on: string | null
  last_touch_at: string | null
  /// 'manual', or the result it came from ('prospect' | 'artifact').
  source_kind: string
  source_id: number | null
  plan_id: number | null
  source_plan: string
  created_at: string
  updated_at: string
}

/// Something that happened with a contact: an email, a call, a meeting, a note.
export interface ContactActivity {
  activity_id: number
  kind: string
  body: string
  occurred_at: string
  created_at: string
  created_by_name: string
}

export interface CrmOption {
  id: string
  label: string
  /// A stage's badge colour: '' | info | warn | ok | bad.
  tone?: string
}

/// What importing results into the CRM came to.
export interface ContactImportResult {
  created: number
  linked: number
  already: number
  skipped: number
  contact_id: number | null
}

/** One person looked up with the email finder (`/api/email-finder`). */
export interface EmailGuess {
  email_guess_id: number
  name: string
  website: string
  /** Empty when nothing was worth offering. */
  email: string
  confidence: 'verified' | 'found' | 'likely' | 'guess' | 'none'
  pattern: string
  source: string
  /** Why it is not verified: catchall, unanswered, check_failed, none_valid, no_mail_server. */
  reason: string
  checks: number
  detail: {
    /** The best five still possible, the answer first. */
    guesses?: { email: string; pattern: string; source: string; verdict: string }[]
    tried?: { email: string; pattern: string; verdict: string }[]
    mail_domain?: string
    pages?: number
    patterns?: [string, number][]
    addresses?: { email: string; page: string; pattern: string; shared: boolean }[]
  } | null
  created_by_name: string
  created_at: string
}

/** A conversation with the model (`/api/chat`): the asker's alone. */
export interface Chat {
  chat_id: number
  title: string
  created_at: string
  updated_at: string
}

export interface ChatMessage {
  chat_message_id: number
  role: 'user' | 'assistant'
  /** The person's words, or the answer as Markdown. */
  body: string
  /** An answer, rendered by the server (raw HTML escaped). */
  html?: string
  web_searches: number
  created_at: string
}
