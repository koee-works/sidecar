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

Radix: Radix Colors scales (slate gray, indigo accent by default) and Radix Themes sizes,
spacing, radius, shadows and components, rebuilt in plain CSS. The full rules, the token →
Radix step table and the component map are in [ui-standard.md](ui-standard.md); read that
before changing any UI.

## Using them in a page

```html
<link rel="stylesheet" href="/assets/tokens.css">
<link rel="stylesheet" href="/assets/sidecar.css">
```

Then use `var(--sc-…)` for any value and the components in `sidecar.css` (see the table in
[ui-standard.md](ui-standard.md#components)): `sc-btn` with Radix variants and sizes,
`sc-card`, `sc-badge`, `sc-callout`, `sc-input`, `sc-switch`, `sc-segmented`, `sc-list`,
`sc-dl`, `sc-status`, `sc-progress`, `sc-skeleton`, `sc-popover`, `sc-dialog`.

Icons:

```html
<svg class="sc-icon" aria-hidden="true"><use href="/assets/icons.svg#wifi"/></svg>
```

`sc-icon--md` (20px) and `sc-icon--lg` (24px) make them bigger; they take the text colour.
In `static/js/core.js`, `icon("wifi")` builds the same element. To add one, put its Lucide name in
`design/icons.json` and run `python3 design/build_icons.py`. A Rust test fails if a page
uses an icon that is not in the sprite.

Rules of thumb (the full list is in [ui-standard.md](ui-standard.md)):

- Never write a hex colour, px font size or one-off spacing in app CSS. If a token is missing,
  add it to `tokens.json` instead. `design/lint_ui.py` fails CI otherwise.
- Use semantic colour names (`--sc-color-surface`, `--sc-color-bad`), never palette steps.
  Palette values are deliberately not exported.
- Cards use a border, not a shadow. Shadows (`--sc-shadow-1..6`) are for things that float.
- Status colour is never the only signal: pair it with a word ("Connected", "Offline").
- Animate with `--sc-motion-duration-*` so reduced-motion users get 0ms automatically.

## Groups

- **palette**: the Radix Colors scales (12 steps, light and dark). Not exported as CSS.
- **color**: semantic colours, each one Radix step (table in ui-standard.md): surfaces
  (`bg`, `surface`, `surface-raised`, `surface-sunken`, `surface-field`, `surface-hover`,
  `surface-active`, `surface-selected`), borders (`border`, `border-subtle`,
  `border-control`), text (`text`, `text-muted`, `text-disabled`), accent (`accent`,
  `accent-hover`, `accent-fill`, `accent-fill-hover`, `accent-subtle`,
  `accent-subtle-hover`, `on-accent`, `focus-ring`), status (`ok`, `warn`, `bad`, `info`,
  each with `-subtle`; `on-bad`, `neutral-dot`), `scrim`.
- **scaling**: the Radix Themes scaling factor (density sets it).
- **font**: families (Inter when the host has it, else the system font; nothing is
  downloaded), Radix `size-1..9`, `line-height-1..9`, `letter-spacing-1..9`, weights
  `light` `regular` `medium` `bold`, and `leading-prose` for long-form reading.
- **type**: roles that set size, line height, weight and letter spacing together, each a
  Radix text size: `clock` 8, `display` 7, `title` 6, `heading` 4, `subheading` 3, `stat` 6, `body` 2,
  `label` 2 medium, `caption` 1, `code`. Classes `.sc-text-<role>`.
- **layout**: `page-pad`, `gap`, `card-pad`, `stack`, `row-pad`, built from the space scale.
- **space**: Radix `space-1..9` (4 to 64px).
- **size**: control heights (Radix sizes 1 to 3), row, icons, sidebar, content and prose widths.
- **radius**: Radix `radius-1..6` and `full`.
- **shadow**: Radix `shadow-1..6`.
- **icon**: `stroke` width for Lucide icons.
- **border-width**, **focus**, **motion**, **z** (layering).
- **breakpoint**: `sm` 30rem · `md` 48rem · `lg` 64rem · `xl` 80rem, as literals for `@media`.

## Themes

Two independent choices, both set on `<html>`:

- **Mode**: follows the host's light or dark setting, or `data-theme="light"` / `"dark"` pins it.
- **Palette**: the default Sidecar colours, or `data-palette="gruvbox"`, `"nord"` or
  `"catppuccin"`. Each palette has a light and a dark variant.

Users pick both in **Settings → Appearance**. The choice is saved on the Sidecar
(`/api/prefs`, `prefs.json` in the data directory, outside the vault so it works while
locked), so it follows them to the next computer. `theme.js` applies the cached copy before
first paint so there is no flash. Density and the collapsed or expanded sidebar are saved the
same way.

To add a palette, add an entry under `themes` in `tokens.json` that sets **every** semantic
colour for light and dark, then run the build. It must pass the same contrast checks as the
default; the build lists any pair that falls short. `themes.json` (ids, labels, swatches)
is generated alongside `tokens.css`; the server only accepts palettes listed there.

Palette credits: Gruvbox by Pavel Pertsev, Nord by Arctic Ice Studio, Catppuccin by the
Catppuccin org, all MIT. A few colours are nudged darker or lighter to pass WCAG AA. Radix
Colors by WorkOS, MIT.

## Density

`<html data-density="dense">` or `"comfy"` (standard is the base values). Density is Radix
Themes' `scaling`: dense sets `--sc-scaling` to 0.9 and comfy to 1.1, and every space, type,
radius and control-size token multiplies by it. Users pick it in Settings → Appearance next
to the theme; it's saved in the same prefs.

## Status bar

The strip along the bottom (`#statusbar`, `.sb-item` in `app.css`) shows internet (and
which connection), live download and upload speed, Tailscale, VPN, vault, and whether the
Sidecar is answering. Speeds come from `/api/traffic` (byte counters read from
`/proc/net/dev`, no helper needed) sampled every 2 s; the rest refresh every 15 s and pause
while the tab is hidden.

## Clock, calendar and usage

Three cards on Home (`static/js/home/`). The clock and calendar use the browser's own time,
time zone and language, so they work offline and ask the Sidecar nothing. The calendar has
no events; one that keeps them is for an add-on. Usage comes from `/api/usage` (`/proc`,
`/sys/class/thermal` and the disk, no helper needed) every 3 s while Home is open and the
tab is visible. Like the network speeds, the processor's load is worked out in the browser
from two readings.

## Changing a token

```sh
$EDITOR design/tokens.json
python3 design/build_tokens.py        # rewrites tokens.css, fails if contrast drops below WCAG AA
```

CI runs `python3 design/build_tokens.py --check` and `python3 design/lint_ui.py`, so a stale
`tokens.css`, an unreadable colour pair or CSS that steps outside the Radix scales fails the build. A Rust test also fails if a stylesheet uses a token that does not exist.
