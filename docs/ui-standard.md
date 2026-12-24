# UI standard: Radix, in plain CSS

Every Sidecar screen follows the [Radix](https://www.radix-ui.com/) design language:
**Radix Colors** for every colour and **Radix Themes** for components, sizes, spacing, type,
radius and shadows. The dashboard has no React and no build step, so we don't ship Radix's
React components. We rebuild them in plain CSS (`crates/sidecar-web/static/sidecar.css`) on
tokens generated from the Radix scales (`design/tokens.json`). This page is the rulebook. CI
enforces most of it (`python3 design/lint_ui.py`, `python3 design/build_tokens.py --check`,
and the Rust token/icon test).

Sources: `@radix-ui/colors` 3.0.0 and `@radix-ui/themes` 3.3.0 (both MIT). When Radix
changes, copy values from those packages, never by eye.

## The rules

1. **Use a component before writing CSS.** Buttons, fields, cards, badges, callouts, rows,
   switches and the rest are in `sidecar.css`. Page CSS (`app.css`) only lays things out.
   It never repaints a shared component; a new look is a new variant in `sidecar.css`,
   copied from the matching Radix Themes component.
2. **Colours only from `--sc-color-*` tokens.** No hex, `rgb()` or named colours in CSS or
   JS. Each semantic token is one Radix step (table below). If none fits, add a token to
   `tokens.json` that names its Radix step, and give every theme a value.
3. **Sizes only from the Radix scales.** Padding, margin and gap use `--sc-space-1..9`;
   corners `--sc-radius-1..6` or `--sc-radius-full`; elevation `--sc-shadow-1..6`; text a
   type role. No raw `px` or `rem` there (hairlines up to 2px and `em` are fine). Half steps
   are `calc(var(--sc-space-1) / 2)`, the way Radix writes them.
4. **Radix sizes for controls.** Size 1 = 24px, size 2 = 32px (default), size 3 = 40px.
   Radius follows size: 1 → radius-1, 2 → radius-2, 3 → radius-3, cards radius-4,
   dialogs radius-5.
5. **Radix variants, not new styles.** Buttons: solid (main action, one per area), soft
   (secondary), surface, outline, ghost (toolbars, quiet actions). Badges: soft by
   default. Callouts: soft, text in the callout colour.
6. **Switch for settings that apply at once, checkbox for choices you submit.**
7. **Lucide icons stay** (Radix Icons is React-first). 16px in text and buttons. The one
   exception is Sidecar's own mark, `#sidecar` in the sprite (sidebar brand). Every app icon
   (favicon, manifest PNGs, apple-touch icon, drive pages) is generated from
   `design/app-icon.svg` by `python3 design/build_app_icon.py`; never edit the outputs by hand.
   Use icons to tell things apart: page titles, section and part headings, facts (`fact()` in
   `ui.js`), folds, rows of different kinds, and buttons that do something. A row's icon shows
   what kind of thing it is (its network type, file type, Wi-Fi strength). Skip an icon that
   would be the same on every row, and never let one stand in for text except in a control
   with a tooltip and an accessible name.
8. **Accessibility beats pixel-matching.** Where a Radix step misses WCAG AA we take the
   nearest step that passes and say so in `tokens.json` (field borders and focus rings
   use step 9, and a few step-11 text colours lean toward 12). `build_tokens.py` fails
   the build if any theme misses a contrast pair.
9. **Every page has one H1: its name.** Build it with `pageHead()` in `ui.js`, outside the
   part that changes, so it stays while the page loads or the vault is locked. Cards under it,
   the vault lock included, use `h2`. Full-window views (an open add-on, a remote session)
   put a compact H1 in their top bar instead.
10. **Themes and density keep working.** Never hard-code a colour that only looks right in
   the default theme. Density is Radix Themes `scaling` (dense 90%, comfy 110%); anything
   built from the scales follows it for free.

## Colour: semantic token → Radix step

Default theme: Radix **slate** (gray) with **indigo** (accent), the Radix Themes defaults.
Status colours: green, amber, red, blue.

| Token | Light | Dark | Radix role |
| --- | --- | --- | --- |
| `bg` | slate 2 | slate 1 | app background |
| `surface`, `surface-raised` | white | slate 2 | panel (Card, Popover) |
| `surface-sunken` | slate 2 | slate 1 | subtle background (wells, code) |
| `surface-field` | white | slate 1 | TextField surface |
| `surface-hover` | slate 3 | slate 3 | component background, hovered row |
| `surface-active` | slate 4 | slate 4 | hovered component |
| `surface-selected` | indigo 3 | indigo 3 | selected row, current nav |
| `border-subtle` | slate 5 | slate 5 | row dividers (Table) |
| `border` | slate 6 | slate 6 | panel borders, separators |
| `border-control` | slate 9 | slate 9 | field and outline edges (Radix uses 7; 9 for 3:1) |
| `text` | slate 12 | slate 12 | high-contrast text |
| `text-muted` | slate 11 | slate 11 | low-contrast text |
| `text-disabled` | slate 8 | slate 8 | disabled |
| `accent` / `accent-hover` | indigo 11 / 12 | indigo 11 / 12 | accent text, links |
| `accent-fill` / `-hover` | indigo 9 / 10 | indigo 9 / 10* | solid fill |
| `accent-subtle` / `-hover` | indigo 3 / 4 | indigo 3 / 4 | soft fill |
| `focus-ring` | indigo 9 | indigo 9 | focus (Radix uses 8; 9 for 3:1) |
| `ok`, `warn`, `bad`, `info` | green, amber, red, blue 11* | 11 | status text |
| `*-subtle` | step 3 | step 3 | status soft fill |

\* nudged slightly toward the next step to pass WCAG AA (see `palette.aa` in `tokens.json`).

The Gruvbox, Nord and Catppuccin themes set the same tokens from their own palettes.

## Scales (Radix Themes, at 100% scaling)

- **Space** `--sc-space-1..9`: 4, 8, 12, 16, 24, 32, 40, 48, 64px.
- **Font size** `--sc-font-size-1..9`: 12, 14, 16, 18, 20, 24, 28, 35, 60px, with
  `--sc-font-line-height-*` and `--sc-font-letter-spacing-*`.
- **Weights**: light 300, regular 400, medium 500 (buttons, badges, labels), bold 700 (headings).
- **Radius** `--sc-radius-1..6`: 3, 4, 6, 8, 12, 16px, plus `full`.
- **Shadow** `--sc-shadow-1..6`: Radix's, without the 1px ring (our panels draw a border).
- **Type roles** (use these, not raw sizes): `clock` 8, `display` 7, `title` 6, `heading` 4,
  `subheading` 3, `stat` 6 (all bold); `body` 2, `label` 2 medium, `caption` 1, `code`.
  `h1` = title, `h2` = subheading, `h3` = label in muted text, `h4` = label.

## Components

| Radix Themes | Sidecar | Older names still styled |
| --- | --- | --- |
| Button / IconButton | `.sc-btn` + `--solid` `--soft` `--surface` `--outline` `--ghost`, `--gray` `--red`, `--1` `--3`, `--icon` | `<button>` (solid), `.ghost` (soft gray), `.danger` (ghost red), `.small` (size 1), `.icon-only` |
| Link | `a`, `.sc-link` | `button.link` |
| Card | `.sc-card`, `.sc-card-header`, `.sc-card-title` | `.card`, `.card-head`, `.status`, `.tile` |
| Badge | `.sc-badge` + `--accent` `--ok` `--warn` `--bad` `--info`, `--solid` `--surface` `--outline`, `--2` | `.sc-tag`, `.tag` |
| Callout | `.sc-callout` + `--info` `--ok` `--warn` `--bad` `--gray` | `.sc-notice`, `.banner`, `.notice` |
| TextField / TextArea / Select | `.sc-input` (and bare `input`, `textarea`, `select`), `.sc-field`, `.sc-hint` | `.field`, `.hint` |
| Checkbox / Radio | native `input`, accent fill, 16px | |
| Switch | `<input type="checkbox" role="switch" class="sc-switch">` | |
| SegmentedControl | `.sc-segmented` with `aria-pressed` buttons | `.segmented` |
| Table (ghost) | `.sc-list` rows, `.sc-row-main` | `ul.list` |
| DataList | `.sc-dl` | `dl.facts` |
| Kbd / Code | `kbd`, `code` | |
| Table of days (Radix has no calendar) | `.sc-calendar`, `aria-current="date"` on today, `.is-outside` for other months | |
| Separator / Progress / Skeleton | `.sc-separator`, `.sc-progress` + `--warn`, `.sc-skeleton` | `.files-bar`, `.skeleton` |
| Popover / Dialog | `.sc-popover`, `.sc-dialog` + `--full` | `#toast`, `.change-panel` |
| Tooltip | `.sc-tooltip`, for icon-only controls (`js/sidebar.js` shows it in the sidebar) | |

`design/preview.html` shows every component, variant, size and token in every theme and
density. Serve the repo (`python3 -m http.server -d . 8000`) and open `/design/preview.html`.

## Adding something new

1. Find the Radix Themes component that does the job and read its CSS in
   `@radix-ui/themes/src/components/<name>.css` for sizes and colour steps.
2. Add it to `sidecar.css` with `sc-` names, using only tokens. Name the Radix component in
   a comment above it.
3. Add it to `design/preview.html` and to the table above.
4. Run `python3 design/lint_ui.py`, `python3 design/build_tokens.py --check` and `cargo test`.

Standalone pages that can't load `tokens.css` (the host page, the rescue pages) copy the
default theme's Radix values into a few custom properties; the lint checks that each hex is
a Radix palette colour from `tokens.json`.

The rescue pages also have their own icon sprite, `static/rescue/icons.svg`, because the
dashboard's needs a sign-in. Add an icon to the `rescue` list in `design/icons.json` and run
`python3 design/build_icons.py`. Their controls are one Radix size up (48px), for thumbs.
