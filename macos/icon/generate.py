"""Generate the Kraken app icon SVG (macOS Big Sur style tile).

usage: python3 macos/icon/generate.py > macos/icon/AppIcon.svg
       python3 macos/icon/generate.py sidebar > macos/brand/kraken-sidebar.svg
       python3 macos/icon/generate.py ios | rsvg-convert -w 180 -h 180 > ios/Kraken/Resources/AppIcon60@3x.png
       Render at 120 × 120 for AppIcon60@2x.png.
AppIcon.icns is built from the SVG with rsvg-convert and iconutil. The
"canary" palette (gold) is kept in case a dev channel comes back.
"""
import math, sys

sidebar = sys.argv[1:] == ["sidebar"]
ios = sys.argv[1:] == ["ios"]
channel = sys.argv[1] if len(sys.argv) > 1 and not (sidebar or ios) else "stable"
P = {
    "stable": dict(bg0="#02040f", bg1="#070b2c", bg2="#141246", glow="#4f6bff",
                   body0="#fbf2ff", body1="#bb78ff", body2="#5b2cb4", rim="#f3e6ff",
                   tent0="#cf9cff", tent1="#7a44d6", eye="#0b0f2e", spot="#f2dcff", eyeglow="#7dffd6", iris0="#eafff6", iris1="#2ee6b0"),
    "canary": dict(bg0="#2b2108", bg1="#6b5212", bg2="#c99a1c", glow="#ffe27a",
                   body0="#fff1c4", body1="#e8b330", body2="#7a4f06", rim="#fff6dc",
                   tent0="#f2c040", tent1="#7a4c04", eye="#2a1d05", spot="#fffbe6", eyeglow="#ff6a3d", iris0="#fff1e0", iris1="#ff7a2e"),
}[channel]


def tentacle(x, y, heading, segs, w0, w1=4.0):
    """Turtle-walk a centerline, then offset it into a tapered filled outline."""
    pts = [(x, y)]
    h = math.radians(heading)
    step = 12.0 if sidebar else 4.0
    for length, curve in segs:  # curve: degrees turned per 100px
        n = max(1, int(length / step))
        for _ in range(n):
            h += math.radians(curve) * step / 100
            x += math.cos(h) * step
            y += math.sin(h) * step
            pts.append((x, y))
    total = len(pts) - 1
    left, right = [], []
    for i, (px, py) in enumerate(pts):
        a = pts[max(i - 1, 0)]
        b = pts[min(i + 1, total)]
        dx, dy = b[0] - a[0], b[1] - a[1]
        d = math.hypot(dx, dy) or 1
        nx, ny = -dy / d, dx / d
        t = i / total
        w = w1 + (w0 - w1) * (1 - t) ** 1.15
        left.append((px + nx * w / 2, py + ny * w / 2))
        right.append((px - nx * w / 2, py - ny * w / 2))
    end = pts[-1]
    poly = left + right[::-1]
    d = "M" + " L".join(f"{px:.1f},{py:.1f}" for px, py in poly) + "Z"
    return d, pts, end, (1 if segs[-1][1] > 0 else -1)


# (start x, start y, heading, [(length, curve)...], base width, layer)
# layer: back (darker, behind the mantle) / front / out (drawn over the tile edge)
def mirror(spec):
    x, y, h, segs, w, layer = spec
    return (1024 - x, y, 180 - h, [(l, -c) for l, c in segs], w, layer)

left = [
    (470, 470, 200, [(170, 8), (160, 40), (110, 160), (80, 380)], 64, "back"),
    (470, 510, 172, [(190, -28), (170, 55), (120, 180), (70, 420)], 76, "out"),
    (480, 530, 125, [(175, -32), (150, 60), (120, 190), (70, 440)], 72, "front"),
    (498, 540, 99, [(150, 4), (90, -40), (80, -230), (55, -480)], 56, "front"),
]
specs = left + [mirror(t) for t in left]

