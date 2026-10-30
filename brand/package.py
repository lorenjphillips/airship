"""Package exported brand assets without external imaging dependencies."""
from pathlib import Path
import struct
import zipfile

ROOT = Path(__file__).resolve().parent


def main():
    sizes = (16, 32, 48, 64)
    header = struct.pack('<HHH', 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    entries, payload = [], []
    for size in sizes:
        data = (ROOT / f'icon-{size}.png').read_bytes()
        entries.append(struct.pack('<BBBBHHII', size, size, 0, 0, 1, 32, len(data), offset))
        payload.append(data)
        offset += len(data)
    (ROOT / 'favicon.ico').write_bytes(header + b''.join(entries) + b''.join(payload))
    files = sorted(p for p in ROOT.iterdir() if p.suffix in ('.svg', '.png', '.ico', '.txt') or p.name == 'README.md')
    with zipfile.ZipFile(ROOT / 'airship-brand-kit.zip', 'w', zipfile.ZIP_DEFLATED) as archive:
        for path in files:
            entry = zipfile.ZipInfo(path.name)
            entry.compress_type = zipfile.ZIP_DEFLATED
            entry.external_attr = 0o644 << 16
            archive.writestr(entry, path.read_bytes())


if __name__ == '__main__':
    main()
