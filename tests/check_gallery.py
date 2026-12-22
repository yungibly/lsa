#!/usr/bin/env python3
"""Larger galleries, adjustable frames, option notices and vector previews."""
from pathlib import Path
import fcntl
import hashlib
import os
import pty
import re
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time
import zlib
from check_pty import APC, BIN, ROOT, capture, check_cursor, images
from check_layout import plain, run
from check_thumbnails import replay


def peak_memory(args):
    """Peak memory used by one PTY listing, and its placement count.

    Not `ru_maxrss`: on macOS that includes blocks lsa has freed but the system
    has not needed yet, which looked like memory kept for every image. On Linux it
    starts at the size of the process that forked, which is this one."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 122, 976, 680))
    env = os.environ.copy()
    for name in ['TMUX', 'STY', 'ZELLIJ', 'SSH_CONNECTION', 'SSH_CLIENT', 'SSH_TTY']:
        env.pop(name, None)
    env.update(TERM='xterm-ghostty', TERM_PROGRAM='ghostty', HOME='', XDG_CACHE_HOME='')
    macos = sys.platform == 'darwin'
    # malloc's footprint varies by several MiB with how many freed blocks it keeps.
    launcher = ['/usr/bin/time', '-l', '/usr/bin/env', 'MallocSpaceEfficient=1'] if macos else []
    child = subprocess.Popen([*launcher, str(BIN), '--preview-time=none', *map(str, args)], env=env,
                             stdin=subprocess.DEVNULL, stdout=slave, stderr=subprocess.PIPE)
    os.close(slave)
    data, peak = bytearray(), 0
    try:
        while True:
            if not select.select([master], [], [], 15)[0]:
                raise TimeoutError('memory fixture listing stalled')
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            data.extend(chunk)
            if not macos:
                status = Path(f'/proc/{child.pid}/status').read_text()
                if found := re.search(r'VmHWM:\s+(\d+) kB', status):  # Gone once it exits.
                    peak = max(peak, int(found[1]) * 1024)
        report = child.communicate()[1].decode()
    finally:
        os.close(master)
    assert child.returncode == 0, report
    if macos:
        peak = int(re.search(r'(\d+)\s+peak memory footprint', report)[1])
    return peak, data.count(b'\x1b_Ga=T')


def check_system_formats(root):
    """macOS previews HEIC/AVIF/TIFF/PSD and large JPEGs through ImageIO;
    other platforms keep those formats as image artwork."""
    formats = root / 'system'; formats.mkdir()
    source = ROOT / 'img-test/generated/landscape.png'  # 320x160: red | blue
    if sys.platform != 'darwin':
        for name in ['photo.heic', 'photo.avif', 'scan.tiff', 'layers.psd', 'camera.CR3']:
            (formats / name).write_bytes(b'not decoded here')
        data = run(['--diagnose', formats])
        assert b'preview_candidates=0' in data, data
        return 1
    # CI runners are VMs whose sips may lack encoders (AVIF, HEVC); a format
    # sips cannot write is skipped, but everything written must decode.
    made = []
    for fmt, src, name, extra in [
        ('heic', source, 'a.heic', []), ('avif', source, 'b.avif', []),
        ('tiff', source, 'c.tiff', []), ('psd', source, 'd.psd', []),
        ('tiff', ROOT / 'img-test/generated/transparent.png', 'e-alpha.tiff', []),
        # 6000x3000 = 18 MP: beyond the Rust decoders' 16 MP limit, but ImageIO
        # decodes JPEG at reduced resolution.
        ('jpeg', source, 'f-large.jpg', ['-z', '3000', '6000']),
    ]:
        out = formats / name
        result = subprocess.run(['sips', *extra, '-s', 'format', fmt, str(src), '--out', str(out)],
                                capture_output=True)
        if result.returncode == 0 and out.exists() and out.stat().st_size:
            made.append(name)
        else:
            out.unlink(missing_ok=True)
            print(f'note: sips cannot write {fmt} here; skipped {name}')
    assert {'c.tiff', 'e-alpha.tiff', 'f-large.jpg'} <= set(made), made
    (formats / 'g-empty.heic').write_bytes(b'')
    geometry = dict(cols=122, rows=40, pixels=(976, 680))
    data = run(['--grid', formats], **geometry)
    frames = images(data, pixels=True)
    names = sorted([*made, 'g-empty.heic'])
    assert len(frames) == len(names), (len(frames), names)
    frame = dict(zip(names, frames))
    def pixel(frame, fx, fy):
        control, raw = frame
        w, h = int(control[b's']), int(control[b'v'])
        i = (int(fy * h) * w + int(fx * w)) * 4
        return raw[i:i + 4]
    for name in made:
        if name == 'e-alpha.tiff':
            # Straight alpha survives premultiplied drawing: green disc over checker.
            center = pixel(frame[name], 0.5, 0.5)
            assert center[1] > 150 and center[1] > center[0] + 60 and center[3] == 255, center
            continue
        left, right = pixel(frame[name], 0.35, 0.5), pixel(frame[name], 0.65, 0.5)
        assert left[0] > 180 and left[2] < 90, (name, left)     # red half
        assert right[2] > 180 and right[0] < 90, (name, right)  # blue half
    # An empty HEIC is a failed preview: shared error artwork, name intact.
    error = images(run(['--grid', ROOT / 'img-test/generated/broken.png'], **geometry), pixels=True)
    assert frame['g-empty.heic'][1] == error[0][1] and b'g-empty.heic' in plain(data)
    # Long view miniatures and the opt-in cache use the same backend.
    data = run(['-l', formats], **geometry)
    assert len(images(data)) == len(names)
    cache = root / 'system-cache'
    flags = [f'--cache-dir={cache}', '--grid', formats]
    assert run(flags, **geometry) == run(flags, **geometry) == run(['--grid', formats], **geometry)
    return 4


def desktop_thumbnail(home, path, color, mtime=None):
    """What a Linux file manager leaves for `path`: a PNG named by its URI's MD5."""
    uri = path.resolve().as_uri().encode()
    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))
    mtime = int(path.stat().st_mtime) if mtime is None else mtime
    out = home / '.cache/thumbnails/normal' / (hashlib.md5(uri).hexdigest() + '.png')
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 64, 64, 8, 2, 0, 0, 0))
                    + chunk(b'tEXt', b'Thumb::URI\0' + uri) + chunk(b'tEXt', b'Thumb::MTime\0%d' % mtime)
                    + chunk(b'IDAT', zlib.compress((b'\0' + bytes(color) * 64) * 64)) + chunk(b'IEND', b''))


