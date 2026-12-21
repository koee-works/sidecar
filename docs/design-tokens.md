# Design tokens

Every Sidecar screen takes its colours, type, spacing, shape, elevation and motion from one
token set, so new apps (notes, files, networking, host tools) look like one product.

| File | Role |
| --- | --- |
| `design/tokens.json` | Source of truth. Edit this. |
| `design/build_tokens.py` | Generates `tokens.css` and checks colour contrast (stdlib Python, no npm). |
| `crates/sidecar-web/static/tokens.css` | Generated CSS custom properties for every theme, served at `/assets/tokens.css`. |
| `crates/sidecar-web/static/themes.json` | Generated theme list for the Settings picker and server validation. |
| `crates/sidecar-web/static/theme.js` | Tiny head script that applies the saved theme before first paint. |
| `crates/sidecar-web/static/sidecar.css` | Base element styles and shared components, served at `/assets/sidecar.css`. |
| `design/icons.json` | The Lucide icons the app bundles (pinned version and checksum). |
| `design/build_icons.py` | Builds `icons.svg` from that list (downloads the pinned package once; stdlib Python). |
| `crates/sidecar-web/static/icons.svg` | Generated icon sprite, served at `/assets/icons.svg`. |
| `design/preview.html` | Every token, component and icon in light and dark. Serve the repo (`python3 -m http.server -d . 8000`) and open `/design/preview.html`. |

## Look

A dense network-console style: cool neutral greys, one crisp blue accent, flat white (or
charcoal) cards on a soft grey page, 4px corners on controls and 8px on cards, quiet dividers,
coloured status dots with a word next to them, 13px rows and controls, and line icons in the
sidebar, card titles and buttons. Inspired by the UniFi console's design language; no
Ubiquiti assets, names or fonts are used.

## Using them in a page

```html
<link rel="stylesheet" href="/assets/tokens.css">
<link rel="stylesheet" href="/assets/sidecar.css">
```

Then use `var(--sc-…)` for any value and the `sc-` classes for common parts:
`sc-topbar`, `sc-sidebar` + `sc-nav-item`, `sc-card` + `sc-card-header` + `sc-card-title`,
`sc-stat`, `sc-btn` (`--primary`, `--outline`, `--quiet`, `--danger`, `--icon`, `--sm`),
`sc-field` + `sc-input`, `sc-list` + `sc-row-main`, `sc-dl`, `sc-status` (`--ok`, `--warn`,
`--bad`, `--info`), `sc-tag` (same modifiers plus `--accent`), `sc-notice`, `sc-meta`,
`sc-muted`, `sc-truncate`.

Icons:

```html
<svg class="sc-icon" aria-hidden="true"><use href="/assets/icons.svg#wifi"/></svg>
```

`sc-icon--md` (20px) and `sc-icon--lg` (24px) make them bigger; they take the text colour.
In `static/js/core.js`, `icon("wifi")` builds the same element. To add one, put its Lucide name in
`design/icons.json` and run `python3 design/build_icons.py`. A Rust test fails if a page
uses an icon that is not in the sprite.

Rules of thumb:

- Never write a hex colour, px font size or one-off spacing in app CSS. If a token is missing,
  add it to `tokens.json` instead.
- Use semantic colour names (`--sc-color-surface`, `--sc-color-bad`), never palette steps.
  Palette values are deliberately not exported.
- Cards use a border, not a shadow. Shadows (`--sc-shadow-raised`, `--sc-shadow-overlay`) are
  for menus and dialogs that float above the page.
- Status colour is never the only signal: pair it with a word ("Connected", "Offline").
- Animate with `--sc-motion-duration-*` so reduced-motion users get 0ms automatically.

## Groups

- **color**: surfaces (`bg`, `surface`, `surface-raised`, `surface-sunken`, `surface-hover`,
  `surface-selected`), borders (`border`, `border-subtle`, `border-control`), text (`text`,
  `text-muted`, `text-disabled`), accent (`accent` and `accent-hover` for text and icons,
  `accent-fill` and `accent-fill-hover` for buttons, `accent-subtle`, `on-accent`,
  `focus-ring`), status (`ok`, `warn`, `bad`, `info`, each with `-subtle`; `on-bad`,
  `neutral-dot`), `scrim`.
