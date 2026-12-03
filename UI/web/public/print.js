// The report print page's "Save as PDF" button (cmd/src/report.rs).
// A file, not an onclick attribute: the CSP is script-src 'self', which blocks
// inline handlers, so an onclick there silently does nothing.
document.addEventListener('click', function (e) {
  var b = e.target && e.target.closest && e.target.closest('[data-print]')
  if (b) {
    e.preventDefault()
    window.print()
  }
})
