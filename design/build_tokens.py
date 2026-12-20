#!/usr/bin/env python3
"""Build crates/sidecar-web/static/tokens.css from design/tokens.json.

    python3 design/build_tokens.py          # regenerate tokens.css and themes.json
    python3 design/build_tokens.py --check  # CI: fail if tokens.css is stale or contrast fails

Standard library only, so it runs anywhere Python 3.8+ does (including the Pi).
Every colour pair in CONTRAST below is checked against WCAG 2.2 in both themes; a build
that would make text unreadable fails instead of shipping.
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "design" / "tokens.json"
OUT = ROOT / "crates" / "sidecar-web" / "static" / "tokens.css"
THEMES_OUT = ROOT / "crates" / "sidecar-web" / "static" / "themes.json"
DEFAULT_THEME = "sidecar"
PREFIX = "sc"

# (foreground, background, minimum ratio). 4.5 = body text, 3 = UI parts and focus rings.
CONTRAST = [
    *[("text", bg, 4.5) for bg in ("bg", "surface", "surface-raised", "surface-sunken", "surface-hover", "surface-selected")],
    *[("text", bg, 4.5) for bg in ("surface-field", "surface-active")],
    *[("text-muted", bg, 4.5) for bg in ("bg", "surface", "surface-raised", "surface-sunken", "surface-field", "surface-hover")],
    *[("accent", bg, 4.5) for bg in ("bg", "surface", "surface-sunken", "accent-subtle", "accent-subtle-hover")],
    ("on-accent", "accent-fill", 4.5),
    ("on-accent", "accent-fill-hover", 4.5),
    *[(s, bg, 4.5) for s in ("ok", "warn", "bad", "info") for bg in ("bg", "surface", f"{s}-subtle")],
    ("on-bad", "bad", 4.5),
    *[("border-control", bg, 3) for bg in ("bg", "surface", "surface-sunken", "surface-field")],
    *[("focus-ring", bg, 3) for bg in ("bg", "surface", "surface-sunken")],
    *[("neutral-dot", bg, 3) for bg in ("surface", "surface-raised")],
    *[("accent", "surface-selected", 4.5), ("text", "surface-selected", 4.5)],
]

REF = re.compile(r"\{([^}]+)\}")


def lookup(palette, path):
    node = palette
    for part in path.split("."):
        if not isinstance(node, dict) or part not in node:
            sys.exit(f"tokens.json: unknown palette reference {{{path}}}")
        node = node[part]
    if not isinstance(node, str):
        sys.exit(f"tokens.json: {{{path}}} is a group, not a colour")
    return node


def resolve(palette, value):
    return REF.sub(lambda m: lookup(palette, m.group(1)), value)


def is_themed(node):
    return isinstance(node, dict) and "light" in node and "dark" in node


def flatten(node, path=()):
    """Yield (path, leaf) for every token, skipping $-keys. Leaves are strings or {light, dark}."""
    for key, val in node.items():
        if key.startswith("$"):
            continue
        if isinstance(val, str) or is_themed(val):
            yield path + (key,), val
        else:
            yield from flatten(val, path + (key,))


def var(path):
    return f"--{PREFIX}-" + "-".join(path)


def luminance(css):
    m = re.fullmatch(r"#([0-9a-fA-F]{6})", css)
    if not m:
        return None
    chans = [int(m.group(1)[i:i + 2], 16) / 255 for i in (0, 2, 4)]
    lin = [c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in chans]
    return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]


def ratio(a, b):
    la, lb = luminance(a), luminance(b)
    hi, lo = max(la, lb), min(la, lb)
    return (hi + 0.05) / (lo + 0.05)


def check_contrast(name, colors, failures):
    for fg, bg, need in CONTRAST:
        for theme in ("light", "dark"):
            got = ratio(colors[theme][fg], colors[theme][bg])
            if got < need:
                failures.append(f"  {name} {theme}: {fg} on {bg} is {got:.2f}:1, needs {need}:1")


def block(selector, lines, indent=""):
    body = "\n".join(indent + l for l in lines)
    return f"{indent[:-2] if indent else ''}{selector} {{\n{body}\n{indent[:-2] if indent else ''}}}"


def build():
    data = json.loads(SRC.read_text())
    palette = data.pop("palette")
    breakpoints = data.pop("breakpoint")
    themes = {k: v for k, v in data.pop("themes").items() if not k.startswith("$")}
    densities = {k: v for k, v in data.pop("density").items() if not k.startswith("$")}
    default_label = data.pop("label")
    static, light, dark = [], [], []
    colors = {"light": {}, "dark": {}}
    for path, leaf in flatten(data):
        if is_themed(leaf):
            lv, dv = resolve(palette, leaf["light"]), resolve(palette, leaf["dark"])
            light.append(f"  {var(path)}: {lv};")
            dark.append(f"  {var(path)}: {dv};")
            if path[0] == "color":
                colors["light"][path[1]], colors["dark"][path[1]] = lv, dv
        else:
            static.append(f"  {var(path)}: {resolve(palette, leaf)};")

    failures = []
    check_contrast(DEFAULT_THEME, colors, failures)
    color_keys = list(colors["light"])
    theme_css, manifest = [], [{"id": DEFAULT_THEME, "label": default_label,
                                "swatches": swatches(colors)}]
    for tid, theme in themes.items():
        if not re.fullmatch(r"[a-z0-9-]{1,32}", tid) or tid == DEFAULT_THEME:
            sys.exit(f"tokens.json: bad theme id {tid!r}")
        tcolors = {"light": {}, "dark": {}}
        for key, val in theme["color"].items():
            if key.startswith("$"):
                continue
            tcolors["light"][key] = resolve(palette, val["light"])
            tcolors["dark"][key] = resolve(palette, val["dark"])
        missing = set(color_keys) ^ set(tcolors["light"])
        if missing:
            sys.exit(f"tokens.json: theme {tid} must set exactly the base colours; differs on {sorted(missing)}")
        check_contrast(tid, tcolors, failures)
        lines = {m: [f"  {var(('color', k))}: {tcolors[m][k]};" for k in color_keys] for m in ("light", "dark")}
        sel = f':root[data-palette="{tid}"]'
        theme_css.append(
            f"/* Theme: {theme['label']}. {theme.get('$description', '')} */\n"
            + block(sel, ["  color-scheme: light;"] + lines["light"]) + "\n"
            + "@media (prefers-color-scheme: dark) {\n"
            + block(f'  {sel}:not([data-theme="light"])', ["  color-scheme: dark;"] + lines["dark"], "  ") + "\n}\n"
            + block(f'{sel}[data-theme="dark"]', ["  color-scheme: dark;"] + lines["dark"])
        )
        manifest.append({"id": tid, "label": theme["label"], "swatches": swatches(tcolors)})
    static_names = {line.split(":")[0].strip() for line in static}
    density_css = []
    for did, overrides in densities.items():
        if not re.fullmatch(r"[a-z0-9-]{1,32}", did):
            sys.exit(f"tokens.json: bad density id {did!r}")
        lines = []
        for key, val in overrides.items():
            name = f"--{PREFIX}-{key}"
            if name not in static_names:
                sys.exit(f"tokens.json: density {did} overrides {name}, which is not a token")
            lines.append(f"  {name}: {val};")
        density_css.append(f"/* Density: {did} (standard is the base values). */\n" + block(f':root[data-density="{did}"]', lines))
    if failures:
        sys.exit("Contrast check failed:\n" + "\n".join(failures))

    bp = ", ".join(f"{k} {v}" for k, v in breakpoints.items() if not k.startswith("$"))
    durations = [line.split(":")[0].strip() for line in static if "-motion-duration-" in line]
    nl = "\n"
    css = f"""/* Sidecar design tokens. GENERATED from design/tokens.json by design/build_tokens.py.
   Do not edit by hand: change tokens.json and run `python3 design/build_tokens.py`.
   Breakpoints (use as literals in @media): {bp}. */

