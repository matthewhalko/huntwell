import React from 'react'

/// The drawn home backdrops (`HomeBackdrop.tsx`): one canvas, a scene per
/// kind. Every colour is read from the theme's tokens, again whenever the
/// theme changes, so a scene follows light, dark and the colour themes. A
/// scene stops while the tab is hidden, and stands still for someone who
/// asked for less motion and in the picker's previews.

/// The theme's colours as "r,g,b", and how strongly to use them.
type Pal = { sky: string; green: string; yellow: string; pink: string; ink: string; on: string; dark: boolean }
type Frame = (ctx: CanvasRenderingContext2D, t: number, dt: number, pal: Pal) => void
/// `keep`: the scene paints over its last frame (trails) instead of starting clean.
type Scene = { frame: Frame; keep?: boolean; warm?: number }
type Make = (w: number, h: number, rnd: () => number) => Scene

function rgb(v: string, fallback: string): string {
  const m = v.trim().match(/^#([0-9a-f]{6})$/i)
  if (!m) return fallback
  const n = parseInt(m[1], 16)
  return `${n >> 16},${(n >> 8) & 255},${n & 255}`
}

function readPal(): Pal {
  const cs = getComputedStyle(document.documentElement)
  const get = (name: string, fb: string) => rgb(cs.getPropertyValue(name), fb)
  return {
    sky: get('--brand-sky', '128,128,128'),
    green: get('--brand-green', '128,128,128'),
    yellow: get('--brand-yellow', '128,128,128'),
    pink: get('--brand-pink', '128,128,128'),
    ink: get('--text-3', '128,128,128'),
    on: get('--brand-on-color', '255,255,255'),
    dark: document.documentElement.dataset.theme === 'dark',
  }
}

/// The same "random" places every time, so a backdrop does not rearrange
/// itself on a resize and a preview always looks the same.
function seeded(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a = (a + 0x6d2b79f5) >>> 0
    let t = a
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v))
const TAU = Math.PI * 2

/// Points adrift, joined while they are near each other.
const constellation: Make = (w, h, rnd) => {
  const n = Math.round(clamp((w * h) / 15000, 14, 90))
  const pts = Array.from({ length: n }, () => ({ x: rnd() * w, y: rnd() * h, vx: (rnd() - 0.5) * 14, vy: (rnd() - 0.5) * 14, c: rnd() < 0.5 }))
  const R = 150
  return {
    frame(ctx, _t, dt, pal) {
      for (const p of pts) {
        p.x = (p.x + p.vx * dt + w) % w
        p.y = (p.y + p.vy * dt + h) % h
      }
      ctx.lineWidth = 1
      for (let i = 0; i < n; i++) {
        for (let j = i + 1; j < n; j++) {
          const dx = pts[i].x - pts[j].x
          const dy = pts[i].y - pts[j].y
          const d = Math.hypot(dx, dy)
          if (d > R) continue
          ctx.strokeStyle = `rgba(${pal.ink},${(1 - d / R) * (pal.dark ? 0.34 : 0.3)})`
          ctx.beginPath()
          ctx.moveTo(pts[i].x, pts[i].y)
          ctx.lineTo(pts[j].x, pts[j].y)
          ctx.stroke()
        }
      }
      for (const p of pts) {
        ctx.fillStyle = `rgba(${p.c ? pal.sky : pal.green},0.85)`
        ctx.beginPath()
        ctx.arc(p.x, p.y, 2, 0, TAU)
        ctx.fill()
      }
    },
  }
}

