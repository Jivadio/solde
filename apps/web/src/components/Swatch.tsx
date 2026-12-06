// SPDX-License-Identifier: AGPL-3.0-or-later
// A category colour dot. Palette tokens use the theme-aware CSS variables; a
// custom `#rrggbb` is painted by an SVG `fill` (a presentation attribute, so
// the strict CSP needs no inline style). Decorative: the label is always
// shown next to it.
import { isCustomColor } from '../lib/categories';

export function Swatch({ color, size = 8 }: { color: string; size?: number }) {
  if (isCustomColor(color)) {
    return (
      <svg
        className="sd-category__svg"
        width={size}
        height={size}
        viewBox="0 0 8 8"
        focusable="false"
        aria-hidden="true"
      >
        <circle cx="4" cy="4" r="4" fill={color} />
      </svg>
    );
  }
  return (
    <span
      className={`sd-category__dot sd-category--${color}`}
      aria-hidden="true"
    />
  );
}
