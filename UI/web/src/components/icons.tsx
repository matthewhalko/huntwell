import React from 'react'

// Outlined, monochrome line icons (lucide-style). They draw with currentColor,
// so they always follow the theme — never a coloured emoji.
function I({ size = 16, children }: { size?: number; children: React.ReactNode }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
      style={{ flex: 'none', verticalAlign: '-0.15em' }}
    >
      {children}
    </svg>
  )
}

export const SearchIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <circle cx="11" cy="11" r="7" />
    <path d="m21 21-4.3-4.3" />
  </I>
)

export const MapIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M9 3 3 5v16l6-2 6 2 6-2V3l-6 2-6-2z" />
    <path d="M9 3v16" />
    <path d="M15 5v16" />
  </I>
)

export const ClockIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <circle cx="12" cy="12" r="9" />
    <path d="M12 7v5l3 2" />
  </I>
)

export const CheckIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <circle cx="12" cy="12" r="9" />
    <path d="m8 12 2.8 2.8L16.5 9" />
  </I>
)

export const CopyIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <rect x="9" y="9" width="11" height="11" rx="2" />
    <path d="M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1" />
  </I>
)

export const TickIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="m5 12.5 4.5 4.5L19 7.5" />
  </I>
)

export const SparkIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M12 3l1.9 5.8L20 12l-6.1 3.2L12 21l-1.9-5.8L4 12l6.1-3.2z" />
  </I>
)

export const DownloadIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M12 4v11" />
    <path d="m7 10 5 5 5-5" />
    <path d="M5 20h14" />
  </I>
)

export const ExternalIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M14 4h6v6" />
    <path d="M20 4 11 13" />
    <path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />
  </I>
)

export const CloseIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M6 6l12 12" />
    <path d="M18 6 6 18" />
  </I>
)

export const PlusIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M12 5v14" />
    <path d="M5 12h14" />
  </I>
)

export const MinusIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M5 12h14" />
  </I>
)

export const SunIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <circle cx="12" cy="12" r="4" />
    <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
  </I>
)

export const MoonIcon = ({ size }: { size?: number }) => (
  <I size={size}>
    <path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z" />
  </I>
)

/// Stripe's card.brand, lowercased. Mock cards store "Visa".
export function cardBrandKey(brand?: string | null): string {
  const b = (brand || '').trim().toLowerCase().replace(/[\s-]+/g, '_')
  if (b === 'american_express' || b === 'americanexpress') return 'amex'
  if (b === 'diners_club' || b === 'dinersclub') return 'diners'
  return b
}

export function cardBrandLabel(brand?: string | null): string {
  const k = cardBrandKey(brand)
  if (k === 'visa') return 'Visa'
  if (k === 'mastercard') return 'Mastercard'
  if (k === 'amex') return 'Amex'
  if (k === 'discover') return 'Discover'
  if (k === 'diners') return 'Diners Club'
  if (k === 'jcb') return 'JCB'
  if (k === 'unionpay') return 'UnionPay'
  return brand?.trim() || 'Card'
}

/// A small card face whose mark says the network — Visa, Mastercard, Amex,
/// and the rest Stripe can return. Drawn in currentColor so it follows the
/// theme; the shapes are what tell the networks apart.
export function CardBrandIcon({ brand, size = 38 }: { brand?: string | null; size?: number }) {
  const k = cardBrandKey(brand)
  const label = cardBrandLabel(brand)
  const h = Math.round(size * 0.64)
  return (
    <svg
      className="card-brand-ico"
      width={size}
      height={h}
      viewBox="0 0 40 26"
      role="img"
      aria-label={label}
    >
      <rect x="0.6" y="0.6" width="38.8" height="24.8" rx="3.4" fill="var(--surface-2)" stroke="var(--border-strong)" />
      {k === 'visa' && (
        <text x="20" y="17.2" textAnchor="middle" className="card-brand-word visa">
          VISA
        </text>
      )}
      {k === 'mastercard' && (
        <g>
          <circle cx="16.2" cy="13" r="6.4" fill="currentColor" opacity="0.82" />
          <circle cx="23.8" cy="13" r="6.4" fill="currentColor" opacity="0.38" />
        </g>
      )}
      {k === 'amex' && (
        <text x="20" y="17.2" textAnchor="middle" className="card-brand-word">
          AMEX
        </text>
      )}
      {k === 'discover' && (
        <text x="20" y="17.2" textAnchor="middle" className="card-brand-word">
          DISC
        </text>
      )}
      {k === 'diners' && (
        <g fill="none" stroke="currentColor" strokeWidth="1.6">
          <circle cx="20" cy="13" r="7" />
          <ellipse cx="20" cy="13" rx="3.2" ry="7" />
        </g>
      )}
      {k === 'jcb' && (
        <text x="20" y="17.2" textAnchor="middle" className="card-brand-word">
          JCB
        </text>
      )}
      {k === 'unionpay' && (
        <text x="20" y="17.2" textAnchor="middle" className="card-brand-word">
          UP
        </text>
      )}
      {k !== 'visa' &&
        k !== 'mastercard' &&
        k !== 'amex' &&
        k !== 'discover' &&
        k !== 'diners' &&
        k !== 'jcb' &&
        k !== 'unionpay' && (
          <g fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round">
            <rect x="7" y="8" width="8" height="6" rx="1" />
            <path d="M18 10.5h12M18 15.5h8" />
          </g>
        )}
    </svg>
  )
}