/// Fine lines following a slow current, each fading behind itself.
const flow: Make = (w, h, rnd) => {
  const n = Math.round(clamp((w * h) / 2400, 70, 560))
  const fresh = () => ({ x: rnd() * w, y: rnd() * h, life: 60 + rnd() * 220, c: Math.floor(rnd() * 4) })
  const ps = Array.from({ length: n }, fresh)
  return {
    keep: true,
    warm: 170,
    frame(ctx, t, _dt, pal) {
      ctx.globalCompositeOperation = 'destination-out'
      ctx.fillStyle = 'rgba(0,0,0,0.045)'
      ctx.fillRect(0, 0, w, h)
      ctx.globalCompositeOperation = 'source-over'
      ctx.lineWidth = 1
      const cols = [pal.sky, pal.green, pal.sky, pal.pink]
      const a = pal.dark ? 0.5 : 0.42
      for (const p of ps) {
        const ang = (Math.sin(p.x * 0.0042 + t * 0.05) + Math.cos(p.y * 0.0051 - t * 0.04) + Math.sin((p.x + p.y) * 0.0023 + t * 0.03)) * 1.6
        const nx = p.x + Math.cos(ang) * 1.5
        const ny = p.y + Math.sin(ang) * 1.5
        ctx.strokeStyle = `rgba(${cols[p.c]},${a})`
        ctx.beginPath()
        ctx.moveTo(p.x, p.y)
        ctx.lineTo(nx, ny)
        ctx.stroke()
        p.x = nx
        p.y = ny
        if (--p.life < 0 || nx < -4 || ny < -4 || nx > w + 4 || ny > h + 4) Object.assign(p, fresh())
      }
    },
  }
}

/// Ribbons of fine lines crossing the page, turning as they go.
const ribbons: Make = (w, h) => ({
  frame(ctx, t, _dt, pal) {
    const a = pal.dark ? 0.4 : 0.36
    const g = ctx.createLinearGradient(0, 0, w, 0)
    g.addColorStop(0, `rgba(${pal.sky},${a})`)
    g.addColorStop(0.38, `rgba(${pal.green},${a})`)
    g.addColorStop(0.7, `rgba(${pal.yellow},${a})`)
    g.addColorStop(1, `rgba(${pal.pink},${a})`)
    ctx.strokeStyle = g
    ctx.lineWidth = 1
    for (let r = 0; r < 3; r++) {
      const base = h * (0.24 + 0.27 * r)
      const amp = h * (0.07 + 0.02 * r)
      for (let j = 0; j < 20; j++) {
        ctx.beginPath()
        for (let x = -20; x <= w + 20; x += 12) {
          const spread = 5.5 * (1 + 0.85 * Math.sin(x * 0.0021 + t * 0.2 + r * 1.7))
          const y = base + Math.sin(x * 0.0031 * (1 + r * 0.22) + t * 0.2 * (1 + r * 0.3) + r * 2) * amp + Math.sin(x * 0.0011 + t * 0.13 + j * 0.15) * 14 + (j - 9.5) * spread
          if (x === -20) ctx.moveTo(x, y)
          else ctx.lineTo(x, y)
        }
        ctx.stroke()
      }
    }
  },
})

