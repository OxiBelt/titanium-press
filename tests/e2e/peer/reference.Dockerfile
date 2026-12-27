# The reference tools of each format: GNU gzip, pigz (zlib), Zstandard, XZ
# Utils, bzip2, Brotli and LZ4, from the Alpine release the base image pins.
# The tools are the `reference` suite's in tests/e2e/e2e.py; the harness
# runs them as user 65532 without a network.
FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e
RUN apk add --no-cache gzip pigz zstd xz bzip2 brotli lz4
COPY --chmod=0444 dictionary /dictionary
USER 65532:65532