/** Gmail's envelope mark, for "Open in Gmail". Its colours are brand tokens
 *  (--gmail-*, styles.css): the mark looks the same in both themes. */
export function GmailIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 48 48" aria-hidden style={{ flex: 'none' }}>
      <path style={{ fill: 'var(--gmail-green)' }} d="M45 16.2l-5 2.75-5 4.75L35 40h7c1.66 0 3-1.34 3-3V16.2z" />
      <path style={{ fill: 'var(--gmail-blue)' }} d="M3 16.2l3.61 1.71L13 23.7V40H6c-1.66 0-3-1.34-3-3V16.2z" />
      <polygon style={{ fill: 'var(--gmail-red)' }} points="35,11.2 24,19.45 13,11.2 12,17 13,23.7 24,31.95 35,23.7 36,17" />
      <path style={{ fill: 'var(--gmail-red-deep)' }} d="M3 12.3v3.9l10 7.5V11.2L9.88 8.86C9.13 8.3 8.21 8 7.27 8 4.91 8 3 9.91 3 12.27z" />
      <path style={{ fill: 'var(--gmail-yellow)' }} d="M45 12.3v3.9l-10 7.5V11.2l3.12-2.34C38.87 8.3 39.79 8 40.73 8 43.09 8 45 9.91 45 12.27z" />
    </svg>
  )
}

/** LinkedIn's "in" mark, for "Open in LinkedIn". Brand colour: --linkedin. */
export function LinkedInIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden style={{ flex: 'none' }}>
      <rect width="24" height="24" rx="4" style={{ fill: 'var(--linkedin)' }} />
      <path
        style={{ fill: 'var(--brand-on-color)' }}
        d="M7.1 9.6h-2.6V19h2.6V9.6zM5.8 5a1.5 1.5 0 100 3 1.5 1.5 0 000-3zM19.5 13.6c0-2.6-1.4-4.2-3.6-4.2-1.3 0-2.2.7-2.6 1.4V9.6h-2.5V19h2.6v-4.9c0-1.3.6-2.2 1.7-2.2 1.1 0 1.6.8 1.6 2.2V19h2.8v-5.4z"
      />
    </svg>
  )
}

/** An envelope in Outlook's blue, for "Open in Outlook". Brand colour: --outlook. */
export function OutlookIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden style={{ flex: 'none' }}>
      <rect x="1" y="4" width="22" height="16" rx="3" style={{ fill: 'var(--outlook)' }} />
      <path d="M3.5 7.5 12 13l8.5-5.5" fill="none" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" style={{ stroke: 'var(--brand-on-color)' }} />
    </svg>
  )
}


/// Huntwell's emblem: a target with its outer ring left open at the top right
/// (a search still reaching out), in the brand gradient. An SVG, not
/// gradient-clipped text, so it prints as drawn and is the same shape in every
/// browser. Sized by the text around it (`.brand-mark`, 1em). The same paths
/// are in `brand/*.html`, `extension/panel.html` and `content/common.js`.
export function BrandMark({ className = '' }: { className?: string }) {
  const id = React.useId()
  const paint = `url(#${id})`
  return (
    <svg className={('brand-mark ' + className).trim()} viewBox="4 4 56 56" aria-hidden>
      <defs>
        <linearGradient id={id} x1="0" y1="0.2" x2="1" y2="0.8">
          <stop offset="0" style={{ stopColor: 'var(--brand-sky)' }} />
          <stop offset="0.38" style={{ stopColor: 'var(--brand-green)' }} />
          <stop offset="0.66" style={{ stopColor: 'var(--brand-yellow)' }} />
          <stop offset="1" style={{ stopColor: 'var(--brand-pink)' }} />
        </linearGradient>
      </defs>
      <circle cx="32" cy="32" r="5" fill={paint} />
      <circle cx="32" cy="32" r="13.5" fill="none" stroke={paint} strokeWidth="5" />
      <path d="M55.18 25.79A24 24 0 1 1 38.21 8.82" fill="none" stroke={paint} strokeWidth="5" strokeLinecap="round" />
    </svg>
  )
}