/// A sweep going round, lighting what it passes: a search under way.
const radar: Make = (w, h, rnd) => {
  const cx = w / 2
  const cy = h * 0.46
  const R = Math.hypot(w, h) * 0.6
  const blips = Array.from({ length: 16 }, () => ({ r: (0.16 + rnd() * 0.8) * R, th: rnd() * TAU, c: rnd() < 0.3 }))
  return {
    frame(ctx, t, _dt, pal) {
      const a = (t * 0.45) % TAU
      const line = pal.dark ? 0.17 : 0.2
      ctx.lineWidth = 1
      ctx.strokeStyle = `rgba(${pal.ink},${line})`
      for (let r = 84; r < R; r += 84) {
        ctx.beginPath()
        ctx.arc(cx, cy, r, 0, TAU)
        ctx.stroke()
      }
      ctx.beginPath()
      ctx.moveTo(cx - R, cy)
      ctx.lineTo(cx + R, cy)
      ctx.moveTo(cx, cy - R)
      ctx.lineTo(cx, cy + R)
      ctx.stroke()
      if (ctx.createConicGradient) {
        const g = ctx.createConicGradient(a, cx, cy)
        g.addColorStop(0, `rgba(${pal.green},0)`)
        g.addColorStop(0.8, `rgba(${pal.green},0)`)
        g.addColorStop(1, `rgba(${pal.green},${pal.dark ? 0.22 : 0.2})`)
        ctx.fillStyle = g
        ctx.beginPath()
        ctx.arc(cx, cy, R, 0, TAU)
        ctx.fill()
      }
      ctx.strokeStyle = `rgba(${pal.green},0.55)`
      ctx.beginPath()
      ctx.moveTo(cx, cy)
      ctx.lineTo(cx + Math.cos(a) * R, cy + Math.sin(a) * R)
      ctx.stroke()
      for (const b of blips) {
        const since = (((a - b.th) % TAU) + TAU) % TAU / TAU
        const lit = Math.max(0, 1 - since * 2.4)
        if (lit <= 0) continue
        const x = cx + Math.cos(b.th) * b.r
        const y = cy + Math.sin(b.th) * b.r
        const col = b.c ? pal.yellow : pal.green
        ctx.fillStyle = `rgba(${col},${lit * 0.9})`
        ctx.beginPath()
        ctx.arc(x, y, 3, 0, TAU)
        ctx.fill()
        ctx.strokeStyle = `rgba(${col},${lit * 0.45})`
        ctx.beginPath()
        ctx.arc(x, y, 4 + since * 60, 0, TAU)
        ctx.stroke()
      }
    },
  }
}

/// A plain running out to a low sun.
const horizon: Make = (w, h) => ({
  frame(ctx, t, _dt, pal) {
    const hy = h * 0.6
    const vx = w / 2
    const k = pal.dark ? 1 : 0.85
    const sun = ctx.createRadialGradient(vx, hy, 0, vx, hy, h * 0.42)
    sun.addColorStop(0, `rgba(${pal.yellow},${0.34 * k})`)
    sun.addColorStop(0.4, `rgba(${pal.pink},${0.16 * k})`)
    sun.addColorStop(1, `rgba(${pal.pink},0)`)
    ctx.fillStyle = sun
    ctx.fillRect(0, 0, w, hy)
    ctx.save()
    ctx.beginPath()
    ctx.rect(0, hy, w, h - hy)
    ctx.clip()
    ctx.lineWidth = 1
    const fade = ctx.createLinearGradient(0, hy, 0, h)
    fade.addColorStop(0, `rgba(${pal.sky},0)`)
    fade.addColorStop(1, `rgba(${pal.sky},${0.5 * k})`)
    ctx.strokeStyle = fade
    ctx.beginPath()
    for (let i = -30; i <= 30; i++) {
      ctx.moveTo(vx + i * 16, hy)
      ctx.lineTo(vx + i * 16 * 16, h)
    }
    ctx.stroke()
    const rows = 16
    for (let j = 0; j < rows; j++) {
      const p = (j + ((t * 0.22) % 1)) / rows
      const y = hy + (h - hy) * Math.pow(p, 2.3)
      ctx.strokeStyle = `rgba(${pal.sky},${0.5 * k * p})`
      ctx.beginPath()
      ctx.moveTo(0, y)
      ctx.lineTo(w, y)
      ctx.stroke()
    }
    ctx.restore()
    const edge = ctx.createLinearGradient(0, 0, w, 0)
    edge.addColorStop(0, `rgba(${pal.pink},0)`)
    edge.addColorStop(0.5, `rgba(${pal.pink},${0.7 * k})`)
    edge.addColorStop(1, `rgba(${pal.pink},0)`)
    ctx.strokeStyle = edge
    ctx.beginPath()
    ctx.moveTo(0, hy)
    ctx.lineTo(w, hy)
    ctx.stroke()
  },
})

