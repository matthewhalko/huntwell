import { readsAsPeople } from './peopleSearch'

/// Whether a prompt reads as a question to answer rather than a search to
/// run, told from its words alone, in the browser, as it is typed (like
/// `readsAsPeople`: no request, no cost). It decides only what the home
/// page's main button does: "Ask" opens a chat, and "Build plan" is still
/// beside it, so a wrong guess costs one click and nothing else.

/// Asking for a list to be gathered: a search, whatever else it says.
const GATHER =
  /^(please\s+|can you\s+|could you\s+)?(find|get|list|search|look (for|up)|build|give me|show me|scrape|collect|gather|pull|compile|track|monitor|download|i need|i want|we need|we want)\b/i

/// The ways a question opens.
const ASKING =
  /^(what|what's|whats|why|how|when|is|are|was|were|am|can|could|should|do|does|did|will|would|explain|define|compare|summari[sz]e|tell me (about|how|why|what)|help me (understand|think|decide|write|plan)|write|draft|rewrite|translate|brainstorm)\b/i

/// "Who are the CFOs of…" is a search; "who founded Stripe?" is a question.
const WHO = /^(who|which|where)\b/i

export function readsAsQuestion(brief: string): boolean {
  const b = brief.trim()
  if (b.length < 8) return false
  if (GATHER.test(b)) return false
  if (WHO.test(b)) return !readsAsPeople(b)
  if (ASKING.test(b)) return true
  return b.endsWith('?') && !readsAsPeople(b)
}
