"""Prove di forma e colore per l'icona: scrive icona/varianti.svg."""
import math, os
def feather(curve, start, left, right, slits, stem, quill, fg, bg):
    P0, P1, P2 = curve
    at = lambda t: tuple((1-t)**2*a + 2*t*(1-t)*b + t*t*c for a, b, c in zip(P0, P1, P2))
    def normal(t):
        dx, dy = (2*(1-t)*(b-a) + 2*t*(c-b) for a, b, c in zip(P0, P1, P2))
        n = math.hypot(dx, dy); return dy/n, -dx/n
    def width(s, shape):
        size, a, b = shape; s = min(max(s, 0), 1)
        return size * s**a*(1-s)**b / ((a/(a+b))**a*(b/(a+b))**b)
    pt = lambda s, side, w: (lambda t: (at(t)[0]+side*normal(t)[0]*w, at(t)[1]+side*normal(t)[1]*w))(start+(1-start)*s)
    path = lambda p: "M" + " L".join(f"{x:.1f} {y:.1f}" for x, y in p)
    edge = lambda side, shape: [pt(i/140, side, width(i/140, shape)) for i in range(141)]
    out = [f'<path d="{path(edge(1, left)+edge(-1, right)[::-1])} Z" fill="{fg}"/>']
    for side, s, reach, gap in slits:
        shape = left if side == 1 else right
        a, b = (pt(s+d, side, width(s+d, shape)+16) for d in (-gap, gap))
        out.append(f'<path d="{path([a, pt(s-reach, side, stem*1.3), b])} Z" fill="{bg}"/>')
    out.append(f'<path d="{path([at(start+.06+i/60*(.86-start)) for i in range(61)])}" fill="none" stroke="{bg}" stroke-width="{stem}" stroke-linecap="round"/>')
    out.append(f'<path d="{path([at(i/20*(start+.03)) for i in range(21)])}" fill="none" stroke="{fg}" stroke-width="{quill}" stroke-linecap="round"/>')
    return "".join(out)
SHAPES = {
 # sottile e semplice, una sola curva, nessun taglio
 "A": dict(curve=((300, 800), (330, 430), (730, 210)), start=.2, left=(78, .55, .8), right=(112, .7, .75), slits=[], stem=16, quill=26),
 # ampia e mossa, riempie il quadrato
 "B": dict(curve=((236, 812), (470, 560), (770, 190)), start=.16, left=(150, .45, .62), right=(150, .6, .6), stem=15, quill=26,
           slits=[(1, .38, .16, .022), (1, .62, .18, .022), (-1, .30, .14, .022), (-1, .52, .18, .024), (-1, .74, .2, .02)]),
 # ad arco, come mossa dal vento
 "C": dict(curve=((262, 742), (640, 800), (752, 236)), start=.2, left=(150, .7, .62), right=(74, .6, .8), slits=[(1, .42, .17, .024), (1, .66, .18, .024)], stem=15, quill=26),
}
COLORS = [("#2B5CE6", "#FFFFFF"), ("#F7F8FA", "#2B5CE6"), ("#101114", "#FFFFFF")]
if __name__ == "__main__":
    cell = 1024; parts = []
    for r, (name, shape) in enumerate(SHAPES.items()):
        for c, (bg, fg) in enumerate(COLORS):
            parts.append(f'<g transform="translate({c*cell+90},{r*cell})"><rect x="100" y="100" width="824" height="824" rx="186" fill="{bg}"/>{feather(**shape, fg=fg, bg=bg)}<text x="512" y="1010" font-family="Helvetica" font-weight="bold" font-size="72" text-anchor="middle" fill="#222">{name}{c+1}</text></g>')
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="1086" height="1044" viewBox="0 0 3258 3132"><rect width="3258" height="3132" fill="#D4D6DB"/>{"".join(parts)}</svg>'
    open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "varianti.svg"), "w").write(svg)