/// A night sky: stars that twinkle, and now and then one that falls.
const stars: Make = (w, h, rnd) => {
  const n = Math.round(clamp((w * h) / 4600, 30, 340))
  const ss = Array.from({ length: n }, () => ({ x: rnd() * w, y: rnd() * h, r: 0.5 + rnd() * rnd() * 1.6, ph: rnd() * TAU, sp: 0.5 + rnd() * 1.8, c: rnd() }))
  return {
    frame(ctx, t, dt, pal) {
      const glow = ctx.createRadialGradient(w / 2, 0, 0, w / 2, 0, h * 0.9)
      glow.addColorStop(0, `rgba(${pal.sky},${pal.dark ? 0.16 : 0.12})`)
      glow.addColorStop(1, `rgba(${pal.sky},0)`)
      ctx.fillStyle = glow
      ctx.fillRect(0, 0, w, h)
      const white = pal.dark ? pal.on : pal.ink
      for (const s of ss) {
        s.x = (s.x - s.r * 1.6 * dt + w) % w
        const a = (pal.dark ? 0.9 : 0.8) * (0.5 + 0.5 * Math.sin(t * s.sp + s.ph)) * (0.4 + s.r / 2.1)
        ctx.fillStyle = `rgba(${s.c < 0.12 ? pal.yellow : s.c < 0.26 ? pal.sky : white},${a})`
        ctx.beginPath()
        ctx.arc(s.x, s.y, s.r, 0, TAU)
        ctx.fill()
      }
      const every = 8
      const u = (t % every) / 0.9
      if (u < 1) {
        const r2 = seeded(Math.floor(t / every) + 7)
        const x0 = (0.15 + r2() * 0.7) * w
        const y0 = r2() * h * 0.4
        const len = 150
        const x = x0 + u * 320
        const y = y0 + u * 130
        const g = ctx.createLinearGradient(x - len, y - len * 0.4, x, y)
        g.addColorStop(0, `rgba(${white},0)`)
        g.addColorStop(1, `rgba(${white},${0.8 * Math.sin(u * Math.PI)})`)
        ctx.strokeStyle = g
        ctx.lineWidth = 1.4
        ctx.beginPath()
        ctx.moveTo(x - len, y - len * 0.4)
        ctx.lineTo(x, y)
        ctx.stroke()
      }
    },
  }
}

/// Soft discs of light rising slowly, out of focus.
const bokeh: Make = (w, h, rnd) => {
  const ds = Array.from({ length: 18 }, () => ({ x: rnd() * w, y: rnd() * h, r: 36 + rnd() * 120, c: Math.floor(rnd() * 4), sp: 4 + rnd() * 9, ph: rnd() * TAU }))
  return {
    frame(ctx, t, dt, pal) {
      const cols = [pal.sky, pal.green, pal.yellow, pal.pink]
      const k = pal.dark ? 1 : 0.85
      for (const d of ds) {
        d.y -= d.sp * dt
        if (d.y < -d.r) d.y = h + d.r
        const x = d.x + Math.sin(t * 0.15 + d.ph) * 26
        const g = ctx.createRadialGradient(x, d.y, 0, x, d.y, d.r)
        g.addColorStop(0, `rgba(${cols[d.c]},${0.2 * k})`)
        g.addColorStop(0.72, `rgba(${cols[d.c]},${0.13 * k})`)
        g.addColorStop(0.8, `rgba(${cols[d.c]},${0.2 * k})`)
        g.addColorStop(1, `rgba(${cols[d.c]},0)`)
        ctx.fillStyle = g
        ctx.beginPath()
        ctx.arc(x, d.y, d.r, 0, TAU)
        ctx.fill()
      }
    },
  }
}

