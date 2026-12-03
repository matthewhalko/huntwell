import { ContactField } from './api'

/// Whether a prompt reads as a search for people, told from its words alone,
/// in the browser, as it is typed: no request, no cost, instant. It decides
/// only whether to *offer* the must-have chips under the prompt; the server
/// still works out what the plan really is, and ignores a must-have the plan
/// cannot hold, so a wrong guess here shows or hides a row of chips and
/// nothing more.

/// Someone to reach: roles, professions, and the words for contact details.
const PEOPLE =
  /\b(people|persons?|contacts?|leads?|prospects?|decision[- ]makers?|owners?|co-?founders?|founders?|c[efmot]os?|vps?|vice presidents?|presidents?|executives?|directors?|managers?|gms?|heads? of|chiefs?|principals?|partners?|recruiters?|buyers?|investors?|realtors?|agents?|brokers?|attorneys?|lawyers?|doctors?|dentists?|physicians?|surgeons?|nurses?|therapists?|veterinarians?|vets|pharmacists?|engineers?|developers?|designers?|architects?|marketers?|consultants?|accountants?|bookkeepers?|advisors?|advisers?|planners?|professors?|researchers?|scientists?|teachers?|coaches?|trainers?|editors?|journalists?|reporters?|writers?|authors?|bloggers?|podcasters?|influencers?|creators?|photographers?|freelancers?|contractors?|builders?|superintendents?|administrators?|officers?|organi[sz]ers?|operators?|chefs?|pastors?|staff|employees?|team members?|e-?mails?|phone numbers?|linkedin|who (runs|owns|manages|leads|heads))\b/i

/// A written report, files to keep, or a list of things: not people.
const NOT_PEOPLE =
  /\b(report on|write (me )?(a|up)|research\b|tell me everything|background on|brief on|deep dive|download|pdfs?|filings|spec sheets|annual reports|for sale|listings?|job postings?|jobs\b|inventory|prices? (for|of)|price list|tenders|rfps)\b/i

/// Asking for a contact detail outright beats a "not people" word:
/// "used cars for sale with the seller's email" still wants the chips.
const ASKS_CONTACT = /\b(e-?mails?|phone numbers?|linkedin|contacts?|leads?|prospects?|decision[- ]makers?)\b/i

export function readsAsPeople(brief: string): boolean {
  const b = brief.trim()
  if (b.length < 8) return false
  if (!PEOPLE.test(b)) return false
  return ASKS_CONTACT.test(b) || !NOT_PEOPLE.test(b)
}

/// What a people search requires before anyone has touched the chips: the
/// person's own email of either kind (or the one kind the prompt names),
/// plus whatever else it names.
/// "Email optional" waives the email. Mirrors `require::default_for`.
export function impliedMustHaves(brief: string): ContactField[] {
  const b = brief.toLowerCase()
  const out: ContactField[] = []
  if (!/\b(without|no) e-?mails?\b|\be-?mails? (is |are )?(optional|if available)\b/.test(b)) {
    const personal = /\b(personal|private) e-?mails?\b|\bgmail\b/.test(b)
    const work = /\b(work|business|company|corporate) e-?mails?\b/.test(b)
    // Unnamed, either kind: many people run a business from a Gmail address.
    if (work || !personal) out.push('work_email')
    if (personal || !work) out.push('personal_email')
  }
  if (/\b(phone|mobile|cell)( numbers?)?\b/.test(b)) out.push('phone')
  if (/\blinkedin\b/.test(b)) out.push('linkedin')
  // A postal address, not "email address". A business's unless a home is named.
  const home = /\b(home|residential|personal) address(es)?\b/.test(b)
  if (home) out.push('home_address')
  else if (/\baddress(es)?\b/.test(b.replace(/e-?mail address(es)?/g, ''))) out.push('work_address')
  return out
}
