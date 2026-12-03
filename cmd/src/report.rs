//! Rendering a stored report for reading and printing.
//!
//! The Markdown is written by an agent that read attacker-controlled pages, so
//! it is untrusted input: raw HTML inside it is **escaped, never passed
//! through**. That is the first line of defence; the app's CSP
//! (`script-src 'self'`, see `web/mod.rs`) is the second.
//!
//! There is no server-side PDF renderer. The print page below carries a print
//! stylesheet and the browser's own Save-as-PDF produces the file — which
//! works identically on a laptop and in a container with no Chrome installed.

use pulldown_cmark::{html, Options, Parser};

use crate::store::ReportRow;

/// Markdown → HTML, with raw HTML escaped rather than emitted.
pub fn to_html(markdown: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_FOOTNOTES);
    let parser = Parser::new_ext(markdown, opts).map(|event| match event {
        // Escape rather than trust: an injected <script> in a scraped page
        // must not become one in the report.
        pulldown_cmark::Event::Html(t) | pulldown_cmark::Event::InlineHtml(t) => {
            pulldown_cmark::Event::Text(t)
        }
        // Links and images only to the web: a `javascript:` or `data:` target
        // from a scraped page is defused to a dead link. The CSP would block
        // it too; this does not rely on it.
        pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { link_type, dest_url, title, id }) => {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { link_type, dest_url: safe_href(dest_url), title, id })
        }
        pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { link_type, dest_url, title, id }) => {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { link_type, dest_url: safe_href(dest_url), title, id })
        }
        other => other,
    });
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}

/// `url` if it is http(s), mailto or an in-page anchor; `#` otherwise.
fn safe_url(url: &str) -> &str {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:") || lower.starts_with('#') {
        url
    } else {
        "#"
    }
}