/// A honeycomb, a cell lighting here and there.
const honeycomb: Make = (w, h, rnd) => {
  const s = 30
  const dx = s * Math.sqrt(3)
  const dy = s * 1.5
  const cells: { x: number; y: number; ph: number; sp: number; c: number; near: number }[] = []
  for (let row = -1; row * dy < h + s; row++) {
    for (let col = -1; col * dx < w + dx; col++) {
      const x = col * dx + (row & 1 ? dx / 2 : 0)
      const y = row * dy
      const d = Math.hypot((x - w / 2) / (w * 0.62), (y - h * 0.45) / (h * 0.62))
      cells.push({ x, y, ph: rnd() * TAU, sp: 0.25 + rnd() * 0.5, c: Math.floor(rnd() * 3), near: clamp(1.2 - d, 0, 1) })
    }
  }
  const hex = (ctx: CanvasRenderingContext2D, x: number, y: number) => {
    for (let i = 0; i < 6; i++) {
      const a = (Math.PI / 3) * i + Math.PI / 6
      const px = x + Math.cos(a) * s
      const py = y + Math.sin(a) * s
      if (i === 0) ctx.moveTo(px, py)
      else ctx.lineTo(px, py)
    }
    ctx.closePath()
  }
  return {
    frame(ctx, t, _dt, pal) {
      const cols = [pal.green, pal.sky, pal.yellow]
      ctx.lineWidth = 1
      for (const c of cells) {
        if (c.near <= 0) continue
        const v = Math.pow(Math.max(0, Math.sin(t * c.sp + c.ph)), 8)
        ctx.beginPath()
        hex(ctx, c.x, c.y)
        if (v > 0.02) {
          ctx.fillStyle = `rgba(${cols[c.c]},${v * 0.3 * c.near})`
          ctx.fill()
        }
        ctx.strokeStyle = `rgba(${pal.ink},${(pal.dark ? 0.2 : 0.24) * c.near})`
        ctx.stroke()
      }
    },
  }
}

export const SCENES: Record<string, Make> = { constellation, flow, ribbons, radar, horizon, stars, bokeh, honeycomb }

export function CanvasBackdrop({ kind, preview }: { kind: string; preview?: boolean }) {
  const canvas = React.useRef<HTMLCanvasElement>(null)

  React.useEffect(() => {
    const cv = canvas.current
    const ctx = cv?.getContext('2d')
    const make = SCENES[kind]
    if (!cv || !ctx || !make) return
    const still = preview || !!window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    // A preview is the scene seen from further off, so it is not a crop.
    const zoom = preview ? 0.3 : 1
    let pal = readPal()
    let scene: Scene | null = null
    let raf = 0
    let last = 0
    let t = 0

    /// A scene as it looks once it has been running a while.
    const settle = () => {
      if (!scene) return
      ctx.clearRect(0, 0, cv.width, cv.height)
      const steps = scene.warm ?? 1
      for (let i = 0; i < steps; i++) scene.frame(ctx, 6 + i * 0.05, 0.016, pal)
      t = 6 + steps * 0.05
    }
    const resize = () => {
      const dpr = Math.min(2, window.devicePixelRatio || 1)
      const w = cv.clientWidth
      const h = cv.clientHeight
      if (!w || !h) return
      cv.width = Math.round(w * dpr)
      cv.height = Math.round(h * dpr)
      ctx.setTransform(dpr * zoom, 0, 0, dpr * zoom, 0, 0)
      scene = make(w / zoom, h / zoom, seeded(11))
      settle()
    }
    const tick = (now: number) => {
      const dt = Math.min(0.05, (now - last) / 1000 || 0.016)
      last = now
      t += dt
      if (scene) {
        if (!scene.keep) ctx.clearRect(0, 0, cv.width, cv.height)
        scene.frame(ctx, t, dt, pal)
      }
      raf = requestAnimationFrame(tick)
    }
    const start = () => {
      if (still || raf) return
      last = performance.now()
      raf = requestAnimationFrame(tick)
    }
    const stop = () => {
      cancelAnimationFrame(raf)
      raf = 0
    }
    const onVisible = () => (document.visibilityState === 'visible' ? start() : stop())
    const ro = new ResizeObserver(resize)
    ro.observe(cv)
    // A theme switch changes the colours at once.
    const mo = new MutationObserver(() => {
      pal = readPal()
      if (still || scene?.keep) settle()
    })
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-palette'] })
    resize()
    start()
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      stop()
      ro.disconnect()
      mo.disconnect()
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [kind, preview])

  return <canvas className="hb-canvas" ref={canvas} />
}
