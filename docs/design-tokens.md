# Design tokens

Every Sidecar screen takes its colours, type, spacing, shape, elevation and motion from one
token set, so new apps (notes, files, networking, host tools) look like one product.

| File | Role |
| --- | --- |
| `design/tokens.json` | Source of truth. Edit this. |
| `design/build_tokens.py` | Generates `tokens.css` and checks colour contrast (stdlib Python, no npm). |
| `crates/sidecar-web/static/tokens.css` | Generated CSS custom properties, served at `/assets/tokens.css`. |
| `crates/sidecar-web/static/sidecar.css` | Base element styles and shared components, served at `/assets/sidecar.css`. |
| `design/preview.html` | Open in a browser to see every token and component in light and dark. |

## Using them in a page

```html
<link rel="stylesheet" href="/assets/tokens.css">
<link rel="stylesheet" href="/assets/sidecar.css">
```

Then use `var(--sc-…)` for any value and the `sc-` classes for common parts:
`sc-card`, `sc-btn` (`--primary`, `--danger`, `--quiet`, `--lg`), `sc-field` + `sc-input`,
`sc-list`, `sc-dl`, `sc-tag` (`--ok`, `--warn`, `--bad`, `--info`, `--accent`), `sc-notice`,
`sc-meta`, `sc-muted`, `sc-truncate`.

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
  `text-muted`, `text-disabled`), accent (`accent`, `accent-hover`, `accent-subtle`,
  `on-accent`, `focus-ring`), status (`ok`, `warn`, `bad`, `info`, each with `-subtle`;
  `on-bad`), `scrim`.
- **font**: `family-sans`/`family-mono` (system fonts only, nothing to download on the Pi),
  sizes `xs` 12 · `sm` 13 · `md` 14 · `base` 15 · `lg` 18 · `xl` 22 · `2xl` 28 (in rem),
  weights `regular` and `semibold`, `leading-*`.
- **space**: 4px grid, `space-0-5` (2px) to `space-16` (64px).
- **size**: control heights, minimum target, icon sizes, sidebar, content and prose widths.
- **radius**, **border-width**, **focus**, **shadow**, **motion**, **z** (layering).
- **breakpoint**: `sm` 30rem · `md` 48rem · `lg` 64rem · `xl` 80rem, as literals for `@media`.

## Themes

`tokens.css` follows the host's light or dark setting. A page can pin one with
`<html data-theme="light">` or `data-theme="dark"` (for a future theme switch in settings).

## Changing a token

```sh
$EDITOR design/tokens.json
python3 design/build_tokens.py        # rewrites tokens.css, fails if contrast drops below WCAG AA
```

CI runs `python3 design/build_tokens.py --check`, so a stale `tokens.css` or an unreadable
colour pair fails the build. A Rust test also fails if a stylesheet uses a token that does not exist.
