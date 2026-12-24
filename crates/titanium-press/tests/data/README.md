# Test vectors

## DEFLATE

Raw DEFLATE streams that Python's `zlib` module (the reference zlib)
produced from the test text of `text()` in `tests/common/mod.rs`: a word
sequence from a 64-bit linear congruential generator. The tests check the
text against its CRC-32 before comparing.

| File | Text | Settings |
|---|---|---|
| `text-dynamic.deflate` | `text(70000, 1)` | level 9: dynamic blocks |
| `text-fast.deflate` | `text(20000, 7)` | level 1 |
| `text-fixed.deflate` | `text(20000, 7)` | level 6, `Z_FIXED` |
| `text-huffman.deflate` | `text(20000, 7)` | level 6, `Z_HUFFMAN_ONLY` |

To regenerate them (from the repository root):

```python
import zlib

M = (1 << 64) - 1


def text(n, seed):
    s = seed

    def nxt():
        nonlocal s
        s = (s * 6364136223846793005 + 1442695040888963407) & M
        return s >> 33

    vocab = []
    for _ in range(64):
        length = 1 + nxt() % 9
        vocab.append(bytes(97 + nxt() % 26 for _ in range(length)))
    out = bytearray()
    while len(out) < n:
        out += vocab[min(nxt() % 64, nxt() % 64)]
        out += b"\n" if nxt() % 16 == 0 else b" "
    return bytes(out[:n])


def raw(data, level, strategy=zlib.Z_DEFAULT_STRATEGY):
    c = zlib.compressobj(level, zlib.DEFLATED, -15, 8, strategy)
    return c.compress(data) + c.flush()


big, small = text(70000, 1), text(20000, 7)
for name, data in {
    "text-dynamic": raw(big, 9),
    "text-fast": raw(small, 1),
    "text-fixed": raw(small, 6, zlib.Z_FIXED),
    "text-huffman": raw(small, 6, zlib.Z_HUFFMAN_ONLY),
}.items():
    path = f"crates/titanium-press/tests/data/{name}.deflate"
    open(path, "wb").write(data)
```

## bzip2

Streams of several encoders for the same data, 40,000 lines with a number
in each (`lines()` in `tests/bzip2.rs`): four blocks, which pbzip2 writes as
four streams.

| File | Command |
|---|---|
| `lines-bzip2.bz2` | `bzip2 -1` (1.0.8) |
| `lines-lbzip2.bz2` | `lbzip2 -1 -n 1` (2.5) |
| `lines-7zip.bz2` | `7z a -tbzip2 -mx=1 -mmt=1 -si -so dummy` (23.01) |
| `lines-pbzip2.bz2` | `pbzip2 -1 -b1 -p2 -c lines` (1.1.13) |

To make the data (Python):

```python
lines = b"".join(b"line %d\n" % (i * i % 1000) for i in range(40000))
open("lines", "wb").write(lines)
```
