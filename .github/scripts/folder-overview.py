#!/usr/bin/env python3
"""Draws the folder overview in the README, once for a light and once for a dark background."""

import pathlib

ASSETS = pathlib.Path(__file__).resolve().parents[1] / "assets"

FOLDER, SETTINGS, SOURCE, RESULT = "folder", "settings", "source", "result"
MOVIE, EPISODE = "The Movie (2021).mkv", "Episode 01.mkv"

INPUT = [
    (0, FOLDER, "movies"),
    (1, SETTINGS, "encode.toml"),
    (1, SOURCE, MOVIE),
    (0, FOLDER, "anime"),
    (1, SETTINGS, "encode.toml"),
    (1, FOLDER, "The Show"),
    (2, SOURCE, EPISODE),
]
OUTPUT = [(0, RESULT, MOVIE), (0, FOLDER, "The Show"), (1, RESULT, EPISODE)]
PROCESSED = [(0, SOURCE, MOVIE), (0, FOLDER, "The Show"), (1, SOURCE, EPISODE)]

THEMES = {
    "light": {
        "text": "#1f2328",
        "note": "#59636e",
        "line": "#d1d9e0",
        "card": "#f6f8fa",
        FOLDER: "#54aeff",
        SETTINGS: "#8250df",
        SOURCE: "#59636e",
        RESULT: "#e8590c",
    },
    "dark": {
        "text": "#f0f6fc",
        "note": "#9198a1",
        "line": "#3d444d",
        "card": "#151b23",
        FOLDER: "#54aeff",
        SETTINGS: "#ab7df8",
        SOURCE: "#9198a1",
        RESULT: "#ff922b",
    },
}

VIDEO = (
    '<rect x="1" y="2.75" width="14" height="10.5" rx="1.5" fill="none" stroke="{0}" stroke-width="1.5"/>'
    '<path d="M6.25 5.5v5L10.5 8z" fill="{0}"/>'
)
ICONS = {
    FOLDER: '<path d="M0 3.5A1.5 1.5 0 0 1 1.5 2h4L7 4h7.5A1.5 1.5 0 0 1 16 5.5v7a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 0 12.5z" fill="{0}"/>',
    SETTINGS: (
        '<path d="M1 4h14M1 8h14M1 12h14" stroke="{0}" stroke-width="1.5" stroke-linecap="round"/>'
        '<g fill="{0}"><circle cx="10.5" cy="4" r="2"/><circle cx="5" cy="8" r="2"/><circle cx="10.5" cy="12" r="2"/></g>'
    ),
    SOURCE: VIDEO,
    RESULT: VIDEO,
}

WIDTH, CARD, ROW, HEADER, GAP = 830, 350, 30, 46, 20


def icon(kind, x, y, colors):
    return f'<g transform="translate({x} {y})">{ICONS[kind].format(colors[kind])}</g>'


def card(x, y, height, name, note, rows, colors):
    parts = [
        f'<rect x="{x + 0.5}" y="{y + 0.5}" width="{CARD - 1}" height="{height - 1}" rx="10" fill="{colors["card"]}" stroke="{colors["line"]}"/>',
        f'<path d="M{x} {y + HEADER - 6.5}h{CARD}" stroke="{colors["line"]}"/>',
        icon(FOLDER, x + 18, y + 12, colors),
        f'<text x="{x + 43}" y="{y + 25}" font-weight="600" fill="{colors["text"]}">{name}</text>',
        f'<text x="{x + CARD - 18}" y="{y + 25}" text-anchor="end" font-size="13" fill="{colors["note"]}">{note}</text>',
    ]
    for number, (depth, kind, label) in enumerate(rows):
        left, top = x + 43 + depth * 25, y + HEADER + 6 + number * ROW
        parts.append(icon(kind, left, top, colors))
        parts.append(
            f'<text x="{left + 25}" y="{top + 13}" fill="{colors["text"]}">{label}</text>'
        )
    return "".join(parts)


def arrow(start, end, color):
    left, right = CARD + 12, WIDTH - CARD - 18
    middle = (left + right) / 2
    return (
        f'<path d="M{left} {start}C{middle} {start} {middle} {end} {right} {end}" fill="none" stroke="{color}" stroke-width="2"/>'
        f'<path d="M{right - 2} {end - 6}l9 6-9 6z" fill="{color}"/>'
    )


for theme, colors in THEMES.items():
    small = HEADER + len(OUTPUT) * ROW + 12
    height = 2 * small + GAP
    right = WIDTH - CARD
    body = [
        card(0, 0, height, "input", "your videos", INPUT, colors),
        card(right, 0, small, "output", "finished AV1 videos", OUTPUT, colors),
        card(
            right,
            small + GAP,
            small,
            "input/processed",
            "your originals",
            PROCESSED,
            colors,
        ),
        arrow(height / 2, small / 2, colors[RESULT]),
        arrow(height / 2, small * 1.5 + GAP, colors[SOURCE]),
    ]
    (ASSETS / f"folders-on-{theme}.svg").write_text(
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {height}" width="{WIDTH}" height="{height}" '
        "font-family=\"-apple-system,BlinkMacSystemFont,'Segoe UI','Noto Sans',Helvetica,Arial,sans-serif\" font-size=\"14\">"
        + "".join(body)
        + "</svg>\n",
        encoding="utf-8",
    )
