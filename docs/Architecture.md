# Architecture

This document records the intended structure of titanium-press. Only the parts
marked as implemented exist; the rest guides future work and changes with
it.

## Crates

| Crate | Published | Status |
|---|---|---|
| `titanium-press` | Yes, from release tags | `Format`, magic-byte detection and the decoders and encoders of all formats implemented |
| `titanium-press-e2e` | No (test tooling) | The [Docker end-to-end](../tests/e2e/README.md) peer; compresses and decompresses all formats but raw DEFLATE, gzip and zlib also through the pools |

The project starts with a single published crate. Splitting a format into
a crate of its own (for example to let applications depend on one decoder
only) is decided when the format lands; cargo features of `titanium-press` are
the default way to select formats. Every published crate is listed in
`RELEASE_CRATES` of `scripts/release/release_contract.py`
([releases](Maintenance.md#releases)).

## Formats

`titanium_press::Format` names every format: raw DEFLATE, zlib, gzip,
Zstandard, Brotli, xz, bzip2, LZ4 (frame format), `dcz` and `dcb`.
Its names are shared
by the end-to-end harness, the peer's capabilities and the fuzz targets.
`Format::detect` examines up to `Format::DETECT_LEN` leading bytes (eight
as of 0.2.0). Raw DEFLATE and Brotli have no magic bytes and are never
detected. The dictionary codings have their own signatures.

## Design principles

- Pure Rust, `unsafe` code denied (`unsafe_code = "deny"` in the workspace)
  except in the architecture backend modules of `titanium-press`
  ([Unsafe code](#unsafe-code)). Any other exception needs the review
  described in the
  [contributor guide](../CONTRIBUTING.md#security-requirements).
- Compressed input is untrusted: decoders bound the memory and work a
  stream can cause (window sizes, dictionary sizes, output limits that the
  caller sets), and report malformed input as errors, never panics.
- Streaming first: decoders and encoders take input in pieces of any size
  and give the same result however the input is split; one-shot helpers
  build on them.
- Sans-I/O cores that need only `core` and `alloc`; what needs `std` is
  behind the `std` feature, on by default ([`no_std`](#no_std)).
  [`std::io` adapters](#io-adapters) go on top.
- Interoperability is checked against the reference implementation of
  each format in the end-to-end matrix, both ways.

## no_std

`titanium-press` is `no_std` with `alloc`: every format works without the
`std` feature, which is on by default. The feature adds only the [I/O
adapters](#io-adapters), the functions that use [several
threads](#several-threads) and the run-time detection of processor
instructions ([Hardware acceleration](#hardware-acceleration)). The
non-test build is `no_std` whatever the features, so code that needs `std`
names it and is behind the feature. CI builds the crate for targets without
`std` and runs the tests without the feature.

## Streaming API

`titanium_press::stream` has the traits `Decode` and `Encode` that every
streaming decoder and encoder implements with its own methods of the same
names, so that code on top of the codecs, such as the I/O adapters, is
written once. They are sealed: adapters rely on their contracts (input
and output counts within the slices, progress on every call), and they can
still change with the formats to come.

## I/O adapters

`titanium_press::io` (feature `std`) puts any `Decode` or `Encode` on an I/O
source or sink. The decisions about the stream are in `Decoding` and
`Encoding`, which do no I/O; the trait implementations only move bytes.

- `DecodeReader` reads from a `BufRead` and consumes exactly the stream, so
  what follows it stays in the source. It never asks the source for more
  while the decoder can give output without it: a peer that waits for an
  answer to a flushed message is not waited for. Once the stream has ended
  it does not touch the source again, except that a decoder of several gzip
  members, Zstandard frames or bzip2 streams has to look for the next one.
- `EncodeWriter` buffers the output. Once there are 8 KiB, it writes them
  on before it takes more input, at most 32 KiB per call, and it drops
  what has been written, so the buffer stays bounded however little the
  sink takes, an error loses nothing and the call can be repeated. A flush
  without new input emits nothing, so a flush that was interrupted can
  start over.
- The end of a stream is written only by `finish`, `try_finish` or tokio's
  `shutdown`, not on drop: a program that gives up half-way leaves a
  truncated stream, which decoders detect, not a valid stream with part of
  the data.
- Decoding errors become `io::Error` with the `DecodeError` inside.
- The `tokio` feature, off by default, implements tokio's `AsyncRead` and
  `AsyncWrite` for the same types, over the same `Decoding` and `Encoding`.
  The adapters need only tokio's traits. The source or sink has to be
  `Unpin`: that avoids pin projection, which needs `unsafe` code or a macro
  dependency. The adapters start no task and do not depend on a tokio
  runtime.

The end-to-end peer streams through these adapters, and the `io_adapters`
fuzz target compares them with the one-shot functions over sources and
sinks that split and fail.

## Pools

`titanium_press::pool` (feature `tokio`) decides which encoding and
decoding operations go first when there are more than may run at the same
time. It is apart from the I/O adapters, which stay as they are, and has
two levels:

- `QueryPool` (low level) hands out permits. A query is any work that holds
  one. Waiting queries are in one ordered map by priority, an `i64`, with
  the largest or the smallest number first (`PriorityOrder`), and then by
  the order in which they came. A permit that is given back goes to the
  first of them in the same step, so queries wait only while all permits
  are in use. The order is strict: nothing is interrupted, and nothing gets
  ahead because it has waited for long.
- `ContextPool` (low level) lends streaming encoders and decoders with the
  allocations of earlier ones. It limits only the contexts that it keeps
  unused. An encoder from it writes the bytes of a new one: a reset leaves
  exactly the state of a new encoder, down to the unused parts of the ring
  and the tables. After at most 8 KiB of input it clears only the entries
  that the input can have made, found by its hashes, because to clear all
  500 KiB would take longer than to compress a short input. A decoder keeps
  its window, but matches cannot reach what is there from an earlier
  stream. Dropping a context half-way gives it back as well, except in a
  panic.
- `Pool` (high level) encodes and decodes whole inputs. A query goes to its
  `QueryPool` at once and runs on a thread for blocking work of the tokio
  runtime that made it, with a context of its `ContextPool`. The results
  and errors are those of the one-shot functions. Dropping the future takes
  the query out of the queue, or stops it after at most 256 KiB more of
  input or output.

A thread that has finished a query of a `Pool` runs the next one itself, if
that is one of the same runtime, since handing over to another thread takes
longer than a short query. After 10 ms it hands over all the same: the
runtime can use the thread for something else, and a runtime that shuts
down does not wait for the whole queue. Queries that come to their turn in
a runtime that has shut down end with `PoolError::NotRun`, and the queue
goes on.

The queue and DEFLATE-family output have no limit by default. Set
`QueryOptions::max_waiting` and `InflateOptions::max_output` for untrusted
requests. The dictionary codings default to 64 MiB per decoded resource.

The `pool_contexts` fuzz target compares contexts, used for one stream after
another, with new encoders and decoders.

## DEFLATE decoder

`titanium_press::deflate` decodes raw DEFLATE (RFC 1951); it is
implemented. Its modules:

- `huffman`: canonical Huffman decoding tables. An 11-bit primary
  literal/length table and an 8-bit primary distance table with
  subtables for longer codes; each entry packs the symbol value, its code
  length and its extra bits, so a literal or a length decodes in one
  lookup. Incomplete codes are accepted only where zlib accepts them.
  The primary part is built by writing each code once and doubling the
  filled part, so a small block's tables cost little to build.
- `inflate`: the state machine. Each step either completes or leaves the
  state untouched, so input and output can be split anywhere; input is
  taken a byte at a time only when a step needs it, except that the code
  lengths of a dynamic block are read eight bytes at a time while eight
  remain, giving back the whole bytes read ahead.
- `fast`: the inner loop, used while at least 15 input and 280 output
  bytes remain. It refills a 64-bit bit buffer eight bytes at a time,
  decodes up to three literals per refill and copies matches, from the
  output or the window, in chunks that may overrun the match end into the
  output slack; it gives back the whole bytes it read ahead. Its exact
  mode decodes the last 280 bytes of an output buffer one symbol per
  refill with exact copies, so a streaming call leaves the slow path
  only the end of the input.
- `window`: the history ring of the streaming decoder.
- `planes` (feature `std`): decoding from the middle of a stream, without
  the 32 KiB before it. The output is two planes of bytes that say for
  each byte what it is, or which byte of the unknown window. A match copies
  both planes alike, so the fast loop writes both with its usual copies.
  Once the window is known, a lookup per byte gives the output. Nothing
  that the decoder checks depends on the bytes of the window.

The streaming `Inflater` writes directly into the caller's output; a
match that reaches before the current output reads the window, which is
updated from each call's output afterwards. The window keeps the ceiling
(32 KiB), its capacity, the live history and the cursor apart. Its
capacity follows a `HistoryPolicy` as the demand `min(output, ceiling)`
grows (`Eager`, or the `Powers`, `Minimax` and `Terminal` reservation
schedules of the project's Lean research), and growth copies the live
history in order. With `WindowTransfer::Compact` a batch larger than the
window writes only its last window's worth of bytes and advances the
cursor by the batch length modulo the capacity; `Every` writes every byte.
The one-shot `inflate` decodes into a growing vector that is its own
history and keeps no window. Since the decoder writes into initialized
output, the vector grows in zeroed steps that double up to 256 KiB, so
zeroing stays a step ahead of the output and in cache; stored blocks are
appended straight from the input without zeroing. The capacity is
reserved from the expected size (twice the input, or a size the
container claims) up to 64 MiB, and doubles beyond it.

## zlib and gzip decoders

`titanium_press::zlib` and `titanium_press::gzip` wrap the DEFLATE decoder;
they are implemented in `decode.rs` files beside the encoders.
Their streaming decoders read the container fields in pieces of any size
and pass the body to an `Inflater`, checksumming its output as it goes;
the one-shot functions decode the body into one vector.

- zlib: the header check, method and window size (CINFO) are verified;
  the window size is the ceiling of the history, so a match reaching
  farther back is an error even when the bytes are in the output. A
  preset dictionary (FDICT) must have the stream's Adler-32 identifier;
  its last window's worth of bytes becomes the history.
- gzip: concatenated members decode as one stream by default, each with
  fresh history. The header CRC (FHCRC) is the low 16 bits of a CRC-32
  kept with its full 32-bit state over the whole header. The extra field,
  file name and comment are bounded by `GzipOptions`; the first member's
  header is reported. Bytes after a member that do not start another one
  are trailing data. The one-shot function takes the size field at the
  end of the input as a hint for the first member's capacity, ignored
  beyond the 1032:1 ratio DEFLATE allows; it is never trusted otherwise.
  A forged size field can still make one call reserve, without touching,
  up to 64 MiB (at most 1032 times the input and the output limit),
  which counts against systems that commit memory on reservation.

## Zstandard decoder

`titanium_press::zstd` decodes Zstandard frames (RFC 8878), one after the
other, and skips skippable ones. Its modules:

- `frame`: the headers of frames and blocks, read from a slice that may
  end anywhere.
- `decode/fse`: the FSE tables. A cell of 8 bytes has all that a state
  gives: the value of its symbol, the number of extra bits, and how to get
  to the next state. The tables of the predefined distributions are
  constants.
- `decode/huffman`: the Huffman codes of the literals, at most 11 bits, in
  one table of 4 KiB. The four streams of a block are decoded together,
  five symbols of each per load. A 1 bit below the loaded bits moves up
  with them and so tells how many are used up.
- `decode/literals` and `decode/sequences`: the two sections of a block.
- `decode/execute`: copies the literals and matches in chunks of 16 bytes
  that may write past their end, over what comes next.
- `decode/block`: decodes a block in one of two ways. The usual one copies
  each sequence as soon as it is decoded, into room for the largest block.
  It gives up at anything unusual, and then the other way starts over: it
  decodes all sequences first, which tells the exact size of the block or
  its first error, and then copies. So memory is made for what a block
  really has, and an error is the same however the input is split.

The history of a one-shot call is its output. Memory for that is reserved
once, from the sizes in the headers of all frames, but never more than the
headers of the blocks allow, and no more than 64 MiB or 16 times the input.
That is a guess: if the system does not have as much, the call takes less,
and the output grows with the blocks.

The streaming `Decoder` (`decode/stream`) decodes whole blocks into its own
memory, from the caller's input if a block is complete there, and hands out
the output from it. That memory grows with the output up to a window and
two blocks. Then the output goes on at its start, and the end of the older
output stays in reach until a whole window is after it. The input of a
block that came in pieces, its literals and its sequences take about 1 MiB
more at most.

Blocks decode to at most 128 KiB, or the window if that is smaller; both
decoders refuse larger ones, matches that reach farther back than the
window, and streams of bits that do not end exactly with their last symbol.
`DecodeOptions` limits the output and the window. A `Dictionary` with
tables or only content is in reach until the output of a frame is longer
than its window.

### Blocks on several threads

`zstd::decompress_parallel` decodes the blocks of a frame on several
threads, whichever encoder wrote it. The code is in `decode/parallel`.

- The literals and the sequences of a block can be decoded without the
  output before it. What they may need from earlier blocks is the last
  Huffman code and the last FSE tables. The headers tell which blocks have
  these, and a thread reads them there. So each thread takes the next
  blocks, a portion of about 128 KiB of output, and decodes both sections
  of each. An offset that comes from before the portion is left open.
- Once the portions before it are decoded as well, its place in the output
  is known, and the last offsets there. Then it can be copied. If the
  output is complete up to there, the portion goes right to it. If not, it
  goes to a draft, with a number of 16 bits for each byte. The numbers
  below 256 are the bytes themselves. Each of the others stands for a byte
  that is missing, because it comes from before the portion. A match
  copies numbers. So a number leads out of the portion in one step, through
  however many matches it came.
- When all bytes before a portion are known, whether in the output or in
  drafts, the missing ones can be found there. Then the portion is known
  as well, and any thread can write its bytes to the output, one lookup
  for each, at any time.
- So to find the missing bytes is all that goes from portion to portion.
  Those of a draft are sorted by how far before it they are. Once more of
  the output is known, threads find the ones that come from there, in each
  of the next few portions. When it is the turn of a portion, only those
  that come from the portion just before it are left, and several threads
  share them. Such work goes first, and a thread that is busy with other
  blocks looks for it after each one. Up to four threads that have nothing
  to do look for new work for some microseconds before they sleep.
- With up to four threads, the first portion that waits is left for the
  output, because a draft takes about three times as long.
- Nothing of this makes an error. If a block is malformed, a match reaches
  too far back or the output gets too long, the output ends before that
  portion, and the serial decoder goes on from there. So the output, the
  errors and the limits are those of one thread.
- XXH64 has no way to join the checksums of parts. One thread at a time
  moves it on over the output that is complete.
- At most 5/4 portions for each thread, and two more, are decoded and not
  known, and as many are in drafts. Portions that decode to more than twice
  the expected size are divided. A draft takes two bytes for each of its
  bytes, and up to about 0.6 MiB for its missing ones. There are at most
  65,280 of these, so a portion may need several drafts. In all, common
  frames took 1.5 to 6 MiB for each thread, and frames that are made to
  take much up to 15 MiB, in measurements with 2 to 32 threads.

A frame of less than 8 KiB, one that cannot decode to 512 KiB and one with
a dictionary are decoded on one thread.

### Frames on several threads

One frame is decoded about four times as fast at most, because its bytes
come from the ones before. No frame needs another one, though. So
`zstd::decompress_parallel` decodes several frames at the same time if it
can. Then no work goes from thread to thread, and the throughput has no
upper limit of its own. The code is in `decode/frames` and `decode/crew`.

- A thread decodes a frame right to its place in the output. For that the
  headers of all frames before it have to say how long their content is.
  So this ends at the first frame that does not say so. That one is decoded
  as above, and then the next ones are looked at.
- The frames are divided into jobs that have at least 256 KiB of output or
  of input: one large frame or some small ones. Each thread takes the next
  job until none is left.
- A thread that finds no job helps with those that others are at. For
  that, each thread looks for free ones before every block of a large
  frame. It takes its share of them, by how much its frame still decodes
  to, and they decode the other blocks of the frame together, as above.
  More threads can join them later on. This is for inputs with fewer frames
  than threads, and for the last frames if they are long.
- A thread that helps does less than one with a frame of its own, and it
  slows the others down. So only frames that have more than a quarter of what
  is left get their share rounded up. With many frames, some threads may have
  no work until fewer are left, and the throughput is best with at least as
  many frames as threads.
- The headers are not trusted. The size of a frame counts only if its
  blocks can decode to that much, and what the output has room for then is
  never more than for one thread. Once it is full, one more frame is
  decoded alone, which makes more room.
- As in a frame, nothing of this makes an error. If a job goes wrong, the
  threads leave the jobs after it, the output before it is kept, and the
  decoder of one thread goes on from there.

## Zstandard encoder

`zstd::Encoder` takes the input in pieces and `zstd::compress` as a whole.
Both write one frame, or several if asked ([below](#several-frames)), in
blocks of 128 KiB, or shorter ones from level 13 on, at a `Level` from 1 to
22 or below 0. The modules, in `encode`:

- `level`: the settings of each level. Those of the match finders up to
  level 12 are like the ones of the reference implementation.
- `fast` and `double`: the parsers of levels 1 to 4. They look up the last
  position of a hash, or of two, and take the first match. The levels below
  0 use `fast` with longer steps: level -5 skips 4 more positions than level
  1 from one pair to the next. They also write literals without a Huffman
  code, which saves time in both directions.
- `rows`: the parser of levels 5 to 12. Each hash has a row of its last 15,
  31 or 63 positions, with a byte of the hash for each, so one comparison
  of vectors tells which ones are worth a look. The best match of a few
  positions in a row is taken. On x86-64 the encoder asks the processor in
  advance for the rows and candidates that it will need; that hint is all
  that `zstd/prefetch/x86_64.rs` does.
- `pairs`: finds the matches for levels 13 to 15, at every position of a
  block. One set of rows is for matches of 5 bytes and more, and one for
  those of 8, which it finds much farther back.
- `forest` and `grove`: find the matches for levels 16 to 22, and for short
  inputs from level 13 on, with the binary trees that the xz encoder uses as
  well (`trees`), and those of 3 bytes with a small table.
- `optimal` and `prices`: the parser of these levels
  ([below](#optimal-parsing)).
- `blocks` and `split`: go from its drafts to blocks.
- `matches`: what the parsers share, and the literals, sequences and last
  offsets that they produce.
- `block`, `literals`, `sequences`, `huffman`, `fse` and `bits`: write a
  block from those. A new Huffman code or FSE table is written only if it
  saves more than its description takes, compared to the last one and the
  predefined one. A block that does not get smaller is stored.

### Optimal parsing

From level 13 on, the encoder knows all matches of a block that could be of
use: for each position the nearest one of every length that was found. It
chooses among them, and among the last three offsets, what takes the fewest
bits. `optimal` goes over the positions in order, and to each one it keeps
the cheapest way, whose last step is a literal or a match.

What a literal, a length or an offset costs depends on how often it occurs in
the block, which is known only after the parse. So `prices` takes the numbers
from the draft of the 128 KiB before. At the start of a segment there is none.
There the encoder makes a first draft with a rough guess, only for the numbers
of the second one. After a `flush` a draft can be very short. Then the numbers
of those before it still count, for as much as is missing to a full one.

Prices that come from a parse can be a trap: what is dear is not used, and
what is not used stays dear. So level 19 and those above make a second draft
of every 128 KiB with the rough guess, and go on with the better one.

Where the data changes, new codes can save more than their description takes.
So `split` looks at the tokens of a draft about every 4 KiB, adds up the
entropy of what is between any two of these places, and chooses the blocks
with the smallest sum. From level 18 on, each of these is then parsed once
more, with the numbers from its own part of the draft. All arithmetic is with
integers, so every machine makes the same choices.

For inputs of up to 256 KiB, trees do not take more time than rows. There
levels 13 to 15 use them as well, level 14 and those above parse each block
once more, and level 15 and those above make the second draft.

### Segments

After every segment of the input the encoder starts over: it forgets the
tables and the last offsets of the blocks before, and all input but the
last part of it, the history of the segment. Segments are 2 MiB long at
levels up to 8 and 4 MiB up to level 15, with a history of 64 KiB to 4 MiB.
So the blocks of a segment depend only on the segment and its history, and
several threads can write segments that join to exactly the output of one
thread.

The match finders of levels up to 4 take note of only some positions, which
ones depends on the matches before. So a segment starts with a table that
is made from its history alone, which takes a few percent of the time. The
rows of the higher levels have every position. There the positions of the
history are in the rows already, in the same order as if they had just been
inserted, and older ones are not used.

`zstd::compress_parallel` does that, with the scheduling of the DEFLATE
functions ([below](#several-threads)): each thread takes the next job, some
segments in a row, compresses it on its own, and copies the output to its
place once all lengths before it are known. At the start of a job the
thread has to go over the history again, which the encoder of one thread
saves from level 5 on. So a job has up to four segments while there is much
input left. The last ones have one, so that the threads end at about the
same time.

From level 16 on, the history is the whole window, up to 128 MiB. To go over
that again for a segment would take far too long, so the trees go on from one
segment to the next. The rest starts over there as at the other levels, after
every 1 MiB, or 2 MiB from level 20 on. What the trees find depends on the
input alone, not on the matches that the parser takes. They compare up to
264 bytes, so the encoder waits for so many behind a segment. The positions
in the trees have 32 bits. In a frame of more than 1 GiB they are counted
from a later start after a while.

At these levels several threads grow the same trees (`grove`). As for xz, the
strings are divided into parts by a hash of their first bytes, and each part
goes from segment to segment on its own. A thread that takes the next segment
first helps to find the matches there and in all segments before it, and then
parses it, for which it needs nothing else from them.

A decoder does not notice any of this: the frame has one window, and
matches just do not reach behind the history at the start of a segment. An
encoder does not know the last offsets there, so it does not refer to them
until it has set them itself.

### Several frames

A decoder needs the data before a segment for its history, so it cannot
start there. It can start at a frame. With a frame size
(`EncodeOptions::frame_size`), `zstd::compress_with` ends the frame after so
many bytes of input and starts another one, as if each part of the input was
compressed on its own. Then every frame forgets the data before it, which
costs space, more at higher levels: for the Silesia corpus from 0.02% at
level 1 to 0.3% at level 12 with 16 MiB, and from 0.1% to 1.9% with 4 MiB.

The segments start over with every frame, so nothing changes for the
threads of `zstd::compress_parallel_with`. Their jobs end where a segment or
a frame does, and frames that are shorter than a segment go together.

To decode several frames at the same time, it helps to know how long the
content of each one is. The header says so, but it comes first. So with a
frame size, the streaming encoder holds the blocks of a frame back until its
end. A `flush` cannot wait for that. Then the header goes out without the
size, and the other blocks follow as they are made. The frame itself goes
on, so that a flush costs no more space than without frames. Frames of more
than 128 MiB are never held back, which bounds the memory.

Nothing in the format tells whether another frame comes. So the streaming
encoder also keeps the last byte of a frame until the next one goes out. A
program that stops in between then leaves a truncated stream, and not a
valid one with part of the data.

## DEFLATE encoder

`titanium_press::deflate::Deflater` (streaming) and `deflate::deflate`
(one shot) compress at a `Level` from 0 to 9, in `deflate/encode/`:

- `window`: a ring of the last 64 KiB of input, shared by the parsers.
  A position in it is the low 16 bits of a stream offset, so nothing
  slides and no position is rebased within a segment (see below). The
  ring keeps the 32 KiB before the parse position and the input of the
  block in progress, from which the block's literals are written. A
  table entry older than the ring names a position that holds other
  bytes of the stream: every candidate match is compared byte by byte
  and must lie at most 32 KiB back; a hash hit alone proves nothing.
- `fast` (level 1): greedy parsing with a table of the two latest
  positions of each 4-byte hash.
- `chain` (levels 2 to 9): greedy parsing at levels 2 and 3 and lazy matching at
  4 to 9. A three-byte hash finds nearby triples. The main chains normally hash
  four bytes. A link holds four earlier positions. The search reads the next
  link ahead and stops when that link would repeat the same four candidates. A
  chain normally ends where it reaches a position more than 32 KiB back. So that
  no chain head stays long enough to read as a recent position again, every 24
  to 29 KiB of parsing the heads older than 32 KiB are moved to just outside the
  window, at points that depend only on the data and the flushes. Links are not
  cleared: one that keeps a position until it reads as recent costs search time
  up to the level's depth. At levels 8 and 9, after 16 positions a deep search
  with a known prefix of at least seven bytes may instead probe the middle and
  end of the prefix it needs. It follows the chain starting furthest back for
  the rest of the same budget. The shifted source must be within the actual
  history, including at stream start.
- The minimum match length comes from the previous block's codes and a
  literal-only estimate. Levels 2 to 9 also check 256 bytes of lookahead
  at the start of a block and after about 4 KiB of ordinary parsing.
  With at most five distinct bytes, they use an eight-byte key, omit
  near-table updates and seek at least nine bytes. They check again
  after 256 bytes in this mode. On richer input an old prediction of
  eight or nine falls back to three. A pending lazy match may cross
  the change. The two key widths share storage. Stale entries may
  miss opportunities, but every match is verified. Short tails keep
  the current mode and final blocks skip unused prediction work.
- Segments: after every 1 MiB of input (`Deflater::SEGMENT_LEN`), once
  more follows, a stream flushes and starts over. The ring keeps only the
  last 32 KiB, the tables are cleared and entered again from these bytes,
  and every prediction is made anew. The state is then exactly that of a
  new encoder that is given these 32 KiB (`Deflater::for_segment`), down
  to the unused parts of the ring and the tables. So encoders that each
  compress some segments write the bytes of a single encoder when their
  outputs are joined in order. Without this, the minimum match length, the
  key width, the ends of the blocks and what is left in old links would
  tie the parse to all of the input before it. Level 0 does not start
  over.
- The start of a segment (`chain/predict`): levels 2 to 9 parse the last
  6 KiB before it as two blocks that are not written, with a shallow
  search. They predict the first block of the segment as any block
  predicts the next one. That block ends after 24 KiB, since it is
  predicted from less than the others. A preset dictionary gets no such
  parse, which would cost short messages more than it saves.
- A segment costs a sync marker, a shorter last block and a rougher
  prediction for the first one. Compared with an encoder that never starts
  over, the Silesia corpus and three large files, on which the lengths
  above were tuned, give 0.002 to 0.008% fewer bytes at levels 2 to 9 and
  less than 0.001% more at level 1. No file grows by more than 0.062%. Ten
  other files give 0.01 to 0.03% more bytes together, and none of them
  grows by more than 0.094%. There is no such bound for all data: zeros
  grow by 1.4%, to 0.12% of their size, and data made so that the end of
  every segment misleads the prediction for the next one by up to 4%. The
  encoder runs about 1% more instructions.
- `block`: blocks of at most 48 KiB of input and 16384 matches, kept as
  the matches with the number of literals before each, and written as
  the smallest of a stored, fixed or dynamic block by exact bit count.
- `codes`: the symbol tables and the packed code tables that a block is
  written from.
- `huffman`: length-limited canonical codes (15 bits, 7 for the
  code-length code), always complete.
- `writer`: the 64-bit bit writer, and the sink that writes the symbols
  of a block into output reserved by its exact bit count.

The parsers only advance with a full lookahead and blocks end at
positions that depend only on the data, so the output does not depend on
how the input is split, except at a `flush` (a sync flush).
`zlib::Encoder` (with preset dictionaries) and `gzip::Encoder` (with
optional header fields) wrap it. Sequence storage is reserved from
the first write and grows as needed. On x86-64 a new encoder at
levels 2 to 9 requests about 513 KiB of heap, or 193 KiB at level 1,
plus up to 128 KiB of sequence entries for a full block. This excludes
caller output. Raw one-shot compression at levels 2 to 9 uses 8,192
links for messages up to 8 KiB. All inserted positions fit that table,
so the choices are identical to streaming with 32,768 links.
See the [encoder measurements](../bench/research/deflate.md).

## Brotli decoder

`titanium_press::brotli` decodes Brotli (RFC 7932); it is implemented, in
`brotli/decode/`. Windows of more than 24 bits, an extension of the format,
are an error. The parts:

- `header` reads the header of a meta-block, `prefix` the prefix codes in it,
  and `huffman` makes the tables to decode with. The codes of Brotli are
  complete, so every table entry has a meaning. An entry holds the bits to
  take, extra bits included, so a symbol takes one lookup, or two if its code
  is long. The tables stay in vectors that later meta-blocks use again.
- `block`: what the commands of a meta-block are decoded with. It knows
  nothing of the output, so all loops share it.
- `core`: the state machine. As in the DEFLATE decoder, each step either
  completes or leaves the state untouched, so input and output can be split
  anywhere.
- `fast`: the loop for the middle of the stream. It takes eight bytes of
  input at a time, copies in chunks that may write past the end of a copy,
  and stops before anything that needs the state machine: the end of a block
  or of the input, or the last bytes of the output.
- `dictionary`: the words of the format's static dictionary, as the file
  `dictionary.bin`, and their 121 transforms.

The output and the errors have the types of the DEFLATE family: `Progress`,
`Status` and `DecodeError`, whose variant `Brotli` has the reason
(`brotli::FormatError`). The streaming `Decoder` keeps its history in the
`Window` of the DEFLATE decoder. It grows in powers of two up to the size
that the stream asks for, but not beyond twice the output so far, so a
header alone cannot make the decoder take 16 MiB. The one-shot `decompress`
decodes into a growing vector that is its own history. It grows in steps of
at most 256 KiB of zeros, so a short stream that claims a long output cannot
make it take much more memory than it writes.

## Brotli encoder

`brotli::Encoder` (streaming) and `brotli::compress` (one shot) compress at
a `brotli::Level` from 0 to 11, in `brotli/encode/`. The level fixes the
window, from 256 KiB to 16 MiB.

- Segments: a meta-block holds 1 MiB of input, or less at the end and at a
  `flush`. Its commands depend on its own bytes, on the window before it and
  on its place in the stream, but not on how the segments before it were
  parsed or written: the last distances do not count at its start, no
  symbol statistics are carried over, and what a table holds of the window
  does not depend on the parse. An empty metadata block of at most 2 bytes
  makes it end at a byte boundary. So encoders that each write some segments
  give the bytes of a single one when their outputs are joined. That is
  tested as such and is the ground of `compress_parallel`.
- Stripes: some segments in a row, 16 MiB of input at levels 0 to 4, 32 MiB
  at 5 to 9 and 64 MiB at 10 and 11. No copy goes back over the start of a
  stripe. Behind each one, if there is more than one, a metadata block of 18
  bytes says where it started (`marker`), which decoders have to skip, so
  the stream is a usual one. Compared with an encoder without stripes, that
  costs 0.04 to 0.15% of the size of the joined Silesia corpus (212 MB), and
  at most 0.34% for one of its files.
- `finder` (levels 0 to 9): greedy parsing with a table of the latest
  position of each hash at levels 0 to 2, and lazy parsing from rows of the 8
  to 256 latest positions of each hash at levels 3 to 9. Every position (at
  levels 0 and 1 every fourth and second one) enters, whatever the parse
  does. The bytes of a table entry that are not the position are more bits of
  the hash, so most wrong candidates are never read.
- `optimal` (levels 10 and 11): all useful copies of a segment and the words
  of the static dictionary, then a shortest path at prices that are learned
  from the commands of the pass before.
- `writer`: from commands to bits. It picks the distance parameters, divides
  literals, commands and distances into blocks, joins similar histograms and
  makes the context maps, as far as the level goes: one code for each
  category at levels 0 to 3, from 4 on blocks in one pass and codes by the
  context of a distance, from 5 on also by that of a literal, and many rounds
  at 10 and 11. Costs are integers, so the output is the same on every
  machine. A meta-block is never more than a few bytes longer than its input,
  since the uncompressed form is always at hand.

The parse of a segment starts once all of it is there or at a flush, so the
output does not depend on how the input is split. The tables take between 128
KiB and 32 MiB at levels 0 to 9, and about 100 to 150 MiB at 10 and 11; an
input of up to 1 MiB takes tables for its size only if its length is known.

## xz decoder

`titanium_press::xz` decodes the xz container and the LZMA2 compression in
it. The parts of the decoder:

- `header.rs` and `index.rs` read the container and check every size,
  padding byte, reserved bit and CRC, as strictly as liblzma. The index
  lists the sizes of all blocks and can be as long as the stream, so it is
  not stored: a SHA-256 of the sizes that it lists must be that of the
  sizes that the blocks had.
- `decode/machine.rs` is the one state machine that reads streams, blocks
  and chunks and finds every error. The streaming decoder and the one-shot
  function both run it. They differ only in the sink that takes the output
  (`decode/sink.rs`), so they agree about data, errors and limits however
  the input is split. `decode/parallel.rs` runs it on [several
  threads](#several-threads).
- `decode/lzma.rs` and `decode/range.rs` decode the LZMA data of a chunk.
  A chunk has at most 64 KiB of it and is decoded only when all of it is
  there. So the inner loop does not have to stop for input, only for
  output, at any byte. It reads zeros after the end of the data, and the
  caller finds out before it takes the result.
- `filter/` undoes the Delta and BCJ filters: over a whole block at once,
  or in pieces, where the last bytes wait until it is known what follows
  them.

Nearly all the time goes into the decoding of single bits, each with a
model that depends on the bits before it. The bits of literals, lengths and
distances cannot be predicted well, so they are decoded without a branch,
and both models that may come next are loaded before the bit is known.
Only the decisions between kinds of symbols are branches. The tables have
sizes that are powers of two, so that a masked index needs no bounds check.

The memory follows from the data and not from what a header claims:

- The one-shot function decodes into the output vector, which is also the
  dictionary. The vector grows chunk by chunk. A chunk header can claim
  2 MiB of output that is not there, so a step of the decoder is never
  longer than what the data of the chunk can decode to.
- The streaming decoder keeps its latest output in a window as large as the
  dictionary. It starts with 64 KiB and doubles when the output has filled
  it; at its full size it becomes a ring. A stream that is long enough can
  still fill the dictionary that it declares, up to 4 GiB, so
  `DecodeOptions::max_dictionary` limits that. The parts of a chunk that
  came in pieces and the data in the filters are at most 64 KiB each, in
  vectors that may have room for twice as much.
- LZMA2 can expand data about 7000 times. `DecodeOptions::max_output` is
  exact, as for the other formats, and every decoder finds it at the same
  byte: an error in the data behind the limit is not reported.

## xz encoder

`xz::compress` and `xz::Encoder` write one stream with the LZMA2 filter, in
one block unless the input is long. The levels have the dictionary sizes and
search limits of the presets of `xz`. LZMA codes every bit with a
probability that depends on all bits before it, so most encoders work
through a block strictly in order. This one divides the work such that
only the last step has to:

1. *Search.* Levels 4 to 9 look for the matches at every position before
   anything is chosen (`trees`). The positions are divided into
   classes by a hash of their first 4 bytes, each with a binary tree that is
   ordered by the strings and by age. A search sees no other class, and
   nothing that is farther back than the dictionary. The classes are dealt
   out to up to 256 parts, whose nodes fit into the cache. This makes the
   search faster on one thread as well, and the parts can work apart.
   Levels 0 to 3 use hash chains with an index for each segment
   (`encode/chains.rs`), which are searched only where the parser asks.
   Short segments, as after a flush, share one.
2. *Parse.* A block is divided into segments of 1 MiB. The tokens of a
   segment are chosen without anything that the encoder made of the data
   before it (`encode/parse.rs`), though matches reach back into that data
   as far as the dictionary. Two things are missing then. The prices of the
   optimal parser come from a dry run over the last 32 KiB before the
   segment. And the parser does not know the latest distances, so no token
   repeats one of them until the segment itself has set it.

   A dry run can mislead: the parser takes what is cheap in its model, and
   the model learns only from what the parser takes. A new model takes every
   literal for 8 bits. In the digits of hashes there is a match of a few
   bytes nearly everywhere. It costs less than its bytes would as such
   literals, but more than they really would, 4 bits each, and the parser
   never finds that out. So there is a second dry run if the segment has at
   least 128 KiB and the one before it 32 KiB. The model of that run has
   learned the 32 KiB as literals, and in the first half its parser passes
   over the matches of 4 to 7 bytes that go back to data before the 32 KiB.
   The parser that makes the second half smaller goes on with the segment.
3. *Code.* The tokens are coded one segment after the other, with the
   probabilities and distances that the encoder really has by then
   (`encode/range.rs`). No state starts over at the end of a segment. This
   step takes 1% to 2% of the time.

The output is a function of the input, the options and the places of
flushes. The streaming encoder keeps the dictionary, the 32 KiB for the dry
run and the segment that is not full yet. It compresses a segment when the
72 bytes after it are there as well, since the trees compare strings of up
to 64 bytes. After a flush the positions at the end wait until they can be
compared in full, so that no tree depends on where a flush was.

Decoders can work on several blocks at the same time, but a new block
cannot refer to the data before it. Unless `EncodeOptions::block_size` says
something else, a block ends after 48 times the dictionary size, but not
before 24 MiB. The files of the Silesia corpus set these numbers: a second
block makes such a file larger by 2 to 4 KB at level 0, 1 to 7 KB at level
1, 3 to 83 KB at level 6 and 25 to 231 KB at level 9, so blocks of this
length cost up to 0.1% for each kind of data. At level 6, blocks of 24 MiB
instead of 384 MiB make the whole corpus 0.5% larger, and text 1.6%.

What a new block costs depends much more on the place where it starts than
on the length of the blocks: in the Silesia corpus at level 6 anything from
250 bytes to 120 KB, and least where one file ends and another one starts. So
`EncodeOptions::block_budget` does not say where blocks end, but how much
they may cost in all, as a share of the output (`encode/blocks/`):

1. *Scan.* One of 64 strings of 8 bytes, chosen by a hash, is looked up in a
   table of the latest ones. So are the 16 and the 32 bytes from the same
   place, as 8 bytes often have a copy by chance in a genome or in text in
   UTF-16. One of 256 strings of 4 bytes stands for the shorter matches.
   What a match with the latest copy saves is lost if a block starts between
   the two. A match has fewer strings than bytes, so each counts for some
   more bytes, as far as there is room. The sums over the matches are the
   estimates for all places after a whole number of MiB. In a genome or
   among random numbers, even the best matches are ones by chance. They get
   longer with the data before them, so there every block costs a share of
   the window behind its start, if that is longer than 1 MiB. The scan takes
   about 5 ms for each MiB on one thread, and the threads share it.
2. *Plan.* A decoder with a thread for every block needs the time of the
   longest one. That is measured in packed bytes, with a small share for the
   bytes that come out. Data that cannot be compressed counts little, as it
   is only copied. The plan has the shortest longest block that the budget
   allows, found by halving: for a given length, the cheapest cuts come from
   one pass over the places. A plan that saves a decoder less than a quarter
   of the time is not worth its cost, so short inputs often stay in one
   block.

All of this is done with integers, so the output is the same on every
machine and for any number of threads. The streaming encoder cannot look
ahead and leaves a budget aside.

The estimates are not always good. For most data the blocks cost about half
of the budget, but for random words up to four times as much as it allows.
The scan does not know that a match takes only a few bits if it has the
distance of one just before it. So data that comes again and again with a
changed byte in every nine can cost up to twelve times the budget.

Data that cannot be compressed is stored, in units of up to 64 KiB. Which
units these are follows from their tokens alone and not from the state that
they would be coded with, and the state starts over after them.

A tree node has 20 bytes: the first 8 bytes of its string, which decide
most comparisons without a look at the data, its position and two links.
With a full dictionary the trees need 23 to 30 bytes for each of its bytes,
about 250 MB at level 6 and 1.6 GB at level 9, but they grow only as far as
the data does. The trees are in up to 256 parts by a hash of the strings, and
a part gives memory back when other data give it far fewer strings. An input
that fits into the first segment gets the smallest dictionary that holds it,
so small inputs need little memory, and their decoders as well.

## bzip2 decoder

`titanium_press::bzip2` decodes bzip2 streams; it is implemented. The only
description of the format is its reference implementation, so the decoder
accepts what bzip2 1.0.8 accepts, but for Huffman codes that need more bits
than there are: a table with such a code is an error once the block uses
it. A stream is a chain of blocks that start at any bit. Its modules, in
`bzip2/decode/`:

- `block`: the state machine that reads a block. It can stop for more input
  before every field and every symbol and goes on from there, so nothing is
  read twice however the input is split. While 136 bytes of input remain it
  reads the 50 symbols between two selectors in one go.
- `code`: the Huffman tables, 1,024 entries for the codes of up to 10 bits.
  Longer ones, up to 20 bits, are found by comparing with the last code of
  each length. An entry holds what the next step needs, the place in the
  move-to-front list or the digit of a run length, not the symbol.
- `column`: from the symbols to the last column of the sorted block, kept
  as runs of equal bytes: usually that is a fraction of its length. The
  first 16 places of the list are in two registers. Whether a symbol is a
  digit or a place is as good as random, so there is no branch on that.
- `inverse`: the inverse of the sorting. A table with a link for every row
  leads from each byte of the text to the next, and almost every step is a
  cache miss. So the text is cut into chains at about every 1,024th row, and
  32 of them are followed at the same time, each until it comes to the start
  of another one. In the end the pieces are put in order.
- `runs`: the run-length code of the text, four equal bytes and the number of
  those that follow, looked for eight bytes at a time.
- `random`: blocks whose text was changed with a table of numbers, as bzip2
  did it for repetitive data before version 0.9.5.

Both decoders take in a whole block before they give out any of its data,
and only once its checksum is right. The limit is checked before that too,
so a block that would exceed it gives no data. The memory follows from the
length of the blocks, at most 900,000 bytes: about 10 bytes for each of
them, and the output of the one-shot function.

## bzip2 encoder

`titanium_press::bzip2::Encoder` (streaming) and `bzip2::compress` (one
shot) compress at a `Level` from 1 to 9, the size of the blocks in units
of 100,000 bytes, in `bzip2/encode/`:

- `runs`: the first run-length step, which also divides the input into
  blocks. A run of a byte is cut into tokens after every 255 bytes from its
  start on. So the tokens depend on the input alone, and so does the place
  of each one in the text that all of them make. That text has a share for
  each block, and a block gets the tokens that start in its share. A share
  is 24 bytes shorter than a block may be, so that the last token always
  has room. In bzip2 a block gets tokens until it has its size. There it
  starts where the block before it is full, which depends on all of them.
  Here every block can be found on its own
  ([Several threads](#several-threads)).
- `sort`: the last bytes of all rotations of a block, in the order of the
  rotations (the Burrows-Wheeler transform). Only rotations that sort before
  both of their neighbours are compared, at most every second one, by up to
  60 bits at a time. Two passes over the block then place all others. How
  often one is compared is bounded for every input.
- `symbols`: the place of each byte in a list of the byte values to whose
  front it then moves, with the runs of the front as digits. The list is
  not kept in order. Every value has the time when it left the front, and
  its place is the number of later times, which are counted as bits. That
  takes as long for the last place as for the first one.
- `codes`: the Huffman tables and the one for each group of 50 symbols. As
  in bzip2, each group takes the table that codes it with the fewest bits,
  then each table is made anew for its groups, and so on for some rounds.
  Here the bits that name the table count as well. The first tables come
  from ranges of symbols, as in bzip2, or from groups with symbols of about
  the same size. Both ways are tried, on a part of the groups if the block
  has more than 25,000 symbols, and the better one goes on with all groups.
  A block of fewer than 40,000 symbols gets fewer than six tables, because
  their descriptions would take more than they save. No code is longer than
  17 bits, the most that bzip2 itself writes.
- `writer`: the bit writer and the sink that writes the symbols of a block
  into output reserved by their exact bit count.
- `block`: all steps for one block. No block needs another one.

A stream has no point where a decoder has all data so far but its end. So
a `flush` ends the stream, and more input starts another one behind it.

At level 9 the Silesia corpus and three large files, one after the other,
take 0.26% fewer bytes than with bzip2 1.0.8, and each of them takes fewer.
Pieces of these files take about 5% fewer bytes if they are 500 to 4,000
bytes long, and 0.3% fewer if they are 50,000 bytes long.

## LZ4 frames

`titanium_press::lz4` reads and writes LZ4 frames (version 1.6 of the
[frame format](https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md)).
The frames of an input decode as one stream by default, and skippable frames
are passed over. Frames that need a dictionary and legacy frames are errors.

### Decoding

- `block.rs` decodes the data of a block, which is a list of sequences: a
  literal run, then a match. A state machine takes any split of the input
  and output. Between the steps a loop over whole sequences runs as long as
  there is a margin of input and output. A length is checked as soon as it
  has been read, before any byte of the run or match is written, so the
  output before an error is the same in any split.
- `decode.rs` follows the frame: the blocks, their checksums (of the stored
  bytes), the content size and the checksum of the content. The streaming
  decoder writes into the caller's slice and keeps at most 64 KiB of history,
  only where a later match may need it. It never holds a whole block, so
  data of a block is given out before its checksum has been seen, as with
  the trailer of gzip. The one-shot decoder has its history in the output.
- A distance is checked against the history that exists: the output of the
  block, or of the frame if its blocks are linked. A block that decodes to
  more than the maximum in the header is an error. The restrictions for
  encoders at the end of a block (5 literals, no match from the last 11 on)
  are not checked: they keep simple decoders from writing beyond the output,
  which cannot happen here.

The one-shot function takes the content size as a hint for the room. It
ignores one that the input could not decode to (more than 255 times its
length), and reserves at most 64 MiB, or 32 times the length of the input,
without touching it.

### Encoding

The defaults are independent blocks of up to 4 MiB, each with a checksum of
its stored bytes, and no checksum of the content. The blocks of the `lz4`
tool have that size too. A match reaches back at most 64 KiB, so larger
blocks lose little to the ones whose matches may reach into earlier blocks.
A checksum of the content goes through all data in order, so it would limit
the speed of any number of threads. One-shot functions store the content
size, and the smallest block size that holds a short input.

The encoder cuts its input into segments of 1 MiB (`encode/mod.rs`), as the
DEFLATE encoder does. At the start of each one the parser starts over with
the last 64 KiB as its history, and no match goes past the end of a segment.
So the matches in a segment depend only on the segment and the 64 KiB before
it. A block of 4 MiB is made of up to 4 segments, and a segment of up to 16
blocks of 64 KiB. Independent blocks have no history before their start.

- Every segment ends as a block has to (`encode/sequence.rs`): its last 5
  bytes are literals, and no match starts in the last 11. So a block ends
  that way wherever its last segment starts. The reference decoder relies on
  this and refuses other blocks.
- A block that would not get smaller is stored as it is.
- Levels 1 and 2 (`encode/fast.rs`) are greedy: they take the match with the
  last position of the same hash. The hash covers 5 bytes, because a match
  of 4 gains only one byte. After 64 positions without a match the steps
  grow, so data without matches goes fast.
- Levels 3 to 12 (`encode/optimal.rs`) search hash chains. A match that no
  other one overlaps at its end is taken as it is. For a cluster of matches
  that overlap, the parser goes backward and finds the smallest size of the
  rest from each position on. That needs little: the distance always takes
  two bytes, so only the match that ends last is worth knowing at a
  position, and the rest of a match is a match as well. So cutting it only
  pays within its last 3 bytes, or to a length that fits in the token.
- To find all matches that go beyond the end of one, a search looks at its
  last 3 bytes and the one behind them, and goes backward and forward from
  there. Only the last 2 positions need searches of their own. So the depth
  of the search, which is all that differs between these levels, is not
  spent on the positions inside of a match.

### Encoding on several threads

`lz4::compress_parallel` (feature `std`, `lz4/parallel/encode.rs`) gives the
bytes of `lz4::compress` on any number of threads. The threads take the
segments in order, as jobs.

- If the blocks are not longer than a job, a job writes whole blocks.
- A block of 4 MiB has 4 segments, and its length comes before its bytes. So
  each job writes the sequences of its segment as if that was a block. Where
  two segments meet, the first sequence of the second one also takes the
  literals after the last match of the first one. Only the token of this
  sequence and the rest of its literal length change, all other bytes stay.
  The thread that ends the last job of a block writes those, adds up the
  length, decides whether the block is stored as it is, and computes its
  checksum over the parts without joining them.
- A block gets its place in the output once all before it are done. The
  thread that finds this out copies the parts there, while the others go on.
  This is as for [DEFLATE](#several-threads): no pass over the output at the
  end, a few operations per job one after the other, and longer jobs for
  many threads, so the throughput has no upper limit of its own.
- The checksum of the content is the exception. Each step of xxHash32 needs
  the one before, so one thread computes it, while the others compress.
  It is off by default for that reason.

### Decoding on several threads

`lz4::decompress_parallel` (feature `std`) gives the output or the error of
`lz4::decompress` on any number of threads.

- `lz4/parallel/scan.rs` goes from block to block by the lengths alone and
  cuts the input into jobs: blocks that may decode to 1 MiB or more, from
  128 KiB of input or more, or some small frames. Whatever is not regular is
  no job.
- Only the last block of a frame may be shorter than the others, unless the
  encoder had to end some early. So it is known where the output of a job
  starts, as long as the frames before it have a content size.
  `lz4/parallel/decode.rs` gives such jobs their places in the output, and
  the threads decode right into them. If a guess was wrong, all threads
  copy the pieces together at the end. A single job without a place makes
  that necessary as well, so then all jobs get buffers of their own.
- Whether an encoder ends its blocks early shows in the first one. If it is
  shorter than 1/8 of a full block, the scan adds up the lengths in it.
- The places take no more room than the output limit. If they need more than
  the one-shot decoder reserves for a content size, or more than the system
  has, no job gets one. Pages that stay untouched take no memory. If there
  is none for the copy at the end, one thread decodes everything again,
  which takes less.
- The front is the state of the serial decoder. It reads what is no job and
  jumps over the jobs in order: it adds up the length, checks the output
  limit, takes the error of a job, and computes the checksum of the content.
  So the first error in the stream wins, as on one thread.
- Once a job has an error, or all jobs together have more output than the
  limit, no more jobs start. If those under way might exceed the limit, the
  next one waits for what they really make. No job goes on after one byte
  more than the limit. So the threads hold about as much output as the
  limit allows, or twice that if it has to be copied at the end. No more
  threads start than there are jobs that the limit lets go on at a time.
- What runs one after the other is the scan, which reads a few bytes of each
  block, some operations per job, and the checksum of the content if there
  is one. The last one goes through all data, so it limits the speed: about
  8 threads decode as fast as one computes it. More would only push the
  output out of the cache before the checksum gets to it, so no more start.

A job of linked blocks can be decoded once the 64 KiB before it are known,
its window. To wait for the output of the job before would leave all work to
one thread, so the others go ahead as scouts (`lz4/parallel/ahead.rs`).

- A scout decodes a job without its window, to 16-bit codes: a byte, or the
  place in the window that the byte comes from. A match copies codes. Only
  the last 64 KiB of them count, so they are all that is kept, in a buffer
  that fits in the second-level cache. That makes a scout as fast as the
  decoder, although it goes over the same sequences.
- At the end of the job these codes are a map from the window before it to
  the window after it: one table lookup for each byte, some 40 us in all. So
  the windows of all jobs follow from the first one through the maps, long
  before the output is there. Then the usual decoder decodes the job into its
  place, with the window as its history. It checks everything, and it is the
  only one that writes output or reports errors. A map can only give a wrong
  window after a job with an error, and then nothing after that counts.
- If a window without any place turns up at the end of a block, all after it
  can be decoded at once, whatever the window of the job is. Only the
  blocks before it are left for later. At level 1 that happens in half of
  the jobs, on average after 400 KiB.
- 16 bits have room for 256 bytes and 65,280 places, but a match reaches
  65,535 bytes back. The farthest places share one code, which stands for
  a byte that is lost. Only the first 256 bytes of a job can get it. If it
  is still there at the end, there is no map, and the next job waits for the
  output of this one.
- A thread decodes the first job whose window is known, and goes ahead only
  if there is none (`lz4/parallel/plan.rs`). It waits if there are too many
  maps already, or if nothing is left but what others are about to find out.
- Each job but the first ones is gone over about twice. So a frame of linked
  blocks takes about twice the work of one with independent blocks, for any
  number of threads: with 4 of them it is about twice as fast as with one,
  and from there on it grows with their number. The maps are the part that
  runs one after the other. Jobs get longer with the number of threads, as
  long as there are enough for each, so this keeps its share.

## Several threads

With the `std` feature, `deflate::deflate_parallel`,
`zlib::compress_parallel` and `gzip::compress_parallel` compress one input
on several threads, and `deflate::inflate_parallel`,
`zlib::decompress_parallel` and `gzip::decompress_parallel` decode one
stream on several. They start scoped threads that end with the call, take
part with the calling thread, and give the output or the error of the
serial functions: the number of threads changes only the time. The code is
in `deflate/parallel/`. The same holds for the functions of Zstandard,
which divide the work in other ways: into [segments](#segments) and
[blocks](#blocks-on-several-threads). For bzip2 see
[its own section](#bzip2-on-several-threads).

Compression to DEFLATE:

- A job is a segment of the input: the encoder starts over there anyway,
  so an encoder that knows only the 32 KiB before it writes the bytes of
  the serial one ([DEFLATE encoder](#deflate-encoder)). From 64 threads on
  a job may have several segments. A thread keeps the allocations of its
  encoder from job to job.
- The output of a job is copied to its place as soon as the lengths of
  that of all jobs before it are known, by the thread that completes them
  and while the others go on. There is no pass over the output at the end
  and, as long as the jobs take about the same time, no thread that writes
  much more than its share of it. One after the other the threads
  only look up the place, a few operations per job. The jobs get longer
  with the number of threads, so that keeps the same share of the time,
  and the throughput has no upper limit of its own as long as the input
  has enough segments. What a call takes longer than its share of the work
  is, for each thread, its start and about the copy of one output.
- The checksums of the jobs are computed apart and joined with
  `Crc32::append` and `Adler32::append`.

Decompression of DEFLATE:

- A thread can start at a sync marker, the bytes `00 00 FF FF` of an empty
  stored block, which an encoder writes when it flushes: this one after
  every segment, tools like pigz after every block of theirs. Each thread
  takes a part of the input, looks for the first marker in it and decodes
  to the first marker after the part. A stream without a marker after the
  first 32 KiB of output is decoded on one thread. So are the gzip members
  after the first one.
- There it does not know the 32 KiB window. It decodes into two planes of
  bytes: one holds the byte, or the low half of its position in the
  window, and the other the high half, with the top bit set, or zero. A
  match copies both planes with the usual copy loop, so this is about as
  fast as to decode without other threads (`deflate/planes.rs`). With the
  window at hand, one table lookup for each byte that came from it gives
  the output.
- One decoder state, the front, is always that of the serial decoder. The
  output of a thread counts only if the front gets exactly to the place
  where the thread started, with a whole window and enough of the output
  limit left. Then the front moves over all of that output at once: it
  looks up the last 32 KiB for the next window, which takes some 10 us,
  and the rest is filled in at the same time as other parts. Otherwise the
  front decodes the part itself. So markers that are none, damaged
  streams and limits give what they give on one thread, and no work ahead
  of the front can change the result. Nor can it hold up the front: that
  waits for a thread only if this decodes the very output that comes next,
  or looks for the marker where the part starts. Output that starts at
  another place may go on for as long as it likes. It takes time from the
  front only if there are more threads than cores.
- The output of a part is a chain of runs of at most 256 KiB, and all of
  them refer to the window before the chain: the planes of a run start with
  the last 32 KiB of the planes before it. So the front looks up only one
  window for each part. The front also takes over the part it is in,
  because it is faster with the window. It decodes at most 1 MiB at a time,
  as a block has no greatest length.
- The planes are the larger part of the memory traffic. A thread therefore
  fills in the output of its own runs first, whose planes may still be in
  its cache, then decodes further ahead, and fills in that of other threads
  only if it may not: no run starts while 1 MiB of output for each thread
  waits to be filled in. The threads need two bytes of memory for each of
  these bytes and for the runs in progress, usually about 4 MiB for each
  thread and at most 8 MiB. The planes of a run that fails are kept only
  if the front waits for it. So this memory follows from the number of
  threads, whatever is in the input, but for a few words for each piece of
  the output.
- Moving the front is the only work that the threads do one after the
  other. Parts and runs get longer with the number of threads from 32 on,
  so this work keeps the same share of the time, and the throughput has no
  upper limit of its own. The memory for each thread grows as well then.
- The length of the parts follows from the ratio of the last few runs.
  Once a run has turned out to start at no marker, only runs that the front
  has passed count: the others may be no part of the stream, and their
  ratio could make the parts so short that they cost more than they save.
- Before the threads start, the size of the output is guessed from the
  gzip size field if that fits the first output, 32 KiB or more, and
  otherwise from that output alone. Then the call reserves four times the
  guess, or the size in that field if it is larger. It reserves at most 32
  times the input, or 64 MiB, and never more than the output limit; if the
  system does not have that much, it tries less. Where the system hands out
  memory on demand, only what is written counts. Output that finds no room
  there is put together with the rest at the end, so for a moment it is in
  memory twice.

### Brotli

`brotli::compress_parallel` and `brotli::decompress_parallel` do the same for
Brotli, in `brotli/encode/parallel.rs` and `brotli/decode/parallel.rs`.

- Compression: a thread that goes on behind its last
  [segment](#brotli-encoder) has the window in its tables. Elsewhere it
  first has to enter the window, unless the segment starts a stripe. That
  takes up to a third of the time for a segment at most levels, and 0.4 to
  1.4 times that time at 6, 10 and 11. So a thread gets a run of segments:
  its share of the input, but at most a stripe, and at levels 0 and 1,
  whose windows are short, at most 4 segments.
- When no run is left, a thread takes over the second half of what the
  thread with the most segments left has not begun yet, at levels 6, 10 and
  11 only if that is more than one segment. So at the end threads are idle
  for the time of about one to three segments, by a simulation with the
  measured times for the segments of the Silesia corpus on 4 to 64 threads.
- The place of an output is known once all segments before it are done.
  Each thread copies its own outputs there: after each segment those whose
  places are known by then, and the rest when it is out of work and waits
  for the other threads. One after the other, the threads do only a few
  operations for each segment.
- The cost is memory: the output of a run waits for all runs before it.
  That is mostly about the output of one stripe for each thread, or nearly
  the whole stream if each thread has only one run, and never more than the
  stream.
- Decompression: Brotli leaves no room for the method used for DEFLATE. The
  code of a literal can depend on the two bytes before it, so a thread that
  does not know them cannot even find the ends of the symbols. Instead the
  encoder makes stripes that decode without anything before them but the
  position, the window size and those two bytes, which the marker says. The
  last marker stands at the end of the stream and each one leads to the one
  before, so the threads find them without a search.
- A marker is untrusted. A thread decodes a stripe straight to its place in
  the output, and it fails if a copy goes back before the stripe, if one of
  the last distances is used before the stripe has set it, if the output does
  not fill the place exactly, if input is left, or if the stream ends with
  another stripe than the last one or not at all. In the end the two bytes
  of each marker are compared with the output. If any of this fails, the
  serial decoder decodes the whole stream. So a forged marker cannot change
  the result, only cost up to about the time of one more decoding.
- The place for the output is allocated before decoding, so the size that the
  markers claim has to keep a ratio of at most 1024 to 1 to the input, and
  the output limit. Beyond either, the serial decoder is used.
- Streams of other encoders have no markers and are decoded on one thread.
  The speed-up is at most the number of stripes. Other methods were tried or
  worked out, among them a decoder that starts anywhere if the encoder does
  not use contexts (2.4% larger), and copies that are filled in later.

### xz on several threads

`xz -T` gives each thread a block of its own, which has to be large, since
no block can use the data of another: with a dictionary of 8 MiB the blocks
have 24 MiB, a short input keeps few threads busy, and the output is 0.5%
to 1.5% larger. `xz::compress_parallel` shares the work on one block and
writes what `xz::compress` does. The steps of the
[encoder](#xz-encoder) are tasks for the threads:

- The trees of a part only need that their positions come in order. So
  each part of a segment waits for the same part of the segment before
  and for nothing else, and up to 256 threads can search at the same time.
- A segment can be parsed as soon as its matches are there, whatever has
  become of the segments before it. For the levels with hash chains the
  indexes of the segments in reach are enough.
- The state that a segment is coded with comes from the segment before.
  The thread that codes that one also gets the state at its end, and it is
  1% to 2% of the work of the higher levels, but a quarter at level 0. When
  threads have nothing else to do they work out what a segment does to a
  state that they do not know (`encode/maps.rs`). Each probability moves by
  a function that never reverses the order of two values. Mostly, the
  lowest and the highest possible value have met after a few hundred bits,
  so all others have as well. Where they have not, as with fewer bits or
  with a pattern that repeats, the map keeps the bits. The first three
  tokens of a segment wait for the real state: after them the 12 kinds of
  latest tokens that LZMA distinguishes have become one, since a segment
  starts with a literal or a match with a new distance. Taking a state
  through such a map is all that is left to do in order.
- The output of a segment is copied to its place when the sizes before it
  are known, by any thread, while the others go on. CRCs are joined from
  those of the segments. A SHA-256 cannot be joined, so one thread at a
  time continues it, which limits that check to its speed.

The scheduler (`encode/parallel/mod.rs`) has one lock, which the threads
hold only to choose a task and to hand in its result. A thread takes the
task that brings the oldest open segment forward and starts a new segment
if there is none. The lists or the index of a segment, mostly up to 45 MB
and up to 100 MB for data with very many matches, are used again as soon as
no parser needs them, and up to three more segments than there are threads
wait for their parser. Four times as many can be open, so the threads stay
busy when a segment takes longer than those after it, and their tokens wait
for the state to code them with. Blocks with a size below 1 MiB are divided
among the threads as whole blocks.

`xz::decompress_parallel` decodes one file on several threads, in
`xz/decode/parallel.rs`:

- A thread can start only where LZMA2 resets the dictionary. That is at
  every block, such as those of `xz -T0` and `xz --block-size`, and at the
  chunks inside a block where the encoder chose to, as 7-Zip and
  fast-lzma2 can. Two planes as for DEFLATE are no help at other places:
  the byte before a literal selects the models that decode it, so without
  the window it is not even known where the next symbol starts. A block
  without resets is therefore decoded on one thread.
- A scan finds these places before any data is decoded. It runs the state
  machine of the serial decoder over all streams of the file, but goes
  past the data of the chunks, whose headers say how long it is and how
  much it decodes to. So the container is checked by the same rules. It
  takes one short step for each chunk, far less than 1 ms for 50 MB of
  input if the chunks are as long as usual.
- A job is a run of whole blocks or a part of a block, with at least
  about 0.1 ms of work if possible. For each one a thread runs the same
  state machine again, which decodes straight into the job's place in the
  output. So there is nothing to join at the end, and all that the threads
  do one after the other is to count up the number of the next job.
- The CRCs of the parts of a block are joined with `append`. SHA-256 and
  the filters go over the whole block. The thread that decodes the last
  part of it does that, one piece after the other, and stops if another
  thread has found an error. So that it can, a block of more than 1 MiB
  with filters is treated as one of parts even if it has only one.
- The jobs start in the order of the stream, but one that takes longer
  than a thread's share of all that is left goes ahead, just in time to
  end with the others. Any job has fewer of those ahead of it than there
  are threads. So with a processor for each thread, an error is found no
  later than on one thread, and yet no long job is left over at the end.
- All of this is for valid files. After an error in the container, in a
  job or in a check, all threads stop at the end of the chunk that they
  decode, and the serial decoder starts over and reports what it finds.
  With a processor for each thread, a damaged file therefore takes at most
  about twice as long as on one thread, and the time of the scan and of one
  chunk, which has up to 2 MiB of data. All threads together work longer
  than that.
- The output is allocated before it is decoded, with the size that the
  chunk headers claim. If that is more than the output limit or than the
  system has, or if a chunk claims more than 7100 times the length of its
  data, the serial decoder does the work. No valid data decodes to more
  than that: at best, 14 decisions of at least 0.022 bits make a match of
  273 bytes. So a false claim reserves no more than a valid file of that
  length could fill, and where the system hands out memory on demand it
  takes none.
- Besides the output, a thread needs about 40 KiB for its decoder. The list
  of the jobs is short, since jobs get longer with the input. The serial
  decoder does the work if there would be more than 131,072 of them and
  more than one for each KiB of input, as in a file of many tiny streams.

## bzip2 on several threads

With the `std` feature, `bzip2::compress_parallel` compresses one input and
`bzip2::decompress_parallel` decodes one on several threads, with the output
or the error of the serial functions. Like those for the DEFLATE family
([Several threads](#several-threads)), they are scoped threads that end with
the call. The code is in `bzip2/parallel/`.

Compression:

- A job is a block, or some blocks in a row from 64 threads on. Where one
  starts depends on the input alone, but on all of the input before it: on
  the length of the text that its runs make
  ([bzip2 encoder](#bzip2-encoder)). So the threads first look at parts of
  256 KiB and note how much text each one gives, with the runs at both ends
  apart, because these may go on in other parts. That takes about 1% of the
  instructions for most files of the Silesia corpus, and 3% for the one with
  the most runs. One after the other the parts then get their places in the
  text, a few operations for each, and they get longer with the number of
  threads, as the jobs do. From the place of its part, a job finds the first
  token of its block.
- The output of a job starts at a bit rather than a byte. Every job writes
  it from a whole byte on, and it is moved by the bits that are missing when
  it is copied to its place. As with DEFLATE, the thread that completes the
  jobs before a place does so as soon as their lengths are known. The place
  gets whole bytes: the bits left over from the job before, which the
  bookkeeping hands on, go in with it.
- The checksum of the stream follows from those of the blocks in the same
  step.

Decompression:

- No block needs another one, but only the end of a block tells where the
  next one starts, at any bit. So the threads search the input for the 48
  bits that every block starts with, 256 KiB at a time, and decode what
  follows them. The search takes about a hundredth of the time, and up to
  about half of it for data that is made to look like starts of blocks.
- One state, the front, is always that of the serial decoder. If the block
  that starts there has been decoded, the front moves over it: it compares
  the length and the checksum with those that the stream allows and reads
  what comes next. That takes the same few steps for a block of any length.
  The data gets its place in the output at once, and some thread expands the
  text there while the others go on, so there is no pass over the output at
  the end.
- Whatever the front does not accept, such as a block with an error or more
  output than the limit allows, is left to the serial decoder. It goes on
  from the front after the threads have ended, so errors and limits are its
  own.
- The 48 bits can also stand where no block starts, by chance about once in
  2^48 bits or because someone put them there. What is decoded from such a
  place counts for nothing, since the front never comes to it, but it takes
  time and memory. Three rules limit that. The block at the front comes
  before all others: if no thread has taken it, the next one that looks for
  work does, and it goes on only to blocks that follow it. No thread reads
  more input for a block than an encoder makes of one. And once the work in
  vain is more than 16 KiB, whatever the length of the input, no thread works
  ahead any more, and the serial decoder goes on alone. So such input takes
  longer than on one thread by the time of a few of the longest blocks at
  most, and by about as much for each thread that has no core of its own.
- What the threads do one after the other takes less than 1 us for each
  block, whatever its length, while one of 900,000 bytes takes about 10 ms in
  all and one of 1,000 bytes about 20 us. So the throughput grows with the
  threads for as long as there are enough blocks. If the last ones were
  short, a thread takes several of them at a time, but at most twice as many
  as it came to the last time, since what it gives back costs time too.
  Still, blocks of a few bytes, or of a few hundred that stand for fifty
  times as much data, can take up to about twice as long as on one thread.
- A thread needs the memory of a decoder, about 10 MB, and keeps the memory
  of one text to use it again. Texts that wait for the front or to be written
  take at most two of the longest blocks for each thread, then no thread
  starts another block that the front does not wait for.
- The room for the output is reserved before the threads start, four times
  the guess from the length of the first block, at most 32 times the input or
  64 MiB and never more than the output limit. Output that finds no room
  there is put together with the rest at the end, so for a moment it is in
  memory twice.

## Checksums

`titanium_press::checksum` has the checksums of the containers: CRC-32,
Adler-32, XXH64, xxHash32, CRC-64 and SHA-256. All take their input in
pieces of any size.

- CRC-32 and Adler-32 have kernels for processor instructions
  ([Hardware acceleration](#hardware-acceleration)).
- CRC-64 is portable code: tables for the eight bytes of a word, and five
  interleaved lanes of words, so that the lookups of one lane do not wait
  for those of another. That takes a few percent of the time that LZMA
  needs for the same data.
- SHA-256 is portable code as well. It is about 20 times slower than
  CRC-64, because each step needs the result of the one before.
- `append` joins the checksums of two parts of a stream, so that threads
  can compute them apart ([Several threads](#several-threads)). For a CRC
  it multiplies polynomials, once for each bit that is set in the length of
  the second part. XXH64, xxHash32 and SHA-256 have no such step: they have
  to see the data in order.

## Hardware acceleration

`titanium_press::accel` chooses, on each call, a backend for each family of
hot loops: CRC-32, Adler-32, the DEFLATE decoder's main loop, the loop of
the Zstandard decoder that decodes and executes sequences, and the match
search of the fastest Zstandard levels. A
backend is the portable Rust code or a kernel
that uses processor instructions of one or both kinds:

| Kind | Instructions |
|---|---|
| SIMD | SSE, AVX2 and AVX-512 on x86-64; Advanced SIMD (NEON) on aarch64 |
| Dedicated | PCLMULQDQ, VPCLMULQDQ, BMI1/BMI2; the Armv8 CRC-32 and PMULL instructions |

The first kernel of a family (the best first) that the processor supports,
detected at run time with `std::arch::is_x86_feature_detected!` or
`is_aarch64_feature_detected!`, and that the process-wide `accel::Policy`
permits is used; otherwise the portable code. Without the `std` feature
there is no run-time detection: a kernel is used only if the build enables
its instructions (`-C target-cpu`, `-C target-feature`). The kernels are
compiled only for targets whose ABI has vector registers (SSE2 on x86-64,
Advanced SIMD on aarch64), which leaves out the soft-float kernel targets.
The policy allows each kind
or not (`Policy::ACCELERATED`, the default, allows both;
`Policy::PORTABLE` neither), and `accel::backend` reports the choice.
Every kernel gives exactly the portable code's output, so changing the
policy mid-stream is harmless and compressed output does not depend on
the processor. `--cfg titanium_press_force_soft` removes every kernel at
build time. The
Linux x86-64 release build targets x86-64-v3 for GNU and musl.
Instructions beyond v3 require run-time support. AVX-512 is optional.

The kernels so far:

| Family | Kernels, the best first | Kinds |
|---|---|---|
| CRC-32 | x86-64: VPCLMULQDQ on four 512-bit (AVX-512) or 256-bit (AVX2) vectors, PCLMULQDQ on four 128-bit lanes with a Barrett reduction; aarch64: the CRC32X instruction on three interleaved streams combined with PMULL, or on one stream | Dedicated; the VPCLMULQDQ ones also SIMD |
| Inflate | x86-64: BMI1/BMI2 with SSSE3 match copies, BMI1/BMI2 alone | Dedicated; the first also SIMD |
| ZstdEncode | x86-64: BMI1/BMI2 | Dedicated |
| ZstdDecode | x86-64: BMI1/BMI2 with SSSE3 match copies | Dedicated and SIMD |
| Adler-32 | x86-64: AVX-512 with VNNI (VPDPBUSD), AVX-512BW, AVX2 (PSADBW byte sums, PMADDUBSW weighted sums); aarch64: Advanced SIMD | SIMD |

Inputs shorter than a kernel's minimum (32 bytes for CRC-32 on x86-64,
16 on aarch64, 64 for Adler-32) take the portable code; `accel::backend`
reports the kernel used for longer ones. The CRC-32 folding and shift
constants are derived in the modules' documentation and recomputed from
the polynomial by the tests.

The DEFLATE decoder's kernels run the portable fast loop's decoding, on the same
tables with the same checks in the same order, with the next table entry
looked up before each refill, bit fields extracted with `shrx` and
`bzhi`, input loads and literal stores without bounds checks, and
(SSSE3) 16-byte match copies with a `pshufb` repeat for distances below
16. Their bounds follow from the loop's input and output margins,
checked once per iteration; table lookups and matches that reach into
the streaming window stay bounds-checked. A kernel stops at its own,
larger output margin (291 bytes) and leaves the rest of the block to the
portable loop. aarch64 uses the portable loop. Each kernel has a second
form, made from the same generic function, that writes two planes.

The kernel of the Zstandard decoder decodes a sequence and executes it at
once, like the portable loop for blocks that go straight to the output:
the serial decoder, the streaming one, and frames that a thread decodes on
its own. It keeps the state of the bitstream in registers, takes fields
out with `shrx` and `bzhi`, and copies 32 bytes at a time without bounds
checks, or for offsets below 16 a pattern that `pshufb` repeats. Each
sequence is checked once before it is executed: its literals and its match
must end 32 bytes before the end of their buffers, and the match must
start in the output and the window. A sequence that fails this goes to the
portable loop, which copies exactly, reads from the window or dictionary
before the output, or reports the error. The portable loop also takes the
last sequence and those whose bits start in the first 45 bytes of the
bitstream. The parallel decoder of a single frame, which decodes blocks
before the ones in front of them are done, uses portable code.

The kernel of the Zstandard encoder is the parser `fast` of levels 1, 2
and below 0, with the same steps in the same order, so it finds the same
matches and leaves the same table. It shifts with `shrx` and `shlx` and
loads without bounds checks: a position is at least 8 bytes before the end
of the data, checked once for each step. An entry of the table is used only
if it lies in the history or before the position in the block. The other
levels use portable code.

The DEFLATE encoder's match search uses safe Rust. Most candidates fail the
four-byte tests. A trial accelerating longer matches with AVX2 had
a narrow benefit. The encoder still uses the checksum kernels.

The fuzz targets `inflate_accel` and `deflate_accel` compare the
backends that `accel::Policy` selects (portable, all kinds, no SIMD, no
dedicated instructions, and a policy per call) through the public API;
kernels that no policy selects on the fuzzing machine are covered by the
unit tests. `zstd_accel` does the same for Zstandard, in both
directions.

### Unsafe code

The kernels need `core::arch` intrinsics, and calling a
`#[target_feature]` function, or an intrinsic that loads or stores through
a raw pointer, is `unsafe`. That is the crate's only exception to
`unsafe_code = "deny"`
([tracking issue](https://github.com/OxiBelt/titanium-press/issues/23)):

- Only files named `x86_64.rs` or `aarch64.rs` under
  `crates/titanium-press/src/` may carry `#![allow(unsafe_code)]`;
  `tests/scripts/check_unsafe_scope.py` enforces it in CI.
- Each such module states its invariants at its top, and every `unsafe`
  block has a `SAFETY` comment (`clippy::undocumented_unsafe_blocks` is
  denied). A `#[target_feature]` function is called only after
  `has_feature!` of every feature it enables: detected at run time, or
  without `std` enabled for the whole build.
- Memory is reached through slices; raw pointers come only from a slice
  whose length the block has checked, and never outlive it.
- The unit tests compare every kernel the processor supports with the
  portable code, whatever the policy; CI runs them on x86-64 and aarch64
  runners, under Miri where Miri implements the intrinsics, without `std`
  for x86-64-v3 with PCLMULQDQ (compile-time detection; no AVX-512), and
  without kernels (`titanium_press_force_soft`).
- Each kernel is reviewed by a non-author before it lands
  ([independent review](../CONTRIBUTING.md#independent-review)).

## Dictionary compression transport

Version 0.2.0 adds the binary content codings of
[RFC 9842 sections 4 and 5](https://www.rfc-editor.org/rfc/rfc9842#section-4).
Applications negotiate the coding and supply the exact raw dictionary.
They own HTTPS, origin and access checks, caching, partitioning and eviction.
Keep secrets separate from attacker-controlled inputs and dictionaries.
Compressed sizes and timings can reveal similarities to either. The hash
identifies the dictionary and cannot authenticate the response.

- Cache SHA-256 with immutable bytes. Default to a 16 MiB dictionary
  ceiling, explicitly adjustable to 128 MiB. Share a separately prepared
  match index of at most 16 MiB across encoders. Verify the complete header
  before releasing any output. Limit decoded output to 64 MiB by default.
- For `dcz`, use raw Zstandard content with the same dictionary in every
  frame, a dictionary-dependent window limit and checksums on by default.
  For `dcb`, the prefix remains available outside the Brotli history
  window. Decode copies continuing into history per
  [RFC 9841](https://www.rfc-editor.org/rfc/rfc9841#section-3.2) and
  avoid emitting them for interoperability.
- Give streaming, pooled, serial and parallel encoding the same bytes
  unless explicitly flushed. Reuse the existing I/O adapters and priority
  queue. Keep at most 64 MiB by default of idle scratch across the two new
  formats and release dictionary references at the end of each lease.

A `dcz` header occupies 40 bytes and takes precedence over the generic
Zstandard skippable frame signature. Its payload may contain ordinary
skippable frames and multiple data frames. A repeated transport header is
an error. The encoder uses the largest permitted power of two strictly
below the RFC ceiling. The decoder accepts equality. Independent blocks
let workers compress one frame, and the decoder can distribute eligible
blocks or frames. A `dcb` header occupies 36 bytes. Its payload is one
Shared Brotli stream with at most 24 window bits. Workers encode segments
of 128 KiB and decode independent stripes when available. Both decoders
fall back to serial work when necessary.

On targets without pointer atomics, dictionaries and prepared indexes
share storage through `Rc`. The `dcb` streams own these handles and lend
them to the Brotli codec for each call. This keeps ordinary
`brotli::Encoder` and `brotli::Decoder` both `Send` and `Sync` even on
those targets. The `no_std` CI job checks this on `thumbv6m-none-eabi`.

The pools retain input buffers or history allocations separately from
the DEFLATE family. The two dictionary codings share one idle count per
direction and one byte budget across directions. Neither bound covers
active leases, queued inputs, dictionaries, indexes or returned output.
Prepare dictionaries outside runtime tasks. A query uses one blocking
worker and checks cancellation between bounded chunks and before finish.
