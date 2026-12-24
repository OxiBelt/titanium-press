# Zstandard test vectors

Frames that the reference library (libzstd 1.6.0 in Python's `zstandard`
module 0.26.0) produced from the test text of `text()` in
`tests/common/mod.rs`; [the DEFLATE vectors](../README.md) explain it.

| File | Text | Settings |
|---|---|---|
| `fast.zst` | `text(20000, 7)` | level 1, content size, checksum |
| `best.zst` | `text(70000, 1)` | level 19, no content size |
| `small-window.zst` | `text(40000, 3)` | window of 1 KiB, so 40 blocks, checksum |
| `flushed.zst` | `text(30000, 5)` | level 5, a flush after every 700 bytes |
| `with-dictionary.zst` | `text(3000, 7)` | level 3 with the dictionary |
| `dictionary` | | 4 KiB, trained on parts of `text(200000, 7)` |

To regenerate them (from the repository root, with `text` as in the other
README):

```python
import zstandard

Params = zstandard.ZstdCompressionParameters


def frame(data, params, dictionary=None, step=None):
    c = zstandard.ZstdCompressor(
        compression_params=params, dict_data=dictionary)
    if step is None:
        return c.compress(data)
    c = c.compressobj()
    out = b""
    for i in range(0, len(data), step):
        out += c.compress(data[i:i + step])
        out += c.flush(zstandard.COMPRESSOBJ_FLUSH_BLOCK)
    return out + c.flush()


samples = [text(200000, 7)[i:i + 500] for i in range(0, 200000, 500)]
dictionary = zstandard.train_dictionary(4096, samples, dict_id=0x1234)
level = Params.from_level
files = {
    "fast.zst": frame(text(20000, 7), level(1, write_checksum=True)),
    "best.zst": frame(text(70000, 1), level(19, write_content_size=False)),
    "small-window.zst": frame(
        text(40000, 3), level(6, window_log=10, write_checksum=True)),
    "flushed.zst": frame(text(30000, 5), level(5), step=700),
    "with-dictionary.zst": frame(
        text(3000, 7), level(3, write_dict_id=True), dictionary),
    "dictionary": dictionary.as_bytes(),
}
for name, data in files.items():
    path = f"crates/titanium-press/tests/data/zstd/{name}"
    open(path, "wb").write(data)
```