layers = {"back": [], "front": [], "out": []}
suckers = {"back": [], "front": [], "out": []}
for sx, sy, hd, segs, w, layer in specs:
    d, pts, end, sign = tentacle(sx, sy, hd, segs, w)
    layers[layer].append(d)
    n = len(pts)
    for k in range(18, int(n * 0.8), 11):
        (px, py), (qx, qy) = pts[k], pts[k + 1]
        dx, dy = qx - px, qy - py
        dl = (dx * dx + dy * dy) ** 0.5 or 1
        t = k / n
        ww = 4 + (w - 4) * (1 - t) ** 1.15
        off = ww * 0.28 * sign
        cx, cy = px - dy / dl * off, py + dx / dl * off
        suckers[layer].append((cx, cy, ww * 0.12 + 1.5))

MANTLE = (
    "M512 150 C545 190 640 250 650 360 C660 460 615 560 512 575 "
    "C409 560 364 460 374 360 C384 250 479 190 512 150 Z"
)

if sidebar:
    print('<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="880" viewBox="0 72 1024 880">')
    print('<g fill="#a183c4">')
    for layer in ("back", "front", "out"):
        for path in layers[layer]:
            print(f'<path d="{path}"/>')
    print(f'<path d="{MANTLE}"/>')
    print('</g></svg>')
    sys.exit()

S = 1024
out = []
o = out.append
view_box = "100 100 824 824" if ios else f"0 0 {S} {S}"
tile = '<rect x="100" y="100" width="824" height="824"'
if not ios:
    tile += ' rx="185"'
o(f'<svg xmlns="http://www.w3.org/2000/svg" width="{S}" height="{S}" viewBox="{view_box}">')
o(f'''<defs>
  <linearGradient id="bg" x1="0" y1="0" x2="0.35" y2="1">
    <stop offset="0" stop-color="{P['bg0']}"/>
    <stop offset="0.55" stop-color="{P['bg1']}"/>
    <stop offset="1" stop-color="{P['bg2']}"/>
  </linearGradient>
  <radialGradient id="glow" cx="0.5" cy="0.42" r="0.55">
    <stop offset="0" stop-color="{P['glow']}" stop-opacity="0.32"/>
    <stop offset="1" stop-color="{P['glow']}" stop-opacity="0"/>
  </radialGradient>
  <radialGradient id="body" cx="0.38" cy="0.28" r="0.85">
    <stop offset="0" stop-color="{P['body0']}"/>
    <stop offset="0.45" stop-color="{P['body1']}"/>
    <stop offset="1" stop-color="{P['body2']}"/>
  </radialGradient>
  <linearGradient id="tent" x1="0" y1="0.4" x2="0" y2="1">
    <stop offset="0" stop-color="{P['tent0']}"/>
    <stop offset="1" stop-color="{P['tent1']}"/>
  </linearGradient>
  <linearGradient id="sheen" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#fff" stop-opacity="0.28"/>
    <stop offset="0.5" stop-color="#fff" stop-opacity="0"/>
  </linearGradient>
  <linearGradient id="hl" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#fff" stop-opacity="0.85"/>
    <stop offset="1" stop-color="#fff" stop-opacity="0"/>
  </linearGradient>
  <radialGradient id="iris" cx="0.4" cy="0.4" r="0.7">
    <stop offset="0" stop-color="{P['iris0']}"/>
    <stop offset="1" stop-color="{P['iris1']}"/>
  </radialGradient>
  <filter id="bloom" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="8"/></filter>
  <clipPath id="tile">{tile}/></clipPath>
  <filter id="shadow" x="-20%" y="-20%" width="140%" height="140%">
    <feDropShadow dx="0" dy="14" stdDeviation="14" flood-color="#000" flood-opacity="0.35"/>
  </filter>
  <filter id="soft" x="-20%" y="-20%" width="140%" height="140%">
    <feDropShadow dx="0" dy="10" stdDeviation="12" flood-color="#05061a" flood-opacity="0.5"/>
  </filter>
</defs>''')
# tile
if ios:
    o(f'{tile} fill="url(#bg)"/>')
else:
    o(f'<g filter="url(#shadow)">{tile} fill="url(#bg)"/></g>')
