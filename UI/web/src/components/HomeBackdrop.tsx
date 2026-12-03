import React from 'react'
import { CanvasBackdrop, SCENES } from './CanvasBackdrop'
import { PatternBackdrop } from './PatternBackdrop'

/// The backdrops a person can put behind their home page (Settings →
/// Appearance; `account.home_background`, the same ids as
/// `store::HOME_BACKGROUNDS`). Each is drawn from the theme's tokens, so it
/// follows light, dark and the colour themes and nothing is downloaded: most
/// are scenes on a canvas (`CanvasBackdrop.tsx`), Aurora and Contours are CSS
/// (`.hb-*` in styles.css), and `dots` is the sign-in screens' moving grid.
export const HOME_BACKGROUNDS: { id: string; name: string }[] = [
  { id: '', name: 'Plain' },
  { id: 'aurora', name: 'Aurora' },
  { id: 'ribbons', name: 'Ribbons' },
  { id: 'flow', name: 'Currents' },
  { id: 'constellation', name: 'Constellation' },
  { id: 'radar', name: 'Radar' },
  { id: 'stars', name: 'Night sky' },
  { id: 'horizon', name: 'Horizon' },
  { id: 'bokeh', name: 'Bokeh' },
  { id: 'honeycomb', name: 'Honeycomb' },
  { id: 'contours', name: 'Contours' },
  { id: 'dots', name: 'Dots' },
]

/// One backdrop, filling its positioned parent. `preview` is the small still
/// version the picker shows.
export function HomeBackdrop({ id, preview }: { id?: string; preview?: boolean }) {
  if (!id || !HOME_BACKGROUNDS.some((b) => b.id === id)) return null
  return (
    <div className={`home-bg hb-${id}` + (preview ? ' hb-preview' : '')} aria-hidden>
      {SCENES[id] ? (
        <CanvasBackdrop kind={id} preview={preview} />
      ) : id === 'dots' && !preview ? (
        <PatternBackdrop tone="page" />
      ) : (
        <>
          <i />
          <i />
          <i />
        </>
      )}
    </div>
  )
}
