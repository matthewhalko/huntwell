// The Apply tab's rules, with no browser in them (so they can be tested with
// node): what a profile holds, which entry a form's field is asking for, and
// which of a choice's options says the same thing as the profile.
//
// A field is matched here first, by its own markup and its label's words: no
// model, no credit. Only what is left over is sent to the server
// (`/ext/v1/apply/match`, which is given labels and never the profile).

/// The profile: [key, what the panel calls it, group]. The first two groups
/// are read off the resume; "Your answers" are only ever typed by the person.
/// The keys are the server's (`cmd/src/apply.rs` `FROM_RESUME`, `FROM_PERSON`).
export const PROFILE = [
  ['first_name', 'First name', 'About you'],
  ['last_name', 'Last name', 'About you'],
  ['email', 'Email', 'About you'],
  ['phone', 'Phone', 'About you'],
  ['address', 'Street address', 'About you'],
  ['city', 'City', 'About you'],
  ['state', 'State / region', 'About you'],
  ['postal_code', 'Postal code', 'About you'],
  ['country', 'Country', 'About you'],
  ['linkedin', 'LinkedIn', 'About you'],
  ['github', 'GitHub', 'About you'],
  ['website', 'Website', 'About you'],
  ['current_company', 'Current company', 'Work and study'],
  ['current_title', 'Current title', 'Work and study'],
  ['years_experience', 'Years of experience', 'Work and study'],
  ['school', 'School', 'Work and study'],
  ['degree', 'Degree', 'Work and study'],
  ['field_of_study', 'Field of study', 'Work and study'],
  ['graduation_year', 'Graduation year', 'Work and study'],
  ['skills', 'Skills', 'Work and study'],
  ['summary', 'Summary', 'Work and study'],
  ['work_authorization', 'Authorized to work', 'Your answers'],
  ['needs_sponsorship', 'Needs visa sponsorship', 'Your answers'],
  ['salary_expectation', 'Salary expectation', 'Your answers'],
  ['notice_period', 'Notice period / start', 'Your answers'],
  ['willing_to_relocate', 'Willing to relocate', 'Your answers'],
]

/// Entries answered yes or no.
export const YES_NO = ['work_authorization', 'needs_sponsorship', 'willing_to_relocate']

export const KEYS = [...PROFILE.map((p) => p[0]), 'full_name']

const flat = (s) => String(s || '').replace(/\s+/g, ' ').trim()

/// A question only the person may answer, whatever a match says: who they are
/// in the ways the law protects, identity numbers, secrets, and consent. The
/// server holds the same rule (`apply::never`).
export function never(label) {
  const l = flat(label).toLowerCase()
  const WORDS = [
    'gender', 'sex', 'pronoun', 'race', 'racial', 'ethnic', 'hispanic', 'latino', 'veteran', 'military status', 'disab', 'sexual orientation',
    'lgbt', 'transgender', 'religio', 'marital', 'date of birth', 'birth date', 'birthday', 'dob', 'age', 'social security', 'ssn',
    'national insurance', 'national id', 'passport', 'driver', 'tax id', 'password', 'criminal', 'convict', 'felony', 'i agree', 'i consent',
    'i certify', 'signature',
    // Whether the applicant is a person, or had a machine's help.
    'ai', 'llm', 'bot', 'robot', 'human', 'chatgpt', 'artificial intelligence', 'language model', 'captcha',
  ]
  const words = l.split(/[^a-z0-9]+/).filter(Boolean)
  return WORDS.some((w) => (w.length <= 4 ? words.includes(w) : l.includes(w)))
}

/// The browser's own names for what a field holds (`autocomplete`).
const BY_AUTOCOMPLETE = {
  'given-name': 'first_name',
  'additional-name': null,
  'family-name': 'last_name',
  name: 'full_name',
  email: 'email',
  tel: 'phone',
  'tel-national': 'phone',
  'street-address': 'address',
  'address-line1': 'address',
  'address-level2': 'city',
  'address-level1': 'state',
  'postal-code': 'postal_code',
  country: 'country',
  'country-name': 'country',
  organization: 'current_company',
  'organization-title': 'current_title',
}

