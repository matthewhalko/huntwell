import React, { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react'
import { api, Me, setUnauthorizedHandler } from './api'
import { useTheme } from './theme'

interface AuthCtx {
  me: Me | null
  loading: boolean
  refresh: () => Promise<void>
  /// Advanced mode on or off: shown at once, saved to the account behind it.
  setAdvanced: (on: boolean) => void
  setHomeBackground: (id: string) => void
}

const Ctx = createContext<AuthCtx>({ me: null, loading: true, refresh: async () => {}, setAdvanced: () => {}, setHomeBackground: () => {} })

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [me, setMe] = useState<Me | null>(null)
  const [loading, setLoading] = useState(true)
  const { setTheme } = useTheme()
  const themeApplied = useRef(false)

  const refresh = useCallback(async () => {
    try {
      const m = await api.get<Me>('/api/auth/me')
      setMe(m)
      // The account's stored preference is applied once per page load; after
      // that the toggle (which also saves to the account) is what the user
      // last chose, and a refresh must not undo it.
      if (m.theme && !themeApplied.current) {
        themeApplied.current = true
        setTheme(m.theme)
      }
    } catch {
      setMe(null)
    } finally {
      setLoading(false)
    }
  }, [setTheme])

  useEffect(() => {
    refresh()
    setUnauthorizedHandler(() => setMe(null))
  }, [refresh])

  const setAdvanced = useCallback((on: boolean) => {
    setMe((m) => (m ? { ...m, advanced: on } : m))
    api.put('/api/auth/me', { advanced: on }).catch(() => setMe((m) => (m ? { ...m, advanced: !on } : m)))
  }, [])

  const setHomeBackground = useCallback((id: string) => {
    let was = ''
    setMe((m) => {
      was = m?.home_background || ''
      return m ? { ...m, home_background: id } : m
    })
    api.put('/api/auth/me', { home_background: id }).catch(() => setMe((m) => (m ? { ...m, home_background: was } : m)))
  }, [])

  return <Ctx.Provider value={{ me, loading, refresh, setAdvanced, setHomeBackground }}>{children}</Ctx.Provider>
}

export function useAuth() {
  return useContext(Ctx)
}

/// Advanced mode (the top bar's toggle). Off, the app is the few pages someone
/// needs to run a search and read what it found; on, everything. It only
/// decides what is shown — every page still loads by its URL, and nothing on
/// the server depends on it.
export function useAdvanced(): boolean {
  return !!useContext(Ctx).me?.advanced
}
