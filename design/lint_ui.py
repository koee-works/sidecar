#!/usr/bin/env python3
"""Check that Sidecar's UI code follows the Radix-based design standard (docs/ui-standard.md).

    python3 design/lint_ui.py          # CI runs this; exits 1 and lists every problem

Standard library only. What it enforces:

  Dashboard CSS (crates/sidecar-web/static/*.css except the generated tokens.css):
    1. No colour literals (hex, rgb(), hsl(), named colours). Colours come from
       --sc-color-* tokens, which map to Radix Colors steps. `transparent`,
       `currentColor` and color-mix() over tokens are fine.
    2. font-size, line-height, letter-spacing, font-weight, border-radius, box-shadow,
       padding, margin and gap use tokens (the Radix Themes scales), never raw rem or
       px. 0, auto, %, em, unitless numbers and hairlines up to 2px are allowed.
    3. z-index uses --sc-z-* (or 0, 1, -1).
    4. Only the Radix scale steps exist: --sc-space-1..9, --sc-radius-1..6/full,
       --sc-shadow-1..6, --sc-font-size-1..9 (the Rust test catches unknown tokens).
  Standalone CSS (host page, rescue pages, which can't load tokens.css):
    5. Every colour literal must be a value from the Radix palette in design/tokens.json.
  Dashboard JS modules:
    6. No colour literals, and inline styles may not set raw px or rem lengths.
  Page modules and app.css:
    7. Components are not restyled outside sidecar.css: app.css may not set the colours
       of the shared component selectors listed in COMPONENT_SELECTORS.
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "crates" / "sidecar-web" / "static"
TOKEN_CSS = [WEB / "sidecar.css", WEB / "app.css"]
STANDALONE_CSS = [ROOT / "crates" / "sidecar-hostlink" / "static" / "host.css", WEB / "rescue" / "rescue.css"]
JS_DIRS = [WEB / "js"]

SCALED_PROPS = re.compile(
    r"^(font-size|line-height|letter-spacing|font-weight|border-radius|border-(top|bottom)-(left|right)-radius|box-shadow|"
    r"padding(-(top|right|bottom|left|inline|block)(-(start|end))?)?|margin(-(top|right|bottom|left|inline|block)(-(start|end))?)?|"
    r"gap|row-gap|column-gap)$"
)
NAMED_COLORS = {"white", "black", "red", "green", "blue", "gray", "grey", "orange", "yellow", "purple", "pink", "silver", "navy"}
COLOR_LITERAL = re.compile(r"#[0-9a-fA-F]{3,8}\b|\b(rgba?|hsla?|oklch|lab|lch)\(")
LENGTH = re.compile(r"(?<![\w.-])(-?\d*\.?\d+)(px|rem)\b")
# Shared components live in sidecar.css. app.css lays them out but must not repaint them.
COMPONENT_SELECTORS = re.compile(
    r"^(button|\.button|button\.(ghost|danger|small|icon-only|link)|\.sc-btn[\w-]*|\.card|\.tag|\.sc-tag[\w-]*|\.sc-badge[\w-]*|"
    r"\.banner|\.notice|\.sc-callout[\w-]*|\.sc-notice[\w-]*|\.segmented( button)?|input|textarea|select|label|ul\.list|\.sc-list)"
    r"(:hover|:focus|:active|\[[^\]]+\])*$"
)
PAINT_PROPS = {"background", "background-color", "color", "border-color", "box-shadow", "border-radius", "font-size", "font-weight"}


def strip_comments(css):
    return re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), css, flags=re.S)


def declarations(css):
    """Yield (line, selector, property, value) for every declaration."""
    css = strip_comments(css)
    stack, buf, line, start_line = [], "", 1, 1
    for ch in css:
        if ch == "\n":
            line += 1
        if ch == "{":
            stack.append(buf.strip())
            buf, start_line = "", line
        elif ch in ";}":
            decl = buf.strip()
            if ":" in decl and stack and not stack[-1].startswith("@"):
                prop, _, val = decl.partition(":")
                yield start_line, stack[-1], prop.strip().lower(), val.strip()
            elif ":" in decl and stack and stack[-1].startswith("@") and not decl.startswith("@"):
                prop, _, val = decl.partition(":")
                yield start_line, stack[-1], prop.strip().lower(), val.strip()
            buf, start_line = "", line
            if ch == "}" and stack:
                stack.pop()
        else:
            if not buf.strip():
                start_line = line
            buf += ch


def lengths_ok(value):
    for m in LENGTH.finditer(value):
        num, unit = abs(float(m.group(1))), m.group(2)
        if unit == "px" and num <= 2:
            continue
        return m.group(0)
    return None


def palette_values():
    data = json.loads((ROOT / "design" / "tokens.json").read_text())
    out = set()

    def walk(node):
        if isinstance(node, str):
            if node.startswith("#"):
                out.add(node.lower())
        elif isinstance(node, dict):
            for v in node.values():
                walk(v)
    walk(data["palette"])
    out |= {"#fff", "#000"}
    return out


def rel(path):
    return path.relative_to(ROOT)


def check_token_css(path, problems):
    for line, sel, prop, val in declarations(path.read_text()):
        where = f"{rel(path)}:{line} ({sel[:60]} {{ {prop} }})"
        if prop.startswith("--"):
            continue  # local custom properties carry token values; their uses are checked
        lowered = re.sub(r"var\([^)]*\)", "", val.lower())
        if COLOR_LITERAL.search(val) or any(re.search(rf"(?<![\w-]){c}(?![\w-])", lowered) for c in NAMED_COLORS):
            if not (prop in ("content", "font-family", "grid-template-areas", "animation", "animation-name", "transition")):
                problems.append(f"{where}: colour literal '{val}'. Use a --sc-color-* token (Radix step).")
        if SCALED_PROPS.match(prop):
            bad = lengths_ok(val)
            if bad:
                problems.append(f"{where}: raw length {bad}. Use the Radix scale tokens (--sc-space-*, --sc-radius-*, type roles).")
            if prop == "font-weight" and not re.fullmatch(r"(var\(--sc-[\w-]+\)|inherit|normal)", val):
                problems.append(f"{where}: font-weight '{val}'. Use --sc-font-weight-* or a type role.")
        if prop == "z-index" and not re.fullmatch(r"(var\(--sc-z-[\w-]+\)|-?[01]|auto)", val):
            problems.append(f"{where}: z-index '{val}'. Use a --sc-z-* token.")
        if path.name == "app.css" and prop in PAINT_PROPS:
            for part in (s.strip() for s in sel.split(",")):
                if COMPONENT_SELECTORS.match(part):
                    problems.append(f"{where}: app.css repaints the shared component '{part}'. Add a variant in sidecar.css instead.")


def check_standalone_css(path, allowed, problems):
    for line, sel, prop, val in declarations(path.read_text()):
        for m in re.finditer(r"#[0-9a-fA-F]{3,8}\b", val):
            if m.group(0).lower() not in allowed:
                problems.append(f"{rel(path)}:{line}: {m.group(0)} is not a Radix palette colour from design/tokens.json.")
        if re.search(r"\b(rgba?|hsla?)\(", val) and not prop.startswith("--"):
            problems.append(f"{rel(path)}:{line}: use a palette hex in a custom property, not '{val}'.")


def check_js(path, problems):
    text = path.read_text()
    for i, line in enumerate(text.splitlines(), 1):
        code = re.sub(r"//.*$", "", line)
        for m in re.finditer(r"[\"'`](#[0-9a-fA-F]{3,8})[\"'`]|[\"'`]\s*(rgba?|hsla?)\(", code):
            problems.append(f"{rel(path)}:{i}: colour literal in JS. Use a class or a --sc-color-* token.")
        m = re.search(r"\.style\.(\w+)\s*=\s*([\"'`])(.*?)\2", code)
        if m and m.group(1) not in ("width", "height", "transform", "display"):
            bad = lengths_ok(m.group(3))
            if bad:
                problems.append(f"{rel(path)}:{i}: inline style {m.group(1)} = '{m.group(3)}'. Use var(--sc-space-*) or a class.")


def main():
    problems = []
    for path in TOKEN_CSS:
        check_token_css(path, problems)
    allowed = palette_values()
    for path in STANDALONE_CSS:
        check_standalone_css(path, allowed, problems)
    for d in JS_DIRS:
        for path in sorted(d.rglob("*.js")):
            check_js(path, problems)
    if problems:
        print("UI standard check failed (rules: docs/ui-standard.md):")
        print("\n".join("  " + p for p in problems))
        sys.exit(1)
    print("UI standard check passed: dashboard CSS and JS use only Radix-based tokens and components")


if __name__ == "__main__":
    main()