/// Label words, first match wins: the specific before the general ("LinkedIn
/// URL" before "URL", "first name" before "name").
const BY_WORDS = [
  [/\b(linked ?in)\b/, 'linkedin'],
  [/\bgit ?hub\b/, 'github'],
  [/\b(portfolio|personal (web)?site|website|web site|blog)\b/, 'website'],
  [/\b(first|given|fore) ?name\b|\bfname\b/, 'first_name'],
  [/\b(last|family|sur) ?name\b|\blname\b/, 'last_name'],
  [/\b(full|legal|your|candidate|applicant) name\b|^name\b/, 'full_name'],
  [/\be-?mail\b/, 'email'],
  [/\b(phone|mobile|cell|telephone)\b|\btel\b/, 'phone'],
  [/\b(street address|address line ?1|address ?1|mailing address|home address)\b|^address\b/, 'address'],
  [/\b(city|town)\b/, 'city'],
  [/\b(state|province|region|county)\b/, 'state'],
  [/\b(zip|postal|post) ?(code)?\b|\bpostcode\b/, 'postal_code'],
  [/\bcountry\b/, 'country'],
  [/\b(current|present|most recent|latest) (company|employer|organi[sz]ation)\b|^(company|employer)( name)?$/, 'current_company'],
  [/\b(current|present|most recent|latest) (job )?(title|position|role)\b|^(job )?title$/, 'current_title'],
  [/\byears? of (professional |relevant |work )?experience\b|\bexperience \(years\)/, 'years_experience'],
  [/\b(school|university|college|institution)\b/, 'school'],
  [/\b(degree|qualification|level of education|highest education)\b/, 'degree'],
  [/\b(field of study|major|discipline|area of study)\b/, 'field_of_study'],
  [/\bgraduat(ion|ed|ing)\b.*\b(year|date)\b|\byear of graduation\b/, 'graduation_year'],
  [/\b(sponsor(ship)?|visa)\b/, 'needs_sponsorship'],
  [/\b(authori[sz]ed|authori[sz]ation|eligible|eligibility|legally|right) to work\b|\bwork (authori[sz]ation|permit|eligibility)\b/, 'work_authorization'],
  [/\b(salary|compensation|pay|remuneration)\b.*\b(expect|desired|requirement|range)|\b(expected|desired) (salary|compensation|pay)\b/, 'salary_expectation'],
  [/\bnotice period\b|\b(earliest|available|availability).*\b(start|date)\b|\bwhen can you start\b|\bstart date\b/, 'notice_period'],
  [/\b(relocat(e|ion))\b/, 'willing_to_relocate'],
  [/\bskills\b/, 'skills'],
  [/\b(professional )?summary\b|\babout (you|yourself)\b|\bbio\b/, 'summary'],
]

