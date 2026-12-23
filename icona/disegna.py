"""Scrive icona/piuma.svg con la forma e il colore scelti fra quelli di varianti.py."""
import os
from varianti import COLORS, SHAPES, feather
bg, fg = COLORS[2]   # bianca su nero
svg = f'''<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
<rect x="100" y="100" width="824" height="824" rx="186" fill="{bg}"/>
{feather(**SHAPES["B"], fg=fg, bg=bg)}
</svg>'''
open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "piuma.svg"), "w").write(svg)
