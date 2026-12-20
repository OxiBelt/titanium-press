# The titanium-press end-to-end peer image: the statically linked `titanium-press-e2e`
# binary and nothing else. `tests/e2e/e2e.py build` compiles the binary on
# the host and builds this file in a temporary context.
FROM scratch
COPY titanium-press-e2e /usr/local/bin/titanium-press-e2e
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/titanium-press-e2e"]
