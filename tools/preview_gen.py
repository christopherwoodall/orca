#!/usr/bin/env python3
"""ORCA social preview generator — 1280x640 OG card + 1080x1080 square.

Pure PIL (no numpy): GitHub-dark gradient background, orca mark, product
name, tagline, live-scan mock card with animated-looking signal bars,
band chips with RAT labels. Text rendered with DejaVu Sans Bold.
"""
from PIL import Image, ImageDraw, ImageFont, ImageFilter
import math, os, sys

W, H = 1280, 640
BG_TOP = (13, 17, 23)      # #0d1117
BG_BOT = (3, 6, 12)        # deep
BLUE = (77, 159, 255)      # #4d9fff
GREEN = (63, 214, 140)     # #3fd68c
AMBER = (227, 179, 65)
TXT = (220, 227, 236)
DIM = (125, 136, 150)
FAINT = (90, 100, 114)
PANEL = (17, 22, 31)
LINE = (31, 39, 51)

FONT_DIR = "/System/Library/Fonts/Supplemental"
if not os.path.isdir(FONT_DIR):
    FONT_DIR = "/usr/share/fonts/truetype/dejavu"

def font(size, bold=True):
    names = [
        f"{FONT_DIR}/DejaVuSans-Bold.ttf" if not os.path.isdir(FONT_DIR) else None,
        f"{FONT_DIR}/Arial Bold.ttf",
        f"{FONT_DIR}/Helvetica Bold.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
        "/System/Library/Fonts/SFNS.ttf",
    ]
    names = [n for n in names if n and os.path.exists(n)]
    if names:
        return ImageFont.truetype(names[0], size)
    return ImageFont.load_default()

def lerp(a, b, t):
    return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))

def gradient(draw, w, h):
    for y in range(h):
        draw.line([(0, y), (w, y)], fill=lerp(BG_TOP, BG_BOT, y / h))

def rounded(draw, box, r, fill=None, outline=None, width=1):
    draw.rounded_rectangle(box, radius=r, fill=fill, outline=outline, width=width)

def orca_mark(draw, cx, cy, s, fill, eye=None):
    """Simple orca: rounded body, white eye patch, belly."""
    # Body: ellipse-ish blob
    draw.ellipse([cx - s, cy - s * 0.72, cx + s, cy + s * 0.72], fill=fill)
    # Dorsal fin
    draw.polygon([(cx - s * 0.25, cy - s * 0.68), (cx + s * 0.05, cy - s * 1.15), (cx + s * 0.3, cy - s * 0.66)], fill=fill)
    # Tail
    draw.polygon([(cx + s * 0.85, cy), (cx + s * 1.35, cy - s * 0.45), (cx + s * 1.28, cy + s * 0.05), (cx + s * 1.35, cy + s * 0.5)], fill=fill)
    # Eye patch (white oval)
    peye = eye or (240, 246, 252)
    draw.ellipse([cx - s * 0.52, cy - s * 0.34, cx - s * 0.1, cy + s * 0.02], fill=peye)
    # Pectoral fin
    draw.polygon([(cx - s * 0.5, cy + s * 0.3), (cx - s * 0.9, cy + s * 0.85), (cx - s * 0.25, cy + s * 0.62)], fill=fill)

def glow_orb(img, cx, cy, r, color, alpha=60):
    orb = Image.new("RGBA", img.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(orb)
    d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=color + (alpha,))
    orb = orb.filter(ImageFilter.GaussianBlur(r * 0.6))
    img.alpha_composite(orb)

def bars(draw, x, y, level, seg_h=6, gap=3, w=5):
    """5-segment signal bars, `level` of 5 lit."""
    for i in range(5):
        h = seg_h * (i + 1)
        col = GREEN if i < level else (40, 49, 61)
        draw.rounded_rectangle([x + i * (w + gap), y + seg_h * 5 - h, x + i * (w + gap) + w, y + seg_h * 5], radius=1, fill=col)

