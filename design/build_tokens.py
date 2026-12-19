#!/usr/bin/env python3
"""Build crates/sidecar-web/static/tokens.css from design/tokens.json.

    python3 design/build_tokens.py          # regenerate tokens.css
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
PREFIX = "sc"

# (foreground, background, minimum ratio). 4.5 = body text, 3 = UI parts and focus rings.
CONTRAST = [
    *[("text", bg, 4.5) for bg in ("bg", "surface", "surface-raised", "surface-sunken", "surface-hover", "surface-selected")],
    *[("text-muted", bg, 4.5) for bg in ("bg", "surface", "surface-raised", "surface-sunken", "surface-hover")],
    *[("accent", bg, 4.5) for bg in ("bg", "surface", "surface-sunken", "accent-subtle")],
    ("on-accent", "accent-fill", 4.5),
    ("on-accent", "accent-fill-hover", 4.5),
    *[(s, bg, 4.5) for s in ("ok", "warn", "bad", "info") for bg in ("bg", "surface", f"{s}-subtle")],
    ("on-bad", "bad", 4.5),
    *[("border-control", bg, 3) for bg in ("bg", "surface", "surface-sunken")],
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


def build():
    data = json.loads(SRC.read_text())
    palette = data.pop("palette")
    breakpoints = data.pop("breakpoint")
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
    for fg, bg, need in CONTRAST:
        for theme in ("light", "dark"):
            got = ratio(colors[theme][fg], colors[theme][bg])
            if got < need:
                failures.append(f"  {theme}: {fg} on {bg} is {got:.2f}:1, needs {need}:1")
    if failures:
        sys.exit("Contrast check failed:\n" + "\n".join(failures))

    bp = ", ".join(f"{k} {v}" for k, v in breakpoints.items() if not k.startswith("$"))
    durations = [line.split(":")[0].strip() for line in static if "-motion-duration-" in line]
    nl = "\n"
    return f"""/* Sidecar design tokens. GENERATED from design/tokens.json by design/build_tokens.py.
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

@media (prefers-reduced-motion: reduce) {{
  :root {{
{nl.join(f"    {d}: 0ms;" for d in durations)}
  }}
}}
"""


def main():
    css = build()
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text() != css:
            sys.exit(f"{OUT.relative_to(ROOT)} is out of date: run python3 design/build_tokens.py")
        print("tokens.css is up to date and every contrast pair passes")
        return
    OUT.write_text(css)
    print(f"wrote {OUT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
