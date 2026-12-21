# Working on Sidecar

## UI: follow the Radix standard

All dashboard, host-page and rescue-page UI follows the Radix design language, rebuilt in
plain CSS (no React, no build step). Before touching any CSS, HTML or page module, read
[docs/ui-standard.md](docs/ui-standard.md). In short:

- Use the components in `crates/sidecar-web/static/sidecar.css` (Radix Themes look-alikes:
  `sc-btn` with solid/soft/surface/outline/ghost variants and sizes 1 to 3, `sc-card`,
  `sc-badge`, `sc-callout`, `sc-input`, `sc-switch`, `sc-segmented`, `sc-list`, `sc-dl`...).
  Don't restyle them in `app.css`; add a Radix variant in `sidecar.css`.
- Colours only from `--sc-color-*` tokens (each is a Radix Colors step). Spacing, radius,
  shadow and type only from the Radix scales (`--sc-space-1..9`, `--sc-radius-1..6`,
  `--sc-shadow-1..6`, type roles). No raw hex, px or rem for those.
- Tokens live in `design/tokens.json`; run `python3 design/build_tokens.py` after editing.
- Keep all themes (Sidecar, Gruvbox, Nord, Catppuccin; light and dark) and densities working.
- Lucide icons only, apart from the Sidecar mark. To change the app icon, replace
  `design/app-icon.svg` and run `python3 design/build_app_icon.py`, then `python3 design/build_icons.py`.

Before pushing UI changes, run:

```sh
python3 design/build_tokens.py --check
python3 design/lint_ui.py
python3 design/build_app_icon.py --check
cargo test -p sidecar-web
```