o('<g clip-path="url(#tile)">')
o('<rect x="100" y="100" width="824" height="824" fill="url(#glow)"/>')
# light rays from the surface
for i, (x, w) in enumerate([(300, 60), (430, 40), (560, 70), (700, 45)]):
    o(f'<polygon points="{x},100 {x+w},100 {x+w*2.4+40},924 {x+w*0.6+40},924" fill="#fff" opacity="0.045"/>')
# bubbles
for bx, by, br in [(250, 300, 14), (275, 250, 8), (790, 380, 12), (770, 330, 7), (812, 290, 5), (230, 420, 6)]:
    o(f'<circle cx="{bx}" cy="{by}" r="{br}" fill="none" stroke="#fff" stroke-opacity="0.45" stroke-width="3"/>')
    o(f'<circle cx="{bx-br*0.35:.1f}" cy="{by-br*0.35:.1f}" r="{br*0.25:.1f}" fill="#fff" opacity="0.6"/>')
# kraken
def draw_tentacles(layer, fill, dim=0.0):
    for d in layers[layer]:
        o(f'<path d="{d}" fill="{fill}" stroke="{P["rim"]}" stroke-opacity="0.45" stroke-width="4" stroke-linejoin="round"/>')
        o(f'<path d="{d}" fill="url(#sheen)"/>')
        if dim:
            o(f'<path d="{d}" fill="#000" opacity="{dim}"/>')
    for px, py, r in suckers[layer]:
        o(f'<circle cx="{px:.1f}" cy="{py:.1f}" r="{r:.1f}" fill="{P["spot"]}" opacity="0.5"/>')

o('<g filter="url(#soft)">')
draw_tentacles("back", "url(#tent)", 0.22)
draw_tentacles("front", "url(#tent)")
o('</g>')
# tile top sheen + inner rim
o('<rect x="100" y="100" width="824" height="412" fill="url(#sheen)" opacity="0.5"/>')
o('</g>')
o('<g filter="url(#soft)">')
draw_tentacles("out", "url(#tent)")
# mantle: tall hood with a pointed crown and side fins
o(f'<path d="{MANTLE}" fill="url(#body)" '
  f'stroke="{P["rim"]}" stroke-opacity="0.55" stroke-width="5" stroke-linejoin="round"/>')
for sx, sy, sr in [(575, 290, 13), (600, 345, 9), (450, 320, 8), (585, 410, 7), (470, 260, 6), (545, 230, 5)]:
    o(f'<circle cx="{sx}" cy="{sy}" r="{sr}" fill="{P["body2"]}" opacity="0.4"/>')
o('<path d="M512 172 C560 215 618 270 624 340 C570 315 455 315 400 340 C406 270 464 215 512 172 Z" fill="url(#hl)" opacity="0.5"/>')
# glowing slit eyes, angled
for ex, rot in ((462, 18), (562, -18)):
    o(f'<g transform="rotate({rot} {ex} 470)">')
    o(f'<ellipse cx="{ex}" cy="470" rx="46" ry="26" fill="{P["eyeglow"]}" opacity="0.35" filter="url(#bloom)"/>')
    o(f'<ellipse cx="{ex}" cy="470" rx="36" ry="20" fill="url(#iris)"/>')
    o(f'<ellipse cx="{ex}" cy="470" rx="6" ry="17" fill="{P["eye"]}"/>')
    o(f'<ellipse cx="{ex-12}" cy="463" rx="6" ry="4" fill="#fff" opacity="0.9"/>')
    o('</g>')
# heavy brow ridge
o(f'<path d="M408 432 Q462 448 500 466 M616 432 Q562 448 524 466" stroke="{P["body2"]}" stroke-width="9" fill="none" stroke-linecap="round" opacity="0.7"/>')
o('</g>')
if not ios:
    o('<rect x="101.5" y="101.5" width="821" height="821" rx="184" fill="none" stroke="#fff" stroke-opacity="0.18" stroke-width="3"/>')
o('</svg>')
print("\n".join(out))
