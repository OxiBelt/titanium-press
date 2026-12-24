# BusyBox's own implementations of gzip, bzip2 and xz decompression, an
# independent second opinion next to the reference tools. The tools are the
# `busybox` suite's in tests/e2e/e2e.py.
FROM busybox:1.38-musl@sha256:d08c8fa1bd2ff48a2e28bab531d5076edf66eed42730a526557206210ebe529c
USER 65532:65532