def main():
    img = Image.new("RGBA", (W, H))
    d = ImageDraw.Draw(img)
    gradient(d, W, H)

    # Ambient glows
    glow_orb(img, 1090, 120, 220, BLUE, 26)
    glow_orb(img, 180, 520, 260, (47, 111, 254), 20)
    d = ImageDraw.Draw(img)

    # ---- Left: brand block ----
    orca_mark(d, 150, 150, 62, (31, 90, 180))
    f_title = font(88)
    f_sub = font(30)
    f_small = font(22)
    d.text((150, 250), "ORCA", font=f_title, fill=(255, 255, 255))
    d.text((152, 352), "Passive cell-site monitor", font=f_sub, fill=TXT)
    d.text((152, 396), "IMSI-catcher detection · ESP32-S3 · RX-only SDR", font=f_small, fill=DIM)

    # Feature chips
    chips = ["Rust · no_std", "LTE PSS/SSS sync", "9 detection heuristics"]
    cx = 152
    cy = 470
    for c in chips:
        wch = d.textlength(c, font=f_small) + 34
        rounded(d, [cx, cy, cx + wch, cy + 44], 22, fill=(20, 28, 40), outline=LINE, width=1)
        d.text((cx + 17, cy + 10), c, font=f_small, fill=BLUE)
        cx += wch + 14

    # ---- Right: live-scan card mock ----
    card_x, card_y, card_w, card_h = 660, 120, 500, 400
    shadow = Image.new("RGBA", img.size, (0, 0, 0, 0))
    ds = ImageDraw.Draw(shadow)
    rounded(ds, [card_x + 6, card_y + 10, card_x + card_w + 6, card_y + card_h + 10], 18, fill=(0, 0, 0, 110))
    shadow = shadow.filter(ImageFilter.GaussianBlur(14))
    img.alpha_composite(shadow)
    d = ImageDraw.Draw(img)

    rounded(d, [card_x, card_y, card_x + card_w, card_y + card_h], 18, fill=PANEL, outline=LINE, width=2)

    # Card header
    d.ellipse([card_x + 26, card_y + 26, card_x + 42, card_y + 42], fill=GREEN)
    d.text((card_x + 56, card_y + 24), "MONITORING", font=f_small, fill=GREEN)
    d.text((card_x + 26, card_y + 58), "2595 MHz", font=font(34), fill=(255, 255, 255))
    d.text((card_x + 175, card_y + 66), "(B41/n41 · LTE · 5G NR)", font=f_small, fill=FAINT)

    rows = [
        ("2680 MHz", "B7/n7 · LTE · 5G NR", 4, "RECEIVING", AMBER),
        ("2665 MHz", "B41/n41 · LTE · 5G NR", 5, "CELL DETECTED", GREEN),
        ("1950 MHz", "B2/n2 · LTE · 5G NR", 2, "listening", FAINT),
    ]
    ry = card_y + 130
    for freq, rat, lvl, state, scol in rows:
        bars(d, card_x + 30, ry + 8, lvl)
        d.text((card_x + 110, ry), freq, font=font(26), fill=TXT)
        d.text((card_x + 110, ry + 34), rat, font=font(19), fill=DIM)
        tw = d.textlength(state, font=f_small)
        d.text((card_x + card_w - 30 - tw, ry + 8), state, font=f_small, fill=scol)
        ry += 78
        if ry < card_y + card_h - 20:
            d.line([(card_x + 26, ry - 14), (card_x + card_w - 26, ry - 14)], fill=LINE, width=1)

    # Footer strip inside card
    d.text((card_x + 26, card_y + card_h - 46), "tx_audit 0   ·   zero transmissions   ·   strictly passive",
           font=f_small, fill=DIM)

    # Bottom band
    d.line([(0, H - 74), (W, H - 74)], fill=LINE, width=1)
    d.text((150, H - 56), "github.com/christopherwoodall/orca", font=f_small, fill=DIM)
    gh_x = 1130 - d.textlength("open source · MIT-No-Claude", font=f_small)
    d.text((gh_x, H - 56), "open source · MIT-No-Claude", font=f_small, fill=FAINT)

    img.convert("RGB").save(sys.argv[1] if len(sys.argv) > 1 else "docs/preview.png", optimize=True)
    print("saved", sys.argv[1] if len(sys.argv) > 1 else "docs/preview.png")

    # Square variant for Instagram
    S = 1080
    sq = Image.new("RGBA", (S, S))
    dsq = ImageDraw.Draw(sq)
    for y in range(S):
        dsq.line([(0, y), (S, y)], fill=lerp(BG_TOP, BG_BOT, y / S))
    glow_orb(sq, 870, 190, 260, BLUE, 26)
    glow_orb(sq, 200, 900, 300, (47, 111, 254), 18)
    dsq = ImageDraw.Draw(sq)

    fs_title = font(120)
    fs_sub = font(40)
    fs_small2 = font(28)
    orca_mark(dsq, 250, 210, 78, (31, 90, 180))
    dsq.text((250, 330), "ORCA", font=fs_title, fill=(255, 255, 255))
    dsq.text((252, 470), "Passive cell-site monitor", font=fs_sub, fill=TXT)
    dsq.text((252, 528), "IMSI-catcher detection · ESP32-S3 · RX-only SDR", font=fs_small2, fill=DIM)

    # mini card
    cx0, cy0, cw, ch = 620, 620, 380, 300
    rounded(dsq, [cx0, cy0, cx0 + cw, cy0 + ch], 18, fill=PANEL, outline=LINE, width=2)
    dsq.ellipse([cx0 + 24, cy0 + 24, cx0 + 40, cy0 + 40], fill=GREEN)
    dsq.text((cx0 + 54, cy0 + 22), "MONITORING", font=fs_small2, fill=GREEN)
    rows2 = [("2595", 5), ("2680", 4), ("1950", 2)]
    ry = cy0 + 90
    for freq, lvl in rows2:
        bars(dsq, cx0 + 26, ry, lvl, seg_h=5, w=6)
        dsq.text((cx0 + 110, ry - 2), freq + " MHz", font=font(30), fill=TXT)
        ry += 70
    dsq.text((cx0 + 24, cy0 + ch - 50), "tx_audit 0 · strictly passive", font=fs_small2, fill=DIM)

    chips2 = ["Rust · no_std", "PSS/SSS sync", "9 heuristics"]
    cx = 252
    for c in chips2:
        wch = dsq.textlength(c, font=fs_small2) + 40
        rounded(dsq, [cx, 660, cx + wch, 660 + 52], 26, fill=(20, 28, 40), outline=LINE, width=1)
        dsq.text((cx + 20, 660 + 10), c, font=fs_small2, fill=BLUE)
        cx += wch + 16

    dsq.text((252, 960), "github.com/christopherwoodall/orca", font=fs_small2, fill=DIM)
    sq.convert("RGB").save("docs/preview-square.png", optimize=True)
    print("saved docs/preview-square.png")

if __name__ == "__main__":
    main()
