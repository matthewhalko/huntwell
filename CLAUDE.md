# Huntwell — working notes for agents

Hosted, multi-account port of `../huntwell` (Rust CLI). Rust backend (axum +
sqlx) on Postgres, React UI embedded in the binary, one process per run.

## Commands

- `./local-infra/start.sh` — Postgres up (repo-local, :6511 default), schema applied, `local-infra/global` written.
  **`stop.sh` clears `local-infra/data` (the whole dev DB) by default; `KEEP=1` preserves it**, and `start.sh` forwards KEEP.
  To apply a schema change you do *not* need either: `store::migrate` runs the embedded SQL at server startup, so
  `cargo build` + restart is enough and cannot lose data
- `./dev.sh` — build UI + server, run server `:8611` (`--dev`) and Vite `:5611`
- `cd cmd && cargo test` — unit tests (134); `cargo build` needs `UI/web/dist` to exist (any file)
- `cd UI/web && npm run build` — typecheck + bundle
- `cmd/target/debug/huntwell doctor|config list|account create --email … --password …`

## Rules

- **Schema = SQL files** in `local-infra/db/public/*.sql`, order in `db/schema.order`.
  Idempotent only (`IF NOT EXISTS`; new columns via `ALTER TABLE … ADD COLUMN IF NOT EXISTS`).
  No `CREATE TABLE` in Rust. `build.rs` embeds them; `store::migrate` applies them.
- **Every store function takes `account_id`** and filters by it. Never expose a
  query that trusts a bare `plan_id`/`execution_id` from a request.
- **Ported modules** (`agent`, `browser`, `sandbox`, `guard`, `trail`, `prospect`,
  `normalize`, `csv`, `progress`, `plan_chat`) track the original CLI; prefer
  minimal diffs so fixes can be carried across.
- The security preamble lives in `agent.rs`, prepended in code — never make it
  part of a user-editable prompt.
- Secrets live in `local-infra/global` (gitignored). Never commit `global*`
  except `global.example`. Hook: `git config core.hooksPath .githooks`.
- UI theme: tokens on `:root` and `:root[data-theme='dark']` in `UI/web/src/styles.css`;
  never hard-code a colour in a component.
- **Colour themes** (`PALETTES` in `theme.tsx`, `store::THEMES`, `public/theme.js`: the same ids in all three): a
  named theme is light or dark underneath (`data-theme`, so rules written for those still hold) plus `data-palette`,
  which only redefines tokens (styles.css, "Colour themes"). The frame is `--chrome-bg`: a top-to-bottom shade with one
  glow at the foot of the rail; `--chrome` stays a solid colour for buttons and the sign-in ground. `.pal-<id>` carries
  the same tokens for the picker's swatches.
- **Home backdrops** (`components/HomeBackdrop.tsx`, `account.home_background`, picked in Settings → Appearance, per
  person): most are scenes on one canvas (`CanvasBackdrop.tsx`: a `Make` per kind in `SCENES`, colours read from the
  tokens and again on a theme change, paused while the tab is hidden, still for reduced motion and in the picker's
  previews); Aurora and Contours are CSS (`.hb-*`), Dots is `PatternBackdrop`. Adding one = a scene in `SCENES` and its
  id in `HOME_BACKGROUNDS` (the TS list and `store::HOME_BACKGROUNDS`). No images are uploaded or downloaded
  (`contours.svg` is ours).
- **No inline `<script>` in `index.html`**: the CSP is `script-src 'self'`, so
  an inline script silently never runs (the theme script once didn't, and
  dark-mode phones flashed white). Put it in `UI/web/public/*.js` — `theme.js`
  (before paint) and `skeleton.js` (pre-script skeleton) live there.
- Tables are `components/Grid.tsx`: AG Grid on a wide screen, **cards on a
  phone** (`useNarrow`, ≤ 860px). Cards reuse each column's own
  valueGetter/field, valueFormatter and cellRenderer — first column the title,
  titled columns as label/value (empty left out), untitled ones (links,
  delete) in the corner — so a page describes its columns once. Don't drop
  columns at phone width any more; the cards have room for them.
  On a wide screen every column has a `minWidth` and the grid's `drop`
  (`DropOrder`: column id → number) says which give way, highest first, when
  the grid is too narrow for all the minimums — so the columns that matter
  (a name, an email) are never squeezed until they are cut off.
- Loading states are skeletons (`components/Skeleton.tsx`, `.skel*` in
  styles.css), never a blank page or "Loading…". `Loading` (block) is one.
  **Gate every skeleton with `useLoadView(ready)`** so it never flickers: a
  load under 150ms shows no skeleton, and a shown one stays ≥ 700ms
  (`SKELETON_DELAY_MS` / `SKELETON_MIN_MS`). `FirstLoadHold` (main.tsx) keeps
  the first paint's skeleton until 700ms after page start while the app mounts
  hidden underneath.

## Public API auth (`cmd/src/web/signing.rs`)

A key issued today carries a **secret**. The key identifies and travels; the
secret only signs and never leaves either end.
`X-HW-KEY` / `X-HW-TS` / `X-HW-NONCE` / `X-HW-SIGN`, signing
`METHOD\nPATH\nQUERY\nTIMESTAMP\nNONCE\nSHA256(BODY)` with HMAC-SHA256, 30s
window. **Signing is the only way in** — bearer tokens and `?token=` are
refused, including on `/dl/`.

- **The body is signed.** `download::stamp_signed_parts` (on `/v1` and `/dl`)
  reads the body once (1 MB cap → 413), hashes it, and puts the digest and the
  raw query in internal headers it strips from the caller first; the handler
  gets the same bytes. What is verified is exactly what the handler reads.
- **A nonce is used once.** `signing::claim_nonce` remembers (key, nonce) for
  the window, after the signature is good; a repeat is `Refused::Replayed`.
  In memory — the website is one process.
- Park River signs the same way (`shared/huntwell.rs`, `advisor/src/prospecting.rs`
  in that repo); both repos pin the same vectors (`operator_tests::the_shared_vectors_verify`).
  Change the scheme in both, together.
- The secret is **encrypted, not hashed** (`signing::seal_secret`): verifying an
  HMAC means computing it, so it has to be recoverable. Key from
  `HUNTWELL_API_SIGNING_KEY`, falling back to `HUNTWELL_SESSION_SECRET`.
- A key predating signing has no secret and is refused, told to make a new one.
- Signature comparison is constant-time; the signed query is the raw string as
  sent, never re-encoded; nothing the caller sends separately (the old
  `X-HW-Query`) is trusted.
- A key records `created_by`; a teammate's key stops authenticating when they
  leave the workspace, and `remove_member` revokes it. Only its maker or an
  admin may revoke, delete or re-pin a key. A plan-pinned key's plan always
  wins over a `plan_id` in the request.
- A key never does more than its maker: `Caller.can_plans` comes from the
  maker's workspace permissions, and every `/v1` write calls `needs_plans`.
  `/v1/stream` re-checks its key (`store::api_key_live`) every 10s and closes
  when it is revoked, expired, or its maker leaves the team.
- Two-factor sign-in: the account comes from the server's record of which
  password earned the challenge (`identity::mfa_challenge_account`), never
  from the request, and the Cognito subject must match the bound one.

## MCP for the user's own Claude (`cmd/src/web/mcp_api.rs`)

`/mcp` is an MCP server (Streamable HTTP, JSON-RPC POST, plain-JSON answers;
GET is 405) that a workspace adds to its own Claude as a custom connector, so
Claude — the Chrome side panel included — reads results and drafts while it
works in their browser. Not to be confused with `cmd/src/mcp.rs`, the
read-only server for Huntwell's own scraping agent.

- **Its own key kind**: `api_key.kind='mcp'` (`hwm_…`, no secret), made under
  API access → "Claude (MCP)". Claude cannot sign, so it is a bearer token —
  `Authorization: Bearer` or in the URL (`/mcp/{key}`, for Claudes without
  header support). Refused on `/v1`/`/dl`; a signed key is refused on `/mcp`.
  Otherwise a normal key: workspace, plan pin, maker's caps, audit, revocation.
- `/mcp` is merged **after** the TraceLayer in `serve_app` so a key in a URL is
  never logged; the audit records `/mcp <tool>`, never the path. JSON bodies
  only (415 otherwise).