def green_pdf():
    page = b'0.1 0.8 0.1 rg 0 0 200 200 re f'
    data, offsets = b'%PDF-1.4\n', []
    for number, body in enumerate([
            b'<< /Type /Catalog /Pages 2 0 R >>', b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
            b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>',
            b'<< /Length %d >>\nstream\n%s\nendstream' % (len(page), page)], 1):
        offsets.append(len(data))
        data += b'%d 0 obj\n%s\nendobj\n' % (number, body)
    table = b''.join(b'%010d 00000 n \n' % offset for offset in offsets)
    return (data + b'xref\n0 5\n0000000000 65535 f \n' + table
            + b'trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n' % len(data))


def check_videos_and_pdfs(root):
    """Videos and PDFs preview through the system, never choose the layout, and
    keep their ordinary artwork when the system has no picture."""
    folder = root / 'documents'; folder.mkdir()
    home = root / 'desktop-home'; home.mkdir()
    video, pdf, other = folder / 'a.mp4', folder / 'b.pdf', folder / 'c.mp4'
    video.write_bytes((ROOT / 'tests/fixtures/short.mp4').read_bytes())
    pdf.write_bytes(green_pdf())
    other.write_bytes(b'not a video')
    for name in ['d.txt', 'e.mp3', 'f.txt']: (folder / name).touch()
    geometry = dict(cols=122, rows=40, pixels=(976, 680))
    def listing(*args):
        return run([*args, folder], environment={'HOME': str(home)}, **geometry)
    def center(frame):
        control, raw = frame
        w, h = int(control[b's']), int(control[b'v'])
        i = (h // 2 * w + w // 2) * 4
        return tuple(raw[i:i + 4])
    linux = sys.platform != 'darwin'
    if linux:
        # Without any desktop thumbnails nothing changes, not even a gutter.
        assert listing() == run([folder], **geometry) and not images(listing())
        desktop_thumbnail(home, video, (200, 30, 30))
        desktop_thumbnail(home, pdf, (30, 200, 30))
        desktop_thumbnail(home, other, (30, 30, 200), mtime=5)  # Out of date.
    diagnosis = listing('--diagnose')
    assert b'preview_candidates=0' in diagnosis and b'layout=long' in diagnosis, diagnosis
    # Long view: two miniatures; the unavailable one keeps its place and name.
    data = listing()
    assert len(images(data)) == 2, len(images(data))
    assert all(plain(data).count(path.name.encode()) == 1 for path in folder.iterdir())
    tiles = images(listing('--grid'), pixels=True)
    assert len(tiles) == 6
    red, green, blue, alpha = center(tiles[1])
    assert green > 150 and red < 90 and blue < 90 and alpha == 255, center(tiles[1])
    if linux: assert center(tiles[0]) == (200, 30, 30, 255), center(tiles[0])
    # A video without a picture looks like any video, not like a broken image.
    video.write_bytes(b''); os.utime(video, (1, 1))
    unavailable = images(listing('--grid'), pixels=True)[0][1]
    broken = images(run(['--grid', ROOT / 'img-test/generated/broken.png'], **geometry), pixels=True)[0][1]
    assert unavailable == tiles[2][1] and unavailable not in (tiles[0][1], broken)
    for flags in [['-1'], ['-C'], ['--no-images'], ['--preview-limit=0']]:
        assert not images(listing(*flags)), flags
    # Videos and PDFs never use up the previews of the images around them.
    crowd = root / 'crowd'; crowd.mkdir()
    for i in range(20): (crowd / f'a{i:02}.mp4').write_bytes(b'not a video')
    for i in range(3): (crowd / f'b{i}.png').symlink_to(ROOT / 'img-test/generated/many/image-00.png')
    data = run(['--preview-limit=3', crowd], environment={'HOME': str(home)}, **geometry)
    assert len(images(data)) == 3, len(images(data))
    # A link to something else keeps its ordinary look, as it did before.
    odd = root / 'odd'; odd.mkdir()
    os.mkfifo(odd / 'pipe'); (odd / 'x.mp4').symlink_to('pipe'); (odd / 'y.mp4').symlink_to('/dev/null')
    tiles = images(run(['--grid', '-I', 'pipe', odd], environment={'HOME': str(home)}, **geometry), pixels=True)
    assert len(tiles) == 2 and broken not in [pixels for _, pixels in tiles]
    return 6 + linux


def check_decoder_memory(root):
    """Decoding more images must not retain memory per image. Sources over
    4 MiB exposed macOS allocator retention before whole reads were reserved."""
    fixture = BIN.parent / 'examples/jpeg_fixture'
    assert fixture.exists(), 'Build the jpeg_fixture example (cargo build --release --examples)'
    source = root / 'noise.jpg'
    subprocess.run([str(fixture), str(source), '2000', '1400'], check=True)
    assert source.stat().st_size > 4 * 1024 * 1024
    photos = root / 'noise'; photos.mkdir()
    for i in range(72): (photos / f'noise-{i:02}.jpg').symlink_to(source)
    def median_memory(flags, expected):
        samples = []
        for _ in range(3):
            rss, placed = peak_memory(flags)
            assert placed == expected, (placed, expected)
            samples.append(rss)
        return sorted(samples)[1]

    # Five tiles per row; artwork completes the last one.
    first, few, many = [median_memory(['--grid', f'--preview-limit={limit}', photos], placed)
                        for limit, placed in [(8, 10), (24, 25), (72, 72)]]
    print('Peak memory at 8, 24 and 72 previews: '
          + ', '.join(f'{peak / 2**20:.1f} MiB' for peak in (first, few, many)))
    assert many - few < 4 * 1024 * 1024, (few, many)
    return 1


def check_preview_time(root):
    """Once time is up the current row keeps ordinary artwork, every remaining
    name follows as text, running decodes give up, and later sections share the
    limit."""
    many = ROOT / 'img-test/generated/many'
    names = sorted(p.name.encode() for p in many.iterdir())
    geometry = dict(cols=122, rows=40, pixels=(976, 680))
    spent = '--preview-time=0.000000001'
    data = run(['--grid', spent, many], **geometry)
    assert len(images(data)) == 5  # One complete row at this width.
    assert all(plain(data).count(name) == 1 for name in names)
    check_cursor(data, 122, 40, 39)
    data = run(['-l', spent, many], **geometry)
    assert len(images(data)) <= 1  # Only if it was ready at once.
    assert all(plain(data).count(name) == 1 for name in names)
    check_cursor(data, 122, 40, 39)
    tree = root / 'timed'
    for name in ['a', 'b']:
        (tree / name).mkdir(parents=True)
        (tree / name / 'photo.png').symlink_to(many / 'image-00.png')
    data = run(['-R', '--grid', spent, tree], **geometry)
    # The folders' own artwork precedes any decoding; only one photo is drawn.
    assert len(images(data)) == 3 and plain(data).count(b'photo.png') == 2
    assert len(images(run(['--grid', spent, '--preview-time=none', many], **geometry))) == 40
    # Sources that take seconds: a 30 MB file of Huffman tables, all of which a
    # decoder has to read. macOS decodes these itself and may simply reject them.
    slow = root / 'slow'; slow.mkdir()
    segment = b'\xff\xc4' + struct.pack('>H', 2 + 17 * 3800) + (b'\x10' + bytes(16)) * 3800
    photo = (ROOT / 'tests/fixtures/odd-420.jpg').read_bytes()
    (root / 'slow.jpg').write_bytes(photo[:2] + segment * (30_000_000 // len(segment)) + photo[2:])
    for i in range(12): (slow / f'{i:02}.jpg').symlink_to(root / 'slow.jpg')
    for flags in [['--grid'], ['-l'], ['--grid', '--preview-limit=1']]:
        start = time.perf_counter()
        data = run([*flags, '--preview-time=0.2', slow, many], **geometry)
        elapsed = time.perf_counter() - start
        assert elapsed < 1.5, (flags, elapsed)
        assert all(plain(data).count(b'%02d.jpg' % i) >= 1 for i in range(12))
        assert all(plain(data).count(name) == 1 for name in names), flags
    return 7


def png():
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 16, 16, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress((b'\0' + bytes([255, 0, 0, 255]) * 16) * 16))
            + chunk(b'IEND', b''))


def main():
    cases = 0
    with tempfile.TemporaryDirectory(dir=ROOT / 'target', prefix='gallery-') as temp:
        root = Path(temp)
        cases += check_decoder_memory(root)
        cases += check_preview_time(root)
        cases += check_videos_and_pdfs(root)
        cases += check_system_formats(root)
        source = root / 'source.png'; source.write_bytes(png())
        many = root / 'many'; many.mkdir()
        for i in range(300): (many / f'image-{i:03}.png').symlink_to(source)
        cache = root / 'cache'
        code, data, err, _ = capture([f'--cache-dir={cache}', '--cache-stats', many], cols=122)
        hits, misses, writes, errors = map(int, re.findall(rb'\d+', err))
        # One shared source: only workers racing the first write can miss.
        assert code == 0 and hits + misses == 256 and 1 <= misses <= 8, err
        assert writes == misses and errors == 0, err
        assert len(images(data)) == 260  # 256 previews plus four tiles finishing a row
        for i in range(300): assert plain(data).count(f'image-{i:03}.png@'.encode()) == 1
        cases += 1
        for flags in [['--preview-limit', '300'], ['--preview-limit=4096']]:
            data = run([*flags, many], cols=122)
            assert len(images(data)) == 300
            assert check_cursor(data, 122, 24, 23) == 300
            cases += 1
        data = run(['--preview-limit=2', many, many], cols=122)
        assert len(images(data)) == 5
        for i in range(300): assert plain(data).count(f'image-{i:03}.png@'.encode()) == 2
        cases += 1
        data = run(['--fields=size', many], cols=122)
        assert len(images(data)) == 256 and len(replay(data)) == 300
        offsets = [line.index(f'image-{i:03}.png@') for i, line in enumerate(replay(data))]
        assert len(set(offsets)) == 1
        cases += 1

        # Exact row increments, adaptive spacing, clamping and full label wraps.
        small = root / 'small'; small.mkdir()
        for i in range(7): (small / f'{i}-long-filename-spanning-several-cells.png').symlink_to(source)
        for cols, rows, cell in [(122, 40, (8, 17)), (80, 8, (8, 16)), (12, 6, (8, 16)), (200, 24, (32, 80))]:
            for size in range(1, 13):
                geometry = dict(cols=cols, rows=rows, pixels=(cols * cell[0], rows * cell[1]))
                data = run(['--grid', '--thumbnail-size', str(size), small], **geometry)
                frames = images(data)
                assert len(frames) == 7
                assert all(int(c[b'r']) == min(size, rows - 3) for c in frames)
                assert all(int(c[b's']) <= 320 and int(c[b'v']) <= 240 for c in frames)
                assert check_cursor(data, cols, rows, rows - 1) == 7
                # Remove layout spaces/newlines to reassemble complete wrapped names.
                text = b''.join(plain(data).split())
                if cols == 12:
                    for i in range(7): assert text.count(f'{i}-long-filename-spanning-several-cells.png@'.encode()) == 1
                cases += 1
        for selector in ['--header', '--fields=size', '-l', '-n', '-1']:
            for flags in [[selector, '--grid'], ['--grid', selector]]:
                code, data, err, _ = capture([*flags, source, source], cols=122)
                assert code == 0 and err.startswith(b'lsa: --grid ignored:') and err.count(b'\n') == 1, err
                assert b'long' in err if selector != '-1' else b'text lines' in err
                assert len(images(data)) == (0 if selector == '-1' else 2)
                cases += 1
        code, data, err, _ = capture(['--header', '--thumbnail-size=7', source], cols=122)
        assert code == 0 and b'--thumbnail-size ignored:' in err
        assert all(c[b'r'] == b'1' for c in images(data))
        cases += 1

        formats = root / 'formats'; formats.mkdir()
        svg = formats / 'drawing.SVG'
        svg.write_text('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20"><rect width="40" height="20" fill="red"/></svg>')
        (formats / 'linked.svg').symlink_to(svg)
        ico = formats / 'icon.ico'
        payload = png()
        ico.write_bytes(struct.pack('<HHH', 0, 1, 1) + struct.pack('<BBBBHHII', 16, 16, 0, 0, 1, 32, len(payload), 22) + payload)
        data = run([formats], cols=122)
        frames = images(data, pixels=True)
        assert len(frames) == 3
        for c, pixels in frames:
            index = ((int(c[b'v']) // 2) * int(c[b's']) + int(c[b's']) // 2) * 4
            assert pixels[index:index + 4] == bytes([255, 0, 0, 255])
        cases += 1
        for size in [1, 3, 7, 12]:
            flags = [f'--cache-dir={root / "format-cache"}', f'--thumbnail-size={size}', formats]
            cold = run(flags, cols=122)
            warm = run(flags, cols=122)
            assert cold == warm == run([f'--thumbnail-size={size}', formats], cols=122)
            cases += 1
        # Missing resources and unsupported complex SVGs are whole-preview
        # failures, never partial drawings or access to an external FIFO.
        fifo = root / 'external.png'; os.mkfifo(fifo)
        bad = root / 'bad'; bad.mkdir()
        for name, body in [('external', f'<image href="{fifo}"/>'), ('font', '<text>hello</text>'), ('filter', '<filter/>'), ('broken', '')]:
            (bad / f'{name}.svg').write_text(f'<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">{body}</svg>' if body else 'bad xml')
        (bad / 'oversized.svg').write_bytes(b' ' * (256 * 1024 + 1))
        data = run([bad], cols=122)
        assert len(images(data)) == 5 and len({p for c, p in images(data, pixels=True)}) == 1
        for path in bad.iterdir(): assert plain(data).count(path.name.encode()) == 1
        cases += 1
        for flags in [['-1'], ['--no-images'], ['--preview-limit=0'], ['--diagnose']]:
            untouched = root / ('unused-' + flags[0].replace('-', ''))
            data = run([f'--cache-dir={untouched}', *flags, bad])
            assert not APC.search(data) and not untouched.exists()
            cases += 1
        piped = subprocess.run([str(BIN), '--grid', '--thumbnail-size=12', str(formats)], capture_output=True, check=True)
        assert not piped.stderr and b'\x1b' not in piped.stdout and len(piped.stdout.splitlines()) == 3
        cases += 1
    print(f'{cases} gallery checks passed; large defaults, granular sizes, notices, SVG/ICO, cache and fallbacks. Ghostty appearance remains unverified.')


if __name__ == '__main__': main()
