# xz test vectors

Files that the `xz` program (XZ Utils 5.4.5) made from the test text of
`text()` in `tests/common/mod.rs`, which
[the README of the DEFLATE vectors](../README.md) also has in Python. The
input of each is `text(20000, 7)`.

| File | Command |
|---|---|
| `text-default.xz` | `xz -6` |
| `text-positions.xz` | `xz --lzma2=preset=6,lc=0,lp=4,pb=4` |
| `text-contexts.xz` | `xz --lzma2=preset=6,lc=4,lp=0,pb=0` |
| `text-blocks.xz` | `xz -6 -T2 --block-size=6000`: four blocks whose headers have the sizes |