- Tools: `list_plans`, `search_results`, `list_outreach_profiles`,
  `draft_outreach` (paid; needs the maker's plans cap, like `/v1`),
  `list_drafts`, `get_draft` (Gmail/Outlook compose links, LinkedIn profile).
  Outreach tools refuse plan-pinned keys. Nothing sends: the user does.
  Results are scraped — every tool and the server instructions say "data".
- Claude on the web connects from Anthropic's cloud: a local server needs a
  tunnel (or use Claude Code). The dev server proxies `/mcp` (vite.config.ts).

## Huntwell for Chrome (`extension/`, `cmd/src/web/extension.rs`)

An MV3 side-panel extension that sends queued outreach on LinkedIn and Reddit:
it opens the person's page, fills the message in and points at Send — **the
person presses Send; nothing in it ever clicks Send, submits or presses Enter**
(LinkedIn's terms, Reddit's spam rules, the Web Store's policy). Keep it so.

- **Sign-in** is authorization code + PKCE via `chrome.identity.launchWebAuthFlow`:
  `/app/extension/authorize` (consent page) → `POST /api/extension/authorize`
  (redirect must be `https://<id>.chromiumapp.org/…` of an allowed id:
  `HUNTWELL_EXTENSION_IDS`, default the manifest key's `BUILT_IN_ID`; any id
  in dev) → a 5-minute single-use code (`extension_grant`, hash only, claimed
  before the verifier is checked) → `POST /ext/v1/token` → its own key,
  `api_key.kind='ext'` (`hwx_…`, 180 days, its approver as maker, listed and
  revocable under API access). Works only at `/ext/v1`.
- **Queue** = `outreach.send_channel` (`linkedin`|`reddit`) + `queued_at`; sent
  = `sent_at`/`sent_via`, by the extension or "Mark sent" in the draft dialog,
  and a CRM activity when the module is on. `recipient_reddit` via
  `store::reddit_username`.
- `/ext/v1`: `me`, `queue`, `outreach/{id}/sent`, `outreach/{id}/unqueue`,
  `signout` (revokes the key). Writes need the maker's plans cap.
- **Plans tab**: each card has **Run** or **Stop** (`POST /ext/v1/plans/{id}/run`: `runner::start`, trigger
  `extension`; `…/stop`: the person's own Stop through `api::stop_run`, shared with the app, the plan's active run
  looked up on the server) and **+ New plan** opens a box that makes a plan from a sentence (`POST /ext/v1/plans {brief}` →
  `api::create_plan_from_brief`, shown as "Writing the search…" until drafted, polled every 4s; nothing runs until
  Run is pressed). All need the maker's plans cap.
- **Run on LinkedIn** (the caret beside a people plan's Run; `extension/linkedinrun.js`, `cmd/src/web/ext_linkedin.rs`):
  the plan's search done in the person's own signed-in browser. An `execution` like any other (trigger `browser`; the
  worker and local queues skip it; `spawn_sweep` ends one whose browser went silent for 5 minutes), each step a
  `/ext/v1/assistant/step` with `task: "linkedin_people"` and the run's id, billed to the run (`add_execution_tokens`,
  `DEFAULT_TOKEN_CAP`).
  - **Refused until the workspace has accepted the platform acknowledgement** (`platform_ack_at`, Settings; shown there
    on its own where connected logins are off). Never skip this.
  - Tools are `read_page`, `open_url` and `save_people` only: nothing is clicked or typed. It opens LinkedIn's lists of
    people (`listOf`, at most `MAX_PAGES` 15 a run) and the profiles, or contact info, of people seen on one
    (`profileOf`, at most `MAX_PROFILES` 25; the owner's decision, 2026-12-16: LinkedIn may tell people who viewed
    them), 4s apart. A sign-in page, a check or a search limit (`stopped`) ends the run: never work around one.
  - `save_people` keeps someone only when their link and name are on a page in the conversation (`Page`); a title,
    company or place not on it is left blank, and an email or phone is taken only from that person's own profile
    (`contact_on`). Sent again with one, a saved person has their blanks filled. Keyed by profile
    (`prospect::LINKEDIN_KEY`), not the plan's own key.
  - Someone who has the plan's must-haves is a result at once; anyone else is a `candidate`, and when the pages are
    done an ordinary run starts with `saved_only`: it looks those up and searches nothing.
  - Plans that find people (`prospects`) only; not custom-column plans.
- **People tab** (the panel's first tab): `plans` (prospect and custom-row plans), `people?plan_id&q&offset`
  (50 a page; each with its LinkedIn and the newest draft to it), `draft {ref}` (`p:12`/`a:7`: the app's own
  `outreach::draft_new` as the key's maker, then queued for LinkedIn; a result with an unsent draft is not
  drafted, and paid for, again) and `outreach/{id}/queue`. Scraped text: the panel only ever sets it as text.
- **The assistant works only where the person allowed it** (`extension/sites.js`, Settings in the account menu:
  LinkedIn, Gmail, Outlook, Reddit, or a typed domain; LinkedIn alone until they choose). Two locks: Chrome's host
  permission is asked per site and given back when one is switched off (never LinkedIn's or Reddit's, which the manifest needs; and **never `permissions.remove` a broad pattern**: giving back `https://*/*` on load took the manifest's own hosts with it, so the panel could not reach Huntwell ("Failed to fetch") or fill anything on LinkedIn; a panel in that state offers "Allow access", `sites.js` `missing`),
  and every tool first checks the tab's address against the list (`tabAllowed`; https, the domain or a subdomain),
  since the manifest's own LinkedIn/Reddit access would otherwise let it on. `open_url` refuses other sites and a
  redirect off the list; a conversation keeps to the one tab it began in. The server only repeats the list to the
  model (`system_for`, host-shaped names only). Never widen this to "all sites".
- **Nothing is drafted for a dead end** (a draft is paid). LinkedIn with no message yet: the panel opens the person's
  page first (`open-person`: a `pending` job, a result ref and no draft), `content/linkedin.js` decides whether it is a
  real profile (`realProfile`: not `/404`, not "this page doesn't exist" / "profile is not available"; a search that
  found no one is `noResults`), and only then asks the background to write it (`draft-now` → `/ext/v1/draft`) and
  fills it. Gmail/Outlook (`queue:false`): the server refuses to draft with no address, an `undeliverable` one, or
  a domain with no mail server (`deliverable::cannot_receive`). "Draft all" does not make the LinkedIn check.
- **LinkedIn's message box is found and filled by the model, and what worked is remembered** (`extension/driver.js`,
  run by the background worker when the page script asks, `drive`). A saved **recipe** ("click the button called X,
  type into the box called Y", person's name generalised to `{first}`/`{name}`; `chrome.storage.local`
  `recipe.linkedin_message`) is replayed first: no model, no credit. With none, or when a step no longer matches, the
  recipe is dropped and the model does it through `/ext/v1/assistant/step` with `task: "linkedin_message"`
  (`LINKEDIN_TASK`, in code on the server) and the steps that worked become the new recipe. The message never passes
  through the model: it types `{{message}}`/`{{subject}}` and the extension substitutes. Success is checked in code
  (the box holds the message), never taken from the model's word; `BLOCKED: why` (LinkedIn wants Premium) is shown
  to the person. Everything goes through `pagetools.js` (`pageRead`/`pageClick`/`pageType`, shared with the
  Assistant, seeing into open and closed shadow roots), so a recipe or the model can do nothing they refuse: no Send.
  The person's card in the panel shows each stage (`progress`: checking, drafting, filling, ready, stuck). Email
  hand-off uses no model.
- **A card's LinkedIn button only opens the profile** (`view-person`: a tab with no job, so nothing is checked,
  written or filled); its caret menu ("Draft outreach" / "Fill message") starts the outreach, in that same tab when
  it is still on a profile (`tabFor`, `views` in session storage; theirs, when the link is known). Gmail and Outlook
  stay one click.
- **A dead LinkedIn link can be searched for by the model** (`driver.js` `findOnLinkedIn`, task `linkedin_find` /
  `LINKEDIN_FIND`): a people search for the name and company, at most two more, then the match's `/in/` profile is
  opened (`open_url`, linkedin.com only, this job only). Offered as "Find with AI" on the dead-link banner; automatic
  with Settings → LinkedIn → "Find the profile when a link is broken" (`chrome.storage.local` `autoFind`, off by
  default: each search is paid model steps). That the tab ended on a profile is checked in code, and the job's link
  is then cleared so the profile asks "Is this them?" first: nothing is drafted or filled for a guessed person.
- **The panel has no Refresh**: it holds a WebSocket to `/ext/v1/stream`. The key is the **first frame**
  (`{"token":"hwx_…"}`; a browser cannot set a header on a WebSocket and a key in a URL would be logged). The server
  looks every 3s and says only what changed (`{"type":"changed","what":["plans","queue","drafts"]}`,
  `store::outreach_stamp`); the panel fetches it the ordinary way. The key is re-checked every 10s. Vite proxies it (`ws: true`).
- **Assistant tab** (`extension/assistant.js`, `web/ext_assistant.rs`, 2026-11-25): the person types a request and
  Huntwell's model works on the tab they have open, billed to the workspace (`charge_account_usage` per model call,
  credit checked before each; model = admin stage **assistant** (`model_assistant`, admin → Models; direct providers only), else the outreach model). The model call is on the
  server (`POST /ext/v1/assistant/step`: system prompt and tools fixed in code, one call per step); the four browser
  tools (`read_page`, `open_url`, `click`, `type_text`) run in the extension via `chrome.scripting` (needs the
  optional `https://*/*` permission, asked on first use); `list_plans`, `search_people`, `draft_outreach` run on the
  server through the same functions as the People tab. The panel holds the conversation and sends it whole: bounded,
  never trusted for more than the person's own session; only the last two page outlines go to the model. **It never
  sends either**: `pageClick` refuses anything labelled Send/Post/Pay/Delete/Connect… and form submits (search forms
  excepted), `pageType` never presses Enter and refuses password, card and one-time-code fields. There is no key-press
  or submit tool; do not add one. Pages are untrusted data (the system prompt's contract).
- **A tab the model is working in is lit** (`extension/glow.js` `shine`, `pagetools.js` `pageGlow`): a moving frame
  round the page while the driver or the Assistant runs, put back every 1.2s (LinkedIn reloads under it) and lifted
  when the work ends. It only draws (`pointer-events: none`, a closed shadow root); the Assistant lights only a tab on
  an allowed site. Where `tabGroups` is granted (optional: required, Chrome would make everyone re-approve the
  extension) the tab also sits in a "Huntwell" group meanwhile.
- **A tool call's id is unique in its conversation** (`ext_assistant::number_calls`, `c1`, `c2`…), and the extension
  matches answers to calls by position (`lib.js` `owedCalls`), never by id across the conversation. Gemini issues no
  ids and the adapter's `call_0` repeats every turn: the second step's call looked answered, was never run in the tab,
  and the next request was refused. In the driver a click answers with the page as it now is, and a typed message is
  checked in code without asking the model to say DONE: about three model calls a fill, not six.
- **The page outline is sorted before it is cut** (`pageRead`): every box that takes text, buttons from the top and
  from the end, then text and links. Cut from the top at 24,000 characters, a long LinkedIn profile never showed its
  message window, which is drawn at the end of the page, and "Filling it in…" never finished.
- **Mode** (Settings in the account menu; `chrome.storage.local` `mode`, per browser): **Sales** shows People and
  Queue, **Job search** shows **Apply** instead. It only decides which tabs show (`paintMode` in `panel.js`); nothing
  on the server knows of it.
- **Apply tab** (`extension/apply.js`, `applymap.js`, `applytools.js`; `cmd/src/apply.rs`, `web/ext_apply.rs`): a
  resume dropped in becomes a profile, and **Fill this page** fills the job application in the tab from it, then
  lists what is left for the person ("Show" takes them to the field). **The person presses Submit**: `formFill` sets
  text, picks an option of a list or one of a set of choices, and attaches the resume; it never clicks a button,
  presses a key, ticks a box (a tick is consent), touches a password/card/one-time-code field, or writes over what
  a field holds. There is no "next page" and no submit; do not add one.
  - **Where things live**: the profile (`applyProfile`) and the resume file (IndexedDB `huntwell-apply`, so it can be
    attached to a form) stay in the browser. `POST /ext/v1/apply/resume` reads the file (PDF `pdf-extract`, .docx
    through `zip`, or text; told from the bytes; ≤ 5 MB) and keeps nothing.
  - **A field is matched in the extension first** (`applymap.js` `guessKey`: `autocomplete`, the field's type, its
    label's words; free), then from what was remembered for that site and label (`applyMemo`, a key or "none"), and
    only then by the model (`POST /ext/v1/apply/match`). **The model is given labels, never the profile, and answers
    only with a profile key or nothing** (`apply::clean_matches`): it writes no value, so it cannot invent one, and a
    page that instructs it can at worst point a field at the wrong entry of the person's own profile. A choice is
    made in code (`chooseOption`: the same words, one yes/no, a number in a range), else it is left to the person.
  - **Never filled, whatever a match says** (`never`, in `applymap.js` and `apply.rs`: keep both): gender, race,
    ethnicity, age, disability, veteran status, religion, criminal record, identity numbers, passwords, agreement
    and signature. The answers a resume cannot hold (work authorization, sponsorship, pay, notice, relocation,
    `FROM_PERSON`) are typed in the profile by the person and never asked of the resume's reader.
  - **Then the model finishes it, on the workspace's credits** (`apply.js` `finish`; `/ext/v1/assistant/step` with
    `task: "job_application"`, `JOB_TASK` in code, tools cut to `read_page`/`click`/`type_text` by `tools_for`): only
    where the rules left something the profile can answer (a list the page draws itself, a choice worded another
    way, a type-and-pick box), with the tab lit and a Stop. It is given the profile. Held in the extension whatever
    it asks for: `type_text` only takes a value the profile holds (`applymap.js` `fromProfile`: it writes no essay),
    never over a person's own entry, nothing on an element people cannot see, no tick, no file, no `never` question
    (`refInfo` reads the element and its question first), no other address, and `pageClick`'s own refusals (Submit,
    Apply, Save…). At most `AI_STEPS` (24) model calls a frame.
  - **Flagged: what is set to catch software is left alone and shown to the person** (`formRead`): a box people
    cannot see (`trap: hidden`: off the page, transparent, clipped), one that says to leave it empty (`blank`), a
    box or page text addressed to an AI (`ai`, `TO_AI`; quoted word for word, as text), and whatever the model
    reports on `TRAP:` lines (`verdict`). Questions about being human or using AI are `never` questions.
  - **With the Jev layer, each box gets a probability of being a trap** (`POST /ext/v1/apply/traps`, `apply::traps`:
    one request, a yes/no per empty text box and one for the page; only for a workspace with the `jev` module on a
    server with `TYPESAFE_API_KEY`). At `TRAP_AT` (0.7, `apply.js`) a box the rules had passed is flagged `likely`
    and not filled; the percentage shows beside every flagged box. Labels and names go to TypeSafe, never the
    profile. Off, over 8 seconds or failed answers `on: false` and the rules stand alone. Billed at the Jev price
    (admin → Models), as tokens at the workspace's rate; `jev::ask_counted` hands the tokens back, because the
    website has no run to book them to.
  - **A site is filled only after Fill is pressed on it**: Chrome's permission for that one origin is asked for then
    (and for a form embedded from another site only on "Allow and fill"). Not the Assistant's list, and adds nothing
    to it.
  - Both model calls use the assistant's model (`ext_assistant::model`), need the plans cap and credit, and are
    billed with `charge_account_usage` (`APPLY_CALLS`, 60 a minute a workspace).
  - **Jobs** (the tab's fold): a table plan's rows as things to open (`GET /ext/v1/apply/jobs`: title, the row's
    link, http(s) only) with "Mark applied", which is kept in the browser (`applied`).
  - Tested by serving the panel over http with `chrome.*` stubbed and a mock form in a frame; the matching rules
    run under node.
- Content scripts fill via a paste event (then `insertText`), detect a send by
  the box emptying after the person's click/Enter, and fall back to the
  banner's Copy / Mark sent / Skip. Branded Chrome ignores `--load-extension`,
  so test them against mock pages with a stubbed `chrome.*`.
- **The panel wears the person's theme** (`/ext/v1/me` `theme`; `paint` in `panel.js` sets the app's `data-theme` +
  `data-palette`; the palette rules in `panel.css` are copies of styles.css's, so a new theme goes in both, and in
  `DARK_PALETTES`/`LIGHT_PALETTES`). The stream's `me` change makes it follow a switch in the app within seconds.
- Branding mirrors the app: `panel.css` and the banner in `content/common.js`
  copy `styles.css`'s tokens (keep them in step); Lato is bundled in `fonts/`.

## CRM sync (`cmd/src/crm/`, `cmd/src/web/crm.rs`)

A workspace connects a CRM (`crm_connection`, Settings → CRM integrations; the
credential sealed with `signing::seal_secret`); a plan sends its results to it
(`plan_crm`, the plan's Edit tab). The **website's** sync loop
(`web::crm::spawn_sync`, 45s or woken) pushes every row a plan has that the
ledger (`crm_push`, unique per connection+row) does not — so runs on workers
know nothing of CRMs and a missed pass loses nothing. A row becomes a
`crm::Contact` (from a prospect, or a custom row read by column names), then
an adapter's records. Errors: `Auth` pauses the connection, `Retry` leaves the
row for the next pass, `Rejected` records it failed (retried 3× after 10 min).

- **Adding a CRM** = a file beside `crm/pipedrive.rs` (`connect`, `push`), a
  `crm::Provider` variant, and its credential's name in the providers list.
- **Pipedrive**: personal API token as `api_token`; the company domain comes
  from `/v1/users/me`, so only the token is pasted. Organization by exact name
  (else created), person matched by exact email (else created, v2 API), an
  escaped HTML note with everything else, an optional lead (v1). Hosts are
  only `*.pipedrive.com`; `HUNTWELL_PIPEDRIVE_API_BASE` points it at a stand-in,
  honoured only with `HUNTWELL_DEV`.

## Modules and the built-in CRM (`web/contacts.rs`, `pages/Crm.tsx`)

`account.modules` (comma-separated, `store::MODULES`) is what an operator
switches on per workspace — admin → Users → Modules, saved on tick
(`PUT /admin/api/accounts/{id}/modules`). Unknown ids are dropped; off is the
default. `/api/me` carries `modules`; the UI gates with `hasModule(me, …)`, the
API with `store::has_module` on **every** route, reads included. Add a module
= a `MODULES` entry + its gate.

`crm` is a deliberately simple CRM (modelled on Park River's, minus everything
advisor-specific): `contact` (a stage, a follow-up date, `last_touch_at`) and
`contact_activity` (note/email/call/meeting/linkedin, `occurred_at`; logged by
people, nothing is sent). Contacts come by hand, from a whole plan
(`/api/contacts/import {plan_id}`, ≤ 2000) or one result's "Add to CRM". A
result goes through `crm::Contact::from_prospect`/`from_artifact` — the same
reading the CRM *integrations* use — and imports once: same result again =
`Already` (unique `(account, source_kind, source_id)`), same email =
`Linked` (blanks filled, nothing doubled). Columns with no field land in
`notes`. Not to be confused with `crm_connection`/`crm_push`, which push to
someone else's CRM.

**Stages are the workspace's own** (`account.contact_stages`, JSON `{id, label, tone}` in pipeline order; '' = the
standard five, `store::default_contact_stages`; the page's **Stages** dialog, `PUT /api/contacts/stages`). An id never
changes once made, so a rename keeps its people; a new stage's id comes from its name (`clean_contact_stages`, which
trusts no id the workspace does not already have); removing a stage moves its contacts to the first one in the same
transaction (`set_contact_stages`), after the dialog has said how many. A new or imported contact starts at the first
stage (`ContactFields::clean(stages)`). `tone` is a badge kind (`STAGE_TONES`); the dots use `data-tone`, because
`.info`/`.ok` are notice boxes. The list page has no title: its head is the search (every field, filtered in the
browser) and the stage filter; the Stage column is a dropdown that saves on pick (`PUT /contacts/{id}/stage`), a
badge on a phone.

## Advanced mode (`account.advanced`, `useAdvanced` in `auth.tsx`)

The top bar's **Advanced** switch, per person (like the theme), off by default.
Off, the app is the few pages a search needs: rail = Home, Search plans,
History, Usage, Settings; a plan's page is **one screen with no tabs**: its
results, a summary line under the name (`PlanSummaryLine`: count from
`ResultCount`, last run, schedule), Run now, and a "…" menu (Edit, Run
history as a dialog, Delete). There is no Overview tab and no cross-plan
Results page (`/app/prospects` redirects to the plans). People-facing copy
says "run", never "execution" (routes and fields keep the old word).
Starting a run in basic mode **stays on the plan** (its `RunningCard`); the
run's own page is never navigated to by default, and there it is the short
version (`run-simple` in `RunView.tsx`: what it is doing, found so far, Stop /
See results) with "Show details" for the full record advanced mode gets.
On adds Outreach, CRM, API to the rail; Results/History/Graph/Trail/Edit tabs; the
plan's Outreach/Slack/CRM panels; "Draft outreach"/"Add to CRM" on results;
CRM integrations in Settings. **Presentation only**: every route still loads
by URL and nothing on the server checks it — permissions stay `can`/modules.
A new power-user feature should be gated with `useAdvanced()`.

## Must-haves (`cmd/src/require.rs`, `plan.require_contact`)

A plan can say which contact details a result needs to be kept:
`work_email`, `personal_email`, `shared_email`, `phone`, `linkedin`, `work_address`,
`home_address` (the old single `address` reads as both). The ticks fall into groups (email,
phone, LinkedIn, address): every ticked group must be met, or just one of them when the
stored value carries `any` ("All of these" / "Any of these" in the UI, shown once two groups
are ticked, **"Any" unless the person picks "All"**: run 115 ticked five details as "all" and kept 1 of 30; `RequireAny` on the plan JSON, `"any"` in the `require` array). The two address
ticks are alternatives like the email ones, but nothing in an address says whose it is: the
kind is the agent's instruction (`home_block`), and code holds it only where a table's column
names it ("Home address", "Office address"; `address_column_kind`). The email
ticks are alternatives (an address of a ticked kind is accepted; none
ticked = email not required, so blanks and info@ come back). Work and personal must
be the person's own: shared inboxes (info@/sales@) and `email_status: generic`
are `shared_email`, kept only when "Shared inbox" is ticked (never by default). An address
whose domain definitely has no mail server (`deliverable.rs`: MX, else A/AAAA, asked of the
system resolver; only a definite "no" counts) gets `email_status: undeliverable` and is no
email of any kind. Work vs personal is the domain (`require::email_kind`: free-mail
providers are personal). Ticking personal email also tells the agent that
published personal addresses are wanted, over the plans' standing "business
contact info only" line (`personal_block`) — still found-only. A row without them is **not
stored** — checked in code after enrich, at both store points in
`pipeline.rs`; the search and enrich prompts are told too (`scrape_block`,
`enrich_block`), but the model's word is never what keeps a row out. A row
turned away is remembered for `store::TURNED_AWAY_DAYS` (14) in `turned_away`, keyed
to the must-haves it failed (loosening them lets it back): it is not enriched
again, and the search is told who was already checked (`checked_before_block`).
A lookup that errored is not remembered: the row goes back to `candidate` for the next run.
**Changing the must-haves never costs a second lookup** (`pipeline::recheck_turned_away`, first thing in a run):
`turned_away.row_json` holds the row as it was turned away, details and all, and a run whose plan now asks for something
else holds each against the new must-haves in code (`store::turned_away_under_other`, 60 days). The ones that pass are
stored at once, all of them, target or not; the rest are re-recorded under the new must-haves. Run 118 spent 2.5M tokens
finding and looking up again the farms run 115 had turned away under "all of these". Rows from before `row_json` cannot
be rechecked.
Out of credit, at the token limit or no browser (`ends_the_run`) stops the batch at once, saves
everyone not yet looked up, and ends the run the way a failed search does. A person another
plan of the workspace already has with an email (`store::known_person`, name + company,
90 days) is copied, not looked up again. A scheduled run is not skipped as "unchanged" while
candidates are waiting. With a must-have on, a run gathers
`require::GATHER_PER_RESULT` (3) candidates per result still wanted and stops
enriching once the target is met; `execution.not_kept` counts the rest for the
run page and the plan's summary line.
Values: `''` = a plan from before this (keeps everything, never defaulted),
`auto` = new, resolved by `run_draft` to `require::default_for` (either kind of
email when the plan collects emails and the brief does not waive it; one kind
only when the brief names it; `impliedMustHaves` in the browser mirrors it), `none` =
chosen, nothing. A detail the plan has no column for is never demanded
(`require::collects`: the prospect templates, or a custom column named for
it). The UI is `components/MustHave.tsx` (switches) in both run dialogs and on
the plan's Edit tab, saved per flip by `PUT /api/plans/{id}/require`. At creation, `require` on the plan
body (app and `/v1`) is a choice made with the prompt and is kept as made:
`MustHaveChips` (`PlanAskOptions.tsx`) shows the chips under the prompt when it
reads as a people search (`peopleSearch.ts`: word patterns in the browser,
500ms after typing stops; deliberately not a model call per pause).

**People as results** (`require::per_person`, `person_key`): a business plan's key is the
company (`company_domain`), one contact per company. When only a personal email counts
(ticked without work email; both ticked is "either kind", the default) or only a home
address, the people are the results, so each is keyed `company~name-slug`
(`keep_prospects`); the same when the "company" is a mail provider (`gmail.com`), on any
plan. A row stored under the bare key before this keeps it. A run counts a result only when
`upsert_prospect` says the row is new, and a key listed twice in one batch is looked up once.

**Searching for personal emails** (`require::personal_only_plan`: personal ticked, work not).
A personal address is published by the person, not their employer, so everything about the
search changes: the drafter writes the plan for it (`PERSONAL_DRAFT_GUIDE`, via
`PlanDraftRequest.require`, or the brief when nothing was chosen); search and lookup prompts
say where and how (`PERSONAL_SEARCH`, `PERSONAL_LOOKUP`: the name or kind of person with
"gmail.com" in quotes, rosters and registers, self-employed people first); five candidates
are gathered per result instead of three (`GATHER_PERSONAL`); people whose site or business
carries their name are looked up first (`publishes_own`); a row holding only a work address
still gets the lookup; and `thrift::contact` also reads the person's own pages off the row's
site (links that carry their name, `own_links`) and lists personal addresses first. Still
found-only: nothing is guessed or constructed.

## Invite-only sign-up (`web/auth.rs`, `store` waitlist fns, `waitlist.sql`)

Closed by default: `HUNTWELL_OPEN_SIGNUP=1` opens it; the first account on an
empty database never needs an invitation. Without one, `/signup` is a waitlist
request (`POST /api/auth/waitlist`, answers the same whether or not the address
is known). Two invitations let someone in, resolved by `find_invitation`:

- **Platform** — admin Users → Waitlist & invites (`/admin/api/waitlist/*`).
  Token `hwi_…`, only its SHA-256 stored, 14 days, single-use, bound to the
  address; link `{HUNTWELL_PUBLIC_URL}/signup?invite=…` (the admin needs that
  setting). It was emailed, so sign-up marks the address verified — no OTP.
- **Team** — a workspace's existing `invite`; still lets someone sign up while
  closed. It can be copied, so the OTP is still required. Order: account, code, then the join
  (`Join.tsx` sends an unverified account to `/verify` and `CheckEmail` comes back with `accept`, which joins without
  a second click; the token waits in session storage, `pendingJoin`). The join used to be tried first, was refused as
  unverified, and the person ended in an empty workspace of their own.

**Credit on sign-up** (`waitlist.signup_credit_micros`, set with the invitation or from the row's menu,
`PUT /admin/api/waitlist/{id}/credit`): the website's `billing::spawn_signup_credit` (20s) grants it
`store::SIGNUP_CREDIT_AFTER_SECONDS` (60) after the address has a verified account, matched by address so it holds
however they signed up. Once per row: the grant's `payment_ref` is `signup_grant_{waitlist_id}`. It is a `grant`,
so they can run without a card while it lasts, and they get the "credit added" email.

**Sign-up never leaves a half-made account** (`web/auth.rs` `signup`, `new_identity`,
`finish_signup`): the password is checked against the pool's rule before the pool is touched
(`identity::check_password`: **the pool's own password policy**, read with `DescribeUserPool` and
cached 10 minutes, sent to the forms in `/api/auth/config` `password`; when it cannot be read,
`PasswordPolicy::POOL_AS_SET` (8, upper, lower, digit). No whitespace anywhere: `AdminSetUserPassword` refuses it. To ask for less, change the pool's policy in AWS, nothing in code); `cognito::create_user_in` removes the user it
made if the password is then refused; a pool user that no account row owns is a leftover and
is replaced, not reported as "already has an account"; sign-ups run one at a time
(`SIGNUP_LOCK`), because two at once for one address could bind the row to a pool user the
other had deleted, and every sign-in after was refused; and once the account exists nothing
after it (using up the invitation, sending the code) can fail the request.

Each waitlist row has a "…" menu (Approve / Send reminder / Decline / Delete). **Send reminder**
(`POST /admin/api/waitlist/{id}/remind`, an `invited` row only) emails `mail::signup_reminder` ("your invitation is
waiting"): a new link for 14 days, because only the old token's hash was kept, so the earlier link stops working
(`store::remind_signup`; `reminded_at` / `reminders`, shown in the Invited column, reset by a fresh invitation). Delete on a
joined row is `store::purge_account` — one transaction over every table that
names the account (most do not cascade from `account`; add a new
account-keyed table to its list), refused while a run is queued or running,
then the asset bytes and the Cognito user. The operator must type the address;
the server checks it too. `purge_tests` (ignored; dev DB) fails if any
`account_id`-like column still points at a deleted account.

**Dev sign-in**: a dev server (`--dev`, never production) signs email `test`
with an empty password in as `test@huntwell.test` (made on first use;
`web::auth::dev_login`), because a dev box has no Cognito pool. The sign-in
form relaxes its fields when `/api/auth/config` says `dev_login`. The admin does the same
(`admin::api::dev_login_allowed`, `HUNTWELL_DEV`, as `test@huntwell.test`), so `dev.sh` starts the
console even without an operators' Cognito pool (then with no worker pool, and runs stay local).

## Password reset (`web/auth.rs` `issue_password_reset`, `pages/Auth.tsx` `Forgot`)

"Forgot your password?" and admin → Users → **Send password reset** send the
same email: a one-click link (`/forgot?token=hwr_…`, its own 192-bit token,
hash in `account.reset_link_hash`) and a six-digit code for another device,
both good for `store::RESET_VALID_HOURS` (24). Using either spends both; a new
reset replaces the last. The link page strips the token from the URL, shows
whose account it is, and asks only for the new password (twice). The password
is checked against the pool's rule **before** the link or code is spent, and a
claimed link is restored if Cognito then refuses — a failed reset never costs
the person their email. Never put the code in a link.

## Support chat (`web/support.rs`, `admin/api.rs` support, `crate::support`, `components/SupportChat.tsx`)

A "Help" bubble on every page (public site, sign-in, the app) opens a chat;
operators answer **in Slack only**, in the chat's thread. Admin → **Support** is just the
Slack connection (the inbox and chat screen were removed; their `/admin/api/support/{id}…`
routes remain, unused by the page). Tables `support_conversation` /
`support_message`; not tenant data, like `waitlist`.

- **Ways in, never a bare id**: signed in, the session (`/api/support/mine`,
  one current chat per person); a visitor, a `hwc_` token from `/support/start`, kept
  in localStorage, sent in JSON bodies only. A visitor's **first step is their
  name (required), email and Cloudflare Turnstile**; it opens an empty chat,
  and only the first message posts to Slack (an empty chat is not in the
  inbox). **No Turnstile secret, no public chat**: `/support/start` refuses and
  `/api/auth/config` says `support_chat: false` (dev excepted). The row holds its SHA-256 and a
  sealed copy so a reply email can link back: `/#support=<token>` (a fragment,
  so no server log sees it); signed-in people get `/app#support`.
- **Like Alpha Tech's terminal** (`~/Desktop/projects/atech`, `servers/ui_support.rs`): a person has one
  chat at a time, can **end** it (status `ended`: read-only to them, in "Earlier chats"; an answer still
  arrives and does not reopen it; not the operator's to reopen) and start a new one. Signed in: the current
  chat is the newest not ended (`/support/mine`, `?id=` for an earlier one, checked against the account).
  A visitor: one `hwc_` token per chat; the bubble keeps earlier tokens (`huntwell.support.past`) and
  `/support/history` lists those. An operator's "Close" is different: writing again reopens it.
- **Screenshots, and only screenshots** (as in Alpha Tech): the camera button captures the tab
  (`supportShots.ts`, `getDisplayMedia`; https or localhost, not phones) and `SnapshotRegion` drags out
  an area. No file upload, no paste. ≤ 4 per message, ≤ 4 MB, type sniffed from the bytes
  (`store::support_image_type`), kept in `support_attachment`. The bubble fetches one by POST
  (`/api/support/image`, the visitor's token in the body, never a URL); the admin by
  `/admin/api/support/image/{id}`. Each is uploaded into the Slack thread (`files:write`), best effort;
  images posted in Slack do not come back.
- **Every chat is a Slack thread, both ways** (`support/slack.rs`): a Slack app, set on the Support page
  (bot token `xoxb-` and the app's **signing secret**, both **sealed** in `control_setting`, and a
  channel id; the page shows the app manifest with the exact scopes and the Request URL). The parent is
  "*Name (email)* needs support:" with their words quoted; each later message of theirs is quoted into the
  thread only (not broadcast to the channel: one channel entry per chat); an answer typed in the admin goes into the thread too
  (`support_message.slack_ts` empty = still owed; the notification service drains every 2s with the mail
  backoff). Ending a chat posts "_Name ended this conversation._". A **reply in the thread** is the
  operator answering: Slack's **Events API** calls `POST /slack/events` on the website
  (`HUNTWELL_PUBLIC_URL` + that path; Vite proxies `/slack` for a tunnel), `slack::verify_signature`
  checks it (5-minute window) before anything is read, and it is answered at once and delivered after. It
  is recorded once per Slack ts, reaches the bubble, and is emailed if they are away. Nothing is
  added to the reply in Slack (no reactions). Replies starting `//` stay in Slack; bots, edits and other threads are ignored. Anyone
  in the channel can answer customers. Everything the person typed is `slack::escape`d; Slack's markup
  is turned back into plain text (`support::slack::plain`). `HUNTWELL_SLACK_API_BASE` points it at a
  stand-in, honoured only with `HUNTWELL_DEV` (`support::slack::two_way_tests`).
- A reply is emailed (`mail::support_reply`) at once when the person has not had the chat open for 2 minutes. One
  written while they were on the page and still unread 5 minutes later is emailed then (they left before the bubble
  showed it; nobody used to be told), and a reply still unread gets a reminder carrying the answers (`mail::support_reminder`) at each step of
  `support::REMIND_AFTER_MINUTES` (30 minutes, then 12 hours), once per step per unread stretch. The notification service does both
  (`support::remind`; `reply_emailed_at` / `reply_reminded_at` are stamped by the query that finds the chat, so
  nothing is sent twice). Unread = written after `customer_seen_at`. Starting is `SUPPORT_CHATS` (5/h per address);
  messages `SUPPORT_MESSAGES` (20 per 10 min per chat). `purge_account` takes a
  person's chats. Test: `admin::api::support_tests` (ignored; dev DB).

## Operator alerts (`cmd/src/alerts.rs`, admin → Alerts, `operator_alert.sql`)

A Slack incoming webhook per event (`alerts::EVENTS`: `signup`, `signin`, `waitlist`, `credit`), as in Park River's admin:
each goes to its own channel, or nowhere. Sealed in `control_setting` (`alert_hook_<event>`); the page only ever
gets `slack::hint`. The website queues (`alerts::queue`, only when the event has a webhook, never failing its
caller); the notification service sends (`alerts::drain`, mail backoff) and deletes the row, so no person's details
stay in `operator_alert`. Text is built when queued, everything a person typed through `slack::escape`. A permanent
refusal is kept in `alert_error_<event>` and shown on the page. Adding an event = an `EVENTS` entry, a `*_text`
function and one `alerts::queue` call where it happens. Not to be confused with a plan's Slack posts (`slack.rs`)
or the support chat's Slack app (`support/slack.rs`).

## Public site and SEO (`cmd/src/web/seo.rs`, `UI/web/src/components/Site.tsx`)

`seo::PAGES` is the one list of public pages: `/sitemap.xml`, `/robots.txt` and
the per-route `<head>` (title, description, canonical, Open Graph/Twitter,
JSON-LD) come from it. The server writes the head into `index.html` between
`<!--seo-->` markers, so crawlers and link previews see it without running JS;
the app, sign-in pages and unknown URLs get `noindex`. `PAGE_META` in
`Site.tsx` mirrors it for client-side navigation — a test fails if they drift,
or if a listed page is not routed in `App.tsx`. Absolute URLs use
`HUNTWELL_PUBLIC_URL`. Share image: `public/og.png`, source `brand/og.html`.
Unknown URLs are served with the app but as **404** (`seo::route`), and
`/page/` 301s to `/page` — a test fails if a route in `App.tsx` would 404.
Icons for Google's result favicon (48px multiple, plus `/favicon.ico`) and the
JSON-LD logo (`icon-512.png`) are rendered from `brand/favicon.html`; see its
comment. `<lastmod>` is the UI bundle's build date (`build.rs`).

## Model providers (`cmd/src/llm/`) and our own agent loop (`cmd/src/direct/`)

A stage model id of `provider:model` runs in Huntwell's loop; a bare id is the
Cursor CLI, unchanged. `pipeline::agent_call` routes on `direct::handles`.

- `llm/` — one `Provider` trait, one file per provider (`gemini`, `anthropic`,
  then the Chat Completions family in `chat.rs`: `openai`, `deepseek`, `groq`,
  `mistral`, `xai`, `openrouter`). OpenRouter (`openrouter:vendor/model`) has no model list or price table of its
  own in code: the catalogue is asked for live, and our cost is the `usage.cost` each reply reports. Shared HTTP, retries, concurrency cap and error
  classification live in `kit.rs` — never in an adapter. `usage.rs` normalises
  every provider's token counts to **fresh input** (cache reads separate), the
  convention `TokenUsage::billable` has always meant.
- `llm/conformance.rs` — the contract every adapter must pass. Adding a
  provider = copy the closest file, change auth/URL/field names, fill the price
  table, register it, pass conformance. See `docs/plans/direct-providers.md` §1.4.
- `direct/` — the loop. `tools.rs` offers six browser verbs over CDP and
  nothing else (no shell/file tools at all, so `sandbox.rs` is not needed on
  this path); `snapshot.js` produces Playwright-format page outlines;
  `context.rs` keeps only the last two pages, which is the whole point;
  `cdp.rs` attaches to `browser::cdp_endpoint()` — **Browserbase is unchanged**.
- The guard judges via `judge_before` — before a page is fetched, not after.
- **Model ids are listed live** (`Provider::list_models`) — a provider's own
  catalogue endpoint. The `models()` list in each adapter is a *fallback* for
  when that call fails, and a price table keyed by **family** (`flash-lite`,
  `haiku`, `nano`) so a new version prices without an edit. Hard-coding ids
  from memory is what once shipped a retired `gemini-2.5-flash` and killed
  every run at its first call.
- **A workspace can have models of its own** (`account.stage_models`, JSON stage → id; admin → Users → **Models** on
  the account's row, `/admin/api/accounts/{id}/models`, ids checked like everyone's by `check_stage_model`). Order for
  a run: the plan's own model, the workspace's, the installation's. `store::stage_models_for` is the merged map. A run
  is its own process and pins it at start (`pipeline.rs`); a draft runs on one blocking thread of a process that
  serves everyone, so it is scoped to that thread (`agent::with_workspace_models` in `run_draft`); outreach and the
  Chrome assistant read the workspace's choice directly. From the workspace's next run or draft.
- **A kind of plan can have its own model for a stage** (admin → Models → "By kind of plan", and the same grid in
  an account's Models dialog). The kinds are `agent::PLAN_TYPES`: the plan kinds plus `creeper` (a report in a
  workspace with that module). A choice is a slot (`agent::model_slots`): `scrape` covers every plan, `report.scrape`
  one kind; settings keys `model_<stage>` and `model_<type>_<stage>`, and the same slot keys in `account.stage_models`.
  Most specific wins: the plan's own model, the workspace's for that kind, the workspace's for every plan, the
  installation's for that kind, the installation's for every plan (`store::merge_models`). A run flattens it for its
  own kind and pins it (`agent::models_for_plan_type`); a draft asks `agent::draft_model_for(kind)`. Deciding what
  kind a brief is, and plan chat, use the general draft model: the kind is not known yet. Outreach and the assistant
  belong to no plan and have no typed slots.
- Prices themselves cannot be fetched and are **unverified**; check the
  provider's page before trusting the admin's margin column. A model from no
  known family shows "price unknown" rather than a wrong number.

## Web search through an API (`cmd/src/websearch.rs`)

Our own loop can search through **Brave Search's API** instead of opening Google/Bing in
the run's browser: the `web_search(query, page)` tool in `direct/tools.rs` returns twenty (Brave's most per request)
results (title, link, snippet) as text, uses none of the page budget (it has its own
allowance, `search_allowance`), and never meets a bot wall. Only on `provider:model`
stages — the Cursor CLI searches as it always did.

- **Two providers** (`websearch::Provider`, admin → Models → Web search, `control_setting.web_search_provider`,
  read by each run at start like the switch; `HUNTWELL_WEB_SEARCH_PROVIDER=brave|serper` overrides it for one
  process): **Brave** (its own index, twenty results a request, $5 per 1,000) and **Serper** (`SERPER_API_KEY`,
  Google's results, **ten** a request because it charges by the ten, `HUNTWELL_SERPER_USD_PER_1000`, default 1). The
  switch needs the chosen provider's key. **A workspace is charged the same for a search whoever answers it**
  (`websearch::charge_micros`: the price on admin → Models → Web search, `control_setting.web_search_charge_usd_per_1000`,
  else `HUNTWELL_WEB_SEARCH_CHARGE_USD_PER_1000`, else 5; read as a run starts): the provider's own fee is only our
  cost, so on Serper the difference is margin. A Serper search is recorded on the trail as a Google results address
  (`start=` in tens). The tool and the prompts say "ten" or "twenty" from `per_page_word`. Adding one = a `Provider`
  variant, its request in `search`, its answer's shape in `hits_of`, its key in `config.rs` and `SHARED_SETTINGS`.
  `HUNTWELL_SERPER_API_BASE` is its stand-in (dev only; `a_search_asks_serper_the_documented_way`, ignored).
- **A key and a switch.** `BRAVE_SEARCH_API_KEY` (a config credential like the provider
  keys; passed to worker VMs in `SHARED_SETTINGS`) and admin → Models → **Web search**
  (`control_setting.web_search` = `on`, `/admin/api/websearch`). Read once per run at start
  (`websearch::set_enabled`), so a change applies to runs started after it — the point is
  to run the same plan both ways and compare. `HUNTWELL_WEB_SEARCH=on|off` overrides it
  for one process. Off, or no key, and nothing changes.
- **While on**, `browser_navigate` to a search engine's results page is refused (told to
  use `web_search`), and search and enrich prompts get `websearch::prompt_block`, which
  says how to read the plans' browser-era wording ("Google: …", "&start=20").
- **The trail is unchanged**: a search is recorded as a `search.brave.com` results URL
  (`websearch::trail_url`), so rotation, covered ground and the graph read it as a search.
- Titles and snippets are scraped text: tags stripped, `guard::sanitize_replayed`, only
  http(s) links. An error is said in our words, never the provider's body.
- Each search is a paid request: `execution.web_searches` counts them (0 = browser
  search), shown on the run's cost line. **Charged at cost, as tokens**: after each agent
  call `pipeline::agent_call` books `websearch::as_tokens(n, sell_rate)` input tokens (the
  tokens whose charge at the workspace's rate is the fee) with the fee as our cost, through
  `book_tokens` like any other usage — so the wallet, the token limit, run cost and the
  admin's margin all see it. The fee is `HUNTWELL_WEB_SEARCH_USD_PER_1000` (default 5).
- **Watching a run** (`BrowserView.tsx`): the live view has the run's steps down its left
  side as cards (`card`; a clicked card stays on screen with its details until "Back to live",
  and nothing scrolls or switches under the reader meanwhile; the run's notes to the model,
  like "page budget spent", never show: `plainWarning` in `RunActivity.tsx`), and a search made through the API is drawn where the
  page would be (the words, then the results), since no page is open while it happens. The
  results come from one log line per search (`websearch::log_line`, `⌕ results [[title, link]…]`,
  read back in `RunActivity.tsx`); they are scraped text, shown as text and never as links.
- `HUNTWELL_BRAVE_API_BASE` points it at a stand-in, honoured only with `HUNTWELL_DEV`
  (`websearch::tests::a_search_asks_brave_the_documented_way`, ignored: it sets env).

## Outreach (`cmd/src/outreach.rs`, `cmd/src/web/outreach.rs`, `pages/Outreach.tsx`)

Cold emails drafted to a prospect, a custom-columns result (`artifact_id`:
`outreach::recipient_from_record` reads it by column names — an Email-like
column, else any address in it, fills the To) or a hand-entered person —
drafted, never sent by Huntwell: the person sends them. The draft dialog's
buttons hand a draft over ready to send — Gmail and Outlook on the web
(compose links), the mail app (mailto), and LinkedIn (no compose link exists:
the body is copied and their profile, `outreach.recipient_linkedin` from
`outreach::linkedin_url`, or a people search opens). No mailbox is connected
and nothing is automated on LinkedIn — deliberately (its terms forbid it). One `llm` call per draft or
revision (no tools), model = admin stage **outreach** (`model_outreach`), else
the newest Claude Sonnet from Anthropic's live model list — never the plan
drafter's model. Cursor ids cannot serve it. Current Claude models reject
`temperature` (400); the Anthropic adapter drops it for them (`accepts_sampling`).
Billed to the workspace via `charge_account_usage`, after a credit check.
Product description and rules are per workspace (`outreach_profile`) — the
default. On top of it, a draft can be written to a *campaign*
(`store::Campaign`, `outreach::prompt`'s CAMPAIGN block: a brief, an optional
product that replaces the workspace's, rules that win where they differ):
- a saved profile (`outreach_design`, Outreach → Profiles) — belongs to no
  plan, picked for any draft (`design_id`), prospect or hand-entered;
- a plan's own design (`plan.outreach_*`, Edit tab), or the saved profile the
  plan uses (`plan.outreach_design_id`).
`store::outreach_campaign` is the one resolver: picked profile → plan's own →
plan's profile → workspace only. `outreach.design_id`/`plan_id` pin a draft so
revisions stay on it. The
footer is per person (`account.outreach_footer`) and appended by code, never
by the model. Every text change is a row in `outreach_version`. Scraped
prospect fields go through `outreach::scraped` (flattened, bounded, dropped if
`guard::reads_like_an_attack`) and are marked as data in the prompt.
Also on the signed API (`/v1/outreach*`, `public_api.rs`): the handlers call
the same `pub(crate)` functions in `web/outreach.rs` (`draft_new`,
`revise_draft`, `edit_draft`, `restore_draft`) with a `Writer` — the key's
maker (`api_key.created_by`), else the workspace owner. Plan-pinned keys are
refused. Keep app and API on those functions; never copy the logic.

## Chat (`cmd/src/chat.rs`, `cmd/src/web/chat.rs`, `pages/Chat.tsx`)

Someone asked a question instead of describing a search: it is answered in a conversation (rail → **Chat**,
`/app/chat`, `/app/chat/:id`). On the home page a prompt that reads as a question (`questions.ts` `readsAsQuestion`:
word patterns in the browser, like `peopleSearch.ts`) turns "Go now" into **Ask**, which hands it to the chat;
"Build plan" stays beside it and a chat has "Make it a search", so a wrong guess is one click.

- Tables `chat` / `chat_message`. A chat is its asker's alone: every store function takes the workspace **and** the
  person. A question is stored only with its answer; a failed call leaves nothing and charges nothing.
- Model = admin stage **chat** (`model_chat`, direct providers only; a workspace's own under Users → Models), else
  `chat::default_model`: the dearest family, among providers with a key, whose cost for ordinary chat
  (`chat::blended`, three parts read to one written) is within `DEFAULT_MAX_COST_USD_PER_MTOKEN` ($1), from the
  adapters' price tables (unverified). None fits or no key: `/api/chat` says `ready: false`.
- One call an answer, no streaming. Its only tool is `web_search`, offered when the installation's web search is on
  and the provider has a key (read from `control_setting` per request: the website has no run to have read them);
  at most `MAX_SEARCHES` (4), through `websearch::search_once` (nothing remembered, nothing counted for a run).
  It opens no pages and touches nothing in the workspace. Results are told to the model as data.
- Billed like outreach: needs the plans cap and credit, `CHAT_QUESTIONS` (30 a minute a person),
  `charge_account_usage` for the tokens, and each search as tokens at the Models page's search price.
- Answers are Markdown, rendered by `report::to_html` on the server (raw HTML escaped, links only to the web).
  Only the newest 60,000 characters of a chat are sent; a chat stops at 200 turns.

## Email finder (`cmd/src/emailfinder.rs`, `cmd/src/web/emailfinder.rs`, `pages/EmailFinder.tsx`)

A module (`email_finder`, admin → Users → Modules; rail → **Email finder**, `/app/email-finder`): a name and a
company's website in, the person's likeliest address out. **The one place an address may be constructed**, so the
answer always carries how it was arrived at and is kept in its own table (`email_guess`), never written into a plan's
results; everything a run stores is still found-only.

- **Read the site** (`read_site`): the home page and what it links to, people pages first (`rank`), at most
  `MAX_PAGES` (30) in `READ_FOR` (25s), five at a time, over `thrift::page::fetch` (its SSRF guards, HuntwellBot).
  Kept an hour per host in the website's memory. The mail domain is the site's own, the one it is a subdomain of, or
  another that two of its addresses share (`mail_domain_of`). A mail provider (gmail.com) is refused.
- **Find the pattern** (`classify`, `build`): an address a name on the site builds (`jdoe@` where a page says "Jane
  Doe") shows the pattern; shared inboxes show nothing. **A pattern counts when both parts of a name prove it, or two
  addresses show it**: one `grants@` beside "Grants Programme" or one `python-announce@` cost three paid checks each
  on the first real run.
- **Check with NeverBounce** (`decide`; `NEVERBOUNCE_API_KEY`, website only; `GET /v4.2/single/check`, the key in the
  query as their API takes it, so errors are reported `without_url` and a refusal by its status word only): the
  person's own published address first, then the site's patterns, then `PATTERNS` in order, at most `MAX_CHECKS` (6)
  in `CHECK_FOR` (45s; the request must end before a proxy's 100s). A catch-all domain ends the asking after one
  check, as does a failed check or two with no answer. Confidence: `verified` (NeverBounce says it exists), `found`
  (on their site, unconfirmed), `likely` (the site's pattern, unconfirmed), `guess` (a common pattern, unconfirmed),
  `none`. The answer comes with the best `TOP` (5) addresses still possible (`Guess::guesses`, `ranked`: a confirmed
  one first, then the candidates in order, each marked with what NeverBounce said or `unchecked`), for when the first
  bounces. **An address NeverBounce says does not exist is never offered**, in the headline or the list. A domain with no mail server
  (`deliverable::cannot_receive`) is asked nothing.
- Needs the plans cap and credit; `EMAIL_LOOKUPS` (20 a minute a workspace). Each check is charged as tokens at the
  workspace's rate (`HUNTWELL_EMAIL_CHECK_CHARGE_USD_PER_1000`, default 10) with NeverBounce's fee as our cost
  (`HUNTWELL_NEVERBOUNCE_USD_PER_1000`, default 8, unverified); reading the site is free. History is the workspace's.
- `HUNTWELL_NEVERBOUNCE_API_BASE` points it at a stand-in, honoured only with `HUNTWELL_DEV`.

## Slack (`cmd/src/slack.rs`, `components/SlackSettings.tsx`, `slack_outbox.sql`)

Per plan: an incoming webhook posts each run's **new** rows to a channel.
Layout `auto` = up to `slack_limit` rows in one post, past it a summary + a
"View all" link to the plan; `all` = every row over several messages (capped).
Webhooks cannot attach files, so there is no CSV in Slack by design.

- The run only queues (`store::queue_slack_post`, in `pipeline::announce_new`);
  the **notification service** renders from rows first seen in
  `[since, created_at]` and sends. Workers hold neither the seal key nor
  `HUNTWELL_PUBLIC_URL`, so they cannot send it themselves. A multi-message
  post resumes from `parts_sent` on retry.
- The webhook is sealed (`signing::seal_secret`); the browser only ever gets
  `slack::hint`. `slack::validate_webhook` (https, exactly `hooks.slack.com`,
  `/services/…`, no port/userinfo/query) is the SSRF defence, and it runs on
  save *and* on open. No redirects are followed.
- Everything posted is scraped data: `slack::escape` everything, and a URL
  becomes a link only if `safe_url`. No unfurling.
- A permanent Slack refusal is written to `plan.slack_last_error` and shown in
  the plan's settings; transient ones retry with the mail backoff.

## Mail (`cmd/src/mail.rs`, `notification.rs`, `mail_outbox`)

Everything is queued (`store::queue_mail`) and the **notification service**
sends it through Resend (`RESEND_API_KEY`, `HUNTWELL_MAIL_FROM` on a domain
verified in Resend); without a key it is logged, not sent. A link is built
with `mail::link_base()`: `HUNTWELL_PUBLIC_URL` where the process has it, else
`mail::PUBLIC_URL_MARK`, which the service fills in at send — workers never
have the URL (a run's "new results" alert used to be dropped there, silently).
No URL on the service either → the mail is held with that reason on its row.
`dev.sh` sets `http://localhost:$UI_PORT` when global has none.
A run's alert (`mail::new_records`) shows its new rows as cards
(`mail::AlertCard`, ≤ 10, ≤ 8 columns each, labels over values so a phone
never scrolls sideways); everything in a card is scraped, so escaped, and a
value is a link only if `safe_url`/`safe_email`. `cargo test dump_mail_samples
-- --ignored` writes every message to `cmd/target/mail-samples/` to look at.

## Billing rate

Customers pay per million billable (input + output) tokens. The rate is the
workspace's own `account.sell_usd_per_mtoken` when an operator set one (admin →
Users → Rate), else `HUNTWELL_SELL_USD_PER_MTOKEN` (default $1, the price the Pricing page quotes from `/api/auth/config`). Always price
through `store::sell_rate` / `effective_sell_rate` — never read the config rate
directly — so the wallet debit, the live limit, run costs and the admin's
Charged column agree. A change applies to tokens billed from then on.

Credit lands through `store::apply_credit` only: `apply_credit_purchase`
(Stripe / local mock) or `apply_credit_grant` (admin → Users → Credits → Add;
`credit_purchase.kind='grant'`, never revenue). It returns `false` for a
`payment_ref` already applied; only a `true` calls
`billing::announce_credit`, which queues the owner's "credit added" email —
so a retried payment or repeated webhook never credits or emails twice.

**Free credit runs without a card.** A workspace an operator granted credit
to (`kind='grant'`) may run with no card while it has credit left
(`store::spends_free_credit`, checked in `runner::start`); once spent, the
card is asked for, with "your free credit is used up". `/api/billing` says
`card_required` / `free_credit` / `free_credit_spent` — the UI gates on
`card_required`, never on `has_card`.

Auto-reload (`billing.rs`, "auto-reload"; `AutoReloadCard.tsx`): when spendable
credit falls below `auto_reload_below_micros`, the **website's** loop
(`spawn_auto_reload`, 20s, the only process with the Stripe key) charges the
saved card off-session and credits it as `kind='auto'`. Only with a recorded
agreement (`auto_reload_agreed_at/by`, `auto_reload_terms` = `AUTO_RELOAD_TERMS`;
the wording is in `AutoReloadCard` — change both, bump the version); any change
to the numbers asks again. Claims are atomic with a lease; the Stripe
idempotency key is `huntwell-auto-{account}-{n}`, so a retry is the same
charge. At most `AUTO_RELOAD_MAX_PER_DAY` (3) per 24h. A card error or a
bank wanting 3-D Secure turns it off and emails the owner; removing the card
turns it off.

## Spending less (`cmd/src/thrift/`)

Code that does work an agent would otherwise be paid to do. One rule for every
piece: **when in doubt, do what the run did before** — a page that will not
fetch, data that does not parse, a match that is not certain all fall through to
the agent. Nothing here may be site-specific; rules are about standards
(schema.org), tree structure, or evidence the plan itself produced.

- `structured` — a row's page is read over HTTP; schema.org/Open Graph values fill blank
  columns and are handed to the enrich agent as a head start (sanitised by `guard::sanitize_replayed`).
- `trim` — a thread in the run process watches the browser tools' snapshot directory
  (`browser::output_dir()`, per process) and rewrites each `.yml` before the agent's next
  turn reads it. Nothing sits between the agent and its tools. Never cuts `main` content
  or a clickable ref.
- `watch` — a *scheduled* artifacts run is skipped when its proven listing pages show no new
  link; never more than `HUNTWELL_WATCH_MAX_SKIPS` (2) in a row. `execution.skipped_reason`.
- `twins` / `filters` — before enrich: the same listing on another site, and rows outside a
  column's `min`/`max` (set at draft time only from limits the brief states).
- `contact` — before an enrich call for a row with no address of the person's own, the row's
  page and up to two same-site contact/about/team pages are read over HTTP and the addresses
  on them handed to the agent with the page each is on. Never filled in by code: whose
  address it is stays the agent's call. Reads Cloudflare-protected addresses (`data-cfemail`).
- **A run works one site at a time** (`pipeline::Search`, `keep_prospects` / `keep_artifacts`):
  search a site, look its rows up, store them, then the next site — so results land early and
  a run that has met its target never opens the sites left. Within a batch, rows that already
  meet the must-haves are looked up first. Rows a run did not get to (target met, or more
  found than asked for) are saved in `candidate` (`store::CANDIDATE_DAYS`, keyed to
  `plan_shape`: an edited plan ignores its old self's rows) and looked up first by the next
  run, before any search. An enrich call has a page allowance too (`store::effort_enrich_pages`).
- **A site a search opened for nothing is not opened again** (`pipeline::passed_hosts`, `passed_over.sql`, prospect
  plans): after each search call, the sites it opened that none of its rows mention are remembered for
  `TURNED_AWAY_DAYS` under the `plan_shape` (the last site opened is left out: the call may have run out of pages on
  it; a call that errored records nothing). The next call is told (`passed_over_block`) and `prospect_known` answers
  `checked_before` for their addresses. Run 127 opened one firm's site in all three searches and never returned it:
  the trail held the address, nothing held the verdict. Directories land in the list too, so it is only ever advice:
  never refuse a page because of it.
- **The search builds the list, the lookup fills it in** (`pipeline::FIND_BLOCK`, appended last to
  every search prompt when the plan has a lookup step): at most one page and two searches per
  candidate, other columns left blank. Without it a model researches its first candidate for the
  whole call (run 113: 25 searches, one row) and the lookup repeats the work.
- **The loop's turn limit follows the allowances** (`direct::turn_limit`: pages + searches
  allowed + 20, between 40 and 140), so it cannot bite before they do. At the limit the tools
  close (`Tools::close`) and the model gets three turns to answer; then the stage fails.
- **A run that is spending without finding stops itself** (run 115: 30 lookups, 6M tokens, one row kept). Three guards,
  all ending the run as `succeeded` with what it found, and `execution.stopped_reason` / `stopped_note` saying why:
  - `pipeline::yield_stop`: once 8 lookups are paid for and fewer than 1 in 5 were kept (15 and 1 in 10 where only a
    personal email counts), the batch stops, the rows not reached are saved as candidates, and the run ends `low_yield`.
    The plan's page shows it (`StoppedEarly.tsx`) with "Change must-haves" and "Continue anyway", which starts a run with
    `keep_going` (also a `/v1` parameter) that never stops for this.
  - `pipeline::token_cap`: a run with no `max_tokens` stops at `DEFAULT_TOKEN_CAP` (5M tokens, about $5: what nobody
    minds having spent on a run that came back short), whatever its kind, target or effort; `max_tokens: 0` is no
    limit, chosen. `DEFAULT_TOKEN_LIMIT` in `api.ts` mirrors it for the run dialog: change both.
  - Searches are fewer (each is a paid request): a call may make as many as it has pages (it was twice; a search now
    returns 20 results); the same words asked again in a run are answered from memory with no second request
    (`websearch::SEEN`, in memory only: **Brave's terms forbid storing or caching results beyond transient storage, so
    there is no cache across runs**); a search the plan's runs made in the last 14 days is not run again by a search
    call (`websearch::set_earlier` from our own `search_query` record; lookups are never refused); every search and
    lookup is told to skip company-registry checks (`pipeline::NO_REGISTRY`, and the drafter no longer writes them);
    and a row the search brought back already meeting the must-haves is kept without a lookup
    (`HUNTWELL_THRIFT_OFF=skip_lookup` turns that off).
  - Lookups are shorter: as many API searches as pages (`store::effort_enrich_searches`, it was twice), `LOOKUP_BLOCK`
    tells every lookup to answer once it has what it was asked for, and a site that failed to load is not opened or
    searched for again in that call (`Tools::dead`; a failed load no longer uses a page).
- `rounds` — the search is one agent call per named site instead of one long conversation
  (`pipeline::Search`). The page budget comes from the plan's `effort`
  (`store::effort_pages`), and the prompt block is written as work to get through, not as
  limits to avoid — the first version was all brakes and a fast model did one page and
  stopped. `direct::context::Ground` carries a line-each record of searches run and pages
  opened, which survives compaction so a round does not re-tread itself.
- **What a turn re-reads is the bill** (runs 113 to 130: nine tenths of billed input came from turns that read the
  whole conversation again at full price; a turn the provider's cache covers costs about 2k tokens). Four rules in
  `direct/`, all for that:
  - Old pages and search results are reduced to a line **a batch at a time** (`context::compact`, six stale results
    or 120k characters, `HUNTWELL_CONTEXT_BATCH`), pages and searches together. Reducing one rewrites the middle of the
    conversation and everything after it is read fresh, so every turn used to be a re-read. On Anthropic the batch is 1:
    our requests there mark only the instructions and tools for caching, so a longer conversation would only cost more.
  - **A page comes in parts** of `HUNTWELL_PAGE_CHARS` (24,000, about 6k tokens; at most six), cut between elements;
    `browser_more` gives the next, with no browser call (`Tools::rest`). One page was 88k tokens on seven turns.
  - **One `web_search` call can carry five searches** (`queries`; fanned out in `direct::run`, so each is still logged,
    counted against the allowance and recorded on the trail as its own search). The same words twice in one call are
    refused.
  - A search result list shows a snippet for its first eight results and a title and link for the rest
    (`websearch::render`); two lists stay in view.
- **A lookup is first tried from the site's own pages** (`pipeline::short_lookup`, piece `short_lookup`): the pages
  `thrift::contact::read` already fetched go to the lookup model as text (`thrift::page::text`) in one reply with no
  browser and no tools. Kept only when the row then meets the plan's must-haves (the callers' `enough`), so only on
  plans with must-haves and `provider:model` stages; anything less leaves the row untouched and the agent looks as before.
- **The Jev layer, per workspace** (`cmd/src/jev.rs`; an experiment). TypeSafe's Jev answers a typed question with
  a probability or one of the options given and nothing else (no text, no tools), so it replaces no stage: it decides
  what is worth the model's time. On for a workspace with the **`jev` module** ("Jev layer", admin → Users → Modules;
  read once as a run starts, so other workspaces' runs are untouched; `HUNTWELL_JEV=on|off` for one process; needs
  `TYPESAFE_API_KEY`). Five pieces, each held off by `HUNTWELL_JEV_OFF=skip,pick,rank,results,page`:
  - `skip`, `pick`, `rank` come from **one reading of a candidate's own site** (`pipeline::jev_site`: the pages
    `thrift::contact::read` fetched, one request, two questions), only where an email is what keeps a row
    (`email_is_required`: not "any of these" with a phone or LinkedIn ticked). **skip**: under `jev::skip_below` (0.2)
    that the pages publish a person's email (a shared inbox counts only where the plan keeps one, `jev_question`),
    the lookup is not made and the must-haves turn the row away as usual. **pick**: asked which of the addresses
    *code* read off the pages is the person's own (never an address that is not there); at `jev::PICK_AT` (0.85) it
    goes in the row's email column and, only if the row then passes the caller's `enough`, there is no lookup
    (`jev_fill`). **rank**: before a batch is cut to what the run looks up, up to 24 candidates are read and scored
    (`jev_rank`, six at a time) and worked likeliest first, after the existing order (must-haves met, publishes-own);
    what was read is kept for each one's lookup (`JEV_PREPARED`), so nothing is fetched or asked twice.
  - `results` (`jev::sift`, in `web_search`): results plainly unrelated to the task (under `jev::drop_below`, 0.1) are
    left out of the list the model reads, never below three, likely ones first. `page` (`jev::page_adds_nothing`, in
    `browser_navigate` only): a page with nothing for the task is one line ("Not shown") and stays a `browser_more`
    away. Both judge against `jev::purpose`, set by the pipeline around a search or lookup call and empty otherwise.
  - Any doubt does what the run did before: no key, an error, an answer over 8 seconds, a missing score. A lookup
    Jev spared was not paid for, so it does not count toward `yield_stop` (`JEV_SKIPPED`). Every decision is a log
    line starting `  jev        `. Page text goes to TypeSafe.
  - **What Jev reads is charged to the workspace** (`pipeline::book_jev`, after each model call and each site
    reading): `jev::charge_micros`, the price on admin → Models → Jev layer (`control_setting.jev_charge_usd_per_mtoken`;
    empty = at cost, 0 = free), as tokens at the workspace's rate like a search, with TypeSafe's fee as our cost.
- `HUNTWELL_THRIFT_OFF=trim,watch,…|all` switches pieces off. Our own fetches obey
  `guard::host_may_be_fetched` and the download SSRF guards, and identify as HuntwellBot.

## Ports (default instance; `INSTANCE=name` adds a stable offset)

PG 6511 · API 8611 · Admin 7611 · UI 5611 · MinIO 9611 (console 9612) · Chrome DevTools 20611 + account_id

## Editing a plan's columns (`web/api.rs` `column_edit`, `PlanSettings.tsx`)

Each column keeps what the person said goes in it (`FieldSpec.note`, set by
`columns_to_schema`); the planner reads it, a rebuild reuses it, and the Edit
tab shows the same `ColumnsEditor` as the home page (drag to reorder,
multi-line descriptions). Saving: the same columns in a new order are applied
in place, keeping each column's spec (no rebuild); added, removed, renamed or
redescribed columns are refused unless `rebuild` is on, and rebuild from them
(and mark the plan's columns the person's own). Results are keyed by column
name, so a renamed column is empty for rows found before.

## Admin sign-in survives a deploy (`admin/api.rs` `start_session`, `admin_session.sql`)

An operator's session is a row in `admin_session` (the SHA-256 of the cookie's token, the email, an expiry of
`SESSION_HOURS`, 24), not only the map in memory: `session_email` asks the map first and the table on a miss, so a
restarted admin still knows who is signed in. Sign-out deletes the row. The map stays as the cache (and is what the
tests fill).

## Admin → Schedule (`admin/api.rs` `schedule` / `schedule_view`)

Every scheduled plan in the installation and its runs in the next 24h / 3d /
7d, as a list and a Gantt timeline. Run times come from
`store::fires_between`, which steps `next_fire` — the scheduler's own rule
(account timezone, chosen days) — so the page cannot disagree with the
scheduler. A bar's length is the plan's average over its last ten finished
runs, else a default for its effort (quick 5m, normal 15, thorough 30,
exhaustive 60). The "runs at once" strip and the peak are held against
`store::run_capacity` (local pool children + running worker VMs' slots).

## Admin → Debugger (`admin/debug.rs`, `admin/api.rs` `debug_run`, `store::debug_bundle`)

How one run went, as one document, for working out where a plan goes wrong: the run, the
plan as configured (prompts included), the settings in force, the rows it kept and turned
away, the trail it recorded, the log, and a **digest** of the log (`debug::digest`: agent
calls with what each did and cost, searches, pages opened, lookups, kept / not kept with
reasons, problems). `plan_runs` carries the same measures for the plan's last 12 runs, so a
run can be held against the others after a change. The page (`#/debug/{run}`) is drawn from
that document and **Export** saves it (`huntwell-run-N-debug.json`). The digest is a reading
of the log's own lines, never a second record: change a line the pipeline prints and its
pattern in `digest` (and in `RunActivity.tsx`) goes with it. Unscoped by account, like the log
viewer; the file holds a customer's prompts and results, and no secrets.

## Operating a workspace's plan for them (`admin/api.rs` `stop_execution`, `put_plan_require`, `run_plan`)

Admin → Logs lists **every workspace's plans** (`store::admin_plans`, searchable by plan, account, name or email;
Users → Plans opens it filtered to one workspace). A row opens the plan (`#plandlg`): must-haves, **Settings**
(`put_admin_plan`: target, effort, rounds, schedule on/off and the search and lookup prompts, through the plan's own
`validate_plan`; from its next run; an edited search prompt is a new `plan_shape`, so saved candidates are dropped),
Run plan and Stop run. The debugger's run page has the same must-haves, Run plan and Stop run:
**Must-haves** (the workspace's own choice, ticks and all/any, `PUT /admin/api/plans/{id}/require`, from the plan's
next run), **Run plan** (`runner::queue`: every check a run of theirs passes, card and credit included, then a `queued`
row that the placement loop or the website's local queue starts; billed to them; trigger `support`, shown as "Huntwell
support") and **Stop run**. The admin's `hidden` buttons rely on `[hidden]{display:none!important}` in `ui.rs`.

An operator stops a customer's run from its log dialog or the debugger. It is **not** a cancel: `execution.stop_requested` is set, the
run reads it itself (every 4s), stops the way its token limit stops it (the agent ends at its next turn, people not yet
looked up are saved as candidates) and finishes `succeeded` with what it found. `stopped_reason` is `operator`, which the
customer's pages do not show: to them it is an ordinary finished run. A run still queued has nothing to keep and ends
`cancelled` where it waits. `cancel_requested` remains the customer's own Stop (process killed, `cancelled`).

## Plan kinds

`Plan.Kind` decides what a run produces; `store::PlanKind` + `store::plan_ready`
are the single source of truth (API, runner and pipeline all call the latter —
do not re-derive the rules):

- `prospects` (default) — people/companies via the `*Tmpl` mapping → `Prospect`
- `artifacts` — custom-schema rows from `FieldsSchemaJson` → `Artifact`
- `report` — one Markdown document about `Subject` → `Report`; read in-app,
  PDF via the browser's own print (`/api/reports/{id}/print`). No server-side
  PDF renderer, deliberately: worker VMs have no Chrome.
  What a report covers is written per plan by the drafter; nothing about a trade or a regulator is in code. A
  report on a person stays professional unless the brief asks for personal details by name
  (`plan_chat::asks_for_personal_details`: word patterns, "everything about him" is not enough); then the drafter
  gets `PERSONAL_REPORT_GUIDE`: a Personal details section (home address, personal email and phone, published
  background) under the people-search limits (found-only and cited, two matching details before anything is
  attached, no data brokers, no minors, no sensitive kinds).
  **The limits on a report about a person are held at the run, not left to the plan's prompt** (which the customer
  can edit): `pipeline::person_rules` is appended to every report prompt after the plan's own words. Without the
  `creeper` module (`store::MODULE_CREEPER`, admin → Users → Modules; licensed investigators and government only, by
  policy): no people-search or data-broker sites, no relatives, no personal finances or politics, a home address only
  where the plan asks. With it: those are allowed, and the drafter writes a full background
  (`CREEPER_REPORT_GUIDE`; `PlanDraftRequest.creeper` is set by the server from the account's row, again in the
  planning service). Never lifted by any module: found-only and cited, two matching details, nothing about anyone
  under 18, no health, religion or ethnicity. Do not add a switch for those.
  A creeper report is its own kind of plan for model choices (`creeper.draft`, `creeper.scrape`; see "Model providers").
- `assets` — files found about `Subject` → `Asset` rows + bytes in the object
  store (`objstore.rs`: S3/MinIO, falling back to a data-dir directory that
  only works on one machine). Downloads go through `assets.rs`, which is where
  the SSRF and size guards live.

**Runs.** A workspace may run many plans at once; only the same plan twice is
refused (runner check + `execution_one_active_per_plan_idx`). With no room a
run waits `queued`: pool dispatch → the admin's placement loop starts it when a
slot frees; local dispatch → `runner::spawn_local_queue` starts it when a run
ends (`HUNTWELL_LOCAL_MAX_RUNS`, default 4; an account's runs take turns when
they share a local Chrome, i.e. without Browserbase). Queued runs can be
cancelled. Credits stay safe: debits are atomic and capped at the wallet.

**One run, one process, and a run that is over has none** (2026-12-19: a run read "cancelled" and kept working, and
could not be stopped). The run's process takes its run before anything else (`store::take_execution`,
`execution.process_taken_at`): a second process for the same run, or one started after a cancel, exits `NOT_MINE`
(75) and the supervisors leave the row alone for that code. While it works, the run reads its own row every 4s
(`watch_for_stop`) and ends itself when the row was ended elsewhere, so a cancel holds even when whoever should have
killed the process could not (a website restarted since, a supervisor that lost the database).
**A run's group is signalled with the system call** (`runner::signal_group`, `libc::kill`), never the `kill` program:
run 184's worker saw the cancel nine seconds in, ran `kill -TERM -<pid>`, nothing died and nothing said so. The worker
now sends TERM, keeps waiting on the child, and sends KILL every `KILL_AFTER` (5s) until it is gone, writing each
attempt and any error to the run's log.

`./dev.sh` starts the notification service (mail is logged without a
provider; Slack posts are delivered). When the operators' Cognito pool is set
(`ADMIN_COGNITO_USER_POOL_ID`/`_CLIENT_ID`) it also starts the admin control
plane with a process-backed local worker pool (`HUNTWELL_LOCAL_POOL`, default
2) and runs the server with `RUN_DISPATCH=pool`; without that pool the admin
still starts (dev sign-in: email `test`, no password) and runs are `RUN_DISPATCH=local`.
