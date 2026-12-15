"""Build a portable, offline review copy from the local studies."""
import base64
import re
import sys
from pathlib import Path

root = Path(__file__).resolve().parent
html = (root / 'index.html').read_text()
html = html.replace('<link rel="stylesheet" href="style.css">',
                    '<style>' + (root / 'style.css').read_text() + '</style>')
html = html.replace('@import "../rebind-20/style.css";', (root / '../rebind-20/style.css').read_text())
for filename in ('../rebind-20/keys.js', 'studies.js', 'app.js', 'gallery.js'):
    script = (root / filename).read_text()
    html = html.replace(f'<script src="{filename}"></script>', f'<script>{script}</script>')


def data_url(match):
    data = (root / match.group()).read_bytes()
    return 'data:image/png;base64,' + base64.b64encode(data).decode()


Path(sys.argv[1]).write_text(re.sub(r'\.\./\.\./crates/configurator/ui/[\w/-]+\.png', data_url, html))
