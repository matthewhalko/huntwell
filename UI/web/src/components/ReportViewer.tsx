import React, { useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { fmtDate, Report } from '../api'
import { BrandMark, CloseIcon, DownloadIcon, ExternalIcon, MinusIcon, PlusIcon } from './icons'

const ZOOMS = [0.75, 0.9, 1, 1.15, 1.3, 1.5]
/// Matches `.pdfv.out`'s animation, so the viewer unmounts as it finishes.
const CLOSE_MS = 200

/// A report as a branded sheet of paper over the blurred app. "Save as PDF"
/// prints just the sheet (the print rules in styles.css hide everything else),
/// and the document's title becomes the PDF's file name.
export function ReportViewer({ report, html, onClose }: { report: Report; html: string; onClose: () => void }) {
  const [zoom, setZoom] = useState(2)
  const [closing, setClosing] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const title = report.title || report.subject

  const close = useCallback(() => {
    setClosing(true)
    const still = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    window.setTimeout(onClose, still ? 0 : CLOSE_MS)
  }, [onClose])

  const save = useCallback(() => {
    const was = document.title
    document.title = title
    const restore = () => {
      document.title = was
      window.removeEventListener('afterprint', restore)
    }
    window.addEventListener('afterprint', restore)
    window.print()
  }, [title])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') close()
      // ⌘P / Ctrl+P prints the sheet, as Save as PDF does.
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'p') {
        e.preventDefault()
        save()
      }
    }
    window.addEventListener('keydown', onKey)
    const overflow = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    // The dialog itself, not a button, so no focus ring shows on open.
    root.current?.focus({ preventScroll: true })
    return () => {
      window.removeEventListener('keydown', onKey)
      document.body.style.overflow = overflow
    }
  }, [close, save])

  const sources = report.sources || []
  return createPortal(
    <div ref={root} tabIndex={-1} className={'pdfv' + (closing ? ' out' : '')} role="dialog" aria-modal="true" aria-label={title}>
      <div className="pdfv-shade" onClick={close} />
      <div className="pdfv-bar">
        <div className="pdfv-name" title={title}>
          {title}
        </div>
        <div className="pdfv-zoom" aria-label="Zoom">
          <button className="pdfv-icon" onClick={() => setZoom((z) => Math.max(0, z - 1))} disabled={zoom === 0} aria-label="Zoom out">
            <MinusIcon />
          </button>
          <button className="pdfv-pct" onClick={() => setZoom(2)} aria-label="Reset zoom">
            {Math.round(ZOOMS[zoom] * 100)}%
          </button>
          <button className="pdfv-icon" onClick={() => setZoom((z) => Math.min(ZOOMS.length - 1, z + 1))} disabled={zoom === ZOOMS.length - 1} aria-label="Zoom in">
            <PlusIcon />
          </button>
        </div>
        <div className="pdfv-actions">
          <a className="pdfv-icon" href={`/api/reports/${report.report_id}/print`} target="_blank" rel="noreferrer" aria-label="Open in a new tab" title="Open in a new tab">
            <ExternalIcon />
          </a>
          <button className="btn primary pdfv-save" onClick={save}>
            <DownloadIcon /> <span>Save as PDF</span>
          </button>
          <button className="pdfv-icon" onClick={close} aria-label="Close">
            <CloseIcon />
          </button>
        </div>
      </div>
      <div className="pdfv-scroll" onClick={(e) => e.target === e.currentTarget && close()}>
        <article className="pdfv-sheet" style={{ '--pdfv-zoom': ZOOMS[zoom] } as React.CSSProperties}>
          <header className="paper-head">
            <div className="paper-brand">
              <BrandMark className="paper-star" />
              huntwell
            </div>
            <div className="paper-kind">Research report</div>
          </header>
          <h1 className="paper-title">{title}</h1>
          <div className="paper-meta">
            {report.subject} · {report.word_count.toLocaleString()} words · {sources.length} sources · {fmtDate(report.last_seen_utc)}
          </div>
          {/* Server-rendered from Markdown with raw HTML escaped. */}
          <div className="doc paper-body" dangerouslySetInnerHTML={{ __html: html }} />
          {sources.length > 0 && (
            <section className="paper-sources">
              <h2>Sources</h2>
              <ol>
                {sources.map((s, i) => (
                  <li key={i}>
                    <span className="n">[{i + 1}]</span> {s.title && <span>{s.title} </span>}
                    {s.url && (
                      <a href={s.url} target="_blank" rel="noreferrer">
                        {s.url}
                      </a>
                    )}
                  </li>
                ))}
              </ol>
            </section>
          )}
          <footer className="paper-foot">
            <BrandMark className="paper-star" /> Researched and written by Huntwell · {window.location.host}
          </footer>
        </article>
      </div>
    </div>,
    document.body,
  )
}