/// Labels that read like one of the above but are asking something else.
const NOT_OURS = /\b(reference|referee|referr|emergency|manager'?s?|supervisor|recruiter|hiring|previous|former|past|cover letter|how did you hear|why|describe|tell us|explain|confirm (your )?e-?mail|verify)\b/

/// Which profile key a field asks for, from its own markup and its label;
/// null when that cannot be told here.
export function guessKey(field) {
  const label = flat(field.label).toLowerCase().replace(/[*:]+/g, ' ').replace(/\(required\)|\(optional\)/g, ' ').replace(/\s+/g, ' ').trim()
  if (never(label)) return null
  const ac = flat(field.ac).toLowerCase().split(' ').pop()
  if (ac && ac in BY_AUTOCOMPLETE && !NOT_OURS.test(label)) return BY_AUTOCOMPLETE[ac]
  if (field.kind === 'email' && !NOT_OURS.test(label)) return 'email'
  if (field.kind === 'tel' && !NOT_OURS.test(label)) return 'phone'
  // A long question is a question, not a detail to copy in.
  if (label.length > 90 || NOT_OURS.test(label)) return null
  for (const [re, key] of BY_WORDS) if (label && re.test(label)) return key
  // The field's own name, where the label said nothing ("applicant[first_name]").
  const name = flat(field.name).toLowerCase().replace(/[^a-z0-9]+/g, ' ').trim()
  if (name && name.length < 40 && !NOT_OURS.test(name)) for (const [re, key] of BY_WORDS.slice(0, 13)) if (re.test(name)) return key
  return null
}

/// Does this file box want the resume? (Not a cover letter, a photo or a transcript.)
export function wantsResume(field, onlyFile) {
  const l = (flat(field.label) + ' ' + flat(field.name)).toLowerCase()
  if (/\b(cover|letter|photo|picture|avatar|transcript|portfolio|certificate|reference|id|passport|licen[cs]e)\b/.test(l)) return false
  return /\b(resume|résumé|cv|curriculum)\b/.test(l) || onlyFile
}

/// What the profile holds for a key; '' when it holds nothing.
export function valueFor(profile, key) {
  const p = profile || {}
  if (key === 'full_name') return flat([p.first_name, p.last_name].filter(Boolean).join(' '))
  return flat(p[key])
}

const YES = /^(y|yes|true|i am|i do|i will|i would)\b/
const NO = /^(n|no|false|i am not|i do not|i don'?t|i will not|i won'?t|i would not)\b/

const COUNTRIES = [
  ['united states', 'united states of america', 'usa', 'us', 'u.s.', 'u.s.a.', 'america'],
  ['united kingdom', 'uk', 'u.k.', 'great britain', 'britain', 'england'],
  ['united arab emirates', 'uae'],
  ['netherlands', 'the netherlands', 'holland'],
  ['germany', 'deutschland'],
  ['south korea', 'korea, republic of', 'republic of korea'],
]

/// The same thing said another way: "US" for "United States".
function aliases(value) {
  const v = value.toLowerCase()
  return COUNTRIES.find((group) => group.includes(v)) || [v]
}

/// Which of a choice's options says what the profile says; null when none
/// plainly does (the person then picks).
export function chooseOption(options, value, key) {
  const want = flat(value).toLowerCase()
  const opts = (options || []).map(flat).filter(Boolean)
  if (!want || !opts.length) return null
  const low = opts.map((o) => o.toLowerCase())
  const names = aliases(want)
  let i = low.findIndex((o) => names.includes(o))
  if (i >= 0) return opts[i]
  if (YES_NO.includes(key) || YES.test(want) || NO.test(want)) {
    const yes = YES.test(want)
    if (!yes && !NO.test(want)) return null
    const hits = low.map((o, k) => ((yes ? YES : NO).test(o) ? k : -1)).filter((k) => k >= 0)
    // Exactly one option that says yes (or no); two is a question with more to it.
    return hits.length === 1 ? opts[hits[0]] : null
  }
  // One option that holds the value, or that the value holds, as whole words.
  const whole = (hay, needle) => needle.length >= 2 && new RegExp(`(^|[^a-z0-9])${needle.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}([^a-z0-9]|$)`).test(hay)
  const hits = low.map((o, k) => (names.some((n) => whole(o, n) || whole(n, o)) ? k : -1)).filter((k) => k >= 0)
  if (hits.length === 1) return opts[hits[0]]
  // Years of experience against ranges: "5" picks "3-5 years" or "5+".
  if (/^\d+(\.\d+)?$/.test(want)) {
    const n = Number(want)
    i = low.findIndex((o) => {
      const range = o.match(/(\d+)\s*(?:-|–|to)\s*(\d+)/)
      if (range) return n >= Number(range[1]) && n <= Number(range[2])
      const plus = o.match(/(\d+)\s*\+|(?:more than|over)\s*(\d+)/)
      if (plus) return n >= Number(plus[1] || plus[2])
      const under = o.match(/(?:less than|under)\s*(\d+)/)
      return under ? n < Number(under[1]) : false
    })
    if (i >= 0) return opts[i]
  }
  return null
}

/// The words a remembered match is filed under: the site and the label.
export function memoKey(host, label) {
  return `${String(host || '').toLowerCase()}|${flat(label).toLowerCase().replace(/[*:]+/g, '').replace(/\s+/g, ' ').trim().slice(0, 120)}`
}

/// May the model type this into a form? Only something the profile holds: a
/// whole value, or the start or a part of one (to search a list with). It
/// can pick and place; it cannot write an answer of its own.
export function fromProfile(text, profile) {
  const t = flat(text).toLowerCase()
  if (t.length < 2) return false
  const values = KEYS.map((k) => valueFor(profile, k).toLowerCase()).filter(Boolean)
  return values.some((v) => v === t || (t.length >= 3 && v.includes(t)))
}

/// The model's last words on a job application: what it says tried to catch
/// or steer an AI, and what it left. Its words are shown as text.
export function verdict(text) {
  const traps = []
  const left = []
  for (const raw of String(text || '').split('\n')) {
    const line = flat(raw).replace(/^[-*•]\s*/, '')
    const t = line.match(/^TRAP:\s*(.+)$/i)
    const l = line.match(/^LEFT:\s*(.+)$/i)
    if (t) traps.push(t[1].slice(0, 240))
    else if (l) left.push(l[1].slice(0, 240))
  }
  return { traps: traps.slice(0, 12), left: left.slice(0, 40) }
}