:root {{
  color-scheme: light;
{nl.join(static)}
{nl.join(light)}
}}

/* Dark theme: follows the host's setting unless the page pins one with data-theme. */
@media (prefers-color-scheme: dark) {{
  :root:not([data-theme="light"]) {{
    color-scheme: dark;
{nl.join("  " + l for l in dark)}
  }}
}}
:root[data-theme="dark"] {{
  color-scheme: dark;
{nl.join(dark)}
}}

{nl.join(t + nl for t in theme_css)}
{nl.join(t + nl for t in density_css)}
@media (prefers-reduced-motion: reduce) {{
  :root {{
{nl.join(f"    {d}: 0ms;" for d in durations)}
  }}
}}
"""
    return css, json.dumps(manifest, indent=2) + "\n"


def swatches(colors):
    pick = ("bg", "surface", "accent", "text")
    return {m: [colors[m][k] for k in pick] for m in ("light", "dark")}


def main():
    css, manifest = build()
    outputs = ((OUT, css), (THEMES_OUT, manifest))
    if "--check" in sys.argv:
        for path, text in outputs:
            if not path.exists() or path.read_text() != text:
                sys.exit(f"{path.relative_to(ROOT)} is out of date: run python3 design/build_tokens.py")
        print("tokens.css and themes.json are up to date and every contrast pair passes in every theme")
        return
    for path, text in outputs:
        path.write_text(text)
        print(f"wrote {path.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