- **font**: `family-sans` (Inter when the host has it, else the system UI font; nothing is
  downloaded), `family-mono`, sizes `xs` 11 · `sm` 12 · `md` 13 · `base` 14 · `lg` 16 ·
  `xl` 20 · `2xl` 24 · `3xl` 32 (in rem), weights `regular` and `semibold`, `leading-*`.
- **type**: roles that set size, line height, weight and letter spacing together. Use the
  role, not a raw size: `display` 32, `title` 22, `heading` 17, `subheading` 14, `stat` 24,
  `body` 14, `body-sm` 13, `label` 13 medium, `caption` 12, `overline` 11 uppercase, `code`.
  Large text is tightened (down to -0.022em), small caps text opened up (+0.06em). In CSS:
  `font-size: var(--sc-type-body-sm-size); line-height: var(--sc-type-body-sm-leading); …`,
  or the classes `.sc-text-<role>`. Headings map to roles: `h1` title, `h2` subheading,
  `h3` overline, `h4` label. Weights: regular 400, medium 500 (labels, buttons, nav),
  semibold 600 (headings, active nav), bold 700 (rare).
- **layout**: `page-pad`, `gap`, `card-pad`, `stack`, `row-pad`. These follow density.
- **space**: 4px grid, `space-0-5` (2px) to `space-16` (64px).
- **size**: control heights, minimum target, icon sizes, sidebar, content and prose widths.
- **radius**: `sm` 4 (controls, badges), `md` 8 (cards, dialogs), `lg`, `xl`, `pill`.
- **icon**: `stroke` width for Lucide icons.
- **border-width**, **focus**, **shadow**, **motion**, **z** (layering).
- **breakpoint**: `sm` 30rem · `md` 48rem · `lg` 64rem · `xl` 80rem, as literals for `@media`.

## Themes

Two independent choices, both set on `<html>`:

- **Mode**: follows the host's light or dark setting, or `data-theme="light"` / `"dark"` pins it.
- **Palette**: the default Sidecar colours, or `data-palette="gruvbox"`, `"nord"` or
  `"catppuccin"`. Each palette has a light and a dark variant.

Users pick both in **Settings → Appearance**. The choice is saved on the Sidecar
(`/api/prefs`, `prefs.json` in the data directory, outside the vault so it works while
locked), so it follows them to the next computer. `theme.js` applies the cached copy before
first paint so there is no flash.

To add a palette, add an entry under `themes` in `tokens.json` that sets **every** semantic
colour for light and dark, then run the build. It must pass the same contrast checks as the
default; the build lists any pair that falls short. `themes.json` (ids, labels, swatches)
is generated alongside `tokens.css`; the server only accepts palettes listed there.

Palette credits: Gruvbox by Pavel Pertsev, Nord by Arctic Ice Studio, Catppuccin by the
Catppuccin org, all MIT. A few colours are nudged darker or lighter to pass WCAG AA.

## Density

`<html data-density="dense">` or `"comfy"` (standard is the base values). Density changes
control heights, list row height, the status bar, the `layout` spacing, and the small text
roles (`body`, `body-sm`, `label`, `caption`, `code`). Headings stay the same size. Users
pick it in Settings → Appearance next to the theme; it's saved in the same prefs. To make a
new value follow density, add it under `density.dense` and `density.comfy` in `tokens.json`.

## Status bar

The strip along the bottom (`#statusbar`, `.sb-item` in `app.css`) shows internet (and
which connection), live download and upload speed, Tailscale, VPN, vault, and whether the
Sidecar is answering. Speeds come from `/api/traffic` (byte counters read from
`/proc/net/dev`, no helper needed) sampled every 2 s; the rest refresh every 15 s and pause
while the tab is hidden.

## Changing a token

```sh
$EDITOR design/tokens.json
python3 design/build_tokens.py        # rewrites tokens.css, fails if contrast drops below WCAG AA
```

CI runs `python3 design/build_tokens.py --check`, so a stale `tokens.css` or an unreadable
colour pair fails the build. A Rust test also fails if a stylesheet uses a token that does not exist.
