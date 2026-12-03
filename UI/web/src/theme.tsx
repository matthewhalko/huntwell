import React, { createContext, useContext, useEffect, useMemo, useState } from 'react'
import { MoonIcon, SunIcon } from './components/icons'

/// 'light', 'dark', 'system', or a colour theme's id (`PALETTES`).
export type Theme = string

/// The colour themes: each is light or dark underneath (`data-theme`) with its
/// own frame gradient and accent on top (`data-palette`; the tokens are in
/// styles.css). The same ids as `store::THEMES` and `public/theme.js`.
export const PALETTES: { id: string; name: string; base: 'light' | 'dark' }[] = [
  { id: 'ocean', name: 'Ocean', base: 'light' },
  { id: 'forest', name: 'Forest', base: 'light' },
  { id: 'sunset', name: 'Sunset', base: 'light' },
  { id: 'grape', name: 'Grape', base: 'light' },
  { id: 'rose', name: 'Rose', base: 'light' },
  { id: 'slate', name: 'Slate', base: 'light' },
  { id: 'midnight', name: 'Midnight', base: 'dark' },
  { id: 'nebula', name: 'Nebula', base: 'dark' },
  { id: 'abyss', name: 'Abyss', base: 'dark' },
  { id: 'ember', name: 'Ember', base: 'dark' },
  { id: 'terminal', name: 'Terminal', base: 'dark' },
]

const known = (t: string | null): t is Theme => t === 'light' || t === 'dark' || t === 'system' || PALETTES.some((p) => p.id === t)

interface ThemeCtx {
  theme: Theme
  resolved: 'light' | 'dark'
  setTheme: (t: Theme) => void
}

const Ctx = createContext<ThemeCtx>({ theme: 'system', resolved: 'light', setTheme: () => {} })
const KEY = 'huntwell.theme'

function systemDark(): boolean {
  return typeof window !== 'undefined' && window.matchMedia('(prefers-color-scheme: dark)').matches
}

export function ThemeProvider({ children }: { children: React.ReactNode }) {
  const [theme, setThemeState] = useState<Theme>(() => {
    try {
      const t = localStorage.getItem(KEY)
      return known(t) ? t : 'system'
    } catch {
      return 'system'
    }
  })
  const [sys, setSys] = useState(systemDark())

  useEffect(() => {
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const fn = () => setSys(mq.matches)
    mq.addEventListener('change', fn)
    return () => mq.removeEventListener('change', fn)
  }, [])

  const palette = PALETTES.find((p) => p.id === theme)
  const resolved: 'light' | 'dark' = palette ? palette.base : theme === 'dark' || (theme === 'system' && sys) ? 'dark' : 'light'
  useEffect(() => {
    document.documentElement.dataset.theme = resolved
    if (palette) document.documentElement.dataset.palette = palette.id
    else delete document.documentElement.dataset.palette
  }, [resolved, palette])

  const setTheme = (t: Theme) => {
    if (!known(t)) return
    setThemeState(t)
    try {
      localStorage.setItem(KEY, t)
    } catch {}
  }

  const value = useMemo(() => ({ theme, resolved, setTheme }), [theme, resolved])
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>
}

export function useTheme() {
  return useContext(Ctx)
}

// Flips light/dark. Also saved to the account when signed in, so the choice
// follows the user; a 401 (landing page) is simply ignored.
export function ThemeToggle() {
  const { resolved, setTheme } = useTheme()
  const flip = () => {
    const next = resolved === 'dark' ? 'light' : 'dark'
    setTheme(next)
    fetch('/api/auth/me', {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ theme: next }),
      credentials: 'same-origin',
    }).catch(() => {})
  }
  return (
    <button
      className="iconbtn"
      title={resolved === 'dark' ? 'Switch to light mode' : 'Switch to dark mode'}
      onClick={flip}
      aria-label="Toggle theme"
    >
      {resolved === 'dark' ? <SunIcon size={17} /> : <MoonIcon size={17} />}
    </button>
  )
}