fn safe_href(url: pulldown_cmark::CowStr<'_>) -> pulldown_cmark::CowStr<'_> {
    if safe_url(&url) == "#" && !url.trim().starts_with('#') {
        pulldown_cmark::CowStr::Borrowed("#")
    } else {
        url
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A standalone page for reading and printing one report. Self-contained: no
/// scripts, no external assets, so it prints identically anywhere.
pub fn print_page(r: &ReportRow) -> String {
    let body = to_html(&r.markdown);
    let sources = r
        .sources
        .as_array()
        .map(|list| {
            list.iter()
                .enumerate()
                .map(|(i, s)| {
                    let title = s.get("title").and_then(|v| v.as_str()).unwrap_or("");
                    let url = s.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let label = if title.trim().is_empty() { String::new() } else { format!("{} ", esc(title)) };
                    format!(
                        "<li><span class=\"n\">[{}]</span> {}<a href=\"{}\">{}</a></li>",
                        i + 1,
                        label,
                        esc(safe_url(url)),
                        esc(url)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let sources_block = if sources.is_empty() {
        String::new()
    } else {
        format!("<h2 class=\"src-h\">Sources</h2>\n<ol class=\"sources\">\n{sources}\n</ol>")
    };
    let generated = r.last_seen_utc.format("%-d %B %Y").to_string();

    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<link href="https://fonts.googleapis.com/css2?family=Lato:wght@400;700;900&display=swap" rel="stylesheet">
<style>
:root{{--ink:#1d1c1d;--muted:#616061;--rule:#e6e5e6;--link:#1264a3;--code:#f4f4f6;--chrome:#3f0e40;--chrome-2:#350d36;
  --grad:linear-gradient(120deg,#36c5f0,#2eb67d 38%,#ecb22e 66%,#e01e5a)}}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;color:var(--ink);
  background:radial-gradient(120% 90% at 50% 0%,#4d1d4e,var(--chrome) 55%,var(--chrome-2)) fixed;
  font-family:'Lato',-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;font-size:15px;line-height:1.62}}
.star{{width:.82em;height:.82em;flex:none;margin-right:.08em}}
.bar{{position:sticky;top:.75rem;z-index:2;width:min(52rem,calc(100% - 1.5rem));margin:.75rem auto 0;display:flex;align-items:center;
  gap:.75rem;padding:.45rem .5rem .45rem 1rem;border-radius:14px;color:#fff;background:rgba(63,14,64,.72);
  border:1px solid rgba(255,255,255,.14);box-shadow:0 18px 50px -20px rgba(0,0,0,.55);
  backdrop-filter:blur(14px) saturate(1.4);-webkit-backdrop-filter:blur(14px) saturate(1.4)}}
.bar .back{{flex:1;min-width:0;color:#fff;opacity:.8;text-decoration:none;font-weight:700;font-size:.92rem;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}
.bar .back:hover{{opacity:1}}
.bar button{{font:inherit;font-weight:700;background:#007a5a;color:#fff;border:0;border-radius:9px;height:36px;padding:0 1rem;cursor:pointer}}
.bar button:hover{{background:#00604a}}
.sheet{{width:min(52rem,calc(100% - 2rem));margin:1.6rem auto 3rem;background:#fff;padding:3.4rem 4rem 2.6rem;border-radius:6px;
  box-shadow:0 1px 2px rgba(0,0,0,.08),0 30px 80px -24px rgba(0,0,0,.55)}}
.head{{display:flex;align-items:center;justify-content:space-between;gap:1rem;padding-bottom:1.1rem;margin-bottom:2.2rem;border-bottom:1px solid var(--rule)}}
.brand{{display:flex;align-items:center;gap:.3rem;font-size:1.45rem;font-weight:900;letter-spacing:-.03em}}
.kind{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:.68rem;letter-spacing:.14em;text-transform:uppercase;color:var(--muted)}}
h1{{font-size:2.15rem;font-weight:900;letter-spacing:-.025em;line-height:1.12;margin:0 0 .5rem}}
.sub{{position:relative;color:var(--muted);font-size:.88rem;padding-bottom:1.1rem;margin-bottom:1.6rem}}
.sub::after{{content:'';position:absolute;left:0;bottom:0;width:4.5rem;height:3px;border-radius:3px;background:var(--grad)}}
h2{{font-size:1.25rem;font-weight:900;letter-spacing:-.01em;margin:1.8rem 0 .5rem}}
h3{{font-size:1.05rem;font-weight:700;margin:1.3rem 0 .35rem}}
p,li{{margin:0 0 .8rem}}
ul,ol{{padding-left:1.3rem}}
a{{color:var(--link)}}
blockquote{{margin:1rem 0;padding:.2rem 0 .2rem 1rem;border-left:3px solid var(--rule);color:var(--muted)}}
code{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:.88em;background:var(--code);padding:.1em .35em;border-radius:4px}}
pre{{background:var(--code);padding:.9rem 1.1rem;border-radius:8px;overflow-x:auto}}
pre code{{background:none;padding:0}}
table{{width:100%;border-collapse:collapse;margin:1rem 0;font-size:.92em}}
th,td{{text-align:left;padding:.45rem .6rem;border-bottom:1px solid var(--rule);vertical-align:top}}
th{{font-size:.75rem;text-transform:uppercase;letter-spacing:.05em;color:var(--muted)}}
.src-h{{margin-top:2.2rem;padding-top:1.2rem;border-top:1px solid var(--rule);font-size:1.05rem}}
.sources{{list-style:none;padding:0;font-size:.84rem;color:var(--muted)}}
.sources li{{margin-bottom:.45rem;word-break:break-word}}
.sources .n{{font-weight:700;color:var(--ink)}}
.foot{{margin-top:2.6rem;padding-top:1rem;border-top:1px solid var(--rule);font-size:.78rem;color:var(--muted)}}
@media (max-width:640px){{.sheet{{width:calc(100% - 1.2rem);padding:1.8rem 1.3rem 1.6rem}} h1{{font-size:1.6rem}}}}
/* The PDF path: the browser prints this. */
@media print{{
  body{{background:#fff;font-size:10.5pt}}
  .bar{{display:none}}
  .sheet{{width:auto;margin:0;padding:0;border-radius:0;box-shadow:none}}
  .sub::after{{-webkit-print-color-adjust:exact;print-color-adjust:exact}}
  /* Every page carries the brand in its corner; a closing line alone on a
     last page is worse than none. */
  .foot{{display:none}}
  h1{{font-size:21pt}} h2,h3{{break-after:avoid}}
  p,li,blockquote,tr{{break-inside:avoid}}
  a{{color:#000;text-decoration:none}}
  /* Print the destination of a link, since a reader cannot click paper. */
  .sheet p a[href^="http"]::after{{content:" (" attr(href) ")";font-size:8.5pt;color:#555;word-break:break-all}}
}}
@page{{margin:16mm 16mm 18mm;
  @bottom-left{{content:"◎  huntwell";font:700 8.5pt Lato,sans-serif;color:#9a999a}}
  @bottom-right{{content:counter(page) " / " counter(pages);font:8.5pt Lato,sans-serif;color:#9a999a}}}}
</style>
<script src="/print.js" defer></script>
</head>
<body>
<div class="bar">
  <a class="back" href="/app/plans/{plan_id}">← {title}</a>
  <button type="button" data-print>Save as PDF</button>
</div>
<article class="sheet">
  <header class="head">
    <div class="brand"><svg class="star" viewBox="4 4 56 56" aria-hidden="true"><defs><linearGradient id="hw-g" x1="0" y1=".2" x2="1" y2=".8"><stop offset="0" stop-color="#36c5f0"/><stop offset=".38" stop-color="#2eb67d"/><stop offset=".66" stop-color="#ecb22e"/><stop offset="1" stop-color="#e01e5a"/></linearGradient></defs><circle cx="32" cy="32" r="5" fill="url(#hw-g)"/><circle cx="32" cy="32" r="13.5" fill="none" stroke="url(#hw-g)" stroke-width="5"/><path d="M55.18 25.79A24 24 0 1 1 38.21 8.82" fill="none" stroke="url(#hw-g)" stroke-width="5" stroke-linecap="round"/></svg>huntwell</div>
    <div class="kind">Research report</div>
  </header>
  <h1>{title}</h1>
  <div class="sub">{subject} · {words} words · {generated}</div>
  {body}
  {sources_block}
  <footer class="foot">Researched and written by Huntwell</footer>
</article>
</body>
</html>"##,
        title = esc(&r.title),
        subject = esc(&r.subject),
        words = r.word_count,
        generated = generated,
        plan_id = r.plan_id,
        body = body,
        sources_block = sources_block,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renders_to_html() {
        let html = to_html("## Findings\n\nAcme raised **$4M** in 2024 [1].\n\n- one\n- two\n");
        assert!(html.contains("<h2>Findings</h2>"));
        assert!(html.contains("<strong>$4M</strong>"));
        assert!(html.contains("<li>one</li>"));
    }

    #[test]
    fn raw_html_in_a_report_is_escaped_not_executed() {
        // A scraped page talked the agent into embedding a script tag.
        let html = to_html("Intro\n\n<script>alert(1)</script>\n\nAnd <img src=x onerror=y> inline.");
        assert!(!html.contains("<script"), "script tag must not survive: {html}");
        assert!(!html.contains("<img"), "img tag must not survive: {html}");
        assert!(html.contains("&lt;script&gt;"), "should be escaped text: {html}");
    }

    #[test]
    fn print_page_is_self_contained_and_escapes_the_title() {
        let r = ReportRow {
            report_id: 1,
            plan_id: 7,
            execution_id: Some(3),
            source_key: "acme".into(),
            subject: "Acme <Corp>".into(),
            title: "Acme \"2026\" & co".into(),
            markdown: "## Hello\n\nBody text.".into(),
            sources: serde_json::json!([{"title":"Site","url":"https://example.com/a"}]),
            word_count: 2,
            source: "Acme research".into(),
            first_seen_utc: chrono::Utc::now(),
            last_seen_utc: chrono::Utc::now(),
        };
        let page = print_page(&r);
        assert!(page.contains("Acme &quot;2026&quot; &amp; co"));
        assert!(page.contains("Acme &lt;Corp&gt;"));
        assert!(page.contains("@media print"));
        // The button works through /print.js: the CSP blocks inline handlers.
        assert!(page.contains("data-print") && page.contains(r#"<script src="/print.js""#));
        assert!(!page.contains("onclick"));
        assert!(page.contains("https://example.com/a"));
        assert!(page.contains("<h2>Hello</h2>"));
        // No app bundles — it must print the same anywhere; /print.js is the
        // one script, and only the button needs it.
        assert_eq!(page.matches("<script").count(), 1);
    }
}

#[cfg(test)]
mod link_tests {
    #[test]
    fn only_web_links_survive() {
        let html = super::to_html("[a](javascript:alert(1)) [b](https://ok.test/) ![c](data:text/html,x) [d](JaVaScRiPt:x)");
        assert!(!html.to_ascii_lowercase().contains("javascript:"), "{html}");
        assert!(!html.contains("data:text"), "{html}");
        assert!(html.contains("href=\"https://ok.test/\""), "{html}");
    }
}
