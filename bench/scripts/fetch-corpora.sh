#!/usr/bin/env bash
# Downloads the public corpora the benchmark uses into DIR (default
# ./corpora): the Canterbury corpus, its large files, and the Silesia
# corpus. Each corpus ends up in its own subdirectory; the SHA-256 of every
# file is written to DIR/SHA256SUMS so results can name their inputs.
set -euo pipefail

dir="${1:-corpora}"
mkdir -p "${dir}"
cd "${dir}"

fetch() {
  local url="$1" out="$2"
  if [[ ! -s "${out}" ]]; then
    curl --fail --location --retry 3 --silent --show-error --output "${out}.part" "${url}"
    mv "${out}.part" "${out}"
  fi
}

mkdir -p canterbury large silesia
fetch https://corpus.canterbury.ac.nz/resources/cantrbry.tar.gz cantrbry.tar.gz
tar -xzf cantrbry.tar.gz -C canterbury
fetch https://corpus.canterbury.ac.nz/resources/large.tar.gz large.tar.gz
tar -xzf large.tar.gz -C large
fetch https://sun.aei.polsl.pl/~sdeor/corpus/silesia.zip silesia.zip
python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' \
  silesia.zip silesia

find canterbury large silesia -type f -print0 | sort -z | xargs -0 sha256sum > SHA256SUMS
echo "corpora in $(pwd):"
du -sh canterbury large silesia
